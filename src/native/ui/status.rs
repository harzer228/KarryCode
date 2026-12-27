//! A nonblocking, read-only view over the active tab. The normal event loop owns input.
use super::*;
use crate::native::{Provider, RequestPlan, events::OpKey, input_estimate};

#[derive(Default)]
pub(super) struct View {
    scroll: usize,
    panel: Option<Panel>,
    click: PanelClick,
}

impl View {
    pub(super) fn is_open(&self) -> bool {
        self.panel.is_some()
    }
}

#[derive(Default)]
pub(super) struct HintFrame {
    pub offset: usize,
    pub phase: u64,
    pub pct: Option<u64>,
    pub tokens: Option<u32>,
    pub over: bool,
}

impl Turn {
    pub(super) fn record(&mut self, m: Measurement, reasoning: Option<u32>) {
        self.input = self.input.saturating_add(m.input);
        self.output = self.output.saturating_add(m.output);
        self.cached = self.cached.saturating_add(m.read.unwrap_or(0));
        self.reasoning = self.reasoning.saturating_add(reasoning.unwrap_or(0));
        self.rounds = self.rounds.saturating_add(1);
        self.last_round_context = m.context();
        self.estimated |= m.input_estimated || m.output_estimated;
        self.request_seconds += m.seconds;
        self.writing = false;
    }

    pub(super) fn receipt(self, last_request: Option<Measurement>) -> Receipt {
        let turn = self;
        let duration = turn.started.elapsed().as_secs_f32();
        let speed = turn.output as f32 / turn.request_seconds.max(0.05);
        let ttft = turn
            .first
            .map(|first| first.duration_since(turn.started).as_secs_f32());
        Receipt {
            input: turn.input,
            output: turn.output,
            cached: (turn.cached > 0).then_some(turn.cached),
            reasoning: (turn.reasoning > 0).then_some(turn.reasoning),
            estimated: turn.estimated,
            duration,
            speed,
            ttft,
            rounds: turn.rounds,
            model: turn.model,
            context_tokens: (turn.last_round_context > 0).then_some(turn.last_round_context),
            last_request,
        }
    }
}

impl Stats {
    fn complete(
        &mut self,
        turn: &mut Option<Turn>,
        key: OpKey,
        mut m: Measurement,
        reasoning: Option<u32>,
    ) -> Option<Measurement> {
        m.has_ephemeral_images = self.request_extra_images;
        if !self.last.complete(key, m, self.breakdown.map(|b| b.scope)) {
            return None;
        }
        self.request_extra_images = false;
        if let Some(turn) = turn {
            turn.record(m, reasoning);
        }
        Some(m)
    }
}

impl TabUiState {
    pub(in crate::native) fn advance_background(
        &mut self,
        key: OpKey,
        m: Measurement,
        reasoning: Option<u32>,
        next: OpKey,
        breakdown: context::Breakdown,
        estimate: u32,
    ) {
        self.stats.complete(&mut self.turn, key, m, reasoning);
        self.stats.breakdown = Some(breakdown);
        self.stats.last = LastRequest::Pending(next);
        self.stats.request_extra_images = false;
        self.input_estimate = Some(estimate);
        self.actual_context_tokens = None;
    }

    pub(in crate::native) fn complete_background(
        &mut self,
        key: OpKey,
        m: Measurement,
        reasoning: Option<u32>,
    ) -> Option<Receipt> {
        let m = self.stats.complete(&mut self.turn, key, m, reasoning)?;
        self.actual_context_tokens = m.is_usable_context().then_some(m.context());
        Some(self.turn.take()?.receipt(self.stats.last.measured()))
    }

    pub(in crate::native) fn fail_background(&mut self, key: OpKey) {
        if matches!(self.stats.last, LastRequest::Pending(k) if k == key) {
            self.turn = None;
            self.stats.last = LastRequest::Unavailable;
            self.stats.request_extra_images = false;
            self.actual_context_tokens = None;
        }
    }
}

impl Screen {
    pub(in crate::native) fn sync_request(
        &mut self,
        plan: &Result<RequestPlan>,
        provider: &Provider,
        history: &[Message],
    ) {
        self.set_input_estimate(input_estimate(plan));
        self.stats.breakdown = plan
            .as_ref()
            .ok()
            .map(|plan| context::Breakdown::from_plan(plan, provider, history));
        // A receipt on an earlier message cannot describe a later draft, tool result or failure.
        let tail = history.last().and_then(|msg| msg.receipt.as_ref());
        if !matches!(self.stats.last, LastRequest::Pending(_)) {
            if let Some(receipt) = tail {
                self.stats.last = receipt
                    .last_request
                    .map_or(LastRequest::Unavailable, LastRequest::Finished);
            } else if history.is_empty() {
                self.stats.last = LastRequest::Empty;
            } else {
                self.stats.last = LastRequest::Unavailable;
            }
        }
        self.actual_context_tokens = tail
            .and_then(|r| r.last_request)
            .filter(|m| {
                m.is_usable_context()
                    && m.scope.is_some()
                    && m.scope == self.stats.breakdown.map(|b| b.scope)
            })
            .map(Measurement::context);
    }

    pub(in crate::native) fn begin_request(&mut self, key: OpKey, extra_images: bool) {
        self.stats.last = LastRequest::Pending(key);
        self.stats.request_extra_images = extra_images;
        if let Some(b) = &mut self.stats.breakdown {
            b.partial |= extra_images;
        }
    }

    pub(in crate::native) fn complete_request(
        &mut self,
        key: OpKey,
        m: Measurement,
        reasoning: Option<u32>,
    ) {
        if let Some(m) = self.stats.complete(&mut self.turn, key, m, reasoning) {
            self.actual_context_tokens = m.is_usable_context().then_some(m.context());
        }
    }

    // The provider loop already checks for events at least every 8 ms. A quiet
    // connection therefore needs neither an extra thread nor a full frame.
    pub(super) fn spinner_phase(&self) -> u64 {
        let anim = self.effective_animations();
        self.turn.as_ref().map_or(0, |t| {
            let elapsed = t.started.elapsed();
            if anim == super::super::settings::AnimationMode::Off {
                elapsed.as_secs()
            } else {
                phase_for_ms(elapsed, 80)
            }
        })
    }

    pub(super) fn turn_elapsed_secs(&self) -> u64 {
        self.turn
            .as_ref()
            .map_or(0, |t| t.started.elapsed().as_secs())
    }

    pub(super) fn refresh_wait_line(&mut self) -> Result<()> {
        if !self.last_streaming
            || self.status.is_some()
            || self.panel_frame.is_some()
            || self.turn.is_none()
            || self.picker.open
            || matches!(self.pending_questions, Some((_, false)))
            || self.escape.active(Instant::now())
            || self.hints.offset == 0
            || self.hints.offset > self.background.len()
            || self.layout.hints.h == 0
        {
            return Ok(());
        }
        let phase = self.spinner_phase();
        if self.hints.phase == phase {
            return Ok(());
        }
        self.hints.phase = phase;
        self.frame_out.clear();
        queue!(self.frame_out, BeginSynchronizedUpdate, Hide)?;
        if let Some((x, y, width)) = self.activity_row
            && self.selection.as_ref().is_none_or(Selection::is_empty)
        {
            let line = self.activity_line(width);
            put_line(&mut self.frame_out, x, y, &line, width)?;
        }
        let start = self.frame_out.len();
        self.hits.remove_row(self.layout.hints.y);
        self.draw_hints(true)?;
        queue!(self.frame_out, Hide, EndSynchronizedUpdate)?;
        let mut stdout = io::stdout().lock();
        stdout.write_all(&self.frame_out)?;
        stdout.flush()?;
        // The hints are always emitted last. Keep the saved frame current for overlays.
        self.background.truncate(self.hints.offset);
        self.background.extend_from_slice(&self.frame_out[start..]);
        Ok(())
    }

    pub(in crate::native) fn status_panel(&mut self, model: &str, directory: &Path) -> Result<()> {
        if self.headless.is_some() {
            return Ok(());
        }
        self.last_model = model.to_owned();
        self.status = Some(View::default());
        self.reset_stream_escape();
        self.paint_status(directory)
    }

    pub(super) fn paint_status(&mut self, directory: &Path) -> Result<()> {
        let Some(view) = &self.status else {
            return Ok(());
        };
        let scroll = view.scroll;
        let width = self.panel_inner_width()?.min(58);
        let body = self.status_lines(directory, width);
        let footer = if body.len() > self.panel_visible_cap()? {
            tr!("↑↓ прокрутка   Esc закрыть", "↑↓ scroll   Esc close")
        } else {
            tr!("Esc закрыть", "Esc close")
        };
        let panel = self.draw_panel(tr!("Контекст", "Context"), footer, &body, scroll, None)?;
        if let Some(view) = &mut self.status {
            view.scroll = panel.scroll;
            view.panel = Some(panel);
        }
        Ok(())
    }

    /// Consume every event while the view owns focus, including the closing click.
    pub(super) fn handle_status_event(&mut self, event: Event) -> bool {
        let Some(view) = &mut self.status else {
            return false;
        };
        let scroll = &mut view.scroll;
        let old = *scroll;
        match event {
            Event::Key(key) if key.kind != KeyEventKind::Release => {
                let key = normalize_key(key);
                match key.code {
                    KeyCode::Esc | KeyCode::Enter | KeyCode::Char('q') => {}
                    KeyCode::Char('c') if key.modifiers == KeyModifiers::CONTROL => {}
                    KeyCode::Up => *scroll = scroll.saturating_sub(1),
                    KeyCode::Down => *scroll = scroll.saturating_add(1),
                    KeyCode::PageUp => *scroll = scroll.saturating_sub(10),
                    KeyCode::PageDown => *scroll = scroll.saturating_add(10),
                    KeyCode::Home => *scroll = 0,
                    KeyCode::End => *scroll = usize::MAX,
                    _ => return false,
                }
                if !matches!(
                    key.code,
                    KeyCode::Esc | KeyCode::Enter | KeyCode::Char('q' | 'c')
                ) {
                    return old != *scroll;
                }
            }
            Event::Mouse(mouse) => {
                let Some(panel) = &view.panel else {
                    return false;
                };
                match mouse.kind {
                    MouseEventKind::ScrollUp => {
                        *scroll = scroll.saturating_sub(3);
                        return old != *scroll;
                    }
                    MouseEventKind::ScrollDown => {
                        *scroll = scroll.saturating_add(3);
                        return true;
                    }
                    MouseEventKind::Down(MouseButton::Left) => {
                        view.click.down(panel, mouse.column, mouse.row);
                        return false;
                    }
                    MouseEventKind::Drag(MouseButton::Left) => {
                        view.click.drag(panel, mouse.column, mouse.row);
                        return false;
                    }
                    MouseEventKind::Up(MouseButton::Left)
                        if matches!(
                            view.click.up(panel, mouse.column, mouse.row),
                            Some(PanelTarget::Close | PanelTarget::Outside)
                        ) => {}
                    _ => return false,
                }
            }
            Event::Resize(_, _) => {
                view.click.invalidate();
                self.hits.invalidate();
                return true;
            }
            _ => return false,
        }
        self.status = None;
        self.reset_stream_escape();
        self.panel_frame = None;
        true
    }

    pub(super) fn status_lines(&self, directory: &Path, width: usize) -> Vec<Line> {
        let mut lines = Vec::new();
        let (_, total, over) = self.live_context_usage(directory);
        let limit = |n| if n == 0 { "—".into() } else { number(n) };
        let row = |label: &str, value: String| {
            let value = Line::of(value, Style::fg(render::FG)).truncate(width.saturating_sub(6));
            let pad = width.saturating_sub(value.width());
            let mut line = Line::of(label, Style::dim()).truncate(pad.saturating_sub(1));
            line.pad_to(pad, Style::plain());
            line.extend(value);
            line
        };
        let max = limit(self.input_limit);
        let used = trf!("Занято из {max}", "Used of {max}");
        lines.push(row(&used, estimate(total)));
        let remaining = total
            .filter(|_| self.input_limit != 0)
            .map(|used| self.input_limit.saturating_sub(used));
        lines.push(row(tr!("Осталось", "Remaining"), estimate(remaining)));
        if over {
            lines.push(Line::of(
                tr!("Превышен лимит входа", "Input limit exceeded"),
                Style::fg(render::WARN),
            ));
        }
        let b = self.stats.breakdown;
        let draft = self.draft.estimated_extra_tokens(directory);
        for (label, value) in [
            (
                tr!("Системный промпт", "System prompt"),
                b.map(|b| b.system),
            ),
            (
                tr!("Инструменты и MCP", "Tools and MCP"),
                b.map(|b| b.tools),
            ),
            (tr!("История диалога", "Chat history"), b.map(|b| b.history)),
            (
                tr!("Файлы и вложения", "Files and attachments"),
                b.map(|b| b.attachments),
            ),
            (tr!("Черновик", "Draft"), Some(draft)),
            (
                tr!("Служебные данные", "Request overhead"),
                b.map(|b| b.overhead),
            ),
        ] {
            lines.push(row(label, estimate(value)));
        }
        if let (Some(actual), Some(est)) = (self.actual_context_tokens, self.input_estimate) {
            if actual > est {
                lines.push(row(
                    tr!("Поправка по ответу", "Response adjustment"),
                    format!("+{}", number(actual - est)),
                ));
            } else if est > actual {
                lines.push(row(
                    tr!("Поправка по ответу", "Response adjustment"),
                    format!("−{}", number(est - actual)),
                ));
            }
        }
        if b.is_none() || b.is_some_and(|b| b.partial) {
            lines.push(Line::of(
                tr!("Разбивка неполная", "Partial breakdown"),
                Style::dim(),
            ));
        }
        let model = self.last_model.rsplit(" / ").next().unwrap_or_default();
        lines.push(row(
            tr!("Модель", "Model"),
            render::tail(model, width.saturating_sub(8)),
        ));
        if self.context_limit != self.input_limit {
            lines.push(row(
                tr!("Окно модели", "Model window"),
                limit(self.context_limit),
            ));
            lines.push(row(tr!("Лимит входа", "Input limit"), max));
        }
        lines.push(row(
            tr!("Лимит выхода", "Output limit"),
            if self.output_limit == 0 {
                tr!("авто", "auto").into()
            } else {
                number(self.output_limit)
            },
        ));
        if let Some(used) = total
            && self.context_limit != 0
            && self.output_limit != 0
        {
            let available = crate::native::available_output(
                self.context_limit,
                self.input_limit,
                self.output_limit,
                used,
            );
            lines.push(row(
                tr!("Доступный выход", "Available output"),
                estimate(Some(available)),
            ));
        }
        lines.push(Line::new());
        lines.push(Line::of(
            tr!("Последний запрос", "Last request"),
            Style::brand().bold(),
        ));
        match self.stats.last {
            LastRequest::Empty => lines.push(Line::of(
                tr!("Запросов ещё не было", "No requests yet"),
                Style::dim(),
            )),
            LastRequest::Pending(_) => {
                lines.push(Line::of(tr!("Выполняется", "In progress"), Style::dim()))
            }
            LastRequest::Unavailable => lines.push(Line::of(
                tr!("Нет данных  —", "Unavailable  —"),
                Style::dim(),
            )),
            LastRequest::Finished(m) => {
                let mut read = m.read.map_or_else(|| "—".into(), number);
                if let Some(rate) = m.hit_rate() {
                    read.push_str(&format!(" · {rate:.1}%"));
                }
                lines.push(row(
                    tr!("Вход", "Input"),
                    measured(m.input, m.input_estimated),
                ));
                let label = tr!("  Прочитано из кэша", "  Cache read");
                let label = if label.width() + read.width() >= width {
                    tr!("  Из кэша", "  Cache read")
                } else {
                    label
                };
                lines.push(row(label, read));
                lines.push(row(
                    tr!("  Записано в кэш", "  Cache write"),
                    m.write.map_or_else(|| "—".into(), number),
                ));
                lines.push(row(
                    tr!("Выход", "Output"),
                    measured(m.output, m.output_estimated),
                ));
                if m.seconds.is_finite() && m.seconds > 0.0 {
                    let seconds = m.seconds;
                    let rate = m.output as f32 / seconds;
                    let time = trf!("{seconds:.2} с", "{seconds:.2}s");
                    let speed = trf!("{rate:.1} ток/с", "{rate:.1} tok/s");
                    let speed = if m.output_estimated {
                        format!("≈{speed}")
                    } else {
                        speed
                    };
                    let label = tr!("Время и скорость", "Time and speed");
                    let value = format!("{time} · {speed}");
                    if label.width() + value.width() >= width {
                        lines.push(row(tr!("Время", "Time"), time));
                        lines.push(row(tr!("Скорость", "Speed"), speed));
                    } else {
                        lines.push(row(label, value));
                    }
                }
            }
        }
        lines
    }
}

fn number(n: u32) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i != 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(' ');
        }
        out.push(c);
    }
    out
}

fn estimate(n: Option<u32>) -> String {
    n.map_or_else(|| "—".into(), |n| measured(n, true))
}

fn measured(n: u32, estimated: bool) -> String {
    if estimated {
        format!("≈{}", number(n))
    } else {
        number(n)
    }
}

fn phase_for_ms(elapsed: Duration, step_ms: u128) -> u64 {
    (elapsed.as_millis() / step_ms.max(1)) as u64
}

#[cfg(test)]
fn phase_for(elapsed: Duration) -> u64 {
    phase_for_ms(elapsed, 100)
}

#[test]
fn idle_spinner_skips_missed_ticks_after_a_pause() {
    for (millis, expected) in [(0, 0), (99, 0), (100, 1), (1000, 10), (63488, 634)] {
        assert_eq!(phase_for(Duration::from_millis(millis)), expected);
    }
    for (millis, expected) in [(0, 0), (79, 0), (80, 1), (800, 10)] {
        assert_eq!(phase_for_ms(Duration::from_millis(millis), 80), expected);
    }
}
