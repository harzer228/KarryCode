use super::{
    Editor, Line, PanelClick, PanelTarget, Screen, Style, clip, normalize_key, render, text_key,
};
use crate::native::{
    Reasoning, endpoint,
    models::{
        CatalogModel, Connection, MAX_MODEL_TOKENS, ModelSettings, Protocol, ReasoningLevel,
        SavedModel, valid_effort,
    },
    provider_catalog::{Category, ProviderEntry, ProviderPick, detect_custom_url, is_loopback_url},
};
use anyhow::Result;
use crossterm::event::{
    Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEventKind,
};
use unicode_width::UnicodeWidthStr;

pub(in crate::native) enum ModelAction {
    Add,
    Catalog,
    Activate(usize),
    SetDefault(usize),
    Edit(usize),
    Delete(usize),
    Auto(usize),
    Test(usize),
    Close,
}

pub(in crate::native) enum ProviderAction {
    AddCatalog,
    AddCustom,
    Edit(usize),
    Delete(usize),
    Test(usize),
    Sync(usize),
    Close,
}

pub(in crate::native) enum ReasoningPick {
    Level(Reasoning),
    EditLevels,
}

pub(in crate::native) enum ModelEdit {
    Save(ModelSettings),
    Auto(ModelSettings),
    Catalog(ModelSettings),
    Cancel,
}

enum Field<'a> {
    Text(&'a Editor, &'a str),
    Secret(&'a Editor, &'a str),
    Choice(String),
}

fn cycle_index(length: usize, current: usize, left: bool) -> usize {
    if length == 0 {
        return 0;
    }
    if left {
        (current + length - 1) % length
    } else {
        (current + 1) % length
    }
}

fn cycle_vision(current: Option<bool>, left: bool) -> Option<bool> {
    let values = [None, Some(true), Some(false)];
    let index = values
        .iter()
        .position(|&value| value == current)
        .unwrap_or_default();
    values[cycle_index(values.len(), index, left)]
}

fn marked(text: &str, selected: bool) -> Line {
    if selected {
        let mut line = Line::of(" › ", Style::brand().with_bg(render::CHIP_BG).bold());
        line.push(text, Style::brand().with_bg(render::CHIP_BG).bold());
        line
    } else {
        let mut line = Line::of("   ", Style::plain());
        line.push(text, Style::fg(render::FG));
        line
    }
}

fn form_lines(
    fields: &[(&str, Field<'_>)],
    focus: usize,
    width: usize,
) -> (Vec<Line>, Option<(usize, usize)>) {
    let label_width = if width >= 52 { 17 } else { 13 };
    let value_width = width.saturating_sub(label_width + 2).max(1);
    let mut cursor = None;
    let lines = fields
        .iter()
        .enumerate()
        .map(|(row, (label, field))| {
            let selected = row == focus;
            let color = if selected {
                Style::brand().bold()
            } else {
                Style::dim()
            };
            let mut line = Line::of(" ", Style::plain());
            let mut name = Line::of(*label, color).truncate(label_width);
            name.pad_to(label_width + 1, Style::plain());
            line.extend(name);
            match field {
                Field::Text(editor, empty) | Field::Secret(editor, empty) => {
                    let (mut text, caret) = editor.view(value_width);
                    if matches!(field, Field::Secret(..)) {
                        text = "•".repeat(text.width());
                    }
                    if selected {
                        cursor = Some((row, label_width + 2 + caret));
                    }
                    if text.is_empty() {
                        line.push(*empty, Style::dim());
                    } else {
                        line.push(text, Style::fg(render::FG));
                    }
                }
                Field::Choice(text) => line.push(
                    text.as_str(),
                    if selected {
                        Style::brand()
                    } else {
                        Style::fg(render::FG)
                    },
                ),
            }
            line
        })
        .collect();
    (lines, cursor)
}

fn scroll_to(row: usize, current: usize, lines: usize, visible: usize) -> usize {
    current
        .min(row)
        .max(row.saturating_add(1).saturating_sub(visible))
        .min(lines.saturating_sub(visible))
}

fn edit(editor: &mut Editor, key: KeyEvent, number: bool) {
    match key.code {
        KeyCode::Left => editor.left(),
        KeyCode::Right => editor.right(),
        KeyCode::Home => editor.home(),
        KeyCode::End => editor.end(),
        KeyCode::Backspace => editor.backspace(),
        KeyCode::Delete => editor.delete(),
        KeyCode::Char('a') if key.modifiers == KeyModifiers::CONTROL => editor.select_all(),
        KeyCode::Char('e') if key.modifiers == KeyModifiers::CONTROL => editor.end(),
        KeyCode::Char('k') if key.modifiers == KeyModifiers::CONTROL => editor.kill_to_end(),
        KeyCode::Char('w') if key.modifiers == KeyModifiers::CONTROL => editor.kill_word(),
        KeyCode::Char('u') if key.modifiers == KeyModifiers::CONTROL => editor.clear(),
        KeyCode::Char(c) if text_key(key) && !c.is_control() && (!number || c.is_ascii_digit()) => {
            editor.insert([c]);
        }
        _ => {}
    }
}

fn paste(editor: &mut Editor, value: &str, number: bool) {
    editor.insert(
        value
            .chars()
            .filter(|c| !c.is_control() && (!number || c.is_ascii_digit())),
    );
}

fn number(editor: &Editor, label: &str, minimum: u32) -> std::result::Result<u32, String> {
    let text = editor.text();
    if text.trim().is_empty() {
        return Ok(0);
    }
    text.trim()
        .parse::<u32>()
        .ok()
        .filter(|n| (minimum..=MAX_MODEL_TOKENS).contains(n))
        .ok_or_else(|| {
            trf!(
                "{}: целое число от {} до 10 000 000 или пустое поле для авто.",
                "{}: enter an integer from {} to 10,000,000 or leave it blank for auto.",
                label,
                minimum
            )
        })
}

struct ModelForm {
    name: Editor,
    id: Editor,
    context: Editor,
    input: Editor,
    output: Editor,
    settings: ModelSettings,
    focus: usize,
}

impl ModelForm {
    const FIELDS: usize = 8;

    fn new(settings: ModelSettings, focus_missing: bool) -> Self {
        let limit = |value: u32| {
            if value == 0 {
                Editor::new()
            } else {
                Editor::from(&value.to_string())
            }
        };
        let focus = if settings.model.is_empty() {
            1
        } else if focus_missing {
            [settings.context, settings.input, settings.output]
                .iter()
                .position(|value| *value == 0)
                .map_or(0, |index| index + 2)
        } else {
            0
        };
        Self {
            name: Editor::from(&settings.name),
            id: Editor::from(&settings.model),
            context: limit(settings.context),
            input: limit(settings.input),
            output: limit(settings.output),
            settings,
            focus,
        }
    }

    fn editor(&mut self) -> Option<&mut Editor> {
        match self.focus {
            0 => Some(&mut self.name),
            1 => Some(&mut self.id),
            2 => Some(&mut self.context),
            3 => Some(&mut self.input),
            4 => Some(&mut self.output),
            _ => None,
        }
    }

    fn entry(&self, allow_empty_id: bool) -> std::result::Result<ModelSettings, String> {
        let mut settings = self.settings.clone();
        settings.model = self.id.text().trim().to_owned();
        if (!allow_empty_id && settings.model.is_empty()) || settings.model.chars().count() > 160 {
            return Err(tr!(
                "Укажи ID модели от 1 до 160 символов.",
                "Enter a model ID of 1 to 160 characters."
            )
            .into());
        }
        settings.name = self.name.text().trim().to_owned();
        if settings.name.chars().count() > 64 {
            return Err(tr!(
                "Имя модели длиннее 64 символов.",
                "The model name exceeds 64 characters."
            )
            .into());
        }
        settings.context = number(&self.context, tr!("Контекст", "Context"), 1)?;
        settings.input = number(&self.input, tr!("Макс. вход", "Max input"), 1)?;
        settings.output = number(&self.output, tr!("Макс. выход", "Max output"), 1)?;
        settings
            .validate_limits()
            .map_err(|error| error.to_string())?;
        Ok(settings)
    }
}

impl Screen {
    pub(in crate::native) fn edit_connection(
        &mut self,
        saved: &Connection,
    ) -> Result<Option<Connection>> {
        self.connection_form(saved, None, false, false)
    }

    pub(in crate::native) fn setup_connection(
        &mut self,
        draft: &Connection,
        preset: &crate::native::provider_catalog::Preset,
        keyless: bool,
        onboarding: bool,
    ) -> Result<Option<Connection>> {
        self.connection_form(draft, Some(preset), keyless, onboarding)
    }

    fn connection_form(
        &mut self,
        initial: &Connection,
        preset: Option<&crate::native::provider_catalog::Preset>,
        mut without_key: bool,
        onboarding: bool,
    ) -> Result<Option<Connection>> {
        let saved = preset.is_none().then_some(initial);
        let is_builtin = preset.is_some_and(|p| !p.is_custom());
        let preset_keyless = preset.is_some_and(|p| p.keyless());
        let is_vertex = preset.is_some_and(|p| p.is_vertex());
        let id = initial.id;
        let mut name = Editor::from(&initial.name);
        let mut url = Editor::from(&initial.url);
        let mut protocol = initial.protocol;
        let mut key = Editor::new();
        let mut expanded = !is_builtin;
        let mut focus = if saved.is_some() {
            0
        } else if url.is_empty() {
            2
        } else {
            3
        };
        let cycle = |url: &mut Editor, protocol: &mut Protocol, back| {
            let (next, address) = if let Some(provider) = preset {
                provider.cycle(&initial.url, &url.text(), *protocol, back)
            } else {
                (protocol.next(back), url.text())
            };
            if next == *protocol {
                return false;
            }
            if url.text() != address {
                *url = Editor::from(&address);
            }
            *protocol = next;
            true
        };
        let mut error = None;
        let mut click = PanelClick::default();
        loop {
            let same_route = saved.is_some_and(|provider| {
                endpoint(url.text().trim()).is_ok_and(|url| url == provider.url)
                    && protocol == provider.protocol
            });
            let previous_key = saved
                .filter(|_| same_route && !without_key && !onboarding)
                .map(|provider| provider.key.as_str());
            let inner_w = self.panel_inner_width()?;
            let key_label = if is_vertex { "OAuth token" } else { "API key" };

            let (lines, cursor, title, footer, compact_box_rows) = if !expanded {
                let centered = |text: &str, style: Style| -> Line {
                    let shown = clip(text, inner_w);
                    let pad = inner_w.saturating_sub(shown.width()) / 2;
                    let mut line = Line::of(" ".repeat(pad), Style::plain());
                    line.push(shown, style);
                    line
                };
                let box_w = inner_w.saturating_sub(8).clamp(24, 58).min(inner_w).max(8);
                let box_inner = box_w.saturating_sub(2);
                let box_pad = inner_w.saturating_sub(box_w) / 2;
                let pad_str = " ".repeat(box_pad);
                let box_border = Style::brand();
                let input_bg = Style::plain().with_bg(render::INPUT_BG);

                let mut rows = Vec::new();
                rows.push(centered(&url.text(), Style::dim()));
                rows.push(Line::new());

                let box_start = rows.len();
                let mut cursor_pos = None;
                if preset_keyless {
                    let mut top = Line::of(&pad_str, Style::plain());
                    top.push("╭", box_border);
                    top.push("─".repeat(box_inner), box_border);
                    top.push("╮", box_border);
                    rows.push(top);

                    let msg = clip(
                        tr!(
                            "Локальный сервер · без ключа · Enter",
                            "Local server · no key · Enter"
                        ),
                        box_inner.saturating_sub(2).max(4),
                    );
                    let left_in = box_inner.saturating_sub(msg.width()) / 2;
                    let mut mid = Line::of(&pad_str, Style::plain());
                    mid.push("│", box_border);
                    mid.push(" ".repeat(left_in), input_bg);
                    mid.push(msg, Style::fg(render::ADD).with_bg(render::INPUT_BG).bold());
                    mid.pad_to(box_pad + 1 + box_inner, input_bg);
                    mid.push("│", box_border);
                    rows.push(mid);

                    let mut bot = Line::of(&pad_str, Style::plain());
                    bot.push("╰", box_border);
                    bot.push("─".repeat(box_inner), box_border);
                    bot.push("╯", box_border);
                    rows.push(bot);
                } else {
                    rows.push(centered(key_label, Style::brand().bold()));

                    let mut top = Line::of(&pad_str, Style::plain());
                    top.push("╭", box_border);
                    top.push("─".repeat(box_inner), box_border);
                    top.push("╮", box_border);
                    rows.push(top);

                    let text_budget = box_inner.saturating_sub(4).max(1);
                    let (raw_view, caret) = key.view(text_budget);
                    let mid_row = rows.len();
                    let mut mid = Line::of(&pad_str, Style::plain());
                    mid.push("│", box_border);
                    mid.push("  ", input_bg);
                    if raw_view.is_empty() {
                        let placeholder = if without_key {
                            tr!("без ключа", "no key")
                        } else if is_vertex {
                            tr!(
                                "Вставь OAuth-токен Google Cloud",
                                "Paste Google Cloud OAuth token"
                            )
                        } else {
                            tr!("Вставь API-ключ", "Paste API key")
                        };
                        mid.push(
                            clip(placeholder, text_budget),
                            Style::dim().with_bg(render::INPUT_BG),
                        );
                    } else {
                        mid.push(
                            "•".repeat(raw_view.width()),
                            Style::fg(render::INPUT_FG).with_bg(render::INPUT_BG).bold(),
                        );
                    }
                    mid.pad_to(box_pad + 1 + box_inner, input_bg);
                    mid.push("│", box_border);
                    rows.push(mid);
                    cursor_pos = Some((mid_row, box_pad + 3 + caret));

                    let mut bot = Line::of(&pad_str, Style::plain());
                    bot.push("╰", box_border);
                    bot.push("─".repeat(box_inner), box_border);
                    bot.push("╯", box_border);
                    rows.push(bot);
                }
                let box_end = rows.len();

                rows.push(Line::new());
                if let Some(note) = preset.and_then(|p| p.note()) {
                    rows.push(centered(note, Style::dim()));
                }
                if let Some(message) = &error {
                    rows.push(centered(&format!("! {message}"), Style::fg(render::WARN)));
                }
                let title = if onboarding {
                    trf!("2/3 · {}", "2/3 · {}", initial.name)
                } else {
                    trf!("Новый провайдер · {}", "New provider · {}", initial.name)
                };
                let footer = if onboarding {
                    tr!(
                        "Enter далее · F2 все поля · Esc",
                        "Enter next · F2 all fields · Esc"
                    )
                } else if preset_keyless {
                    tr!(
                        "Enter подключить · F2 все поля · Esc",
                        "Enter connect · F2 all fields · Esc"
                    )
                } else {
                    tr!(
                        "Enter сохранить · F2 все поля · Esc",
                        "Enter save · F2 all fields · Esc"
                    )
                };
                (rows, cursor_pos, title, footer, Some((box_start, box_end)))
            } else {
                let hint = if previous_key.is_some_and(|key| !key.is_empty()) {
                    tr!("сохранён ••••", "saved ••••")
                } else if without_key || previous_key == Some("") {
                    tr!("без ключа", "no key")
                } else {
                    tr!(
                        "введи ключ или выбери «Без ключа» ниже",
                        "enter key or choose No key below"
                    )
                };
                let fields = [
                    (
                        tr!("Название", "Name"),
                        Field::Text(&name, tr!("имя подключения", "connection name")),
                    ),
                    (
                        tr!("Протокол", "Protocol"),
                        Field::Choice(format!("‹ {} ›", protocol.label())),
                    ),
                    (
                        tr!("Адрес", "Base URL"),
                        Field::Text(&url, "https://example.org/v1"),
                    ),
                    (key_label, Field::Secret(&key, hint)),
                    (
                        tr!("Авторизация", "Auth"),
                        Field::Choice(
                            if without_key {
                                tr!("‹ Без ключа ›", "‹ No key ›")
                            } else {
                                tr!("‹ С ключом ›", "‹ Use key ›")
                            }
                            .into(),
                        ),
                    ),
                ];
                let (mut rows, cursor_pos) = form_lines(&fields, focus, inner_w);
                if let Some(note) = preset.and_then(|p| p.note()) {
                    rows.push(Line::of(format!(" {note}"), Style::dim()));
                }
                if let Some(message) = &error {
                    rows.push(Line::of(format!(" ! {message}"), Style::fg(render::WARN)));
                }
                let title = if onboarding {
                    tr!("2/3 · Подключение", "2/3 · Connection").into()
                } else if saved.is_some() {
                    tr!("Изменить провайдера", "Edit provider").into()
                } else {
                    tr!("Новый провайдер", "New provider").into()
                };
                let footer = if onboarding {
                    tr!(
                        "↑↓/Tab поле · ←→ выбор · Enter далее · Esc",
                        "↑↓/Tab field · ←→ choice · Enter next · Esc"
                    )
                } else {
                    tr!(
                        "↑↓/Tab поле · ←→ выбор · Enter сохранить · Esc",
                        "↑↓/Tab field · ←→ choice · Enter save · Esc"
                    )
                };
                (rows, cursor_pos, title, footer, None)
            };

            let panel = self.draw_panel(&title, footer, &lines, 0, cursor)?;
            match self.read_panel_event(&panel)? {
                Event::Mouse(mouse) => match mouse.kind {
                    MouseEventKind::Moved => {
                        if expanded || panel.classify(mouse.column, mouse.row) == PanelTarget::Close
                        {
                            self.update_panel_hover(&panel, mouse.column, mouse.row);
                        } else if self.panel_hover.is_some() {
                            self.panel_hover = None;
                        }
                    }
                    MouseEventKind::ScrollUp if expanded => focus = (focus + 5 - 1) % 5,
                    MouseEventKind::ScrollDown if expanded => focus = (focus + 1) % 5,
                    MouseEventKind::Down(MouseButton::Left) => {
                        let _ = click.down(&panel, mouse.column, mouse.row);
                    }
                    MouseEventKind::Drag(MouseButton::Left) => {
                        click.drag(&panel, mouse.column, mouse.row);
                    }
                    MouseEventKind::Up(MouseButton::Left) => {
                        match click.up(&panel, mouse.column, mouse.row) {
                            Some(PanelTarget::Close) => return Ok(None),
                            Some(PanelTarget::Row(row)) if !expanded && preset_keyless => {
                                if let Some((start, end)) = compact_box_rows
                                    && (start..end).contains(&row)
                                    && let Ok(valid_url) = endpoint(url.text().trim())
                                {
                                    return Ok(Some(Connection {
                                        id,
                                        name: name.text().trim().to_owned(),
                                        url: valid_url,
                                        protocol,
                                        key: String::new(),
                                    }));
                                }
                            }
                            Some(PanelTarget::Row(row)) if expanded && row < 5 => {
                                if row == 1 && focus == 1 {
                                    if cycle(&mut url, &mut protocol, false) {
                                        key.clear();
                                        without_key = preset_keyless;
                                        error = None;
                                    }
                                } else if row == 4 {
                                    focus = 4;
                                    without_key = !without_key;
                                    if without_key {
                                        key.clear();
                                    }
                                    error = None;
                                } else {
                                    focus = row;
                                }
                            }
                            _ => {}
                        }
                    }
                    _ => {}
                },
                Event::Resize(_, _) => click.invalidate(),
                Event::Key(event) if event.kind != KeyEventKind::Release => {
                    let event = normalize_key(event);
                    match event.code {
                        KeyCode::Esc => return Ok(None),
                        KeyCode::Char('c') if event.modifiers == KeyModifiers::CONTROL => {
                            return Ok(None);
                        }
                        KeyCode::F(2) if !expanded => {
                            expanded = true;
                            focus = 3;
                            self.panel_hover = None;
                        }
                        KeyCode::Tab | KeyCode::Down if expanded => focus = (focus + 1) % 5,
                        KeyCode::BackTab | KeyCode::Up if expanded => focus = (focus + 5 - 1) % 5,
                        KeyCode::Left | KeyCode::Right | KeyCode::Char(' ')
                            if expanded && focus == 1 =>
                        {
                            if cycle(&mut url, &mut protocol, event.code == KeyCode::Left) {
                                key.clear();
                                without_key = preset_keyless;
                                error = None;
                            }
                        }
                        KeyCode::Left | KeyCode::Right | KeyCode::Char(' ')
                            if expanded && focus == 4 =>
                        {
                            without_key = !without_key;
                            if without_key {
                                key.clear();
                            }
                            error = None;
                        }
                        KeyCode::F(4) => {
                            key.clear();
                            without_key = true;
                            error = None;
                        }
                        KeyCode::Enter => {
                            let name = name.text().trim().to_owned();
                            if name.is_empty() || name.chars().count() > 64 {
                                error = Some(
                                    tr!(
                                        "Укажи название от 1 до 64 символов.",
                                        "Enter a name of 1 to 64 characters."
                                    )
                                    .into(),
                                );
                                continue;
                            }
                            let url = match endpoint(url.text().trim()) {
                                Ok(url) => url,
                                Err(problem) => {
                                    error = Some(problem.to_string());
                                    continue;
                                }
                            };
                            let key = key.text().trim().to_owned();
                            let key = if !key.is_empty() {
                                key
                            } else if let Some(previous_key) = previous_key {
                                previous_key.to_owned()
                            } else if without_key {
                                String::new()
                            } else {
                                focus = 3;
                                error = Some(tr!("Введи ключ для этого адреса или нажми F4 для работы без ключа.",
                                    "Enter a key for this endpoint or press F4 to connect without one.").into());
                                continue;
                            };
                            return Ok(Some(Connection {
                                id,
                                name,
                                url,
                                protocol,
                                key,
                            }));
                        }
                        _ if !expanded => {
                            if !preset_keyless {
                                edit(&mut key, event, false);
                                without_key = false;
                            }
                        }
                        _ => match focus {
                            0 => edit(&mut name, event, false),
                            2 => {
                                let address = url.text();
                                edit(&mut url, event, false);
                                if url.text() != address {
                                    key.clear();
                                    without_key = false;
                                }
                            }
                            3 => {
                                edit(&mut key, event, false);
                                without_key = false;
                            }
                            _ => {}
                        },
                    }
                }
                Event::Paste(value) => {
                    if !expanded {
                        if !preset_keyless {
                            paste(&mut key, &value, false);
                            without_key = false;
                        }
                    } else {
                        match focus {
                            0 => paste(&mut name, &value, false),
                            2 => {
                                paste(&mut url, &value, false);
                                key.clear();
                                without_key = false;
                            }
                            3 => {
                                paste(&mut key, &value, false);
                                without_key = false;
                            }
                            _ => {}
                        }
                    }
                }
                _ => {}
            }
        }
    }

    pub(in crate::native) fn models(
        &mut self,
        connections: &[Connection],
        models: &[SavedModel],
        active: Option<usize>,
        default_model: Option<usize>,
        collapsed_providers: &mut std::collections::BTreeSet<u32>,
    ) -> Result<ModelAction> {
        let mut query = Editor::new();
        let mut searching = false;
        let (initial_rows, _, _) =
            build_model_rows(connections, models, active, collapsed_providers, "");
        let mut selected = initial_rows
            .iter()
            .position(|row| matches!(row, ModelRow::Item { model_index, .. } if Some(*model_index) == active))
            .or_else(|| {
                let active_conn = active.and_then(|idx| models.get(idx)).map(|m| m.connection);
                active_conn.and_then(|cid| {
                    initial_rows.iter().position(|row| {
                        matches!(row, ModelRow::Header { connection_id, .. } if *connection_id == cid)
                    })
                })
            })
            .unwrap_or(0);
        let mut scroll = 0usize;
        let mut click = PanelClick::default();
        loop {
            let inner_w = self.panel_inner_width()?;
            let visible_cap = self.panel_visible_cap()?;
            let raw_query = query.text();
            let (rows, matched_count, total_count) =
                build_model_rows(connections, models, active, collapsed_providers, &raw_query);
            if rows.is_empty() {
                selected = 0;
            } else {
                selected = selected.min(rows.len() - 1);
            }

            // Row 0: high-contrast search bar on INPUT_BG with ⌕ icon and N / M counter
            let input_bg = Style::plain().with_bg(render::INPUT_BG);
            let counter_text = format!(" {matched_count} / {total_count} ");
            let prefix = " ⌕ ";
            let prefix_w = prefix.width();
            let counter_w = counter_text.width();
            let input_budget = inner_w.saturating_sub(prefix_w + counter_w + 1).max(4);
            let (shown_query, caret) = query.view(input_budget);
            let mut search_row = Line::of(
                prefix,
                if searching {
                    Style::brand().with_bg(render::INPUT_BG).bold()
                } else {
                    Style::dim().with_bg(render::INPUT_BG).bold()
                },
            );
            if query.is_empty() {
                let placeholder = if searching {
                    tr!(
                        "Введи имя модели или провайдера…",
                        "Type model or provider name…"
                    )
                } else {
                    tr!(
                        "/ или Ctrl+F — поиск модели или провайдера…",
                        "/ or Ctrl+F — search models or providers…"
                    )
                };
                search_row.push(
                    clip(placeholder, input_budget),
                    Style::dim().with_bg(render::INPUT_BG),
                );
            } else {
                search_row.push(
                    shown_query,
                    Style::fg(render::INPUT_FG).with_bg(render::INPUT_BG),
                );
            }
            let counter_start = inner_w.saturating_sub(counter_w);
            if search_row.width() > counter_start {
                search_row = search_row.truncate(counter_start);
            }
            search_row.pad_to(counter_start, input_bg);
            let counter_style = if !query.is_empty() && matched_count > 0 {
                Style::brand().with_bg(render::INPUT_BG)
            } else {
                Style::dim().with_bg(render::INPUT_BG)
            };
            search_row.push(counter_text, counter_style);
            search_row.pad_to(inner_w, input_bg);

            let list_cap = visible_cap.saturating_sub(1).max(1);
            scroll = scroll_to(selected, scroll, rows.len(), list_cap);
            let thumb = scrollbar_thumb(rows.len(), list_cap, scroll);
            let row_w = if thumb.is_some() {
                inner_w.saturating_sub(2).max(12)
            } else {
                inner_w
            };

            let mut lines = Vec::with_capacity(1 + list_cap);
            lines.push(search_row);
            if rows.is_empty() {
                lines.push(Line::of(
                    if connections.is_empty() {
                        tr!(
                            "   Сначала добавь подключение через /provider.",
                            "   Add a connection through /provider first."
                        )
                    } else if models.is_empty() {
                        tr!(
                            "   A — добавить модель · C — загрузить каталог",
                            "   A adds a model · C loads a catalog"
                        )
                    } else {
                        tr!(
                            "   Модели не найдены. Esc — сбросить поиск.",
                            "   No matching models. Press Esc to clear search."
                        )
                    },
                    Style::dim(),
                ));
            } else {
                for (vis_idx, row_idx) in (scroll..(scroll + list_cap).min(rows.len())).enumerate()
                {
                    let is_sel = row_idx == selected;
                    let mut line = render_model_row(
                        &rows[row_idx],
                        models,
                        active,
                        default_model,
                        is_sel,
                        row_w,
                    );
                    if let Some(thumb_row) = thumb {
                        line.push(" ", Style::plain());
                        if vis_idx == thumb_row {
                            line.push("█", Style::brand());
                        } else {
                            line.push("│", Style::dim());
                        }
                    }
                    lines.push(line);
                }
            }

            let footer = if searching {
                tr!(
                    "↑↓ выбор · Enter открыть · Tab к списку · Esc сброс поиска",
                    "↑↓ select · Enter open · Tab to list · Esc clear search"
                )
            } else {
                tr!(
                    "Enter выбор/свернуть · ←→ группы · / поиск · A + · C кат. · E · Del · Esc",
                    "Enter open/toggle · ←→ groups · / search · A add · C cat. · E · Del · Esc"
                )
            };
            let cursor = searching.then_some((0, prefix_w + caret));
            let panel = self.draw_panel(tr!("Модели", "Models"), footer, &lines, 0, cursor)?;
            match self.read_panel_event(&panel)? {
                Event::Key(event) if event.kind != KeyEventKind::Release => {
                    let event = normalize_key(event);
                    match event.code {
                        KeyCode::Char('c') if event.modifiers == KeyModifiers::CONTROL => {
                            return Ok(ModelAction::Close);
                        }
                        KeyCode::Char('f') if event.modifiers == KeyModifiers::CONTROL => {
                            searching = true;
                        }
                        KeyCode::Esc => {
                            if !query.is_empty() {
                                query.clear();
                                searching = false;
                                selected = 0;
                                scroll = 0;
                            } else if searching {
                                searching = false;
                            } else {
                                return Ok(ModelAction::Close);
                            }
                        }
                        KeyCode::Tab | KeyCode::BackTab => {
                            searching = !searching;
                        }
                        KeyCode::Up if !rows.is_empty() => {
                            selected = (selected + rows.len() - 1) % rows.len();
                        }
                        KeyCode::Down if !rows.is_empty() => {
                            selected = (selected + 1) % rows.len();
                        }
                        KeyCode::PageUp if !rows.is_empty() => {
                            selected = selected.saturating_sub(list_cap.max(1));
                        }
                        KeyCode::PageDown if !rows.is_empty() => {
                            selected = (selected + list_cap.max(1)).min(rows.len() - 1);
                        }
                        KeyCode::F(4) => return Ok(ModelAction::Catalog),
                        KeyCode::F(5) => {
                            if let Some(ModelRow::Item { model_index, .. }) = rows.get(selected) {
                                return Ok(ModelAction::Auto(*model_index));
                            }
                        }
                        KeyCode::Enter => match rows.get(selected) {
                            Some(ModelRow::Header { connection_id, .. })
                                if raw_query.trim().is_empty() =>
                            {
                                let cid = *connection_id;
                                if !collapsed_providers.remove(&cid) {
                                    collapsed_providers.insert(cid);
                                }
                                let (next_rows, _, _) = build_model_rows(
                                    connections,
                                    models,
                                    active,
                                    collapsed_providers,
                                    &raw_query,
                                );
                                if let Some(pos) = next_rows.iter().position(|r| {
                                    matches!(r, ModelRow::Header { connection_id, .. } if *connection_id == cid)
                                }) {
                                    selected = pos;
                                }
                            }
                            Some(ModelRow::Item { model_index, .. }) => {
                                return Ok(ModelAction::Activate(*model_index));
                            }
                            _ => {}
                        },
                        _ if searching => {
                            if event.code == KeyCode::Delete && query.is_empty() {
                                if let Some(ModelRow::Item { model_index, .. }) = rows.get(selected)
                                {
                                    return Ok(ModelAction::Delete(*model_index));
                                }
                            } else {
                                let before = query.text();
                                edit(&mut query, event, false);
                                if query.text() != before {
                                    selected = 0;
                                    scroll = 0;
                                }
                            }
                        }
                        KeyCode::Home if !rows.is_empty() => selected = 0,
                        KeyCode::End if !rows.is_empty() => selected = rows.len() - 1,
                        KeyCode::Char('/') => {
                            searching = true;
                        }
                        KeyCode::Left if raw_query.trim().is_empty() => match rows.get(selected) {
                            Some(ModelRow::Header { connection_id, .. }) => {
                                collapsed_providers.insert(*connection_id);
                            }
                            Some(ModelRow::Item { connection_id, .. }) => {
                                let cid = *connection_id;
                                collapsed_providers.insert(cid);
                                let (next_rows, _, _) = build_model_rows(
                                    connections,
                                    models,
                                    active,
                                    collapsed_providers,
                                    &raw_query,
                                );
                                if let Some(pos) = next_rows.iter().position(|r| {
                                    matches!(r, ModelRow::Header { connection_id, .. } if *connection_id == cid)
                                }) {
                                    selected = pos;
                                }
                            }
                            None => {}
                        },
                        KeyCode::Right if raw_query.trim().is_empty() => {
                            if let Some(ModelRow::Header { connection_id, .. }) = rows.get(selected)
                            {
                                collapsed_providers.remove(connection_id);
                            }
                        }
                        KeyCode::Char('a' | 'A' | 'ф' | 'Ф') => return Ok(ModelAction::Add),
                        KeyCode::Char('c' | 'C' | 'с' | 'С') => return Ok(ModelAction::Catalog),
                        code => match rows.get(selected) {
                            Some(ModelRow::Header { connection_id, .. })
                                if code == KeyCode::Char(' ') && raw_query.trim().is_empty() =>
                            {
                                let cid = *connection_id;
                                if !collapsed_providers.remove(&cid) {
                                    collapsed_providers.insert(cid);
                                }
                            }
                            Some(ModelRow::Item { model_index, .. }) => match code {
                                KeyCode::Char(' ') => {
                                    return Ok(ModelAction::SetDefault(*model_index));
                                }
                                KeyCode::Char('e' | 'E' | 'у' | 'У') => {
                                    return Ok(ModelAction::Edit(*model_index));
                                }
                                KeyCode::Delete | KeyCode::Char('d' | 'D' | 'в' | 'В') => {
                                    return Ok(ModelAction::Delete(*model_index));
                                }
                                KeyCode::Char('t' | 'T' | 'е' | 'Е') => {
                                    return Ok(ModelAction::Test(*model_index));
                                }
                                KeyCode::Char('r' | 'R' | 'к' | 'К') => {
                                    return Ok(ModelAction::Auto(*model_index));
                                }
                                _ => {}
                            },
                            _ => {}
                        },
                    }
                }
                Event::Paste(value) => {
                    searching = true;
                    let before = query.text();
                    paste(&mut query, &value, false);
                    if query.text() != before {
                        selected = 0;
                        scroll = 0;
                    }
                }
                Event::Mouse(mouse) => match mouse.kind {
                    MouseEventKind::Moved => {
                        self.update_panel_hover(&panel, mouse.column, mouse.row);
                    }
                    MouseEventKind::ScrollUp if !rows.is_empty() => {
                        selected = selected.saturating_sub(1);
                    }
                    MouseEventKind::ScrollDown if !rows.is_empty() => {
                        selected = (selected + 1).min(rows.len() - 1);
                    }
                    MouseEventKind::Down(MouseButton::Left) => {
                        if let PanelTarget::Row(hit) = click.down(&panel, mouse.column, mouse.row) {
                            if hit == 0 {
                                searching = true;
                                query.end();
                            } else if let Some(row_idx) = hit.checked_sub(1).map(|o| scroll + o)
                                && row_idx < rows.len()
                            {
                                selected = row_idx;
                            }
                        }
                    }
                    MouseEventKind::Drag(MouseButton::Left) => {
                        click.drag(&panel, mouse.column, mouse.row);
                    }
                    MouseEventKind::Up(MouseButton::Left) => {
                        match click.up(&panel, mouse.column, mouse.row) {
                            Some(PanelTarget::Close | PanelTarget::Outside) => {
                                return Ok(ModelAction::Close);
                            }
                            Some(PanelTarget::Row(0)) => {
                                searching = true;
                                query.end();
                            }
                            Some(PanelTarget::Row(hit)) => {
                                if let Some(row_idx) = hit.checked_sub(1).map(|o| scroll + o)
                                    && let Some(row) = rows.get(row_idx)
                                {
                                    selected = row_idx;
                                    match row {
                                        ModelRow::Header { connection_id, .. }
                                            if raw_query.trim().is_empty() =>
                                        {
                                            let cid = *connection_id;
                                            if !collapsed_providers.remove(&cid) {
                                                collapsed_providers.insert(cid);
                                            }
                                        }
                                        ModelRow::Item { model_index, .. } => {
                                            return Ok(ModelAction::Activate(*model_index));
                                        }
                                        _ => {}
                                    }
                                }
                            }
                            _ => {}
                        }
                    }
                    _ => {}
                },
                Event::Resize(_, _) => click.invalidate(),
                _ => {}
            }
        }
    }

    pub(in crate::native) fn edit_model(
        &mut self,
        connection: &Connection,
        settings: ModelSettings,
        editing: bool,
        allow_catalog: bool,
        mut message: Option<String>,
    ) -> Result<ModelEdit> {
        let mut form = ModelForm::new(settings, message.is_some());
        let mut scroll = 0;
        let mut click = PanelClick::default();
        loop {
            let levels = form.settings.available_reasoning(connection);
            let mut fields = vec![
                (
                    tr!("Название", "Name"),
                    Field::Text(&form.name, tr!("по ID модели", "use model ID")),
                ),
                (
                    tr!("Модель · ID", "Model ID"),
                    Field::Text(
                        &form.id,
                        tr!("например glm-5.3-flash", "e.g. glm-5.3-flash"),
                    ),
                ),
                (
                    tr!("Контекст", "Context"),
                    Field::Text(&form.context, tr!("авто", "auto")),
                ),
                (
                    tr!("Макс. вход", "Max input"),
                    Field::Text(&form.input, tr!("авто", "auto")),
                ),
                (
                    tr!("Макс. выход", "Max output"),
                    Field::Text(&form.output, tr!("авто", "auto")),
                ),
                (
                    "Reasoning",
                    Field::Choice(format!("‹ {} ›", form.settings.reasoning.label())),
                ),
                (
                    tr!("Формат API", "API format"),
                    Field::Choice(format!("‹ {} ›", form.settings.reasoning_api.label())),
                ),
                (
                    tr!("Изображения", "Images"),
                    Field::Choice(
                        match form.settings.vision {
                            Some(true) => tr!("вкл", "on"),
                            Some(false) => tr!("выкл", "off"),
                            None => tr!("авто", "auto"),
                        }
                        .into(),
                    ),
                ),
                (
                    tr!("Уровни", "Levels"),
                    Field::Choice(
                        tr!(
                            "› Настроить рассуждения (Enter)",
                            "› Configure reasoning (Enter)"
                        )
                        .into(),
                    ),
                ),
                (
                    tr!("Лимиты", "Limits"),
                    Field::Choice(
                        tr!("› Автозаполнить (Enter)", "› Auto-fill limits (Enter)").into(),
                    ),
                ),
            ];
            if allow_catalog {
                fields.push((
                    tr!("Каталог", "Catalog"),
                    Field::Choice(
                        tr!("› Выбрать из каталога (Enter)", "› Browse catalog (Enter)").into(),
                    ),
                ));
            }
            let total_rows = fields.len();
            let (form_rows, cursor) = form_lines(&fields, form.focus, self.panel_inner_width()?);
            let mut lines = vec![Line::of(
                format!(" {} · {}", connection.name, connection.protocol.label()),
                Style::dim(),
            )];
            lines.extend(form_rows);
            if let Some(message) = &message {
                lines.push(Line::of(format!(" {message}"), Style::fg(render::WARN)));
            }
            scroll = scroll_to(
                form.focus + 1,
                scroll,
                lines.len(),
                self.panel_visible_cap()?,
            );
            let panel = self.draw_panel(
                if editing {
                    tr!("Изменить модель", "Edit model")
                } else {
                    tr!("Новая модель", "New model")
                },
                tr!(
                    "↑↓/Tab поле · ←→ выбор · Enter сохранить/открыть · Esc",
                    "↑↓/Tab field · ←→ choice · Enter save/open · Esc"
                ),
                &lines,
                scroll,
                cursor.map(|(row, col)| (row + 1, col)),
            )?;
            match self.read_panel_event(&panel)? {
                Event::Mouse(mouse) => match mouse.kind {
                    MouseEventKind::Moved => {
                        self.update_panel_hover(&panel, mouse.column, mouse.row);
                    }
                    MouseEventKind::ScrollUp => {
                        form.focus = (form.focus + total_rows - 1) % total_rows;
                    }
                    MouseEventKind::ScrollDown => {
                        form.focus = (form.focus + 1) % total_rows;
                    }
                    MouseEventKind::Down(MouseButton::Left) => {
                        let _ = click.down(&panel, mouse.column, mouse.row);
                    }
                    MouseEventKind::Drag(MouseButton::Left) => {
                        click.drag(&panel, mouse.column, mouse.row);
                    }
                    MouseEventKind::Up(MouseButton::Left) => {
                        match click.up(&panel, mouse.column, mouse.row) {
                            Some(PanelTarget::Close) => return Ok(ModelEdit::Cancel),
                            Some(PanelTarget::Row(row)) => {
                                if let Some(field_idx) = row.checked_sub(1)
                                    && field_idx < total_rows
                                {
                                    if field_idx == 8 {
                                        form.focus = 8;
                                        let _ = self.edit_reasoning_levels_inner(
                                            &mut form.settings,
                                            connection,
                                            false,
                                        )?;
                                    } else if field_idx == 9 {
                                        form.focus = 9;
                                        match form.entry(false) {
                                            Ok(settings) => return Ok(ModelEdit::Auto(settings)),
                                            Err(error) => message = Some(error),
                                        }
                                    } else if field_idx == 10 && allow_catalog {
                                        form.focus = 10;
                                        match form.entry(true) {
                                            Ok(settings) => {
                                                return Ok(ModelEdit::Catalog(settings));
                                            }
                                            Err(error) => message = Some(error),
                                        }
                                    } else if field_idx == form.focus && field_idx >= 5 {
                                        match field_idx {
                                            5 => {
                                                let at = levels
                                                    .iter()
                                                    .position(|l| *l == form.settings.reasoning)
                                                    .unwrap_or(0);
                                                form.settings.reasoning =
                                                    levels[(at + 1) % levels.len()];
                                            }
                                            6 => {
                                                form.settings.reasoning_api =
                                                    form.settings.reasoning_api.next();
                                            }
                                            7 => {
                                                form.settings.vision =
                                                    cycle_vision(form.settings.vision, false);
                                            }
                                            _ => {}
                                        }
                                    } else {
                                        form.focus = field_idx;
                                    }
                                }
                            }
                            _ => {}
                        }
                    }
                    _ => {}
                },
                Event::Resize(_, _) => click.invalidate(),
                Event::Key(event) if event.kind != KeyEventKind::Release => {
                    let event = normalize_key(event);
                    match event.code {
                        KeyCode::Esc => return Ok(ModelEdit::Cancel),
                        KeyCode::Char('c') if event.modifiers == KeyModifiers::CONTROL => {
                            return Ok(ModelEdit::Cancel);
                        }
                        KeyCode::Tab | KeyCode::Down => {
                            form.focus = (form.focus + 1) % total_rows;
                        }
                        KeyCode::BackTab | KeyCode::Up => {
                            form.focus = (form.focus + total_rows - 1) % total_rows;
                        }
                        KeyCode::F(3) => {
                            let _ = self.edit_reasoning_levels_inner(
                                &mut form.settings,
                                connection,
                                false,
                            )?;
                        }
                        KeyCode::Enter | KeyCode::Char(' ') if form.focus == 8 => {
                            let _ = self.edit_reasoning_levels_inner(
                                &mut form.settings,
                                connection,
                                false,
                            )?;
                        }
                        KeyCode::F(4) if allow_catalog => match form.entry(true) {
                            Ok(settings) => return Ok(ModelEdit::Catalog(settings)),
                            Err(error) => message = Some(error),
                        },
                        KeyCode::Enter | KeyCode::Char(' ')
                            if form.focus == 10 && allow_catalog =>
                        {
                            match form.entry(true) {
                                Ok(settings) => return Ok(ModelEdit::Catalog(settings)),
                                Err(error) => message = Some(error),
                            }
                        }
                        KeyCode::Enter | KeyCode::Char(' ') if form.focus == 9 => {
                            match form.entry(false) {
                                Ok(settings) => return Ok(ModelEdit::Auto(settings)),
                                Err(error) => message = Some(error),
                            }
                        }
                        KeyCode::F(5) | KeyCode::Enter => match form.entry(false) {
                            Ok(settings) if event.code == KeyCode::F(5) => {
                                return Ok(ModelEdit::Auto(settings));
                            }
                            Ok(settings) => return Ok(ModelEdit::Save(settings)),
                            Err(error) => message = Some(error),
                        },
                        KeyCode::Left | KeyCode::Right | KeyCode::Char(' ')
                            if (5..ModelForm::FIELDS).contains(&form.focus) =>
                        {
                            match form.focus {
                                5 => {
                                    let at = levels
                                        .iter()
                                        .position(|level| *level == form.settings.reasoning)
                                        .unwrap_or(0);
                                    let offset = if event.code == KeyCode::Left {
                                        levels.len() - 1
                                    } else {
                                        1
                                    };
                                    form.settings.reasoning = levels[(at + offset) % levels.len()];
                                }
                                6 => {
                                    let current = form.settings.reasoning_api;
                                    form.settings.reasoning_api = if event.code == KeyCode::Left {
                                        current.previous()
                                    } else {
                                        current.next()
                                    };
                                }
                                7 => {
                                    form.settings.vision = cycle_vision(
                                        form.settings.vision,
                                        event.code == KeyCode::Left,
                                    );
                                }
                                _ => {}
                            }
                        }
                        _ => {
                            let limit = form.focus >= 2;
                            if let Some(editor) = form.editor() {
                                edit(editor, event, limit);
                            }
                        }
                    }
                }
                Event::Paste(value) => {
                    let limit = form.focus >= 2;
                    if let Some(editor) = form.editor() {
                        paste(editor, &value, limit);
                    }
                }
                _ => {}
            }
        }
    }

    pub(in crate::native) fn edit_reasoning_levels_direct(
        &mut self,
        settings: &mut ModelSettings,
        connection: &Connection,
    ) -> Result<bool> {
        self.edit_reasoning_levels_inner(settings, connection, true)
    }

    fn edit_reasoning_levels_inner(
        &mut self,
        settings: &mut ModelSettings,
        connection: &Connection,
        direct_save: bool,
    ) -> Result<bool> {
        let mut draft = settings.clone();
        let mut selected = 0;
        let mut scroll = 0;
        let mut click = PanelClick::default();
        loop {
            let levels: Vec<_> = draft
                .configured_reasoning(connection)
                .into_iter()
                .filter(|level| *level != Reasoning::ProviderDefault)
                .collect();
            let total_rows = levels.len() + 1;
            selected = selected.min(total_rows.saturating_sub(1));
            let enabled = draft.available_reasoning(connection);
            let source = if draft.reasoning_levels.is_some() {
                tr!("уровни модели", "model levels")
            } else {
                tr!(
                    "предустановки API (не проверены)",
                    "API presets (unverified)"
                )
            };
            let mut lines = vec![Line::of(
                trf!(
                    "  Для /reasoning: {} из {} · {source}",
                    "  For /reasoning: {} of {} · {source}",
                    enabled.len().saturating_sub(1),
                    levels.len()
                ),
                Style::dim(),
            )];
            if !direct_save {
                lines.push(Line::of(
                    tr!(
                        "  Черновик · изменения сохранятся после Enter в форме модели",
                        "  Draft · changes save only after pressing Enter in Edit model"
                    ),
                    Style::fg(render::WARN),
                ));
            }
            let header_rows = lines.len();
            let visible = self.panel_visible_cap()?.saturating_sub(header_rows).max(1);
            scroll = scroll_to(selected, scroll, total_rows, visible);
            for index in scroll..(scroll + visible).min(total_rows) {
                if let Some(&level) = levels.get(index) {
                    let check = if enabled.contains(&level) {
                        "[x]"
                    } else {
                        "[ ]"
                    };
                    lines.push(marked(
                        &format!("{check}  {}", level.label()),
                        index == selected,
                    ));
                } else {
                    lines.push(marked(
                        tr!("Настроить маппинг API →", "Configure API mapping →"),
                        index == selected,
                    ));
                }
            }
            let title = if direct_save {
                tr!("Доступные уровни рассуждений", "Available reasoning levels")
            } else {
                tr!(
                    "Доступные уровни рассуждений (черновик)",
                    "Available reasoning levels (draft)"
                )
            };
            let hint = if direct_save {
                tr!(
                    "↑↓ · Пробел отметить · Enter сохранить/открыть · Esc",
                    "↑↓ · Space toggle · Enter save/open · Esc"
                )
            } else {
                tr!(
                    "↑↓ · Пробел отметить · Enter в черновик/открыть · Esc",
                    "↑↓ · Space toggle · Enter apply/open · Esc"
                )
            };
            let panel = self.draw_panel(title, hint, &lines, 0, None)?;
            match self.read_panel_event(&panel)? {
                Event::Key(key) if key.kind != KeyEventKind::Release => {
                    let key = normalize_key(key);
                    match key.code {
                        KeyCode::Up => selected = (selected + total_rows - 1) % total_rows,
                        KeyCode::Down => selected = (selected + 1) % total_rows,
                        KeyCode::Home => selected = 0,
                        KeyCode::End => selected = total_rows.saturating_sub(1),
                        KeyCode::PageUp => selected = selected.saturating_sub(visible),
                        KeyCode::PageDown => {
                            selected = (selected + visible).min(total_rows.saturating_sub(1));
                        }
                        KeyCode::Char(' ') | KeyCode::Tab => {
                            if let Some(&level) = levels.get(selected) {
                                let was_enabled = enabled.contains(&level);
                                let mut chosen = enabled;
                                chosen.retain(|&item| {
                                    item != Reasoning::ProviderDefault && item != level
                                });
                                if !was_enabled {
                                    chosen.push(level);
                                }
                                draft.enabled_reasoning = Some(chosen);
                            } else {
                                self.edit_reasoning_mapping(&mut draft, connection)?;
                            }
                        }
                        KeyCode::F(2) => self.edit_reasoning_mapping(&mut draft, connection)?,
                        KeyCode::Enter if selected == levels.len() => {
                            self.edit_reasoning_mapping(&mut draft, connection)?;
                        }
                        KeyCode::Enter => {
                            if !enabled.contains(&draft.reasoning) {
                                draft.reasoning = Reasoning::ProviderDefault;
                            }
                            *settings = draft;
                            return Ok(true);
                        }
                        KeyCode::Esc => return Ok(false),
                        KeyCode::Char('c') if key.modifiers == KeyModifiers::CONTROL => {
                            return Ok(false);
                        }
                        _ => {}
                    }
                }
                Event::Mouse(mouse) => match mouse.kind {
                    MouseEventKind::Moved => {
                        self.update_panel_hover(&panel, mouse.column, mouse.row);
                    }
                    MouseEventKind::ScrollUp => selected = (selected + total_rows - 1) % total_rows,
                    MouseEventKind::ScrollDown => selected = (selected + 1) % total_rows,
                    MouseEventKind::Down(MouseButton::Left) => {
                        if let PanelTarget::Row(hit) = click.down(&panel, mouse.column, mouse.row)
                            && let Some(offset) = hit.checked_sub(header_rows)
                            && scroll + offset < total_rows
                        {
                            selected = scroll + offset;
                        }
                    }
                    MouseEventKind::Drag(MouseButton::Left) => {
                        click.drag(&panel, mouse.column, mouse.row);
                    }
                    MouseEventKind::Up(MouseButton::Left) => {
                        match click.up(&panel, mouse.column, mouse.row) {
                            Some(PanelTarget::Close) => return Ok(false),
                            Some(PanelTarget::Row(hit)) => {
                                if let Some(offset) = hit.checked_sub(header_rows) {
                                    let idx = scroll + offset;
                                    if let Some(&level) = levels.get(idx) {
                                        selected = idx;
                                        let was_enabled = enabled.contains(&level);
                                        let mut chosen = enabled;
                                        chosen.retain(|&item| {
                                            item != Reasoning::ProviderDefault && item != level
                                        });
                                        if !was_enabled {
                                            chosen.push(level);
                                        }
                                        draft.enabled_reasoning = Some(chosen);
                                    } else if idx == levels.len() {
                                        selected = idx;
                                        self.edit_reasoning_mapping(&mut draft, connection)?;
                                    }
                                }
                            }
                            _ => {}
                        }
                    }
                    _ => {}
                },
                Event::Resize(_, _) => click.invalidate(),
                _ => {}
            }
        }
    }

    fn edit_reasoning_mapping(
        &mut self,
        settings: &mut ModelSettings,
        connection: &Connection,
    ) -> Result<()> {
        let mut draft = settings.clone();
        loop {
            let available = draft.configured_reasoning(connection);
            let mut entries = vec![
                tr!("Применить настройки", "Apply settings").into(),
                tr!("Восстановить настройки формата API", "Restore API presets").into(),
            ];
            entries.extend(Reasoning::LEVELS.iter().map(|&level| {
                let option = draft
                    .reasoning_levels
                    .as_deref()
                    .unwrap_or_default()
                    .iter()
                    .find(|option| option.level == level);
                let status = if !available.contains(&level) {
                    tr!("не включён", "not enabled")
                } else if let Some(option) = option {
                    option
                        .wire
                        .as_deref()
                        .unwrap_or(tr!("по формату API", "API preset"))
                } else {
                    tr!("по формату API", "API preset")
                };
                format!("{}  —  {status}", level.label())
            }));
            let Some(index) = self.choose(
                tr!("Настройка уровней API", "Configure API levels"),
                &entries,
            )?
            else {
                return Ok(());
            };
            match index {
                0 => {
                    if !available.contains(&draft.reasoning) {
                        draft.reasoning = Reasoning::ProviderDefault;
                        self.notice(tr!(
                            "Выбранный уровень убран. Теперь решает провайдер.",
                            "Selected level removed. The provider now decides."
                        ));
                    }
                    *settings = draft;
                    return Ok(());
                }
                1 => {
                    draft.reasoning_levels = None;
                }
                _ => {
                    let level = Reasoning::LEVELS[index - 2];
                    let mut choices = vec![
                        tr!("Указать значение API", "Set API value").into(),
                        tr!("Убрать уровень", "Remove level").into(),
                    ];
                    if level == Reasoning::Off {
                        choices.push(tr!("Без значения API", "No API value").into());
                    }
                    let Some(choice) = self.choose(level.label(), &choices)? else {
                        continue;
                    };
                    let wire = if choice == 0 {
                        let Some(value) =
                            self.ask_text(tr!("Значение для API", "API value"), false)?
                        else {
                            continue;
                        };
                        let value = value.trim();
                        if !valid_effort(value) {
                            self.report(tr!("Значение для API", "API value"), tr!("Используй до 64 латинских букв, цифр, точек, подчёркиваний или дефисов.", "Use up to 64 ASCII letters, digits, dots, underscores or hyphens."))?;
                            continue;
                        }
                        Some(value.to_owned())
                    } else {
                        None
                    };
                    draft.set_reasoning_mapping(
                        connection,
                        level,
                        (choice != 1).then_some(ReasoningLevel { level, wire }),
                    );
                }
            }
        }
    }

    pub(in crate::native) fn reasoning(
        &mut self,
        current: Reasoning,
        levels: &[Reasoning],
        allow_edit: bool,
    ) -> Result<Option<ReasoningPick>> {
        let mut entries: Vec<_> = levels
            .iter()
            .map(|&level| {
                format!(
                    "{} {}",
                    if current == level { "●" } else { " " },
                    level.label()
                )
            })
            .collect();
        if allow_edit {
            entries.push(format!(
                "  {}",
                tr!("Изменить список уровней…", "Edit available levels…")
            ));
        }
        Ok(self.choose("Reasoning", &entries)?.map(|index| {
            if index < levels.len() {
                ReasoningPick::Level(levels[index])
            } else {
                ReasoningPick::EditLevels
            }
        }))
    }

    pub(in crate::native) fn catalog_picker(
        &mut self,
        models: &[&CatalogModel],
        multiple: bool,
    ) -> Result<Option<Vec<usize>>> {
        let rows = models
            .iter()
            .map(|model| {
                let label = if model.name == model.id {
                    model.id.clone()
                } else {
                    format!("{} · {}", model.id, model.name)
                };
                (label, String::new())
            })
            .collect::<Vec<_>>();
        self.searchable_catalog(
            tr!("Каталог моделей", "Model catalog"),
            &rows,
            multiple,
            tr!("Модели не найдены.", "No matching models."),
        )
    }
}

fn short_protocol_badge(protocol: Protocol) -> &'static str {
    match protocol {
        Protocol::ChatCompletions => "Chat",
        Protocol::Responses => "Responses",
        Protocol::AnthropicMessages => "Messages",
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CategoryTab {
    All,
    Popular,
    Local,
    Cloud,
}

impl CategoryTab {
    const ALL: [Self; 4] = [Self::All, Self::Popular, Self::Local, Self::Cloud];

    fn label(self, narrow: bool) -> &'static str {
        match (self, narrow) {
            (Self::All, _) => tr!("Все", "All"),
            (Self::Popular, false) => tr!("Популярные", "Popular"),
            (Self::Popular, true) => tr!("Попул.", "Top"),
            (Self::Local, false) => tr!("Локальные", "Local"),
            (Self::Local, true) => tr!("Лок.", "Local"),
            (Self::Cloud, false) => tr!("Облако / Шлюзы", "Cloud / Gateways"),
            (Self::Cloud, true) => tr!("Облако", "Cloud"),
        }
    }

    fn matches(self, category: Category) -> bool {
        match self {
            Self::All => true,
            Self::Popular => category == Category::Popular,
            Self::Local => category == Category::Local,
            Self::Cloud => category == Category::Cloud,
        }
    }

    fn next(self, back: bool) -> Self {
        let idx = Self::ALL.iter().position(|&tab| tab == self).unwrap_or(0);
        Self::ALL[cycle_index(Self::ALL.len(), idx, back)]
    }
}

/// Bidirectional RU ЙЦУКЕН ↔ EN QWERTY layout converter for mistyped search queries.
fn flip_keyboard_layout(input: &str) -> String {
    const EN: &str = "qwertyuiop[]asdfghjkl;'zxcvbnm,.`QWERTYUIOP{}ASDFGHJKL:\"ZXCVBNM<>~";
    const RU: &str = "йцукенгшщзхъфывапролджэячсмитьбюёЙЦУКЕНГШЩЗХЪФЫВАПРОЛДЖЭЯЧСМИТЬБЮЁ";
    let en: Vec<char> = EN.chars().collect();
    let ru: Vec<char> = RU.chars().collect();
    input
        .chars()
        .map(|ch| {
            if let Some(pos) = ru.iter().position(|&c| c == ch) {
                en[pos]
            } else if let Some(pos) = en.iter().position(|&c| c == ch) {
                ru[pos]
            } else {
                ch
            }
        })
        .collect()
}

fn find_highlight_range(name: &str, tokens: &[String]) -> Option<(usize, usize)> {
    let chars: Vec<(usize, char)> = name.char_indices().collect();
    let lowered: Vec<char> = chars
        .iter()
        .map(|&(_, c)| c.to_lowercase().next().unwrap_or(c))
        .collect();
    for token in tokens {
        let needle: Vec<char> = token.chars().collect();
        if needle.is_empty() || needle.len() > lowered.len() {
            continue;
        }
        for start in 0..=lowered.len() - needle.len() {
            if lowered[start..start + needle.len()] == needle[..] {
                let byte_start = chars[start].0;
                let byte_end = if start + needle.len() < chars.len() {
                    chars[start + needle.len()].0
                } else {
                    name.len()
                };
                return Some((byte_start, byte_end));
            }
        }
    }
    None
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct FilteredProvider {
    index: usize,
    rank: u8,
    highlight: Option<(usize, usize)>,
}

fn score_tokens(entry: &ProviderEntry, full: &str, tokens: &[String]) -> Option<u8> {
    if tokens.is_empty() {
        return Some(0);
    }
    let name_lc = entry.name.to_lowercase();
    let aliases_lc = entry.aliases.to_lowercase();
    let meta_lc = format!(
        "{} {} {} {}",
        entry.host, entry.base_url, entry.protocols, entry.badge
    )
    .to_lowercase();
    if name_lc == full || name_lc.starts_with(full) {
        return Some(0);
    }
    let mut worst = 0u8;
    for token in tokens {
        let rank = if name_lc == *token || name_lc.starts_with(token.as_str()) {
            0
        } else if name_lc.contains(token.as_str()) {
            1
        } else if aliases_lc.contains(token.as_str()) {
            2
        } else if meta_lc.contains(token.as_str()) {
            3
        } else {
            return None;
        };
        worst = worst.max(rank);
    }
    Some(worst)
}

fn filter_providers(
    entries: &[ProviderEntry],
    tab: CategoryTab,
    query: &str,
) -> Vec<FilteredProvider> {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return entries
            .iter()
            .enumerate()
            .filter(|(_, entry)| tab.matches(entry.category))
            .map(|(index, _)| FilteredProvider {
                index,
                rank: 0,
                highlight: None,
            })
            .collect();
    }
    let orig_full = trimmed.to_lowercase();
    let orig_tokens: Vec<String> = orig_full.split_whitespace().map(str::to_owned).collect();
    let flipped = flip_keyboard_layout(trimmed);
    let flipped_full = flipped.to_lowercase();
    let use_flipped = flipped_full != orig_full;
    let flipped_tokens: Vec<String> = if use_flipped {
        flipped_full.split_whitespace().map(str::to_owned).collect()
    } else {
        Vec::new()
    };

    let mut out = Vec::new();
    for (index, entry) in entries.iter().enumerate() {
        if !tab.matches(entry.category) {
            continue;
        }
        let orig_score = score_tokens(entry, &orig_full, &orig_tokens);
        let flip_score = if use_flipped {
            score_tokens(entry, &flipped_full, &flipped_tokens)
        } else {
            None
        };
        let best = match (orig_score, flip_score) {
            (Some(a), Some(b)) if b < a => Some((b, &flipped_tokens)),
            (Some(a), _) => Some((a, &orig_tokens)),
            (None, Some(b)) => Some((b, &flipped_tokens)),
            (None, None) => None,
        };
        if let Some((rank, winning_tokens)) = best {
            out.push(FilteredProvider {
                index,
                rank,
                highlight: find_highlight_range(&entry.name, winning_tokens),
            });
        }
    }
    out.sort_by_key(|item| (item.rank, item.index));
    out
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum ModelRow {
    Header {
        connection_id: u32,
        name: String,
        total_count: usize,
        visible_count: usize,
        collapsed: bool,
        has_active: bool,
    },
    Item {
        connection_id: u32,
        model_index: usize,
        highlight: Option<(usize, usize)>,
    },
}

fn match_model_tokens(provider_name: &str, settings: &ModelSettings, tokens: &[String]) -> bool {
    let haystack = format!(
        "{} {} {}",
        provider_name.to_lowercase(),
        settings.name.to_lowercase(),
        settings.model.to_lowercase()
    );
    tokens.iter().all(|tok| haystack.contains(tok.as_str()))
}

fn build_model_rows(
    connections: &[Connection],
    models: &[SavedModel],
    active: Option<usize>,
    collapsed_providers: &std::collections::BTreeSet<u32>,
    query: &str,
) -> (Vec<ModelRow>, usize, usize) {
    let trimmed = query.trim();
    let filtering = !trimmed.is_empty();
    let orig_lc = trimmed.to_lowercase();
    let orig_tokens: Vec<String> = orig_lc.split_whitespace().map(str::to_owned).collect();
    let flipped = flip_keyboard_layout(trimmed);
    let flipped_lc = flipped.to_lowercase();
    let use_flipped = filtering && flipped_lc != orig_lc;
    let flipped_tokens: Vec<String> = if use_flipped {
        flipped_lc.split_whitespace().map(str::to_owned).collect()
    } else {
        Vec::new()
    };

    let mut rows = Vec::new();
    let mut matched_models = 0usize;
    let mut total_models = 0usize;

    for connection in connections {
        let provider_models: Vec<(usize, &SavedModel)> = models
            .iter()
            .enumerate()
            .filter(|(_, m)| m.connection == connection.id)
            .collect();
        if provider_models.is_empty() {
            continue;
        }
        let provider_total = provider_models.len();
        total_models += provider_total;
        let provider_name = connection.display_name(connections);
        let has_active = provider_models.iter().any(|(idx, _)| Some(*idx) == active);

        let mut visible_items: Vec<(usize, Option<(usize, usize)>)> = Vec::new();
        for (index, saved) in provider_models {
            if !filtering {
                visible_items.push((index, None));
                continue;
            }
            let winning = if match_model_tokens(&provider_name, &saved.settings, &orig_tokens) {
                Some(&orig_tokens)
            } else if use_flipped
                && match_model_tokens(&provider_name, &saved.settings, &flipped_tokens)
            {
                Some(&flipped_tokens)
            } else {
                None
            };
            if let Some(tokens) = winning {
                let label = if saved.settings.name == saved.settings.model {
                    saved.settings.name.clone()
                } else {
                    format!("{} · {}", saved.settings.name, saved.settings.model)
                };
                visible_items.push((index, find_highlight_range(&label, tokens)));
            }
        }

        if filtering && visible_items.is_empty() {
            continue;
        }
        matched_models += visible_items.len();

        let is_collapsed = !filtering && collapsed_providers.contains(&connection.id);
        rows.push(ModelRow::Header {
            connection_id: connection.id,
            name: provider_name,
            total_count: provider_total,
            visible_count: visible_items.len(),
            collapsed: is_collapsed,
            has_active,
        });
        if !is_collapsed {
            for (model_index, highlight) in visible_items {
                rows.push(ModelRow::Item {
                    connection_id: connection.id,
                    model_index,
                    highlight,
                });
            }
        }
    }

    (rows, matched_models, total_models)
}

fn render_model_row(
    row: &ModelRow,
    models: &[SavedModel],
    active: Option<usize>,
    default_model: Option<usize>,
    selected: bool,
    width: usize,
) -> Line {
    let fill = if selected {
        Style::plain().with_bg(render::CHIP_BG)
    } else {
        Style::plain()
    };
    let mut line = match row {
        ModelRow::Header {
            name,
            total_count,
            visible_count,
            collapsed,
            has_active,
            ..
        } => {
            let arrow = if *collapsed { "›" } else { "⌄" };
            let count_str = if visible_count != total_count {
                format!(" ({visible_count}/{total_count})")
            } else {
                format!(" ({total_count})")
            };
            let prefix_st = if selected {
                Style::brand().with_bg(render::CHIP_BG).bold()
            } else {
                Style::brand().bold()
            };
            let count_st = if selected {
                Style::fg(render::FG).with_bg(render::CHIP_BG)
            } else {
                Style::dim()
            };
            let mut l = Line::of(format!(" {arrow} "), prefix_st);
            let active_badge = if *collapsed && *has_active {
                " · ●"
            } else {
                ""
            };
            let budget = width
                .saturating_sub(3 + count_str.width() + active_badge.width())
                .max(6);
            l.push(clip(name, budget), prefix_st);
            l.push(count_str, count_st);
            if !active_badge.is_empty() {
                l.push(active_badge, prefix_st);
            }
            l
        }
        ModelRow::Item {
            model_index,
            highlight,
            ..
        } => {
            let settings = &models[*model_index].settings;
            let is_active = Some(*model_index) == active;
            let is_default = Some(*model_index) == default_model;
            let prefix = if selected { "   › " } else { "     " };
            let mark = if is_active { "● " } else { "  " };
            let prefix_st = if selected {
                Style::brand().with_bg(render::CHIP_BG).bold()
            } else if is_active {
                Style::brand().bold()
            } else {
                Style::plain()
            };
            let base_st = if selected {
                Style::brand().with_bg(render::CHIP_BG).bold()
            } else {
                Style::fg(render::FG)
            };
            let match_st = if selected {
                Style::fg(render::INPUT_FG).with_bg(render::CHIP_BG).bold()
            } else {
                Style::brand().bold()
            };
            let suffix = if is_default {
                format!("  ★ {}", tr!("по умолч.", "default"))
            } else {
                String::new()
            };
            let label = if settings.name == settings.model {
                settings.name.clone()
            } else {
                format!("{} · {}", settings.name, settings.model)
            };
            let mut l = Line::of(prefix, prefix_st);
            l.push(mark, prefix_st);
            let budget = width
                .saturating_sub(prefix.width() + mark.width() + suffix.width())
                .max(8);
            push_highlighted_name(&mut l, &label, *highlight, budget, base_st, match_st);
            if !suffix.is_empty() {
                let suf_st = if selected {
                    Style::brand().with_bg(render::CHIP_BG).bold()
                } else {
                    Style::brand()
                };
                l.push(suffix, suf_st);
            }
            l
        }
    };
    if line.width() > width {
        line = line.truncate(width);
    }
    line.pad_to(width, fill);
    line
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum PickerRow {
    Custom {
        label: String,
        prefill_name: Option<String>,
        prefill_url: Option<String>,
    },
    Preset {
        index: usize,
        highlight: Option<(usize, usize)>,
    },
}

fn build_provider_rows(
    entries: &[ProviderEntry],
    tab: CategoryTab,
    query: &str,
) -> (Vec<PickerRow>, usize) {
    let trimmed = query.trim();
    let matches = filter_providers(entries, tab, trimmed);
    let match_count = matches.len();
    let mut rows = Vec::with_capacity(match_count + 1);
    if trimmed.is_empty() {
        rows.push(PickerRow::Custom {
            label: tr!(
                "＋ Добавить своего провайдера · вручную (Chat/Responses/Msg)",
                "＋ Add custom provider · manual (Chat/Responses/Msg)"
            )
            .into(),
            prefill_name: None,
            prefill_url: None,
        });
        rows.extend(matches.into_iter().map(|m| PickerRow::Preset {
            index: m.index,
            highlight: m.highlight,
        }));
    } else if let Some(url) = detect_custom_url(trimmed) {
        rows.push(PickerRow::Custom {
            label: trf!(
                "＋ Добавить свой провайдер · {url}",
                "＋ Add custom provider · {url}"
            ),
            prefill_name: None,
            prefill_url: Some(url),
        });
        rows.extend(matches.into_iter().map(|m| PickerRow::Preset {
            index: m.index,
            highlight: m.highlight,
        }));
    } else if !matches.is_empty() {
        rows.extend(matches.into_iter().map(|m| PickerRow::Preset {
            index: m.index,
            highlight: m.highlight,
        }));
        rows.push(PickerRow::Custom {
            label: trf!(
                "＋ Добавить свой провайдер «{trimmed}»",
                "＋ Add custom provider \"{trimmed}\""
            ),
            prefill_name: Some(trimmed.to_owned()),
            prefill_url: None,
        });
    } else {
        rows.push(PickerRow::Custom {
            label: trf!(
                "＋ Добавить свой провайдер «{trimmed}»",
                "＋ Add custom provider \"{trimmed}\""
            ),
            prefill_name: Some(trimmed.to_owned()),
            prefill_url: None,
        });
    }
    (rows, match_count)
}

fn scrollbar_thumb(total: usize, visible: usize, scroll: usize) -> Option<usize> {
    if total <= visible || visible == 0 {
        return None;
    }
    if visible == 1 {
        return Some(0);
    }
    let range = total - visible;
    let thumb = ((visible - 1) * scroll + range / 2) / range;
    Some(thumb.min(visible - 1))
}

fn push_highlighted_name(
    line: &mut Line,
    name: &str,
    highlight: Option<(usize, usize)>,
    max_width: usize,
    base: Style,
    match_style: Style,
) {
    let Some((start, end)) = highlight.filter(|&(s, e)| s < e && e <= name.len()) else {
        line.push(clip(name, max_width), base);
        return;
    };
    let mut temp = Line::new();
    if start > 0 {
        temp.push(&name[..start], base);
    }
    temp.push(&name[start..end], match_style);
    if end < name.len() {
        temp.push(&name[end..], base);
    }
    if temp.width() > max_width && max_width > 1 {
        let mut truncated = temp.truncate(max_width - 1);
        truncated.push("…", base);
        line.extend(truncated);
    } else {
        line.extend(temp.truncate(max_width));
    }
}

fn render_provider_row(
    row: &PickerRow,
    entries: &[ProviderEntry],
    selected: bool,
    width: usize,
) -> Line {
    let row_bg = selected.then_some(render::CHIP_BG);
    let fill = match row_bg {
        Some(bg) => Style::plain().with_bg(bg),
        None => Style::plain(),
    };
    let mut line = match row {
        PickerRow::Custom { label, .. } => {
            let prefix = if selected { " › " } else { "   " };
            let style = if selected {
                Style::brand().with_bg(render::CHIP_BG).bold()
            } else {
                Style::brand().bold()
            };
            let mut l = Line::of(prefix, style);
            l.push(clip(label, width.saturating_sub(3)), style);
            l
        }
        PickerRow::Preset { index, highlight } => {
            let entry = &entries[*index];
            let prefix = if selected { " › " } else { "   " };
            let prefix_style = if selected {
                Style::brand().with_bg(render::CHIP_BG).bold()
            } else {
                Style::plain()
            };
            let name_style = if selected {
                Style::brand().with_bg(render::CHIP_BG).bold()
            } else {
                Style::fg(render::FG)
            };
            let match_style = if selected {
                Style::fg(render::INPUT_FG).with_bg(render::CHIP_BG).bold()
            } else {
                Style::brand().bold()
            };
            let badge_style = if selected {
                Style::fg(render::FG).with_bg(render::CHIP_BG)
            } else if entry.keyless {
                Style::fg(render::ADD)
            } else {
                Style::dim()
            };
            let host_style = if selected {
                Style::dim().with_bg(render::CHIP_BG)
            } else {
                Style::dim()
            };

            let mut l = Line::of(prefix, prefix_style);
            let badge = format!("[{}]", entry.badge);
            let show_host = width >= 54;
            let host_w = if show_host {
                width.saturating_sub(38).clamp(12, 26)
            } else {
                0
            };
            let badge_w = badge.width().max(10);
            let name_w = if show_host {
                width.saturating_sub(3 + badge_w + host_w + 3).max(12)
            } else {
                width.saturating_sub(3 + badge_w + 2).max(10)
            };
            push_highlighted_name(
                &mut l,
                &entry.name,
                *highlight,
                name_w,
                name_style,
                match_style,
            );
            l.pad_to(3 + name_w + 1, fill);
            l.push(&badge, badge_style);
            if show_host {
                l.pad_to(3 + name_w + 1 + badge_w + 1, fill);
                l.push(clip(&entry.host, host_w), host_style);
            }
            l
        }
    };
    if line.width() > width {
        line = line.truncate(width);
    }
    line.pad_to(width, fill);
    line
}

impl Screen {
    pub(in crate::native) fn providers(
        &mut self,
        connections: &[Connection],
        models: &[SavedModel],
        active_connection: Option<u32>,
        initial_selected: usize,
    ) -> Result<(ProviderAction, usize)> {
        let total = connections.len() + 1;
        let mut selected = initial_selected.min(total.saturating_sub(1));
        let mut scroll = 0usize;
        let mut click = PanelClick::default();
        loop {
            let inner_w = self.panel_inner_width()?;
            let mut lines = Vec::new();
            let mut row_items: Vec<Option<usize>> = Vec::new();
            let mut focus_line = 0usize;

            let add_label = tr!("＋ Добавить провайдера", "＋ Add provider");
            let add_line = if selected == 0 {
                let st = Style::brand().with_bg(render::CHIP_BG).bold();
                let mut l = Line::of(" › ", st);
                l.push(add_label, st);
                l
            } else {
                let mut l = Line::of("   ", Style::plain());
                l.push(add_label, Style::brand().bold());
                l
            };
            lines.push(add_line);
            row_items.push(Some(0));

            if connections.is_empty() {
                lines.push(Line::of(
                    tr!(
                        "   Enter / A — выбрать из каталога · N — сразу свой провайдер",
                        "   Enter / A — pick from catalog · N — custom provider"
                    ),
                    Style::dim(),
                ));
                row_items.push(None);
            } else {
                for (idx, connection) in connections.iter().enumerate() {
                    let item_index = idx + 1;
                    let is_sel = selected == item_index;
                    if is_sel {
                        focus_line = lines.len();
                    }
                    let bg = is_sel.then_some(render::CHIP_BG);
                    let fill = match bg {
                        Some(c) => Style::plain().with_bg(c),
                        None => Style::plain(),
                    };
                    let active = Some(connection.id) == active_connection;
                    let mark = if active { "●" } else { " " };
                    let count = models
                        .iter()
                        .filter(|m| m.connection == connection.id)
                        .count();
                    let proto = short_protocol_badge(connection.protocol);
                    let auth = if connection.key.is_empty() {
                        tr!("без ключа", "no key")
                    } else {
                        tr!("ключ", "key")
                    };
                    let mods = trf!("{count} мод.", "{count} mod.");
                    let meta = format!("[{proto}] {auth} · {mods}");

                    let name = connection.display_name(connections);
                    let prefix_st = if is_sel {
                        Style::brand().with_bg(render::CHIP_BG).bold()
                    } else if active {
                        Style::brand().bold()
                    } else {
                        Style::plain()
                    };
                    let name_st = if is_sel {
                        Style::brand().with_bg(render::CHIP_BG).bold()
                    } else {
                        Style::fg(render::FG)
                    };
                    let meta_st = if is_sel {
                        Style::fg(render::FG).with_bg(render::CHIP_BG)
                    } else {
                        Style::dim()
                    };
                    let url_st = if is_sel {
                        Style::dim().with_bg(render::CHIP_BG)
                    } else {
                        Style::dim()
                    };

                    let mut row = Line::of(if is_sel { " › " } else { "   " }, prefix_st);
                    row.push(format!("{mark} "), prefix_st);
                    let name_budget = (inner_w / 3).clamp(12, 24);
                    row.push(clip(&name, name_budget), name_st);
                    if inner_w >= 44 {
                        row.push("  ", fill);
                        row.push(&meta, meta_st);
                    }
                    let used = row.width();
                    if inner_w > used + 8 {
                        row.push("  ", fill);
                        let url_budget = inner_w.saturating_sub(row.width());
                        row.push(clip(&connection.url, url_budget), url_st);
                    }
                    row.pad_to(inner_w, fill);
                    lines.push(row);
                    row_items.push(Some(item_index));
                }
            }

            let visible_cap = self.panel_visible_cap()?;
            scroll = scroll_to(focus_line, scroll, lines.len(), visible_cap);
            let panel = self.draw_panel(
                tr!("Провайдеры", "Providers"),
                tr!(
                    "Enter/E править · A каталог · N свой · R модели · T тест · Del удалить · Esc",
                    "Enter/E edit · A catalog · N custom · R sync · T test · Del delete · Esc"
                ),
                &lines,
                scroll,
                None,
            )?;
            match self.read_panel_event(&panel)? {
                Event::Key(event) if event.kind != KeyEventKind::Release => {
                    let event = normalize_key(event);
                    match event.code {
                        KeyCode::Up => selected = cycle_index(total, selected, true),
                        KeyCode::Down => selected = cycle_index(total, selected, false),
                        KeyCode::PageUp => {
                            selected = selected.saturating_sub(panel.visible.max(1));
                        }
                        KeyCode::PageDown => {
                            selected = (selected + panel.visible.max(1)).min(total - 1);
                        }
                        KeyCode::Home => selected = 0,
                        KeyCode::End => selected = total - 1,
                        KeyCode::Esc => return Ok((ProviderAction::Close, selected)),
                        KeyCode::Char('c') if event.modifiers == KeyModifiers::CONTROL => {
                            return Ok((ProviderAction::Close, selected));
                        }
                        KeyCode::Char('a' | 'A' | 'ф' | 'Ф') => {
                            return Ok((ProviderAction::AddCatalog, selected));
                        }
                        KeyCode::Char('n' | 'N' | 'т' | 'Т') => {
                            return Ok((ProviderAction::AddCustom, selected));
                        }
                        KeyCode::Enter => {
                            if selected == 0 {
                                return Ok((ProviderAction::AddCatalog, selected));
                            }
                            return Ok((ProviderAction::Edit(selected - 1), selected));
                        }
                        code if selected > 0 => {
                            let idx = selected - 1;
                            match code {
                                KeyCode::Char('e' | 'E' | 'у' | 'У') => {
                                    return Ok((ProviderAction::Edit(idx), selected));
                                }
                                KeyCode::Delete | KeyCode::Char('d' | 'D' | 'в' | 'В') => {
                                    return Ok((ProviderAction::Delete(idx), selected));
                                }
                                KeyCode::Char('t' | 'T' | 'е' | 'Е') => {
                                    return Ok((ProviderAction::Test(idx), selected));
                                }
                                KeyCode::Char('r' | 'R' | 'к' | 'К') => {
                                    return Ok((ProviderAction::Sync(idx), selected));
                                }
                                _ => {}
                            }
                        }
                        _ => {}
                    }
                }
                Event::Mouse(mouse) => match mouse.kind {
                    MouseEventKind::Moved => {
                        self.update_panel_hover(&panel, mouse.column, mouse.row);
                    }
                    MouseEventKind::ScrollUp => selected = selected.saturating_sub(1),
                    MouseEventKind::ScrollDown => selected = (selected + 1).min(total - 1),
                    MouseEventKind::Down(MouseButton::Left) => {
                        if let PanelTarget::Row(hit) = click.down(&panel, mouse.column, mouse.row)
                            && let Some(Some(item_idx)) = row_items.get(hit)
                        {
                            selected = *item_idx;
                        }
                    }
                    MouseEventKind::Drag(MouseButton::Left) => {
                        click.drag(&panel, mouse.column, mouse.row);
                    }
                    MouseEventKind::Up(MouseButton::Left) => {
                        match click.up(&panel, mouse.column, mouse.row) {
                            Some(PanelTarget::Close | PanelTarget::Outside) => {
                                return Ok((ProviderAction::Close, selected));
                            }
                            Some(PanelTarget::Row(hit)) => {
                                if let Some(Some(item_idx)) = row_items.get(hit) {
                                    selected = *item_idx;
                                    if selected == 0 {
                                        return Ok((ProviderAction::AddCatalog, selected));
                                    }
                                    return Ok((ProviderAction::Edit(selected - 1), selected));
                                }
                            }
                            _ => {}
                        }
                    }
                    _ => {}
                },
                Event::Resize(_, _) => click.invalidate(),
                _ => {}
            }
        }
    }

    pub(in crate::native) fn provider_picker(
        &mut self,
        title: &str,
        entries: &[ProviderEntry],
        onboarding: bool,
    ) -> Result<Option<ProviderPick>> {
        let mut query = Editor::new();
        let mut tab = CategoryTab::All;
        let mut selected = 0usize;
        let mut scroll = 0usize;
        let mut click = PanelClick::default();

        loop {
            let inner_w = self.panel_inner_width()?;
            let visible_cap = self.panel_visible_cap()?;
            let raw_query = query.text();
            let (rows, match_count) = build_provider_rows(entries, tab, &raw_query);
            let category_total = entries.iter().filter(|e| tab.matches(e.category)).count();
            selected = selected.min(rows.len().saturating_sub(1));

            // Row 0: high-contrast search bar on INPUT_BG with ⌕ icon, placeholder and N / M counter
            let input_bg = Style::plain().with_bg(render::INPUT_BG);
            let counter_text = format!(" {match_count} / {category_total} ");
            let prefix = " ⌕ ";
            let prefix_w = prefix.width();
            let counter_w = counter_text.width();
            let input_budget = inner_w.saturating_sub(prefix_w + counter_w + 1).max(4);
            let (shown_query, caret) = query.view(input_budget);
            let mut search_row = Line::of(prefix, Style::brand().with_bg(render::INPUT_BG).bold());
            if query.is_empty() {
                let placeholder = tr!(
                    "Введи имя, модель (gpt/claude) или URL…",
                    "Type name, model (gpt/claude) or URL…"
                );
                search_row.push(
                    clip(placeholder, input_budget),
                    Style::dim().with_bg(render::INPUT_BG),
                );
            } else {
                search_row.push(
                    shown_query,
                    Style::fg(render::INPUT_FG).with_bg(render::INPUT_BG),
                );
            }
            let counter_start = inner_w.saturating_sub(counter_w);
            if search_row.width() > counter_start {
                search_row = search_row.truncate(counter_start);
            }
            search_row.pad_to(counter_start, input_bg);
            let counter_style = if !query.is_empty() && match_count > 0 {
                Style::brand().with_bg(render::INPUT_BG)
            } else {
                Style::dim().with_bg(render::INPUT_BG)
            };
            search_row.push(counter_text, counter_style);
            search_row.pad_to(inner_w, input_bg);

            // Row 1: Category tabs with recorded column hit spans
            let narrow_tabs = inner_w < 54;
            let mut tab_row = Line::of(" ", Style::plain());
            let mut tab_spans = [(0usize, 0usize); 4];
            for (i, candidate) in CategoryTab::ALL.iter().enumerate() {
                let start = tab_row.width();
                let label = candidate.label(narrow_tabs);
                if *candidate == tab {
                    tab_row.push(
                        format!(" {label} "),
                        Style::brand().with_bg(render::CHIP_BG).bold(),
                    );
                } else {
                    tab_row.push(format!(" {label} "), Style::dim());
                }
                let end = tab_row.width();
                tab_spans[i] = (start, end);
                if i + 1 < CategoryTab::ALL.len() {
                    tab_row.push(" ", Style::plain());
                }
            }

            // Row 2: Divider
            let divider = Line::of("─".repeat(inner_w), Style::fg(render::DIVIDER));

            // Preview area (1-2 lines below bottom divider)
            let preview_lines =
                build_preview_lines(rows.get(selected), entries, inner_w, visible_cap >= 11);
            let chrome_rows = 3 + 1 + preview_lines.len();
            let list_visible = visible_cap.saturating_sub(chrome_rows).max(2);
            scroll = scroll_to(selected, scroll, rows.len(), list_visible);

            let thumb = scrollbar_thumb(rows.len(), list_visible, scroll);
            let has_bar = thumb.is_some();
            let item_w = inner_w.saturating_sub(usize::from(has_bar) * 2).max(8);

            let mut lines = Vec::with_capacity(chrome_rows + list_visible);
            lines.push(search_row);
            lines.push(tab_row);
            lines.push(divider.clone());

            let list_start_row = lines.len();
            for vis_idx in 0..list_visible {
                let abs_idx = scroll + vis_idx;
                let mut line = if let Some(row) = rows.get(abs_idx) {
                    render_provider_row(row, entries, abs_idx == selected, item_w)
                } else {
                    Line::of(" ".repeat(item_w), Style::plain())
                };
                if has_bar {
                    if thumb == Some(vis_idx) {
                        line.push(" ┃", Style::brand());
                    } else {
                        line.push(" │", Style::fg(render::DIVIDER));
                    }
                }
                lines.push(line);
            }

            lines.push(divider);
            lines.extend(preview_lines);

            let (footer_hint, footer_action) = if onboarding {
                (
                    tr!(
                        "Текст поиск · Tab категория · Enter далее",
                        "Type search · Tab category · Enter next"
                    ),
                    Some(tr!("[ Пропустить · Esc ]", "[ Skip · Esc ]")),
                )
            } else {
                (
                    tr!(
                        "Текст поиск · Tab категория · F2 свой · Enter далее · Esc",
                        "Type search · Tab category · F2 custom · Enter next · Esc"
                    ),
                    None,
                )
            };

            let panel = self.draw_panel_with_action(
                title,
                footer_hint,
                footer_action,
                &lines,
                0,
                Some((0, prefix_w + caret)),
            )?;

            match self.read_panel_event(&panel)? {
                Event::Mouse(mouse) => match mouse.kind {
                    MouseEventKind::Moved => {
                        self.update_panel_hover(&panel, mouse.column, mouse.row);
                    }
                    MouseEventKind::ScrollUp => selected = selected.saturating_sub(1),
                    MouseEventKind::ScrollDown => {
                        selected = (selected + 1).min(rows.len().saturating_sub(1));
                    }
                    MouseEventKind::Down(MouseButton::Left) => {
                        if let PanelTarget::Row(hit) = click.down(&panel, mouse.column, mouse.row)
                            && let Some(offset) = hit.checked_sub(list_start_row)
                            && offset < list_visible
                            && scroll + offset < rows.len()
                        {
                            selected = scroll + offset;
                        }
                    }
                    MouseEventKind::Drag(MouseButton::Left) => {
                        click.drag(&panel, mouse.column, mouse.row);
                    }
                    MouseEventKind::Up(MouseButton::Left) => {
                        match click.up(&panel, mouse.column, mouse.row) {
                            Some(PanelTarget::Close) => return Ok(None),
                            Some(PanelTarget::FooterAction) if onboarding => {
                                return Ok(Some(ProviderPick::Skip));
                            }
                            Some(PanelTarget::Row(1)) => {
                                let col = usize::from(mouse.column).saturating_sub(panel.left + 2);
                                if let Some((idx, _)) = tab_spans
                                    .iter()
                                    .enumerate()
                                    .find(|&(_, &(s, e))| col >= s && col < e)
                                {
                                    tab = CategoryTab::ALL[idx];
                                    selected = 0;
                                    scroll = 0;
                                }
                            }
                            Some(PanelTarget::Row(hit)) => {
                                if let Some(offset) = hit.checked_sub(list_start_row)
                                    && offset < list_visible
                                    && let Some(row) = rows.get(scroll + offset)
                                {
                                    return Ok(Some(pick_from_row(row)));
                                }
                            }
                            _ => {}
                        }
                    }
                    _ => {}
                },
                Event::Resize(_, _) => click.invalidate(),
                Event::Key(event) if event.kind != KeyEventKind::Release => {
                    let event = normalize_key(event);
                    match event.code {
                        KeyCode::Up if !rows.is_empty() => {
                            selected = cycle_index(rows.len(), selected, true);
                        }
                        KeyCode::Down if !rows.is_empty() => {
                            selected = cycle_index(rows.len(), selected, false);
                        }
                        KeyCode::PageUp => {
                            selected = selected.saturating_sub(list_visible);
                        }
                        KeyCode::PageDown => {
                            selected = (selected + list_visible).min(rows.len().saturating_sub(1));
                        }
                        KeyCode::Home if query.is_empty() => selected = 0,
                        KeyCode::End if query.is_empty() => {
                            selected = rows.len().saturating_sub(1);
                        }
                        KeyCode::Tab => {
                            tab = tab.next(false);
                            selected = 0;
                            scroll = 0;
                        }
                        KeyCode::BackTab => {
                            tab = tab.next(true);
                            selected = 0;
                            scroll = 0;
                        }
                        KeyCode::Left if query.is_empty() => {
                            tab = tab.next(true);
                            selected = 0;
                            scroll = 0;
                        }
                        KeyCode::Right if query.is_empty() => {
                            tab = tab.next(false);
                            selected = 0;
                            scroll = 0;
                        }
                        KeyCode::F(2) => {
                            let trimmed = raw_query.trim();
                            let prefill_url = detect_custom_url(trimmed);
                            let prefill_name = (!trimmed.is_empty() && prefill_url.is_none())
                                .then(|| trimmed.to_owned());
                            return Ok(Some(ProviderPick::Custom {
                                prefill_name,
                                prefill_url,
                            }));
                        }
                        KeyCode::F(10) if onboarding => {
                            return Ok(Some(ProviderPick::Skip));
                        }
                        KeyCode::Enter => {
                            if let Some(row) = rows.get(selected) {
                                return Ok(Some(pick_from_row(row)));
                            }
                        }
                        KeyCode::Esc => {
                            if !query.is_empty() {
                                query.clear();
                                selected = 0;
                                scroll = 0;
                            } else if onboarding {
                                return Ok(Some(ProviderPick::Skip));
                            } else {
                                return Ok(None);
                            }
                        }
                        KeyCode::Char('c') if event.modifiers == KeyModifiers::CONTROL => {
                            return Ok(None);
                        }
                        _ => {
                            let before = query.text();
                            edit(&mut query, event, false);
                            if query.text() != before {
                                selected = 0;
                                scroll = 0;
                            }
                        }
                    }
                }
                Event::Paste(value) => {
                    paste(&mut query, &value, false);
                    selected = 0;
                    scroll = 0;
                }
                _ => {}
            }
        }
    }
}

fn pick_from_row(row: &PickerRow) -> ProviderPick {
    match row {
        PickerRow::Custom {
            prefill_name,
            prefill_url,
            ..
        } => ProviderPick::Custom {
            prefill_name: prefill_name.clone(),
            prefill_url: prefill_url.clone(),
        },
        PickerRow::Preset { index, .. } => ProviderPick::Preset(*index),
    }
}

fn build_preview_lines(
    selected: Option<&PickerRow>,
    entries: &[ProviderEntry],
    width: usize,
    two_lines: bool,
) -> Vec<Line> {
    let mut out = Vec::new();
    match selected {
        Some(PickerRow::Custom {
            prefill_url: Some(url),
            ..
        }) => {
            let auth = if is_loopback_url(url) {
                tr!(" · локально, без ключа", " · local, keyless")
            } else {
                ""
            };
            let first = format!(
                " URL: {url}{auth} · {}: Chat, Responses, Messages",
                tr!("Протоколы", "Protocols")
            );
            out.push(Line::of(clip(&first, width), Style::dim()));
            if two_lines {
                out.push(Line::of(
                    clip(
                        tr!(
                            " Нажми Enter — откроется форма с подставленным Base URL.",
                            " Press Enter to open the form with Base URL prefilled."
                        ),
                        width,
                    ),
                    Style::brand(),
                ));
            }
        }
        Some(PickerRow::Custom { prefill_name, .. }) => {
            let first = if let Some(name) = prefill_name {
                trf!(
                    " Свой провайдер «{name}» · Протоколы: Chat, Responses, Messages",
                    " Custom provider \"{name}\" · Protocols: Chat, Responses, Messages"
                )
            } else {
                tr!(
                    " Ручная настройка · любой OpenAI- или Anthropic-совместимый API",
                    " Manual setup · any OpenAI- or Anthropic-compatible API"
                )
                .into()
            };
            out.push(Line::of(clip(&first, width), Style::dim()));
            if two_lines {
                out.push(Line::of(
                    clip(
                        tr!(
                            " Совет: вставь URL прямо в поиск (https://… или 127.0.0.1:порт/v1).",
                            " Tip: paste any URL right into search (https://… or 127.0.0.1:port/v1)."
                        ),
                        width,
                    ),
                    Style::dim(),
                ));
            }
        }
        Some(PickerRow::Preset { index, .. }) => {
            let entry = &entries[*index];
            let keyless = if entry.keyless {
                tr!(" · без ключа", " · no key")
            } else {
                ""
            };
            let first = format!(
                " URL: {} · {}: {}{}",
                entry.base_url,
                tr!("Протоколы", "Protocols"),
                entry.protocols,
                keyless
            );
            out.push(Line::of(clip(&first, width), Style::dim()));
            if two_lines {
                if let Some(note) = entry.note {
                    out.push(Line::of(clip(&format!(" {note}"), width), Style::brand()));
                } else {
                    out.push(Line::of(
                        clip(
                            tr!(
                                " Введите любой URL в поиск или нажмите F2 для своего провайдера.",
                                " Type any URL in search or press F2 for a custom provider."
                            ),
                            width,
                        ),
                        Style::dim(),
                    ));
                }
            }
        }
        None => {
            out.push(Line::new());
            if two_lines {
                out.push(Line::new());
            }
        }
    }
    out
}

impl Screen {
    fn searchable_catalog(
        &mut self,
        title: &str,
        rows: &[(String, String)],
        multiple: bool,
        empty: &str,
    ) -> Result<Option<Vec<usize>>> {
        let mut query = Editor::new();
        let mut selected = 0usize;
        let mut scroll = 0;
        let mut marked_rows = vec![false; rows.len()];
        let mut click = PanelClick::default();
        let terms: Vec<_> = rows
            .iter()
            .map(|(text, aliases)| format!("{text} {aliases}").to_lowercase())
            .collect();
        loop {
            let needle = query.text().to_lowercase();
            let matches: Vec<_> = rows
                .iter()
                .enumerate()
                .filter(|(index, _)| {
                    needle
                        .split_whitespace()
                        .all(|word| terms[*index].contains(word))
                })
                .collect();
            selected = selected.min(matches.len().saturating_sub(1));
            let badge = if multiple {
                trf!(
                    "Выбрано {} · Поиск: ",
                    "{} selected · Search: ",
                    marked_rows.iter().filter(|&&item| item).count()
                )
            } else {
                tr!("Поиск: ", "Search: ").into()
            };
            let (shown, caret) = query.view(
                self.panel_inner_width()?
                    .saturating_sub(badge.width())
                    .max(1),
            );
            let mut heading = Line::of(&badge, Style::dim());
            heading.push(shown, Style::fg(render::FG));
            let mut lines = vec![heading];
            let visible = self.panel_visible_cap()?.saturating_sub(1).max(1);
            scroll = scroll_to(selected, scroll, matches.len(), visible);
            for (row, (index, (label, _))) in matches.iter().enumerate().skip(scroll).take(visible)
            {
                let check = if !multiple {
                    ""
                } else if marked_rows[*index] {
                    "[x] "
                } else {
                    "[ ] "
                };
                lines.push(marked(&format!("{check}{label}"), row == selected));
            }
            if matches.is_empty() {
                lines.push(Line::of(empty, Style::dim()));
            }
            let panel = self.draw_panel(
                title,
                if multiple {
                    tr!(
                        "Текст поиск · ↑↓ выбор · Tab отметить · Enter добавить · Esc",
                        "Type to search · ↑↓ select · Tab mark · Enter add · Esc"
                    )
                } else {
                    tr!(
                        "Текст поиск · ↑↓ выбор · Enter далее · Esc",
                        "Type to search · ↑↓ select · Enter next · Esc"
                    )
                },
                &lines,
                0,
                Some((0, badge.width() + caret)),
            )?;
            match self.read_panel_event(&panel)? {
                Event::Mouse(mouse) => match mouse.kind {
                    MouseEventKind::Moved => {
                        self.update_panel_hover(&panel, mouse.column, mouse.row);
                    }
                    MouseEventKind::ScrollUp => selected = selected.saturating_sub(1),
                    MouseEventKind::ScrollDown => {
                        selected = (selected + 1).min(matches.len().saturating_sub(1));
                    }
                    MouseEventKind::Down(MouseButton::Left) => {
                        if let PanelTarget::Row(hit) = click.down(&panel, mouse.column, mouse.row)
                            && let Some(offset) = hit.checked_sub(1)
                            && scroll + offset < matches.len()
                        {
                            selected = scroll + offset;
                        }
                    }
                    MouseEventKind::Drag(MouseButton::Left) => {
                        click.drag(&panel, mouse.column, mouse.row);
                    }
                    MouseEventKind::Up(MouseButton::Left) => {
                        match click.up(&panel, mouse.column, mouse.row) {
                            Some(PanelTarget::Close) => return Ok(None),
                            Some(PanelTarget::Row(hit)) => {
                                if let Some(offset) = hit.checked_sub(1)
                                    && let Some(&(index, _)) = matches.get(scroll + offset)
                                {
                                    selected = scroll + offset;
                                    if multiple {
                                        marked_rows[index] = !marked_rows[index];
                                    } else {
                                        return Ok(Some(vec![index]));
                                    }
                                }
                            }
                            _ => {}
                        }
                    }
                    _ => {}
                },
                Event::Resize(_, _) => click.invalidate(),
                Event::Key(event) if event.kind != KeyEventKind::Release => {
                    let event = normalize_key(event);
                    match event.code {
                        KeyCode::Up if !matches.is_empty() => {
                            selected = (selected + matches.len() - 1) % matches.len();
                        }
                        KeyCode::Down if !matches.is_empty() => {
                            selected = (selected + 1) % matches.len();
                        }
                        KeyCode::PageUp => selected = selected.saturating_sub(visible),
                        KeyCode::PageDown => {
                            selected = (selected + visible).min(matches.len().saturating_sub(1))
                        }
                        KeyCode::Tab if multiple => {
                            if let Some((index, _)) = matches.get(selected) {
                                marked_rows[*index] = !marked_rows[*index];
                            }
                        }
                        KeyCode::Enter => {
                            let mut indices: Vec<_> = marked_rows
                                .iter()
                                .enumerate()
                                .filter_map(|(index, &marked)| marked.then_some(index))
                                .collect();
                            if indices.is_empty()
                                && let Some((index, _)) = matches.get(selected)
                            {
                                indices.push(*index);
                            }
                            if !indices.is_empty() {
                                return Ok(Some(indices));
                            }
                        }
                        KeyCode::Esc => return Ok(None),
                        KeyCode::Char('c') if event.modifiers == KeyModifiers::CONTROL => {
                            return Ok(None);
                        }
                        _ => {
                            edit(&mut query, event, false);
                            selected = 0;
                        }
                    }
                }
                Event::Paste(value) => {
                    paste(&mut query, &value, false);
                    selected = 0;
                }
                _ => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::native::ReasoningApi;

    #[test]
    fn left_and_right_cycle_fields_in_opposite_directions() {
        assert_eq!(cycle_index(7, 0, true), 6);
        assert_eq!(cycle_index(7, 6, false), 0);
        assert_eq!(cycle_index(3, 0, false), 1);
        assert_eq!(cycle_index(0, 0, true), 0);
        assert_eq!(cycle_vision(None, false), Some(true));
        assert_eq!(cycle_vision(None, true), Some(false));
        assert_eq!(cycle_vision(Some(true), true), None);
        assert_eq!(ReasoningApi::Auto.previous(), ReasoningApi::None);
        assert_eq!(ReasoningApi::None.next(), ReasoningApi::Auto);
    }

    #[test]
    fn new_model_focuses_id_and_accepts_equal_token_limits() {
        let mut form = ModelForm::new(ModelSettings::default(), true);
        assert_eq!(form.focus, 1);
        form.id = Editor::from("manual");
        form.context = Editor::from("1048576");
        form.input = Editor::from("1048576");
        form.output = Editor::from("1048576");
        let caps = form.entry(false).unwrap();
        assert_eq!(
            (caps.context, caps.input, caps.output),
            (1_048_576, 1_048_576, 1_048_576)
        );
        form.output = Editor::from("128000");
        assert_eq!(form.entry(false).unwrap().output, 128_000);
    }

    #[test]
    fn keyboard_layout_flip_converts_ru_and_en_queries() {
        assert_eq!(flip_keyboard_layout("щзутфш"), "openai");
        assert_eq!(flip_keyboard_layout("вуузыуул"), "deepseek");
        assert_eq!(flip_keyboard_layout("щддфьф"), "ollama");
        assert_eq!(flip_keyboard_layout("фтеркщзшс"), "anthropic");
        assert_eq!(flip_keyboard_layout("пзе"), "gpt");
        assert_eq!(flip_keyboard_layout("сдфгву"), "claude");
        assert_eq!(flip_keyboard_layout("kjr"), "лок");
        assert_eq!(flip_keyboard_layout("123-45"), "123-45");
    }

    fn sample_entries() -> Vec<ProviderEntry> {
        vec![
            ProviderEntry {
                name: "OpenAI".into(),
                badge: "Responses".into(),
                host: "api.openai.com".into(),
                base_url: "https://api.openai.com/v1".into(),
                protocols: "Responses, Chat".into(),
                aliases: "gpt codex OpenAI Responses".into(),
                category: Category::Popular,
                note: None,
                keyless: false,
            },
            ProviderEntry {
                name: "DeepSeek".into(),
                badge: "Chat".into(),
                host: "api.deepseek.com".into(),
                base_url: "https://api.deepseek.com/v1".into(),
                protocols: "Chat, Responses, Messages".into(),
                aliases: "r1 v3 OpenAI Chat Completions".into(),
                category: Category::Popular,
                note: None,
                keyless: false,
            },
            ProviderEntry {
                name: "Ollama".into(),
                badge: "Local".into(),
                host: "127.0.0.1:11434".into(),
                base_url: "http://127.0.0.1:11434/v1".into(),
                protocols: "Chat, Responses".into(),
                aliases: "local локальный llama".into(),
                category: Category::Local,
                note: None,
                keyless: true,
            },
            ProviderEntry {
                name: "OpenRouter".into(),
                badge: "Chat".into(),
                host: "openrouter.ai".into(),
                base_url: "https://openrouter.ai/api/v1".into(),
                protocols: "Chat, Responses, Messages".into(),
                aliases: "router gateway claude gpt".into(),
                category: Category::Popular,
                note: None,
                keyless: false,
            },
        ]
    }

    #[test]
    fn provider_search_ranks_name_before_aliases_and_supports_flipped_layout() {
        let entries = sample_entries();

        // Prefix name match ("openai") beats alias match ("gpt" on OpenRouter)
        let by_gpt = filter_providers(&entries, CategoryTab::All, "gpt");
        assert_eq!(by_gpt.len(), 2);
        assert_eq!(by_gpt[0].index, 0);

        // Mistyped Russian layout finds DeepSeek & Ollama with highlight on name
        let deepseek = filter_providers(&entries, CategoryTab::All, "вуузыуул");
        assert_eq!(deepseek.len(), 1);
        assert_eq!(deepseek[0].index, 1);
        assert_eq!(deepseek[0].rank, 0);
        assert_eq!(deepseek[0].highlight, Some((0, "DeepSeek".len())));

        let ollama = filter_providers(&entries, CategoryTab::Local, "щддфьф");
        assert_eq!(ollama.len(), 1);
        assert_eq!(ollama[0].index, 2);

        // Substring highlight inside name
        let sub = filter_providers(&entries, CategoryTab::All, "seek");
        assert_eq!(sub.len(), 1);
        assert_eq!(sub[0].rank, 1);
        assert_eq!(sub[0].highlight, Some((4, 8)));
    }

    #[test]
    fn provider_rows_pin_custom_first_on_empty_url_and_zero_matches() {
        let entries = sample_entries();

        // Empty query -> Custom provider is pinned at index 0
        let (rows, count) = build_provider_rows(&entries, CategoryTab::All, "");
        assert_eq!(count, entries.len());
        assert!(matches!(
            rows[0],
            PickerRow::Custom {
                prefill_name: None,
                prefill_url: None,
                ..
            }
        ));
        assert_eq!(rows.len(), entries.len() + 1);

        // URL query -> Custom provider with prefilled URL is pinned at index 0
        let (url_rows, _) =
            build_provider_rows(&entries, CategoryTab::All, "https://my-proxy.local/v1");
        assert!(matches!(
            &url_rows[0],
            PickerRow::Custom {
                prefill_name: None,
                prefill_url: Some(url),
                ..
            } if url == "https://my-proxy.local/v1"
        ));

        // Normal match -> Best matching preset is at index 0, custom fallback at bottom
        let (match_rows, count) = build_provider_rows(&entries, CategoryTab::All, "deepseek");
        assert_eq!(count, 1);
        assert!(matches!(match_rows[0], PickerRow::Preset { index: 1, .. }));
        assert!(matches!(
            match_rows.last(),
            Some(PickerRow::Custom {
                prefill_name: Some(name),
                prefill_url: None,
                ..
            }) if name == "deepseek"
        ));

        // Zero matches -> Selectable custom row with query prefilled as name
        let (zero_rows, count) = build_provider_rows(&entries, CategoryTab::All, "MyInternalLLM");
        assert_eq!(count, 0);
        assert_eq!(zero_rows.len(), 1);
        assert!(matches!(
            &zero_rows[0],
            PickerRow::Custom {
                prefill_name: Some(name),
                prefill_url: None,
                ..
            } if name == "MyInternalLLM"
        ));
    }

    #[test]
    fn model_list_supports_collapsible_provider_groups_and_live_search() {
        let connections = vec![
            Connection {
                id: 1,
                name: "CommandCode".into(),
                ..Connection::default()
            },
            Connection {
                id: 2,
                name: "OpenAI".into(),
                ..Connection::default()
            },
        ];
        let models = vec![
            SavedModel {
                connection: 1,
                settings: ModelSettings {
                    name: "DeepSeek V4.1 Flash".into(),
                    model: "deepseek/deepseek-v4.1-flash".into(),
                    ..ModelSettings::default()
                },
            },
            SavedModel {
                connection: 1,
                settings: ModelSettings {
                    name: "Claude Sonnet 4.6".into(),
                    model: "anthropic/claude-sonnet-4-6".into(),
                    ..ModelSettings::default()
                },
            },
            SavedModel {
                connection: 2,
                settings: ModelSettings {
                    name: "GPT-5".into(),
                    model: "gpt-5".into(),
                    ..ModelSettings::default()
                },
            },
        ];

        let mut collapsed = std::collections::BTreeSet::new();
        let (rows, matched, total) =
            build_model_rows(&connections, &models, Some(0), &collapsed, "");
        assert_eq!((matched, total), (3, 3));
        assert_eq!(rows.len(), 5); // 2 headers + 3 items

        // Collapsing provider 1 hides its 2 models while marking its header with `has_active: true`.
        collapsed.insert(1);
        let (collapsed_rows, _, _) =
            build_model_rows(&connections, &models, Some(0), &collapsed, "");
        assert_eq!(collapsed_rows.len(), 3); // header 1 + header 2 + item 2
        assert!(matches!(
            collapsed_rows[0],
            ModelRow::Header {
                connection_id: 1,
                collapsed: true,
                has_active: true,
                total_count: 2,
                ..
            }
        ));

        // Live search (including flipped RU layout `вуузыуул` -> `deepseek`) temporarily expands
        // matching collapsed groups and hides non-matching providers.
        let (search_rows, matched, total) =
            build_model_rows(&connections, &models, Some(0), &collapsed, "вуузыуул");
        assert_eq!((matched, total), (1, 3));
        assert_eq!(search_rows.len(), 2); // CommandCode header + DeepSeek item
        assert!(matches!(
            search_rows[0],
            ModelRow::Header {
                connection_id: 1,
                collapsed: false,
                visible_count: 1,
                total_count: 2,
                ..
            }
        ));
        assert!(matches!(
            search_rows[1],
            ModelRow::Item {
                model_index: 0,
                highlight: Some(_),
                ..
            }
        ));
    }
}
