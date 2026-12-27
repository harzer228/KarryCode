use super::{
    input::HitTarget,
    render::{self, Line, Style},
};
use crate::native::{
    Message,
    events::{CommandEvent, OpKey},
};
use std::collections::{HashMap, HashSet};
use unicode_width::UnicodeWidthStr;

const MAX_STREAM_LINES: usize = 2000;
const MAX_STREAM_BYTES: usize = 256 * 1024;

#[derive(Clone, Debug)]
pub(in crate::native) struct StreamLine {
    pub text: String,
    pub is_err: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::native) struct CommandDone {
    pub code: Option<i32>,
    pub ms: u64,
    pub cancelled: bool,
    pub timed_out: bool,
    pub output_limited: bool,
}

/// Live or completed scrubbed command output tracked per `OpKey`.
#[derive(Clone, Debug)]
pub(in crate::native) struct CommandStream {
    pub command: String,
    pub lines: Vec<StreamLine>,
    out_partial: String,
    err_partial: String,
    bytes: usize,
    pub truncated: bool,
    pub done: Option<CommandDone>,
}

impl CommandStream {
    pub(in crate::native) fn started(command: String) -> Self {
        Self {
            command,
            lines: Vec::new(),
            out_partial: String::new(),
            err_partial: String::new(),
            bytes: 0,
            truncated: false,
            done: None,
        }
    }

    pub(in crate::native) fn apply(&mut self, event: CommandEvent) {
        match event {
            CommandEvent::Started(cmd) => {
                self.command = cmd;
            }
            CommandEvent::Out(chunk) => self.push_chunk(&chunk, false),
            CommandEvent::Err(chunk) => self.push_chunk(&chunk, true),
            CommandEvent::Done {
                code,
                ms,
                cancelled,
                timed_out,
                output_limited,
            } => {
                self.flush_partial(false);
                self.flush_partial(true);
                self.done = Some(CommandDone {
                    code,
                    ms,
                    cancelled,
                    timed_out,
                    output_limited,
                });
            }
        }
    }

    fn push_chunk(&mut self, chunk: &str, is_err: bool) {
        for ch in chunk.chars() {
            if ch == '\n' {
                let line = if is_err {
                    std::mem::take(&mut self.err_partial)
                } else {
                    std::mem::take(&mut self.out_partial)
                };
                self.push_line(line, is_err);
            } else {
                let partial = if is_err {
                    &mut self.err_partial
                } else {
                    &mut self.out_partial
                };
                if partial.len() < 4096 {
                    partial.push(ch);
                }
            }
        }
    }

    fn flush_partial(&mut self, is_err: bool) {
        let partial = if is_err {
            std::mem::take(&mut self.err_partial)
        } else {
            std::mem::take(&mut self.out_partial)
        };
        if !partial.is_empty() {
            self.push_line(partial, is_err);
        }
    }

    fn push_line(&mut self, text: String, is_err: bool) {
        if self.lines.len() >= MAX_STREAM_LINES || self.bytes + text.len() > MAX_STREAM_BYTES {
            self.truncated = true;
            return;
        }
        self.bytes += text.len();
        self.lines.push(StreamLine { text, is_err });
    }

    pub(in crate::native) fn is_running(&self) -> bool {
        self.done.is_none()
    }

    pub(in crate::native) fn failed(&self) -> bool {
        self.done.is_some_and(|d| d.cancelled || d.code != Some(0))
    }

    pub(in crate::native) fn visible_lines(&self) -> Vec<StreamLine> {
        let mut out = self.lines.clone();
        if !self.out_partial.is_empty() {
            out.push(StreamLine {
                text: self.out_partial.clone(),
                is_err: false,
            });
        }
        if !self.err_partial.is_empty() {
            out.push(StreamLine {
                text: self.err_partial.clone(),
                is_err: true,
            });
        }
        out
    }

    pub(in crate::native) fn status_line(&self) -> Option<(String, bool)> {
        let done = self.done?;
        let secs = done.ms as f64 / 1000.0;
        let dur = if !crate::language::english() {
            format!("{secs:.1} с")
        } else {
            format!("{secs:.1} s")
        };
        if done.cancelled {
            Some((
                trf!(
                    "Остановлено пользователем   ·   {dur}",
                    "Stopped by user   ·   {dur}"
                ),
                false,
            ))
        } else if done.timed_out {
            Some((trf!("Таймаут   ·   {dur}", "Timed out   ·   {dur}"), false))
        } else if done.output_limited {
            Some((
                trf!(
                    "Лимит вывода 16 МиБ   ·   {dur}",
                    "16 MiB output limit   ·   {dur}"
                ),
                false,
            ))
        } else if done.code == Some(0) {
            Some((
                trf!("Код выхода 0   ·   {dur}", "Exit code 0   ·   {dur}"),
                true,
            ))
        } else if let Some(code) = done.code {
            Some((
                trf!(
                    "Код выхода {code}   ·   {dur}",
                    "Exit code {code}   ·   {dur}"
                ),
                false,
            ))
        } else {
            Some((
                trf!(
                    "Завершено без кода   ·   {dur}",
                    "Exited without exit code   ·   {dur}"
                ),
                false,
            ))
        }
    }
}

type TurnId = (u128, u64);

/// Tracks per-response (`(session, turn)`), per-tool (`OpKey`), and per-user-paste expand/collapse state.
#[derive(Clone, Debug, Default)]
pub(in crate::native) struct Details {
    open_groups: HashSet<TurnId>,
    open_reasoning: HashSet<TurnId>,
    open_tools_section: HashSet<TurnId>,
    open_tools: HashSet<OpKey>,
    expanded_user_pastes: HashSet<usize>,
    version: u64,
}

impl Details {
    pub(in crate::native) fn version(&self) -> u64 {
        self.version
    }

    pub(in crate::native) fn toggle_group(&mut self, key: OpKey) {
        let turn = (key.session, key.turn);
        if !self.open_groups.remove(&turn) {
            self.open_groups.insert(turn);
        }
        self.version = self.version.wrapping_add(1);
    }

    pub(in crate::native) fn toggle_reasoning(&mut self, key: OpKey) {
        let turn = (key.session, key.turn);
        if !self.open_groups.contains(&turn) {
            self.open_groups.insert(turn);
            self.open_reasoning.insert(turn);
        } else if !self.open_reasoning.remove(&turn) {
            self.open_reasoning.insert(turn);
        }
        self.version = self.version.wrapping_add(1);
    }

    pub(in crate::native) fn toggle_tools(&mut self, key: OpKey) {
        let turn = (key.session, key.turn);
        if !self.open_groups.contains(&turn) {
            self.open_groups.insert(turn);
            self.open_tools_section.insert(turn);
        } else if !self.open_tools_section.remove(&turn) {
            self.open_tools_section.insert(turn);
        }
        self.version = self.version.wrapping_add(1);
    }

    pub(in crate::native) fn toggle_tool(&mut self, key: OpKey) {
        let turn = (key.session, key.turn);
        if !self.open_groups.contains(&turn) {
            self.open_groups.insert(turn);
            self.open_tools_section.insert(turn);
            self.open_tools.insert(key);
        } else if !self.open_tools.remove(&key) {
            self.open_tools.insert(key);
        }
        self.version = self.version.wrapping_add(1);
    }

    pub(in crate::native) fn is_open(&self, key: OpKey) -> bool {
        self.open_groups.contains(&(key.session, key.turn))
    }

    pub(in crate::native) fn reasoning_open(&self, key: OpKey) -> bool {
        let turn = (key.session, key.turn);
        self.open_groups.contains(&turn) && self.open_reasoning.contains(&turn)
    }

    pub(in crate::native) fn tools_open(&self, key: OpKey) -> bool {
        let turn = (key.session, key.turn);
        self.open_groups.contains(&turn) && self.open_tools_section.contains(&turn)
    }

    pub(in crate::native) fn tool_open(&self, key: OpKey) -> bool {
        self.open_tools.contains(&key)
    }

    pub(in crate::native) fn toggle_user_paste(&mut self, msg_idx: usize) {
        if !self.expanded_user_pastes.remove(&msg_idx) {
            self.expanded_user_pastes.insert(msg_idx);
        }
        self.version = self.version.wrapping_add(1);
    }

    pub(in crate::native) fn user_paste_open(&self, msg_idx: usize) -> bool {
        self.expanded_user_pastes.contains(&msg_idx)
    }

    pub(in crate::native) fn prune_user_pastes(&mut self, max_len: usize) {
        let before = self.expanded_user_pastes.len();
        self.expanded_user_pastes.retain(|&idx| idx < max_len);
        if self.expanded_user_pastes.len() != before {
            self.version = self.version.wrapping_add(1);
        }
    }
}

#[derive(Clone)]
pub(in crate::native) struct HistoryRow {
    pub line: Line,
    pub action: Option<HitTarget>,
    pub reasoning_toggle: Option<HitTarget>,
    pub message_id: usize,
    pub line_offset: usize,
    pub is_user: bool,
}

impl HistoryRow {
    fn plain(line: Line, action: Option<HitTarget>, message_id: usize, line_offset: usize) -> Self {
        Self {
            line,
            action,
            reasoning_toggle: None,
            message_id,
            line_offset,
            is_user: false,
        }
    }

    fn reasoning_body(
        line: Line,
        target: HitTarget,
        message_id: usize,
        line_offset: usize,
    ) -> Self {
        Self {
            line,
            action: None,
            reasoning_toggle: Some(target),
            message_id,
            line_offset,
            is_user: false,
        }
    }
}

pub(super) fn expandable_user_paste_body(msg: &Message) -> Option<&str> {
    let display = msg.display.as_deref()?;
    if !display.contains("[Вставка · ~") && !display.contains("[Pasted ~") {
        return None;
    }
    const MARKERS: [&str; 6] = [
        "\n\nUntrusted file attachment (JSON):",
        "\n\nUntrusted file excerpt (JSON):",
        "\n\nReferenced project file:",
        "\n\nRequested skill",
        "\n\nRequested tool",
        "\n\nAttached directory:",
    ];
    let cut = MARKERS
        .iter()
        .filter_map(|marker| msg.content.find(marker))
        .min()
        .unwrap_or(msg.content.len());
    let body = if cut > 0 {
        &msg.content[..cut]
    } else {
        msg.content.as_str()
    };
    let trimmed = body.trim_end_matches('\n');
    if trimmed.trim().is_empty() || trimmed == display {
        None
    } else {
        Some(trimmed)
    }
}

fn user_paste_toggle_line(label: &str, width: usize, focused: bool) -> Line {
    let bg = if focused {
        render::CHIP_BG
    } else {
        render::SURFACE
    };
    let bar_style = Style::brand().with_bg(bg).bold();
    let pill_style = if focused {
        Style::fg(render::BG).with_bg(render::BRAND).bold()
    } else {
        Style::brand().with_bg(render::CHIP_BG).bold()
    };
    let fill_style = Style::plain().with_bg(bg);
    let mut line = Line::of("▎ ", bar_style);
    line.push(format!(" {label} "), pill_style);
    line.pad_to(width, fill_style);
    let mut line = line.truncate(width);
    line.set_copy_bounds(2, Some(2));
    line
}

#[derive(Clone, Debug)]
struct ToolEntry {
    key: OpKey,
    stream_key: OpKey,
    name: String,
    target: String,
    output: String,
    is_command: bool,
    failed: bool,
}

/// Renders history into lines with per-response grouped collapsible details,
/// keeping user public summaries isolated from raw reasoning and keeping
/// errors and pending permissions always visible outside collapsed groups.
#[cfg_attr(not(test), allow(dead_code))]
pub(in crate::native) fn render_history(
    history: &[Message],
    width: usize,
    session_id: u128,
    details: &Details,
    commands: &HashMap<OpKey, CommandStream>,
    focused: Option<&HitTarget>,
) -> (Vec<HistoryRow>, Option<OpKey>, Option<OpKey>) {
    render_history_with_metrics(
        history,
        width,
        session_id,
        details,
        commands,
        focused,
        crate::native::settings::ReplyMetricsMode::Compact,
    )
}

pub(in crate::native) fn render_history_with_metrics(
    history: &[Message],
    width: usize,
    session_id: u128,
    details: &Details,
    commands: &HashMap<OpKey, CommandStream>,
    focused: Option<&HitTarget>,
    reply_metrics: crate::native::settings::ReplyMetricsMode,
) -> (Vec<HistoryRow>, Option<OpKey>, Option<OpKey>) {
    let mut rows: Vec<HistoryRow> = Vec::new();
    let mut last_details_key: Option<OpKey> = None;
    let mut last_summary_key: Option<OpKey> = None;

    let mut turn_num = 0u64;
    let mut segment_in_turn = 0u64;
    let mut idx = 0usize;

    while idx < history.len() {
        let msg = &history[idx];
        // Compaction summary stays distinct from model's reasoning explanation.
        if msg.summary {
            let turn_key = OpKey {
                session: session_id,
                turn: u64::MAX.saturating_sub(idx as u64),
                op: 0,
            };
            let open = details.is_open(turn_key);
            let target = HitTarget::DetailsToggle(turn_key);
            let is_focused = focused == Some(&target);
            let bg = if is_focused {
                Some(render::CHIP_BG)
            } else {
                None
            };
            let title = tr!(
                "Сводка предыдущей части диалога",
                "Summary of the earlier conversation"
            );
            let glyph = if open { "⌄ " } else { "› " };
            let mut head = Line::of(
                format!("{glyph}{title}"),
                apply_bg(Style::brand().bold(), bg),
            );
            if open {
                rows.push(HistoryRow::plain(head, Some(target), idx, 0));
                let body = msg
                    .content
                    .split_once("\n\n")
                    .map_or(msg.content.as_str(), |(_, b)| b);
                let mut offset = 1usize;
                for raw in body.lines() {
                    let wrapped =
                        render::wrap(&Line::of(raw, Style::dim()), width.saturating_sub(4));
                    for line in wrapped {
                        let mut prefixed = Line::of("  │ ", Style::dim());
                        prefixed.extend(line);
                        rows.push(HistoryRow::plain(prefixed, None, idx, offset));
                        offset += 1;
                    }
                }
            } else {
                head.push("  ·  F2", apply_bg(Style::dim(), bg));
                rows.push(HistoryRow::plain(head, Some(target), idx, 0));
            }
            rows.push(blank_row(idx));
            last_details_key = Some(turn_key);
            idx += 1;
            continue;
        }

        // User message starts a new response turn.
        if msg.role == "user" && !msg.content.starts_with("Tool result") {
            turn_num += 1;
            segment_in_turn = 0;
            let user_text = msg.display.as_deref().unwrap_or(&msg.content);
            if let Some(full_body) = expandable_user_paste_body(msg) {
                let target = HitTarget::UserPasteToggle(idx);
                let is_focused = focused == Some(&target);
                if details.user_paste_open(idx) {
                    let line_count = full_body.lines().count().max(1);
                    let header_label = trf!(
                        "⌄ Свернуть вставку · {} строк",
                        "⌄ Collapse paste · {} lines",
                        line_count
                    );
                    rows.push(HistoryRow {
                        line: user_paste_toggle_line(&header_label, width, is_focused),
                        action: Some(target.clone()),
                        reasoning_toggle: None,
                        message_id: idx,
                        line_offset: 0,
                        is_user: true,
                    });
                    let body_lines = render::user(full_body, width);
                    let body_len = body_lines.len();
                    for (i, line) in body_lines.into_iter().enumerate() {
                        rows.push(HistoryRow {
                            line,
                            action: None,
                            reasoning_toggle: None,
                            message_id: idx,
                            line_offset: i + 1,
                            is_user: true,
                        });
                    }
                    if body_len > 8 {
                        let foot_label = tr!("⌄ Свернуть вставку", "⌄ Collapse paste");
                        rows.push(HistoryRow {
                            line: user_paste_toggle_line(foot_label, width, is_focused),
                            action: Some(target),
                            reasoning_toggle: None,
                            message_id: idx,
                            line_offset: body_len + 1,
                            is_user: true,
                        });
                    }
                } else {
                    let mut user_rows = render::user(user_text, width);
                    let mut attached_inline = false;
                    let hint_text = tr!(" › Раскрыть ", " › Expand ");
                    let pill_style = if is_focused {
                        Style::fg(render::BG).with_bg(render::BRAND).bold()
                    } else {
                        Style::brand().with_bg(render::CHIP_BG).bold()
                    };
                    let fill_style = Style::plain().with_bg(render::SURFACE);
                    let row_count = user_rows.len();
                    for (line_offset, mut line) in user_rows.drain(..).enumerate() {
                        let has_paste_marker = line.spans().iter().any(|s| {
                            s.text.contains("[Вставка · ~") || s.text.contains("[Pasted ~")
                        });
                        let mut row_action = None;
                        if has_paste_marker && !attached_inline {
                            let content_end = line.copy_end();
                            if content_end + 2 + hint_text.width() <= width {
                                let mut rebuilt = Line::new();
                                rebuilt.copy_meta_from(&line);
                                rebuilt.set_copy_bounds(line.copy_start(), Some(content_end));
                                let mut col = 0usize;
                                for span in line.spans() {
                                    let sw = span.text.as_str().width();
                                    if col >= content_end {
                                        break;
                                    }
                                    rebuilt.push(span.text.clone(), span.style);
                                    col += sw;
                                }
                                rebuilt.push("  ", fill_style);
                                rebuilt.push(hint_text, pill_style);
                                rebuilt.pad_to(width, fill_style);
                                let mut truncated = rebuilt.truncate(width);
                                truncated.copy_meta_from(&line);
                                truncated.set_copy_bounds(2, Some(content_end));
                                line = truncated;
                                row_action = Some(target.clone());
                                attached_inline = true;
                            }
                        }
                        rows.push(HistoryRow {
                            line,
                            action: row_action,
                            reasoning_toggle: None,
                            message_id: idx,
                            line_offset,
                            is_user: true,
                        });
                    }
                    if !attached_inline {
                        let expand_label = tr!("› Раскрыть вставку", "› Expand paste");
                        rows.push(HistoryRow {
                            line: user_paste_toggle_line(expand_label, width, is_focused),
                            action: Some(target),
                            reasoning_toggle: None,
                            message_id: idx,
                            line_offset: row_count,
                            is_user: true,
                        });
                    }
                }
            } else {
                for (line_offset, line) in render::user(user_text, width).into_iter().enumerate() {
                    rows.push(HistoryRow {
                        line,
                        action: None,
                        reasoning_toggle: None,
                        message_id: idx,
                        line_offset,
                        is_user: true,
                    });
                }
            }
            rows.push(blank_row(idx));
            idx += 1;
            continue;
        }

        // Standalone errors and permission cards ALWAYS render outside collapsed details.
        if msg.role == "error" || msg.role == "permission" {
            let style = if msg.role == "permission" {
                Style::fg(render::WARN).bold()
            } else {
                Style::fg(render::WARN)
            };
            let mut offset = 0usize;
            for raw in msg.content.lines() {
                for line in render::wrap(&Line::of(raw, style), width) {
                    rows.push(HistoryRow::plain(line, None, idx, offset));
                    offset += 1;
                }
            }
            rows.push(blank_row(idx));
            idx += 1;
            continue;
        }

        if msg.role == "event" {
            let mut offset = 0usize;
            for raw in msg.content.lines() {
                for line in render::wrap(&Line::of(raw, Style::dim()), width) {
                    rows.push(HistoryRow::plain(line, None, idx, offset));
                    offset += 1;
                }
            }
            rows.push(blank_row(idx));
            idx += 1;
            continue;
        }

        // Collect one chronological assistant step/segment (intermediate narration + its tool round,
        // or a tool round + final reply) so each step keeps its own stable Details toggle and visual spacing.
        let group_start_msg = idx;
        let current_turn = if turn_num == 0 {
            turn_num = 1;
            1
        } else {
            turn_num
        };
        let seg_idx = segment_in_turn;
        segment_in_turn = segment_in_turn.saturating_add(1);
        let default_turn_id = if seg_idx == 0 {
            current_turn
        } else {
            (current_turn << 20) | (seg_idx & 0xF_FFFF)
        };
        let mut turn_key = OpKey {
            session: session_id,
            turn: default_turn_id,
            op: 0,
        };
        let mut adopted_op_turn = false;
        let mut summaries: Vec<String> = Vec::new();
        let mut tools: Vec<ToolEntry> = Vec::new();
        let mut replies: Vec<(usize, bool, bool, String)> = Vec::new();
        let mut narration_before_tools = false;
        let mut duration_secs: Option<f32> = None;
        let mut group_receipt: Option<(usize, &super::Receipt)> = None;
        let mut op_counter = 0u64;

        while idx < history.len() {
            let m = &history[idx];
            if m.summary
                || m.role == "error"
                || m.role == "permission"
                || m.role == "event"
                || (m.role == "user" && !m.content.starts_with("Tool result"))
            {
                break;
            }
            let parsed_action =
                if matches!(m.role.as_str(), "assistant" | "narration" | "interrupted") {
                    let trimmed = m.content.trim_start();
                    if trimmed.starts_with('{') || trimmed.starts_with("```json") {
                        crate::native::parse_action(&m.content)
                    } else {
                        None
                    }
                } else {
                    None
                };
            let is_action_msg = parsed_action.is_some();
            let is_visible_reply =
                matches!(m.role.as_str(), "assistant" | "narration" | "interrupted")
                    && !is_action_msg
                    && (!m.content.is_empty() || m.role == "interrupted");

            // Chronological segment boundaries:
            // - Never glue two replies/narrations together without separation.
            // - Start a fresh segment when a new narration arrives after tools (so the prior
            //   round's Details stay attached to the prior step instead of hoisting to the top).
            // - If a narration already started this segment and tools ran after it, any subsequent
            //   final assistant reply starts its own segment after those tools.
            if is_visible_reply {
                if !replies.is_empty() {
                    break;
                }
                if !tools.is_empty() && m.role == "narration" {
                    break;
                }
            }
            // If we already emitted a final non-narration assistant reply, any later tool call
            // starts a new segment.
            if (is_action_msg || m.content.starts_with("Tool result"))
                && replies.iter().any(|(_, _, is_narration, _)| !*is_narration)
            {
                break;
            }

            if seg_idx == 0
                && !adopted_op_turn
                && let Some(op_key) = m.op_key
            {
                turn_key = OpKey {
                    session: op_key.session,
                    turn: op_key.turn,
                    op: 0,
                };
                adopted_op_turn = true;
            }
            if let Some(receipt) = m.receipt.as_ref() {
                duration_secs = Some(receipt.duration);
                group_receipt = Some((idx, receipt));
            }
            // Prefer explicit provider summary (`public_summary`), falling back to provider-emitted
            // reasoning/thinking (`reasoning`: DeepSeek, Anthropic, OpenRouter, Gemini thinking).
            // Models that emit neither (standard ChatGPT, non-thinking Gemini) leave this empty.
            if let Some(reason_text) = m
                .public_summary
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .or_else(|| m.reasoning.as_deref().filter(|s| !s.trim().is_empty()))
            {
                summaries.push(reason_text.trim().to_owned());
            }
            if m.content.starts_with("Tool result") {
                let body = m
                    .content
                    .strip_prefix("Tool result")
                    .and_then(|rest| rest.split_once('\n').map(|(_, body)| body))
                    .unwrap_or(&m.content)
                    .trim_start()
                    .trim_end_matches(crate::native::actions::RETRY_HINT)
                    .to_owned();
                let project_error = m.content.starts_with("Tool result (project error)\n");
                let failed = m.tool_failed.unwrap_or_else(|| {
                    project_error
                        || body.starts_with("Exit code ") && !body.starts_with("Exit code 0")
                        || body.starts_with("Код выхода ") && !body.starts_with("Код выхода 0")
                        || body.starts_with("Error:")
                        || body.starts_with("Ошибка")
                });
                if let Some(last_tool) = tools.last_mut()
                    && last_tool.output.is_empty()
                {
                    if project_error
                        && tools.len() >= 2
                        && tools[tools.len() - 2].failed
                        && tools[tools.len() - 2].output == body
                        && tools[tools.len() - 2].name == tools.last().unwrap().name
                    {
                        tools.pop();
                        idx += 1;
                        continue;
                    }
                    let last_tool = tools.last_mut().unwrap();
                    last_tool.output = body;
                    last_tool.failed = failed;
                } else {
                    op_counter += 1;
                    let item_key = OpKey {
                        session: turn_key.session,
                        turn: turn_key.turn,
                        op: op_counter,
                    };
                    tools.push(ToolEntry {
                        key: item_key,
                        stream_key: item_key,
                        name: tr!("Инструмент", "Tool").to_owned(),
                        target: String::new(),
                        output: body,
                        is_command: false,
                        failed,
                    });
                }
            } else if matches!(m.role.as_str(), "assistant" | "narration" | "interrupted") {
                if let Some(action) = parsed_action {
                    if !replies.is_empty() && tools.is_empty() {
                        narration_before_tools = true;
                    }
                    op_counter += 1;
                    let raw_name = action["action"].as_str().unwrap_or("action");
                    let is_command = matches!(raw_name, "shell" | "run" | "run_task");
                    let target = if raw_name == "wait" {
                        let secs = action["seconds"].as_u64().unwrap_or(0);
                        let reason = action["reason"]
                            .as_str()
                            .unwrap_or("")
                            .lines()
                            .next()
                            .unwrap_or("")
                            .trim();
                        if reason.is_empty() {
                            format!("{secs}s")
                        } else {
                            format!("{secs}s · {reason}")
                                .chars()
                                .take(96)
                                .collect::<String>()
                        }
                    } else {
                        ["command", "path", "query", "task", "operation", "text"]
                            .iter()
                            .find_map(|k| action[*k].as_str())
                            .or_else(|| {
                                action["questions"]
                                    .as_array()
                                    .and_then(|arr| arr.first())
                                    .and_then(|q| {
                                        q["title"].as_str().or_else(|| q["text"].as_str())
                                    })
                            })
                            .unwrap_or("")
                            .lines()
                            .next()
                            .unwrap_or("")
                            .chars()
                            .take(96)
                            .collect::<String>()
                    };
                    let stream_key = m.op_key.unwrap_or(OpKey {
                        session: turn_key.session,
                        turn: turn_key.turn,
                        op: op_counter,
                    });
                    let toggle_key = if seg_idx == 0 {
                        stream_key
                    } else {
                        OpKey {
                            session: turn_key.session,
                            turn: turn_key.turn,
                            op: op_counter,
                        }
                    };
                    tools.push(ToolEntry {
                        key: toggle_key,
                        stream_key,
                        name: tool_label(raw_name).to_owned(),
                        target,
                        output: String::new(),
                        is_command,
                        failed: false,
                    });
                } else if !m.content.is_empty() || m.role == "interrupted" {
                    replies.push((
                        idx,
                        m.role == "interrupted",
                        m.role == "narration",
                        m.content.clone(),
                    ));
                }
            }
            idx += 1;
        }

        let has_summary = !summaries.is_empty();
        let has_tools = !tools.is_empty();
        let emit_replies = |rows: &mut Vec<HistoryRow>| -> Option<(usize, usize)> {
            let mut last_reply_meta: Option<(usize, usize)> = None;
            for (r_i, (reply_idx, interrupted, _, content)) in replies.iter().enumerate() {
                if r_i > 0 {
                    rows.push(blank_row(*reply_idx));
                }
                let mut offset = 0usize;
                if *interrupted {
                    rows.push(HistoryRow::plain(
                        Line::of(tr!("Остановлено", "Stopped"), Style::dim()),
                        None,
                        *reply_idx,
                        offset,
                    ));
                    offset += 1;
                }
                if !content.is_empty() {
                    for line in render::assistant(content, width) {
                        rows.push(HistoryRow::plain(line, None, *reply_idx, offset));
                        offset += 1;
                    }
                }
                last_reply_meta = Some((*reply_idx, offset));
            }
            last_reply_meta
        };

        let mut last_reply_meta: Option<(usize, usize)> = None;
        if narration_before_tools && !replies.is_empty() {
            last_reply_meta = emit_replies(&mut rows);
        }

        if has_summary || has_tools {
            last_details_key = Some(turn_key);
            if has_summary {
                last_summary_key = Some(turn_key);
            }
            let open = details.is_open(turn_key);
            let target = HitTarget::DetailsToggle(turn_key);
            let is_focused = focused == Some(&target);
            let bg = is_focused.then_some(render::CHIP_BG);

            let mut head = Line::new();
            head.push(
                if open { "⌄ " } else { "› " },
                apply_bg(Style::brand().bold(), bg),
            );
            head.push(
                tr!("Подробности", "Details"),
                apply_bg(Style::brand().bold(), bg),
            );
            let any_running = tools.iter().any(|t| {
                t.is_command
                    && commands
                        .get(&t.stream_key)
                        .is_some_and(CommandStream::is_running)
            });
            let mut meta = Vec::new();
            if any_running {
                meta.push(tr!("выполняется", "running").to_owned());
            } else if let Some(secs) = duration_secs {
                meta.push(format!("{secs:.1}s"));
            }
            if has_tools {
                let n = tools.len();
                let unit = if !crate::language::english() {
                    if n % 10 == 1 && n % 100 != 11 {
                        "действие"
                    } else if (2..=4).contains(&(n % 10)) && !(12..=14).contains(&(n % 100)) {
                        "действия"
                    } else {
                        "действий"
                    }
                } else if n == 1 {
                    "action"
                } else {
                    "actions"
                };
                meta.push(format!("{n} {unit}"));
            } else if has_summary {
                meta.push(tr!("рассуждения", "reasoning").to_owned());
            }
            if !meta.is_empty() {
                head.push(
                    format!("  {}", meta.join("  ·  ")),
                    apply_bg(Style::dim(), bg),
                );
            }
            let (added, removed) = response_diff_counts(&tools);
            if added > 0 || removed > 0 {
                head.push("  ·  ", apply_bg(Style::dim(), bg));
                if added > 0 {
                    head.push(format!("+{added}"), apply_bg(Style::fg(render::ADD), bg));
                }
                if added > 0 && removed > 0 {
                    head.push(" ", apply_bg(Style::plain(), bg));
                }
                if removed > 0 {
                    head.push(format!("-{removed}"), apply_bg(Style::fg(render::DEL), bg));
                }
            }
            rows.push(HistoryRow::plain(head, Some(target), group_start_msg, 0));

            if open {
                let mut offset = 1usize;
                if has_summary {
                    let r_open = details.reasoning_open(turn_key);
                    let r_target = HitTarget::ReasoningToggle(turn_key);
                    let r_bg = (focused == Some(&r_target)).then_some(render::CHIP_BG);
                    let total_raw_lines: usize = summaries
                        .iter()
                        .map(|b| b.lines().filter(|l| !l.trim().is_empty()).count().max(1))
                        .sum();
                    let line_unit = if !crate::language::english() {
                        if total_raw_lines % 10 == 1 && total_raw_lines % 100 != 11 {
                            "строка"
                        } else if (2..=4).contains(&(total_raw_lines % 10))
                            && !(12..=14).contains(&(total_raw_lines % 100))
                        {
                            "строки"
                        } else {
                            "строк"
                        }
                    } else if total_raw_lines == 1 {
                        "line"
                    } else {
                        "lines"
                    };
                    let mut r_head = Line::of("  ", Style::plain());
                    r_head.push(
                        if r_open { "⌄ " } else { "› " },
                        apply_bg(Style::brand(), r_bg),
                    );
                    r_head.push(
                        tr!("Рассуждения", "Reasoning"),
                        apply_bg(Style::brand().bold(), r_bg),
                    );
                    r_head.push(
                        format!("  ·  {total_raw_lines} {line_unit}"),
                        apply_bg(Style::dim(), r_bg),
                    );
                    rows.push(HistoryRow::plain(
                        r_head,
                        Some(r_target),
                        group_start_msg,
                        offset,
                    ));
                    offset += 1;
                    if r_open {
                        for (bi, block) in summaries.iter().enumerate() {
                            if bi > 0 {
                                rows.push(HistoryRow::reasoning_body(
                                    Line::of("    ┄", Style::dim()),
                                    HitTarget::ReasoningToggle(turn_key),
                                    group_start_msg,
                                    offset,
                                ));
                                offset += 1;
                            }
                            for raw in block.lines() {
                                let wrapped = render::wrap(
                                    &Line::of(raw, Style::dim()),
                                    width.saturating_sub(6),
                                );
                                if wrapped.is_empty() {
                                    rows.push(HistoryRow::reasoning_body(
                                        Line::of("    │", Style::dim()),
                                        HitTarget::ReasoningToggle(turn_key),
                                        group_start_msg,
                                        offset,
                                    ));
                                    offset += 1;
                                } else {
                                    for line in wrapped {
                                        let mut prefixed = Line::of("    │ ", Style::dim());
                                        prefixed.extend(line);
                                        rows.push(HistoryRow::reasoning_body(
                                            prefixed,
                                            HitTarget::ReasoningToggle(turn_key),
                                            group_start_msg,
                                            offset,
                                        ));
                                        offset += 1;
                                    }
                                }
                            }
                        }
                    }
                }

                if has_tools {
                    let t_open = details.tools_open(turn_key);
                    let t_target = HitTarget::ToolsToggle(turn_key);
                    let t_bg = (focused == Some(&t_target)).then_some(render::CHIP_BG);
                    let mut t_head = Line::of("  ", Style::plain());
                    t_head.push(
                        if t_open { "⌄ " } else { "› " },
                        apply_bg(Style::brand(), t_bg),
                    );
                    t_head.push(
                        trf!("Инструменты  {}", "Tools  {}", tools.len()),
                        apply_bg(Style::brand().bold(), t_bg),
                    );
                    rows.push(HistoryRow::plain(
                        t_head,
                        Some(t_target),
                        group_start_msg,
                        offset,
                    ));
                    offset += 1;
                    if t_open {
                        for tool in &tools {
                            let stream = commands.get(&tool.stream_key).filter(|_| tool.is_command);
                            let is_failed =
                                tool.failed || stream.is_some_and(CommandStream::failed);
                            let item_open = details.tool_open(tool.key);
                            let item_target = HitTarget::ToolItemToggle(tool.key);
                            let item_bg =
                                (focused == Some(&item_target)).then_some(render::CHIP_BG);
                            let marker = if item_open { "⌄ " } else { "› " };
                            if tool.is_command || stream.is_some() {
                                let cmd_text = stream
                                    .map(|s| s.command.as_str())
                                    .filter(|s| !s.is_empty())
                                    .unwrap_or(tool.target.as_str());
                                let cmd_body = format!("$ {cmd_text}");
                                let wrap_w = width.saturating_sub(6).max(10);
                                let wrapped_cmd = render::wrap(
                                    &Line::of(cmd_body, apply_bg(Style::fg(render::ADD), item_bg)),
                                    wrap_w,
                                );
                                if wrapped_cmd.is_empty() {
                                    let mut item_line = Line::of("    ", Style::plain());
                                    item_line.push(
                                        format!("{marker}$"),
                                        apply_bg(Style::fg(render::ADD), item_bg),
                                    );
                                    rows.push(HistoryRow::plain(
                                        item_line.truncate(width),
                                        Some(item_target.clone()),
                                        group_start_msg,
                                        offset,
                                    ));
                                    offset += 1;
                                } else {
                                    for (ci, chunk_line) in wrapped_cmd.into_iter().enumerate() {
                                        let mut item_line = if ci == 0 {
                                            let mut l = Line::of("    ", Style::plain());
                                            l.push(
                                                marker,
                                                apply_bg(Style::fg(render::ADD), item_bg),
                                            );
                                            l
                                        } else {
                                            Line::of("      ", Style::plain())
                                        };
                                        item_line.extend(chunk_line);
                                        if ci == 0 && is_failed {
                                            item_line.push(
                                                tr!("  · ошибка", "  · failed"),
                                                apply_bg(Style::fg(render::WARN), item_bg),
                                            );
                                        }
                                        rows.push(HistoryRow::plain(
                                            item_line.truncate(width),
                                            Some(item_target.clone()),
                                            group_start_msg,
                                            offset,
                                        ));
                                        offset += 1;
                                    }
                                }
                                if item_open {
                                    if let Some(stream) = stream {
                                        let live_lines = stream.visible_lines();
                                        if live_lines.is_empty() && stream.is_running() {
                                            let mut wait = Line::of("      │ ", Style::dim());
                                            wait.push(
                                                tr!("Ожидание вывода…", "Waiting for output…"),
                                                Style::dim(),
                                            );
                                            rows.push(HistoryRow::plain(
                                                wait.truncate(width),
                                                None,
                                                group_start_msg,
                                                offset,
                                            ));
                                            offset += 1;
                                        } else {
                                            for sl in &live_lines {
                                                let style = if sl.is_err {
                                                    Style::fg(render::WARN)
                                                } else {
                                                    Style::dim()
                                                };
                                                let wrapped = render::wrap(
                                                    &Line::of(&sl.text, style),
                                                    width.saturating_sub(8).max(8),
                                                );
                                                if wrapped.is_empty() {
                                                    rows.push(HistoryRow::plain(
                                                        Line::of("      │", Style::dim()),
                                                        None,
                                                        group_start_msg,
                                                        offset,
                                                    ));
                                                    offset += 1;
                                                } else {
                                                    for line in wrapped {
                                                        let mut prefixed =
                                                            Line::of("      │ ", Style::dim());
                                                        prefixed.extend(line);
                                                        rows.push(HistoryRow::plain(
                                                            prefixed,
                                                            None,
                                                            group_start_msg,
                                                            offset,
                                                        ));
                                                        offset += 1;
                                                    }
                                                }
                                            }
                                        }
                                        if stream.truncated {
                                            let mut trunc = Line::of("      │ ", Style::dim());
                                            trunc.push(
                                                tr!("[вывод усечён]", "[output truncated]"),
                                                Style::fg(render::WARN),
                                            );
                                            rows.push(HistoryRow::plain(
                                                trunc.truncate(width),
                                                None,
                                                group_start_msg,
                                                offset,
                                            ));
                                            offset += 1;
                                        }
                                        if let Some((status_text, ok)) = stream.status_line() {
                                            let mut status = Line::of("      │ ", Style::dim());
                                            status.push(
                                                status_text,
                                                if ok {
                                                    Style::fg(render::ADD)
                                                } else {
                                                    Style::fg(render::WARN)
                                                },
                                            );
                                            rows.push(HistoryRow::plain(
                                                status.truncate(width),
                                                None,
                                                group_start_msg,
                                                offset,
                                            ));
                                            offset += 1;
                                        }
                                    } else if !tool.output.is_empty() {
                                        for raw in tool.output.lines().take(60) {
                                            let style = if raw.starts_with("Код выхода 0")
                                                || raw.starts_with("Exit code 0")
                                            {
                                                Style::fg(render::ADD)
                                            } else if raw.starts_with("Остановлено")
                                                || raw.starts_with("Stopped")
                                                || raw.starts_with("Код выхода")
                                                || raw.starts_with("Exit code")
                                            {
                                                Style::fg(render::WARN)
                                            } else {
                                                Style::dim()
                                            };
                                            let wrapped = render::wrap(
                                                &Line::of(raw, style),
                                                width.saturating_sub(8),
                                            );
                                            if wrapped.is_empty() {
                                                rows.push(HistoryRow::plain(
                                                    Line::of("      │", Style::dim()),
                                                    None,
                                                    group_start_msg,
                                                    offset,
                                                ));
                                                offset += 1;
                                            } else {
                                                for line in wrapped {
                                                    let mut prefixed =
                                                        Line::of("      │ ", Style::dim());
                                                    prefixed.extend(line);
                                                    rows.push(HistoryRow::plain(
                                                        prefixed,
                                                        None,
                                                        group_start_msg,
                                                        offset,
                                                    ));
                                                    offset += 1;
                                                }
                                            }
                                        }
                                        if tool.output.lines().nth(60).is_some() {
                                            rows.push(HistoryRow::plain(
                                                Line::of("      │ …", Style::dim()),
                                                None,
                                                group_start_msg,
                                                offset,
                                            ));
                                            offset += 1;
                                        }
                                    }
                                }
                            } else {
                                let mut item_line = Line::of("    ", Style::plain());
                                item_line.push(marker, apply_bg(Style::brand(), item_bg));
                                item_line.push(&tool.name, apply_bg(Style::brand(), item_bg));
                                if !tool.target.is_empty() {
                                    item_line.push("   ", apply_bg(Style::plain(), item_bg));
                                    item_line.push(&tool.target, apply_bg(Style::dim(), item_bg));
                                }
                                if is_failed {
                                    item_line.push(
                                        tr!("  · ошибка", "  · failed"),
                                        apply_bg(Style::fg(render::WARN), item_bg),
                                    );
                                }
                                rows.push(HistoryRow::plain(
                                    item_line.truncate(width),
                                    Some(item_target),
                                    group_start_msg,
                                    offset,
                                ));
                                offset += 1;
                                if item_open && !tool.output.is_empty() {
                                    for raw in tool.output.lines().take(60) {
                                        let wrapped = render::wrap(
                                            &Line::of(raw, Style::dim()),
                                            width.saturating_sub(8),
                                        );
                                        if wrapped.is_empty() {
                                            rows.push(HistoryRow::plain(
                                                Line::of("      │", Style::dim()),
                                                None,
                                                group_start_msg,
                                                offset,
                                            ));
                                            offset += 1;
                                        } else {
                                            for line in wrapped {
                                                let mut prefixed =
                                                    Line::of("      │ ", Style::dim());
                                                prefixed.extend(line);
                                                rows.push(HistoryRow::plain(
                                                    prefixed,
                                                    None,
                                                    group_start_msg,
                                                    offset,
                                                ));
                                                offset += 1;
                                            }
                                        }
                                    }
                                    if tool.output.lines().nth(60).is_some() {
                                        rows.push(HistoryRow::plain(
                                            Line::of("      │ …", Style::dim()),
                                            None,
                                            group_start_msg,
                                            offset,
                                        ));
                                        offset += 1;
                                    }
                                }
                            }
                        }
                    }
                }
            }

            // Failed command/tool error summary stays visible even when collapsed!
            if !open {
                for tool in tools.iter().filter(|t| {
                    t.failed
                        || t.is_command
                            && commands
                                .get(&t.stream_key)
                                .is_some_and(CommandStream::failed)
                }) {
                    let stream = commands.get(&tool.stream_key).filter(|_| tool.is_command);
                    let first_err = stream
                        .filter(|s| s.failed())
                        .and_then(|s| {
                            s.lines
                                .iter()
                                .find(|l| l.is_err && !l.text.trim().is_empty())
                                .map(|l| l.text.clone())
                                .or_else(|| s.status_line().map(|(st, _)| st))
                        })
                        .unwrap_or_else(|| {
                            tool.output
                                .lines()
                                .find(|l| !l.trim().is_empty())
                                .unwrap_or("")
                                .to_owned()
                        });
                    let mut err_line =
                        Line::of(format!("! {} ", tool.name), Style::fg(render::WARN).bold());
                    let shown_target = stream
                        .map(|s| s.command.as_str())
                        .filter(|s| !s.is_empty())
                        .unwrap_or(tool.target.as_str());
                    if !tool.is_command && !shown_target.is_empty() {
                        err_line.push(shown_target, Style::fg(render::WARN));
                        err_line.push(" · ", Style::dim());
                    }
                    err_line.push(first_err, Style::fg(render::WARN));
                    rows.push(HistoryRow::plain(
                        err_line.truncate(width),
                        Some(HitTarget::ToolItemToggle(tool.key)),
                        group_start_msg,
                        0,
                    ));
                }
            }
        }

        if !narration_before_tools && !replies.is_empty() {
            last_reply_meta = emit_replies(&mut rows);
        }
        if let Some((reply_idx, offset)) = last_reply_meta
            && let Some((_, receipt)) = group_receipt
            && let Some(meta_line) = format_receipt_line(receipt, reply_metrics, width)
        {
            rows.push(HistoryRow::plain(meta_line, None, reply_idx, offset));
        }
        rows.push(blank_row(group_start_msg));
    }

    while rows.last().is_some_and(|r| r.line.is_blank()) {
        rows.pop();
    }
    (rows, last_details_key, last_summary_key)
}

fn format_receipt_duration(seconds: f32) -> String {
    let s = seconds.max(0.0);
    if s >= 60.0 {
        let total = s.round() as u64;
        let mins = total / 60;
        let rem = total % 60;
        trf!("{mins}м {rem:02}с", "{mins}m {rem:02}s")
    } else {
        trf!("{:.1}с", "{:.1}s", s.max(0.1))
    }
}

fn format_receipt_steps(rounds: u16) -> String {
    let ru = match (rounds % 10, rounds % 100) {
        (1, n) if n != 11 => format!("{rounds} шаг"),
        (2..=4, n) if !(12..=14).contains(&n) => format!("{rounds} шага"),
        _ => format!("{rounds} шагов"),
    };
    let en = if rounds == 1 {
        format!("{rounds} step")
    } else {
        format!("{rounds} steps")
    };
    trf!("{ru}", "{en}")
}

pub(in crate::native) fn format_receipt_line(
    receipt: &super::Receipt,
    mode: crate::native::settings::ReplyMetricsMode,
    width: usize,
) -> Option<Line> {
    use crate::native::settings::ReplyMetricsMode;
    if mode == ReplyMetricsMode::Off || width < 8 {
        return None;
    }
    let fmt_tok = |n: u32| {
        format!(
            "{}{}",
            if receipt.estimated { "~" } else { "" },
            render::human(n)
        )
    };
    let dur = format_receipt_duration(receipt.duration);
    let speed = (receipt.output > 0 && receipt.speed >= 0.5)
        .then(|| trf!("{:.0} т/с", "{:.0} tok/s", receipt.speed));
    let mut parts: Vec<String> = Vec::new();
    match mode {
        ReplyMetricsMode::Off => return None,
        ReplyMetricsMode::Compact => {
            parts.push(dur);
            if let Some(sp) = speed {
                parts.push(sp);
            }
            let total = receipt.input.saturating_add(receipt.output);
            if total > 0 {
                parts.push(trf!("{} ток", "{} tok", fmt_tok(total)));
            }
        }
        ReplyMetricsMode::Detailed => {
            parts.push(dur);
            if let Some(sp) = speed {
                parts.push(sp);
            }
            if receipt.input > 0 || receipt.output > 0 {
                parts.push(trf!("вх {}", "in {}", fmt_tok(receipt.input)));
                parts.push(trf!("вых {}", "out {}", fmt_tok(receipt.output)));
            }
            if let Some(cached) = receipt.cached
                && cached > 0
            {
                parts.push(trf!("кэш {}", "cache {}", render::human(cached)));
            }
            if let Some(reason) = receipt.reasoning
                && reason > 0
            {
                parts.push(trf!("расс. {}", "reason {}", render::human(reason)));
            }
            if let Some(ttft) = receipt.ttft
                && ttft >= 0.05
            {
                parts.push(trf!("ttft {:.1}с", "ttft {:.1}s", ttft));
            }
        }
        ReplyMetricsMode::Full => {
            if let Some(model) = receipt.model.as_deref()
                && !model.is_empty()
            {
                let short = model.rsplit(" / ").next().unwrap_or(model);
                parts.push(short.to_owned());
            }
            parts.push(dur);
            if let Some(sp) = speed {
                parts.push(sp);
            }
            if receipt.input > 0 || receipt.output > 0 {
                parts.push(format!(
                    "{}→{}",
                    fmt_tok(receipt.input),
                    fmt_tok(receipt.output)
                ));
            }
            if receipt.rounds > 1 {
                parts.push(format_receipt_steps(receipt.rounds));
            }
            if let Some(cached) = receipt.cached
                && cached > 0
            {
                parts.push(trf!("кэш {}", "cache {}", render::human(cached)));
            }
            if let Some(reason) = receipt.reasoning
                && reason > 0
            {
                parts.push(trf!("расс. {}", "reason {}", render::human(reason)));
            }
            if let Some(ttft) = receipt.ttft
                && ttft >= 0.05
            {
                parts.push(trf!("ttft {:.1}с", "ttft {:.1}s", ttft));
            }
        }
    }
    if parts.is_empty() {
        return None;
    }
    let sep = " · ";
    let mut line = Line::new();
    for (idx, seg) in parts.iter().enumerate() {
        let sep_w = if idx == 0 { 0 } else { sep.width() };
        if idx > 0 && line.width() + sep_w + seg.width() > width {
            break;
        }
        if idx > 0 {
            line.push(sep, Style::fg(render::LINE));
        }
        line.push(seg, Style::dim());
    }
    Some(line.truncate(width))
}

fn blank_row(message_id: usize) -> HistoryRow {
    HistoryRow::plain(Line::new(), None, message_id, 0)
}

fn apply_bg(style: Style, bg: Option<crossterm::style::Color>) -> Style {
    match bg {
        Some(c) => style.with_bg(c),
        None => style,
    }
}

fn response_diff_counts(tools: &[ToolEntry]) -> (usize, usize) {
    let mut added = 0usize;
    let mut removed = 0usize;
    for tool in tools {
        if tool.is_command || tool.output.is_empty() {
            continue;
        }
        for line in tool.output.lines() {
            if line.starts_with('+') && !line.starts_with("+++") {
                added += 1;
            } else if line.starts_with('-') && !line.starts_with("---") {
                removed += 1;
            }
        }
    }
    (added, removed)
}

pub(in crate::native) fn find_anchor(rows: &[HistoryRow], anchor: (usize, usize)) -> Option<usize> {
    if let Some(exact) = rows
        .iter()
        .position(|r| r.message_id == anchor.0 && r.line_offset == anchor.1)
    {
        return Some(exact);
    }
    if let Some(same_msg) = rows
        .iter()
        .enumerate()
        .filter(|(_, r)| r.message_id == anchor.0)
        .min_by_key(|(_, r)| r.line_offset.abs_diff(anchor.1))
        .map(|(i, _)| i)
    {
        return Some(same_msg);
    }
    rows.iter().position(|r| r.message_id >= anchor.0)
}

fn tool_label(raw: &str) -> &'static str {
    match raw {
        "read" | "read_many" | "read_tool_result" => tr!("Чтение", "Read"),
        "edit" | "create_file" | "apply_changes" | "apply_patch" => tr!("Правка", "Edit"),
        "shell" | "run" | "run_task" => tr!("Команда", "Command"),
        "wait" => tr!("Ожидание", "Wait"),
        "search" | "glob" | "list" | "stat" => tr!("Поиск", "Search"),
        "web_search" | "web_fetch" => tr!("Веб", "Web"),
        "computer_list" => tr!("Список окон", "List windows"),
        "computer_observe" => tr!("Наблюдение за окном", "Observe window"),
        "computer_input" => tr!("Управление компьютером", "Computer Use"),
        "ask_user" => tr!("Вопросы", "Questions"),
        _ => tr!("Действие", "Action"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tui12_12_group() {
        let k = OpKey {
            session: 8,
            turn: 1,
            op: 3,
        };
        let mut d = Details::default();
        assert!(!d.is_open(k));
        d.toggle_tool(k);
        d.toggle_group(k);
        assert!(!d.is_open(k));
        d.toggle_group(k);
        assert!(d.tool_open(k));
        assert!(!d.is_open(OpKey { session: 9, ..k }));
    }

    #[test]
    fn tui12_12_renders_reasoning_when_present_and_hides_when_absent() {
        let cmds = HashMap::new();
        let mut d = Details::default();

        // 1. Model without reasoning (e.g. non-reasoning ChatGPT / Gemini) -> no Details/Reasoning
        let no_reasoning = vec![
            Message {
                role: "user".into(),
                content: "check".into(),
                ..Default::default()
            },
            Message {
                role: "assistant".into(),
                content: "final answer".into(),
                reasoning: None,
                public_summary: None,
                ..Default::default()
            },
            Message {
                role: "error".into(),
                content: "Disk full".into(),
                ..Default::default()
            },
        ];
        let (rows, last_det, last_sum) = render_history(&no_reasoning, 60, 1, &d, &cmds, None);
        assert!(last_det.is_none());
        assert!(last_sum.is_none());
        let joined: String = rows
            .iter()
            .map(|r| r.line.plain_text())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(joined.contains("Disk full"));
        assert!(joined.contains("final answer"));
        assert!(!joined.contains("Рассуждения") && !joined.contains("Reasoning"));

        // 2. Provider reasoning (DeepSeek / Anthropic / OpenRouter) -> collapsed by default,
        //    revealed via Alt+R (toggle_reasoning), keeping errors visible
        let with_reasoning = vec![
            Message {
                role: "user".into(),
                content: "check".into(),
                ..Default::default()
            },
            Message {
                role: "assistant".into(),
                content: "final answer".into(),
                reasoning: Some("Inspecting parser limits step by step.".into()),
                public_summary: None,
                ..Default::default()
            },
            Message {
                role: "error".into(),
                content: "Disk full".into(),
                ..Default::default()
            },
        ];
        let (collapsed, last_det, last_sum) =
            render_history(&with_reasoning, 60, 1, &d, &cmds, None);
        let key = last_det.unwrap();
        assert_eq!(last_sum, Some(key));
        let text_collapsed: String = collapsed
            .iter()
            .map(|r| r.line.plain_text())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(!text_collapsed.contains("Inspecting parser limits step by step."));
        assert!(text_collapsed.contains("Disk full"));

        d.toggle_reasoning(key);
        let (expanded, _, _) = render_history(&with_reasoning, 60, 1, &d, &cmds, None);
        let text_expanded: String = expanded
            .iter()
            .map(|r| r.line.plain_text())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(text_expanded.contains("Inspecting parser limits step by step."));

        // 3. When explicit public_summary is also present, prefer public_summary over raw reasoning
        let mut with_summary = with_reasoning;
        with_summary[1].public_summary = Some("Checked the parser limits.".into());
        let (expanded_summary, _, _) = render_history(&with_summary, 60, 1, &d, &cmds, None);
        let text_summary: String = expanded_summary
            .iter()
            .map(|r| r.line.plain_text())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(text_summary.contains("Checked the parser limits."));
        assert!(!text_summary.contains("Inspecting parser limits step by step."));

        // 4. Expanded reasoning must NOT clip after 240 lines ("… ещё N строк")
        let long_reasoning = (1..=320)
            .map(|i| format!("Reasoning line #{i}: verifying every detail."))
            .collect::<Vec<_>>()
            .join("\n");
        let long_history = vec![
            Message {
                role: "user".into(),
                content: "deep analysis".into(),
                ..Default::default()
            },
            Message {
                role: "assistant".into(),
                content: "Done.".into(),
                reasoning: Some(long_reasoning),
                op_key: Some(key),
                ..Default::default()
            },
        ];
        let (long_rows, _, _) = render_history(&long_history, 72, 1, &d, &cmds, None);
        let long_text: String = long_rows
            .iter()
            .map(|r| r.line.plain_text())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(long_text.contains("Reasoning line #1:"));
        assert!(long_text.contains("Reasoning line #320:"));
        assert!(!long_text.contains("more lines") && !long_text.contains("ещё"));
    }

    #[test]
    fn tui12_13_renders_live_command_and_keeps_failure_visible_when_collapsed() {
        let key = OpKey {
            session: 99,
            turn: 1,
            op: 1,
        };
        let history = vec![
            Message {
                role: "user".into(),
                content: "run build".into(),
                ..Default::default()
            },
            Message {
                role: "assistant".into(),
                content: r#"{"action":"shell","command":"cargo test --all-targets --locked"}"#
                    .into(),
                op_key: Some(key),
                ..Default::default()
            },
        ];
        let mut details = Details::default();
        let mut stream = CommandStream::started("cargo test --all-targets --locked".into());
        stream.apply(CommandEvent::Out("Compiling app\n".into()));
        stream.apply(CommandEvent::Err("error: broken\n".into()));
        stream.apply(CommandEvent::Done {
            code: Some(7),
            ms: 1400,
            cancelled: false,
            timed_out: false,
            output_limited: false,
        });
        let mut cmds = HashMap::new();
        cmds.insert(key, stream);

        // A manual selection shows the wrapped command, stdout, stderr and exit code.
        details.toggle_tool(key);
        let (rows, _, _) = render_history(&history, 40, 1, &details, &cmds, None);
        let text: String = rows
            .iter()
            .map(|r| r.line.plain_text())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(text.contains("$ cargo test"));
        assert!(text.contains("Compiling app"));
        assert!(text.contains("error: broken"));
        assert!(text.contains("7"));

        let mut timed_out_stream = CommandStream::started("slow command".into());
        timed_out_stream.apply(CommandEvent::Done {
            code: None,
            ms: 120_000,
            cancelled: false,
            timed_out: true,
            output_limited: false,
        });
        let (status, ok) = timed_out_stream.status_line().unwrap();
        assert!(!ok);
        assert!(
            status.contains("Таймаут") || status.contains("Timed out"),
            "{status}"
        );
        assert!(status.contains("120.0"), "{status}");

        // Clicking the command hides ONLY its output; parent & tools remain open
        details.toggle_tool(key);
        let (cmd_hidden, _, _) = render_history(&history, 40, 1, &details, &cmds, None);
        let hidden_text: String = cmd_hidden
            .iter()
            .map(|r| r.line.plain_text())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(hidden_text.contains("$ cargo test"));
        assert!(!hidden_text.contains("Compiling app"));

        // Collapsing parent group STILL keeps failure visible outside the group!
        details.toggle_group(key);
        let (collapsed, _, _) = render_history(&history, 60, 1, &details, &cmds, None);
        let col_text: String = collapsed
            .iter()
            .map(|r| r.line.plain_text())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(col_text.contains("error: broken"));
    }

    #[test]
    fn reply_metrics_footer_renders_all_modes_and_respects_off() {
        use crate::native::settings::ReplyMetricsMode;
        let receipt = super::super::Receipt {
            input: 1200,
            output: 420,
            cached: Some(800),
            reasoning: Some(150),
            estimated: false,
            duration: 1.4,
            speed: 68.0,
            ttft: Some(0.3),
            rounds: 3,
            model: Some("Provider / qwen4-35".into()),
            context_tokens: Some(1620),
            last_request: None,
        };
        let compact = format_receipt_line(&receipt, ReplyMetricsMode::Compact, 80)
            .expect("compact")
            .plain_text();
        assert!(compact.contains("1.4") && compact.contains("68") && compact.contains("1.6k"));
        assert!(!compact.contains("qwen4-35") && !compact.contains("ttft"));

        let detailed = format_receipt_line(&receipt, ReplyMetricsMode::Detailed, 100)
            .expect("detailed")
            .plain_text();
        assert!(
            detailed.contains("1.2k")
                && detailed.contains("420")
                && detailed.contains("800")
                && detailed.contains("150")
                && detailed.contains("ttft 0.3")
        );

        let full = format_receipt_line(&receipt, ReplyMetricsMode::Full, 120)
            .expect("full")
            .plain_text();
        assert!(
            full.contains("qwen4-35")
                && full.contains("1.2k→420")
                && full.contains("3 ")
                && full.contains("ttft 0.3")
        );

        assert!(format_receipt_line(&receipt, ReplyMetricsMode::Off, 80).is_none());

        // Verify render_history_with_metrics appends the metrics row right below the reply.
        let history = vec![
            Message {
                role: "user".into(),
                content: "hi".into(),
                ..Default::default()
            },
            Message {
                role: "assistant".into(),
                content: "hello!".into(),
                receipt: Some(receipt),
                ..Default::default()
            },
        ];
        let details = Details::default();
        let cmds = HashMap::new();
        let (rows, _, _) = render_history_with_metrics(
            &history,
            80,
            1,
            &details,
            &cmds,
            None,
            ReplyMetricsMode::Compact,
        );
        let joined: String = rows
            .iter()
            .map(|r| r.line.plain_text())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(joined.contains("hello!"));
        assert!(joined.contains("1.6k"));

        let (rows_off, _, _) = render_history_with_metrics(
            &history,
            80,
            1,
            &details,
            &cmds,
            None,
            ReplyMetricsMode::Off,
        );
        let joined_off: String = rows_off
            .iter()
            .map(|r| r.line.plain_text())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(joined_off.contains("hello!"));
        assert!(!joined_off.contains("1.6k"));
    }

    #[test]
    fn intermediate_narrations_stay_separated_with_per_step_details() {
        let shell_key = OpKey {
            session: 1,
            turn: 4,
            op: 1,
        };
        let history = vec![
            Message {
                role: "user".into(),
                content: "build site".into(),
                ..Default::default()
            },
            Message {
                role: "narration".into(),
                content: "First intermediate status.".into(),
                ..Default::default()
            },
            Message {
                role: "assistant".into(),
                content: r#"{"action":"read","path":"index.html"}"#.into(),
                ..Default::default()
            },
            Message {
                role: "user".into(),
                content: "Tool result\n<html></html>".into(),
                ..Default::default()
            },
            Message {
                role: "narration".into(),
                content: "Second intermediate status.".into(),
                ..Default::default()
            },
            Message {
                role: "assistant".into(),
                content: r#"{"action":"shell","command":"node check.js"}"#.into(),
                op_key: Some(shell_key),
                ..Default::default()
            },
            Message {
                role: "user".into(),
                content: "Tool result\nOK".into(),
                ..Default::default()
            },
            Message {
                role: "assistant".into(),
                content: "Final summary.".into(),
                ..Default::default()
            },
        ];
        let mut details = Details::default();
        let cmds = HashMap::new();
        let (rows, last_det, _) = render_history(&history, 70, 1, &details, &cmds, None);
        let plain: Vec<String> = rows.iter().map(|r| r.line.plain_text()).collect();

        let p1 = plain
            .iter()
            .position(|l| l.contains("First intermediate status."))
            .unwrap();
        let p2 = plain
            .iter()
            .position(|l| l.contains("Second intermediate status."))
            .unwrap();
        let p_final = plain
            .iter()
            .position(|l| l.contains("Final summary."))
            .unwrap();

        // Each intermediate narration is followed by its own Details header and a blank separator.
        let det_between_1_and_2 = plain[p1..p2]
            .iter()
            .any(|l| l.contains("Подробности") || l.contains("Details"));
        let blank_between_1_and_2 = plain[p1..p2].iter().any(|l| l.trim().is_empty());
        assert!(det_between_1_and_2, "{}", plain.join("\n"));
        assert!(blank_between_1_and_2, "{}", plain.join("\n"));

        let det_between_2_and_final = plain[p2..p_final]
            .iter()
            .any(|l| l.contains("Подробности") || l.contains("Details"));
        let blank_between_2_and_final = plain[p2..p_final].iter().any(|l| l.trim().is_empty());
        assert!(det_between_2_and_final, "{}", plain.join("\n"));
        assert!(blank_between_2_and_final, "{}", plain.join("\n"));

        // Expanding step 1 stays open independently of step 2's shell op_key.
        let step1_key = rows[p1..p2]
            .iter()
            .find_map(|r| match r.action {
                Some(HitTarget::DetailsToggle(k)) => Some(k),
                _ => None,
            })
            .unwrap();
        let step2_key = last_det.unwrap();
        assert_ne!(step1_key.turn, step2_key.turn);
        details.toggle_group(step1_key);
        assert!(details.is_open(step1_key));
        assert!(!details.is_open(step2_key));
    }

    #[test]
    fn sent_user_paste_toggles_inline_and_marks_user_rows() {
        let history = vec![Message {
            role: "user".into(),
            content: "first pasted line\nsecond pasted line\nthird pasted line".into(),
            display: Some("[Вставка · ~3 строк]".into()),
            ..Default::default()
        }];
        let mut details = Details::default();
        let cmds = HashMap::new();
        let (rows, _, _) = render_history(&history, 72, 1, &details, &cmds, None);
        assert!(rows.iter().any(|r| r.is_user));
        assert!(
            rows.iter()
                .any(|r| r.action == Some(HitTarget::UserPasteToggle(0)))
        );
        let collapsed_text: Vec<String> = rows.iter().map(|r| r.line.plain_text()).collect();
        assert!(
            collapsed_text
                .iter()
                .any(|l| l.contains("[Вставка · ~3 строк]"))
        );
        assert!(
            !collapsed_text
                .iter()
                .any(|l| l.contains("second pasted line"))
        );

        details.toggle_user_paste(0);
        assert!(details.user_paste_open(0));
        let (expanded_rows, _, _) = render_history(&history, 72, 1, &details, &cmds, None);
        let expanded_text: Vec<String> =
            expanded_rows.iter().map(|r| r.line.plain_text()).collect();
        assert!(
            expanded_text
                .iter()
                .any(|l| l.contains("first pasted line"))
        );
        assert!(
            expanded_text
                .iter()
                .any(|l| l.contains("second pasted line"))
        );
        assert!(
            expanded_text
                .iter()
                .any(|l| l.contains("third pasted line"))
        );
        assert!(
            expanded_rows
                .iter()
                .any(|r| r.action == Some(HitTarget::UserPasteToggle(0)))
        );

        details.prune_user_pastes(0);
        assert!(!details.user_paste_open(0));
    }
}
