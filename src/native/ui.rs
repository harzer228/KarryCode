//! Full-screen console for the built-in agent.
//!
//! Layout, top to bottom: the mark and session header, the conversation,
//! the boxed prompt, then the slash menu, the live spinner or the status line.
//! The screen follows the agent console design and keeps every existing
//! interaction: history, `/` menu, F2 tool details, scrollback and the
//! suspend/resume handshake used while a reviewed edit or a task runs.

mod details;
mod input;
mod layout;
#[cfg(test)]
mod legacy_tests;
mod models;
mod motion;
mod overview;
mod picker;
mod render;
mod selection;
pub(in crate::native) mod sessions;
mod start;
mod status;
pub(super) mod theme;

pub(in crate::native) use sessions::{DrawerAction, DrawerState, SessionEntry};
pub(in crate::native) use start::{StartInfo, cached_git_branch};

use super::{
    Message,
    context::{self, LastRequest, Measurement},
    draft::{Draft, Part},
    permissions::DialogMode,
};
use anyhow::Result;
use crossterm::{
    cursor::{Hide, MoveTo, Show},
    event::{
        self, DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
        Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent,
        MouseEventKind,
    },
    execute, queue,
    style::{
        Attribute, Color, Print, ResetColor, SetAttribute, SetBackgroundColor, SetForegroundColor,
    },
    terminal::{
        self, BeginSynchronizedUpdate, Clear, ClearType, EndSynchronizedUpdate,
        EnterAlternateScreen, LeaveAlternateScreen,
    },
};
pub(super) use models::{ModelAction, ModelEdit, ProviderAction, ReasoningPick};
use render::{Line, Style};
use selection::{Selection, Viewport};
use std::{
    io::{self, Write},
    path::Path,
    time::{Duration, Instant},
};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

const CTX_TOKENS: u32 = 128_000;
const INPUT_LIMIT: usize = 64 * 1024;
#[cfg(windows)]
const PASTE_LIMIT: usize = super::draft::MESSAGE_LIMIT;

/// Commands offered by the slash menu. Descriptions are localized.
#[cfg(test)]
fn commands() -> Vec<(&'static str, &'static str)> {
    super::catalog::find("", super::catalog::Scope::normal())
        .into_iter()
        .map(|entry| (entry.key, entry.hint))
        .collect()
}

#[cfg(test)]
pub(super) fn resolves(name: &str) -> bool {
    super::catalog::parse(name).is_some()
}

/// Slash menu contents for the current buffer.
#[cfg(test)]
fn menu_items(text: &str, closed: bool, navigating: bool) -> Vec<(&'static str, &'static str)> {
    menu_items_in_scope(text, closed, navigating, super::catalog::Scope::normal())
}

fn menu_items_in_scope(
    text: &str,
    closed: bool,
    navigating: bool,
    scope: super::catalog::Scope,
) -> Vec<(&'static str, &'static str)> {
    let typed = text.split_whitespace().last().unwrap_or("");
    if closed
        || navigating
        || !typed.starts_with('/')
        || typed[1..].contains('/')
        || text.ends_with(char::is_whitespace)
    {
        return Vec::new();
    }
    super::catalog::find(typed, scope)
        .into_iter()
        .map(|entry| (entry.key, entry.hint))
        .collect()
}

fn text_key(key: KeyEvent) -> bool {
    // AltGr arrives as Right Alt + Ctrl on Windows and still types text.
    let mask = KeyModifiers::CONTROL | KeyModifiers::ALT;
    !key.modifiers.intersects(mask) || key.modifiers.contains(mask)
}

/// Windows reports Ctrl+A..Ctrl+Z as control characters on a Latin layout and
/// as layout letters on a Cyrillic one (`Ctrl+C` arrives as `с`). Normalize
/// both to the Latin letter with the CONTROL modifier.
fn normalize_key(key: KeyEvent) -> KeyEvent {
    if !key.modifiers.contains(KeyModifiers::CONTROL) || key.modifiers.contains(KeyModifiers::ALT) {
        return key;
    }
    let KeyCode::Char(character) = key.code else {
        return key;
    };
    let value = character as u32;
    let letter = if (1..=26).contains(&value) {
        char::from(b'a' + (value as u8 - 1))
    } else if character.is_ascii() {
        character.to_ascii_lowercase()
    } else {
        match character.to_lowercase().next() {
            // The ЙЦУКЕН layout puts Latin control letters on these keys.
            Some('ф') => 'a',
            Some('и') => 'b',
            Some('с') => 'c',
            Some('в') => 'd',
            Some('у') => 'e',
            Some('а') => 'f',
            Some('п') => 'g',
            Some('р') => 'h',
            Some('ш') => 'i',
            Some('о') => 'j',
            Some('л') => 'k',
            Some('д') => 'l',
            Some('ь') => 'm',
            Some('т') => 'n',
            Some('щ') => 'o',
            Some('з') => 'p',
            Some('й') => 'q',
            Some('к') => 'r',
            Some('ы') => 's',
            Some('е') => 't',
            Some('г') => 'u',
            Some('м') => 'v',
            Some('ц') => 'w',
            Some('ч') => 'x',
            Some('н') => 'y',
            Some('я') => 'z',
            _ => return key,
        }
    };
    KeyEvent::new(KeyCode::Char(letter), KeyModifiers::CONTROL)
}

#[cfg(test)]
fn paste_text(text: &str) -> String {
    super::draft::normalize_paste(text)
}

struct Editor {
    buffer: Vec<char>,
    caret: usize,
    selected_all: bool,
}

impl Editor {
    fn new() -> Self {
        Self {
            buffer: Vec::new(),
            caret: 0,
            selected_all: false,
        }
    }

    fn from(text: &str) -> Self {
        let buffer: Vec<char> = text
            .chars()
            .filter(|character| !character.is_control() || *character == '\n')
            .collect();
        let caret = buffer.len();
        Self {
            buffer,
            caret,
            selected_all: false,
        }
    }

    fn text(&self) -> String {
        self.buffer.iter().collect()
    }

    fn is_empty(&self) -> bool {
        self.buffer.is_empty()
    }

    fn select_all(&mut self) {
        if !self.buffer.is_empty() {
            self.selected_all = true;
            self.caret = self.buffer.len();
        }
    }

    fn is_all_selected(&self) -> bool {
        self.selected_all && !self.buffer.is_empty()
    }

    fn clear_selection(&mut self) {
        self.selected_all = false;
    }

    fn clear(&mut self) {
        self.buffer.clear();
        self.caret = 0;
        self.selected_all = false;
    }

    fn insert(&mut self, text: impl IntoIterator<Item = char>) {
        let text: Vec<char> = text
            .into_iter()
            .filter(|c| !c.is_control() || *c == '\n')
            .take(INPUT_LIMIT)
            .collect();
        if text.is_empty() {
            return;
        }
        if self.selected_all {
            self.clear();
        }
        if self.buffer.len() >= INPUT_LIMIT {
            return;
        }
        let room = INPUT_LIMIT - self.buffer.len();
        let clipped: Vec<char> = text.into_iter().take(room).collect();
        let count = clipped.len();
        self.buffer.splice(self.caret..self.caret, clipped);
        self.caret += count;
    }

    fn backspace(&mut self) {
        if self.selected_all {
            self.clear();
            return;
        }
        if self.caret > 0 {
            self.caret -= 1;
            self.buffer.remove(self.caret);
        }
    }

    fn delete(&mut self) {
        if self.selected_all {
            self.clear();
            return;
        }
        if self.caret < self.buffer.len() {
            self.buffer.remove(self.caret);
        }
    }

    fn left(&mut self) {
        self.selected_all = false;
        self.caret = self.caret.saturating_sub(1);
    }

    fn right(&mut self) {
        self.selected_all = false;
        self.caret = (self.caret + 1).min(self.buffer.len());
    }

    fn home(&mut self) {
        self.selected_all = false;
        self.caret = 0;
    }

    fn end(&mut self) {
        self.selected_all = false;
        self.caret = self.buffer.len();
    }

    fn kill_to_start(&mut self) {
        if self.selected_all {
            self.clear();
            return;
        }
        self.buffer.drain(..self.caret);
        self.caret = 0;
    }

    fn kill_to_end(&mut self) {
        if self.selected_all {
            self.clear();
            return;
        }
        self.buffer.truncate(self.caret);
    }

    fn kill_word(&mut self) {
        let mut start = self.caret;
        while start > 0 && self.buffer[start - 1] == ' ' {
            start -= 1;
        }
        while start > 0 && self.buffer[start - 1] != ' ' {
            start -= 1;
        }
        self.buffer.drain(start..self.caret);
        self.caret = start;
    }

    /// Visible slice and caret column (in cells) for a boxed single-line editor.
    fn view(&self, width: usize) -> (String, usize) {
        if width == 0 {
            return (String::new(), 0);
        }
        let mut start = self.caret;
        let mut caret = 0;
        while let Some(&character) = start.checked_sub(1).and_then(|i| self.buffer.get(i)) {
            let cell = editor_width(character);
            if caret + cell >= width {
                break;
            }
            caret += cell;
            start -= 1;
        }
        let mut shown = String::new();
        let mut used = 0;
        for character in &self.buffer[start..] {
            let cell = editor_width(*character);
            if used + cell > width {
                break;
            }
            shown.push(if *character == '\n' {
                '↵'
            } else {
                *character
            });
            used += cell;
        }
        (shown, caret)
    }

    #[cfg(test)]
    fn composer(&self, width: usize, max_rows: usize) -> (Vec<String>, usize, usize) {
        let text = self.text();
        let row = self.buffer[..self.caret]
            .iter()
            .filter(|&&c| c == '\n')
            .count();
        let column = self.buffer[..self.caret]
            .iter()
            .rev()
            .take_while(|&&c| c != '\n')
            .count();
        let all: Vec<_> = text.split('\n').collect();
        let start = row
            .saturating_sub(max_rows - 1)
            .min(all.len().saturating_sub(max_rows));
        let mut caret = 0;
        let lines = all
            .iter()
            .enumerate()
            .skip(start)
            .take(max_rows)
            .map(|(i, text)| {
                if i == row {
                    let mut editor = Editor::from(text);
                    editor.caret = column;
                    let (text, col) = editor.view(width);
                    caret = col;
                    text
                } else {
                    clip(text, width)
                }
            })
            .collect();
        (lines, row - start, caret)
    }
}

fn editor_width(character: char) -> usize {
    if character == '\n' {
        1
    } else {
        character.width().unwrap_or(0)
    }
}

fn is_zero_u16(n: &u16) -> bool {
    *n == 0
}

#[derive(Clone, Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub(super) struct Receipt {
    pub(super) input: u32,
    pub(super) output: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) cached: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) reasoning: Option<u32>,
    pub(super) estimated: bool,
    pub(super) duration: f32,
    pub(super) speed: f32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) ttft: Option<f32>,
    #[serde(skip_serializing_if = "is_zero_u16")]
    pub(super) rounds: u16,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) context_tokens: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) last_request: Option<Measurement>,
}

pub(super) fn human_tokens(tokens: u32) -> String {
    render::human(tokens)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CompactionPhase {
    Summarizing,
    Applying,
    Done { after_tokens: u32, after_pct: u64 },
}

#[derive(Clone, Debug)]
pub(super) struct CompactionBanner {
    trigger: super::compact::Trigger,
    before_tokens: u32,
    before_pct: u64,
    target_pct: u64,
    #[allow(dead_code)]
    input_limit: u32,
    cut_messages: usize,
    kept_messages: usize,
    part: usize,
    total_parts: usize,
    streamed_bytes: usize,
    phase: CompactionPhase,
    started: Instant,
}

impl CompactionBanner {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn start(
        trigger: super::compact::Trigger,
        before_tokens: u32,
        before_pct: u64,
        target_pct: u64,
        input_limit: u32,
        cut_messages: usize,
        kept_messages: usize,
        total_parts: usize,
    ) -> Self {
        Self {
            trigger,
            before_tokens,
            before_pct: before_pct.min(100),
            target_pct: target_pct.min(100),
            input_limit: input_limit.max(1),
            cut_messages,
            kept_messages,
            part: 1,
            total_parts: total_parts.max(1),
            streamed_bytes: 0,
            phase: CompactionPhase::Summarizing,
            started: Instant::now(),
        }
    }

    fn progress_fraction(&self) -> f32 {
        match self.phase {
            CompactionPhase::Done { .. } => 1.0,
            CompactionPhase::Applying => 0.96,
            CompactionPhase::Summarizing => {
                let total = self.total_parts.max(1) as f32;
                let done_parts = self.part.saturating_sub(1).min(self.total_parts) as f32;
                let elapsed = self.started.elapsed().as_secs_f32();
                let time_frac = 1.0 - (-elapsed / 6.0).exp();
                let stream_frac = 1.0 - (-(self.streamed_bytes as f32) / 1400.0).exp();
                let in_part = (0.28 * time_frac + 0.72 * stream_frac).clamp(0.06, 0.94);
                ((done_parts + in_part) / total * 0.92).clamp(0.05, 0.92)
            }
        }
    }
}

struct ChatTasksRendered {
    lines: Vec<Line>,
    toggle_span: Option<(usize, usize)>,
    open_span: Option<(usize, usize)>,
}

#[derive(Clone, Default)]
struct Stats {
    breakdown: Option<context::Breakdown>,
    last: LastRequest,
    request_extra_images: bool,
}

#[derive(Clone)]
struct Turn {
    started: Instant,
    input: u32,
    output: u32,
    cached: u32,
    reasoning: u32,
    rounds: u16,
    last_round_context: u32,
    model: Option<String>,
    estimated: bool,
    first: Option<Instant>,
    request_seconds: f32,
    writing: bool,
    mode: DialogMode,
}

#[derive(Clone, PartialEq, Eq)]
struct CacheKey {
    messages: usize,
    bytes: usize,
    summary_bytes: usize,
    reasoning_bytes: usize,
    receipts_sig: u64,
    op_sig: u64,
    reply_metrics: super::settings::ReplyMetricsMode,
    render_generation: u64,
    details_version: u64,
    commands_version: u64,
    session_key: u128,
    focused: Option<input::HitTarget>,
    width: usize,
}

struct Cache {
    key: CacheKey,
    rows: Vec<details::HistoryRow>,
    last_details: Option<super::events::OpKey>,
    last_summary: Option<super::events::OpKey>,
}

struct PendingCache {
    width: usize,
    len: usize,
    tail_hash: u64,
    lines: Vec<Line>,
}

fn hash_tail(text: &str) -> u64 {
    let bytes = text.as_bytes();
    let start = bytes.len().saturating_sub(128);
    let mut h: u64 = 0xcbf29ce484222325;
    for &b in &bytes[start..] {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum MessageAction {
    Edit(String),
    Delete,
    Fork,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum LiveModalRequest {
    MessageMenu(usize),
    QueueDraft,
    CloseBusyTab,
    AttachMenu,
    InspectChip(usize),
    DiffViewer(Option<usize>),
    OverviewContext { rel: Option<String>, is_dir: bool },
}

pub(super) enum LiveModalOutcome {
    None,
    MessageAction { index: usize, action: MessageAction },
    CloseActiveTab,
    Command(String),
}

pub(super) enum StreamControl {
    Continue,
    Stop,
    Command(String),
    OpenModal(LiveModalRequest),
}

pub(in crate::native) fn is_user_prompt(msg: &Message) -> bool {
    msg.role == "user" && !msg.summary && !msg.content.starts_with("Tool result")
}

fn last_user_prompt_index(history: &[Message]) -> Option<usize> {
    history.iter().rposition(is_user_prompt)
}

fn message_editable_text(msg: &Message) -> String {
    if let Some(body) = details::expandable_user_paste_body(msg) {
        return body.to_owned();
    }
    msg.display.as_deref().unwrap_or(&msg.content).to_owned()
}

#[derive(Debug, PartialEq)]
pub(super) enum QuestionOutcome {
    Answer(serde_json::Value),
    Switch(super::tabs::TabCommand),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ReviewOutcome {
    Confirm,
    ConfirmAlways,
    DeclineStep,
    StopTurn,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::native) enum ConflictAction {
    Compare,
    Refresh,
    Cancel,
    StopTurn,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::native) enum BusyCdAction {
    Stop,
    Wait,
    NewTab,
    Cancel,
}

#[derive(Default)]
struct EscapeGate {
    since: Option<Instant>,
    held: bool,
}

impl EscapeGate {
    fn active(&self, now: Instant) -> bool {
        self.since
            .is_some_and(|start| now.saturating_duration_since(start) < Duration::from_secs(7))
    }

    fn press(&mut self, now: Instant, release_events: bool) -> bool {
        if release_events && self.held {
            return false;
        }
        self.held = release_events;
        let stop = self.active(now);
        self.since = (!stop).then_some(now);
        stop
    }
}

#[cfg(test)]
fn tab_mark(conflict: bool, asking: bool, busy: bool, done: bool, phase: u64) -> &'static str {
    tab_mark_for(conflict, asking, busy, done, phase, true)
}

fn tab_mark_for(
    conflict: bool,
    asking: bool,
    busy: bool,
    done: bool,
    phase: u64,
    animated: bool,
) -> &'static str {
    const FRAMES: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
    if conflict {
        "!"
    } else if asking {
        "?"
    } else if busy {
        if animated {
            FRAMES[(phase % 10) as usize]
        } else {
            "•"
        }
    } else if done {
        "✓"
    } else {
        " "
    }
}

#[test]
fn tab_indicators_keep_one_column_and_prioritize_decisions() {
    for tick in 0..10 {
        let mark = tab_mark(false, false, true, false, tick);
        assert_eq!(mark.width(), 1);
        assert_ne!(mark, tab_mark(false, false, true, false, tick + 1));
        assert_eq!(tab_mark_for(false, false, true, false, tick, false), "•");
        assert_eq!(tab_mark(false, true, true, false, tick), "?");
        assert_eq!(tab_mark(true, true, true, false, tick), "!");
    }
    assert_eq!(tab_mark(false, false, false, true, 0), "✓");
    assert_eq!(tab_mark(false, false, false, false, 0), " ");
}

fn newline_key(key: KeyEvent) -> bool {
    key.code == KeyCode::Enter
        && key
            .modifiers
            .intersects(KeyModifiers::SHIFT | KeyModifiers::CONTROL)
        || key.code == KeyCode::Char('j') && key.modifiers == KeyModifiers::CONTROL
}

#[derive(Default)]
enum Notice {
    #[default]
    Empty,
    Text(String),
    Localized {
        ru: &'static str,
        en: &'static str,
    },
}

impl Notice {
    fn text(&self) -> &str {
        if let Self::Localized { ru, en } = self {
            crate::language::translate(ru, en)
        } else {
            self.text_in(crate::language::english())
        }
    }

    fn text_in(&self, english: bool) -> &str {
        match self {
            Self::Empty => "",
            Self::Text(text) => text,
            Self::Localized { ru, en } => {
                if english {
                    en
                } else {
                    ru
                }
            }
        }
    }

    #[cfg(test)]
    fn is_empty(&self) -> bool {
        self.text().is_empty()
    }

    fn clear(&mut self) {
        *self = Self::Empty;
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::native) enum MentionKind {
    Skill,
    Tool,
    McpTool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::native) struct MentionSource {
    pub kind: MentionKind,
    pub name: String,
    pub description: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum MenuKind {
    Skill(String),
    Tool(String),
    McpTool(String),
    File,
}

#[derive(Clone, Debug)]
struct MenuItem {
    key: String,
    badge: String,
    detail: String,
    kind: MenuKind,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::native) enum QueueTiming {
    #[default]
    AfterTurn,
    AfterStep,
}

/// Temporarily attached to `Screen` while a live modal/drawer is open during an active turn
/// so `read_panel_event` and `poll_sessions_drawer` keep draining deltas and redrawing the chat
/// behind the modal without losing any `runtime::Envelope`.
pub(in crate::native) struct LiveModalStream {
    pub op_key: super::events::OpKey,
    pub rx: Option<std::sync::mpsc::Receiver<super::runtime::Envelope>>,
    pub buffered: Vec<super::runtime::Envelope>,
    pub history: Vec<Message>,
    pub output: String,
    pub reasoning: String,
    pub tool_label: Option<String>,
    pub model: String,
    pub directory: std::path::PathBuf,
    pub finished: bool,
    pub final_drawn: bool,
    pub last_draw: Instant,
}

pub struct Screen {
    draft: Draft,
    submitted_draft: Option<Draft>,
    saved_draft: Option<Draft>,
    notice: Notice,
    probe_status: Option<String>,
    compaction: Option<CompactionBanner>,
    scroll: usize,
    scroll_anchor: Option<(usize, usize)>,
    details: details::Details,
    commands: std::collections::HashMap<super::events::OpKey, details::CommandStream>,
    commands_version: u64,
    session_key: u128,
    history_actions: Vec<input::HitTarget>,
    history_focus: Option<input::HitTarget>,
    last_details_key: Option<super::events::OpKey>,
    last_summary_key: Option<super::events::OpKey>,
    live_reasoning_open: bool,
    live_reasoning_active: bool,
    live_reasoning_rows: Option<(usize, usize)>,
    last_left_click: Option<(Instant, u16, u16)>,
    last_paste: Option<(Instant, usize)>,
    queued: Option<Draft>,
    queued_timing: QueueTiming,
    submit_queued: bool,
    deferred: Option<String>,
    pub(super) active_tool: Option<String>,
    stream_tool: Option<String>,
    task_epoch: Instant,
    task_tick: u128,
    task_rows: Vec<overview::TaskAnimRow>,
    activity_row: Option<(usize, usize, usize)>,
    submitted: Vec<Draft>,
    nav: Option<usize>,
    selected: usize,
    menu_closed: bool,
    armed: bool,
    diagnose: bool,
    planning: bool,
    header_hidden: bool,
    escape: EscapeGate,
    #[cfg(unix)]
    enhanced_keys: bool,
    theme: theme::Theme,
    appearance: Option<super::appearance::Appearance>,
    custom_locale: bool,
    tick: usize,
    turn: Option<Turn>,
    stats: Stats,
    status: Option<status::View>,
    hints: status::HintFrame,
    cache: Option<Cache>,
    render_generation: u64,
    pending_cache: Option<PendingCache>,
    context_limit: u32,
    input_limit: u32,
    output_limit: u32,
    input_estimate: Option<u32>,
    actual_context_tokens: Option<u32>,
    reasoning: super::Reasoning,
    background: Vec<u8>,
    desktop_active: bool,
    panel_frame: Option<PanelFrame>,
    viewport: Option<Viewport>,
    selection: Option<Selection>,
    layout: layout::Layout,
    hits: input::HitMap,
    focus: input::Focus,
    picker: picker::Picker,
    pending_questions: Option<(super::questions::Questions, bool)>,
    overview_wanted: bool,
    overview_mcp_open: bool,
    overview: overview::OverviewData,
    sessions_drawer: Option<sessions::DrawerState>,
    left_rail_width: u16,
    right_rail_override: Option<u16>,
    overview_before_sessions: Option<bool>,
    pending_message_action: Option<(usize, MessageAction)>,
    workspace_fold: overview::WorkspaceFold,
    chat_tasks_expanded: Option<bool>,
    explorer_root: std::path::PathBuf,
    explorer_expanded: std::collections::BTreeSet<String>,
    explorer_dirty: bool,
    mentions: Vec<MentionSource>,
    change_log: super::changes::ChangeLog,
    draft_layout: Option<(u16, u16, super::draft::InlineLayout)>,
    caret_pos: (u16, u16),
    frame_out: Vec<u8>,
    last_model: String,
    last_streaming: bool,
    last_start_screen: bool,
    start_hero_y: Option<usize>,
    start_info: start::StartInfo,
    available_update: Option<String>,
    update_rx: Option<std::sync::mpsc::Receiver<Option<String>>>,
    git_branch_cache: Option<(std::path::PathBuf, Option<String>)>,
    header_rect: Option<layout::Rect>,
    logo_rect: Option<(usize, usize, bool)>,
    logo_clock: Instant,
    logo_phase: u64,
    logo_was_active: bool,
    permission_mode: super::permissions::Mode,
    default_permission_mode: super::permissions::Mode,
    default_permission_dirty: bool,
    reply_metrics: super::settings::ReplyMetricsMode,
    animations: super::settings::AnimationMode,
    animations_forced_off: bool,
    dialog_mode: DialogMode,
    recovery: bool,
    temporary: bool,
    approval_card: bool,
    tab_bar: Vec<super::tabs::TabBarItem>,
    pub(super) resume_bg_poll: bool,
    tab_clock: Instant,
    tab_phase: u64,
    tab_marquee: bool,
    tab_marquee_epoch: Instant,
    tab_marquee_tick: u128,
    tab_bar_has_closed: bool,
    tab_bar_scroll: usize,
    tab_bar_last_active: usize,
    tab_bar_manual_scroll: bool,
    has_background_turns: bool,
    hovered_id: Option<u64>,
    hovered_user_msg: Option<usize>,
    panel_hover: Option<PanelTarget>,
    live_modal_stream: Option<LiveModalStream>,
    background_only: bool,
    background_dirty: bool,
    headless: Option<super::headless::Headless>,
}

/// Per-tab UI state extracted when switching between tabs (kept strictly in memory).
pub(in crate::native) struct TabUiState {
    pub draft: Draft,
    submitted_draft: Option<Draft>,
    pub saved_draft: Option<Draft>,
    pub queued: Option<Draft>,
    pub queued_timing: QueueTiming,
    pub submit_queued: bool,
    deferred: Option<String>,
    submitted: Vec<Draft>,
    nav: Option<usize>,
    selected: usize,
    menu_closed: bool,
    picker: picker::Picker,
    pub pending_questions: Option<(super::questions::Questions, bool)>,
    scroll: usize,
    scroll_anchor: Option<(usize, usize)>,
    details: details::Details,
    commands: std::collections::HashMap<super::events::OpKey, details::CommandStream>,
    history_focus: Option<input::HitTarget>,
    pub(in crate::native) permission_mode: super::permissions::Mode,
    pub dialog_mode: DialogMode,
    reasoning: crate::native::Reasoning,
    stats: Stats,
    turn: Option<Turn>,
    change_log: super::changes::ChangeLog,
    notice: Notice,
    session_key: u128,
    context_limit: u32,
    input_limit: u32,
    output_limit: u32,
    input_estimate: Option<u32>,
    actual_context_tokens: Option<u32>,
    cache: Option<Cache>,
    temporary: bool,
}

impl TabUiState {
    pub(in crate::native) fn stop_background(&mut self, key: super::events::OpKey) {
        self.fail_background(key);
        self.turn = None;
        self.pending_questions = None;
        self.submit_queued = false;
        self.queued_timing = QueueTiming::AfterTurn;
        if let Some(queued) = self.queued.take() {
            self.draft.prepend_queued(queued);
        }
    }

    pub(in crate::native) fn fresh(session_key: u128) -> Self {
        Self {
            draft: Draft::default(),
            submitted_draft: None,
            saved_draft: None,
            queued: None,
            queued_timing: QueueTiming::AfterTurn,
            submit_queued: false,
            deferred: None,
            submitted: Vec::new(),
            nav: None,
            selected: 0,
            menu_closed: false,
            picker: picker::Picker::default(),
            pending_questions: None,
            scroll: 0,
            scroll_anchor: None,
            details: details::Details::default(),
            commands: std::collections::HashMap::new(),
            history_focus: None,
            permission_mode: Default::default(),
            dialog_mode: DialogMode::Agent,
            reasoning: crate::native::Reasoning::Off,
            stats: Stats::default(),
            turn: None,
            change_log: super::changes::ChangeLog::default(),
            notice: Notice::default(),
            session_key,
            context_limit: CTX_TOKENS,
            input_limit: CTX_TOKENS.saturating_sub(4096),
            output_limit: 4096,
            input_estimate: None,
            actual_context_tokens: None,
            cache: None,
            temporary: false,
        }
    }
}

pub(in crate::native) fn sanitize_text(text: &str) -> String {
    render::sanitize(text)
}

impl Screen {
    pub fn open() -> Result<Self> {
        install_terminal_panic_hook();
        terminal::enable_raw_mode()?;
        let screen = Self::new(None);
        if let Err(error) = enter() {
            restore_terminal();
            return Err(error.into());
        }
        #[cfg(unix)]
        let screen = {
            use crossterm::event::{
                KeyboardEnhancementFlags as Flags, PushKeyboardEnhancementFlags,
            };
            let mut screen = screen;
            screen.enhanced_keys = terminal::supports_keyboard_enhancement().unwrap_or(false)
                && execute!(
                    io::stdout(),
                    PushKeyboardEnhancementFlags(
                        Flags::DISAMBIGUATE_ESCAPE_CODES
                            | Flags::REPORT_EVENT_TYPES
                            | Flags::REPORT_ALL_KEYS_AS_ESCAPE_CODES
                    )
                )
                .is_ok();
            screen
        };
        Ok(screen)
    }

    /// A screen that never touches the terminal; see `super::headless`.
    pub(super) fn headless(task: String) -> Self {
        Self::new(Some(super::headless::Headless::new(task)))
    }

    pub(super) fn is_headless(&self) -> bool {
        self.headless.is_some()
    }

    /// Prints the final reply of a headless run, or returns why it failed.
    pub(super) fn finish_headless(&mut self) -> Result<()> {
        match &mut self.headless {
            Some(headless) => headless.finish(),
            None => Ok(()),
        }
    }

    fn new(headless: Option<super::headless::Headless>) -> Self {
        Self {
            draft: Draft::default(),
            submitted_draft: None,
            saved_draft: None,
            notice: Notice::default(),
            probe_status: None,
            compaction: None,
            scroll: 0,
            scroll_anchor: None,
            details: details::Details::default(),
            commands: std::collections::HashMap::new(),
            commands_version: 0,
            session_key: 1,
            history_actions: Vec::new(),
            history_focus: None,
            last_details_key: None,
            last_summary_key: None,
            live_reasoning_open: true,
            live_reasoning_active: false,
            live_reasoning_rows: None,
            last_left_click: None,
            last_paste: None,
            queued: None,
            queued_timing: QueueTiming::AfterTurn,
            submit_queued: false,
            deferred: None,
            submitted: Vec::new(),
            nav: None,
            selected: 0,
            menu_closed: false,
            armed: false,
            diagnose: false,
            planning: false,
            header_hidden: true,
            escape: EscapeGate::default(),
            #[cfg(unix)]
            enhanced_keys: false,
            theme: theme::Theme::Neutral,
            appearance: None,
            custom_locale: false,
            tick: 0,
            turn: None,
            stats: Stats::default(),
            status: None,
            hints: Default::default(),
            cache: None,
            render_generation: 0,
            pending_cache: None,
            context_limit: CTX_TOKENS,
            input_limit: CTX_TOKENS.saturating_sub(4096),
            output_limit: 4096,
            input_estimate: None,
            actual_context_tokens: None,
            reasoning: crate::native::Reasoning::Off,
            background: Vec::new(),
            desktop_active: false,
            panel_frame: None,
            viewport: None,
            selection: None,
            layout: layout::Layout::default(),
            hits: input::HitMap::default(),
            focus: input::Focus::Editor,
            picker: picker::Picker::default(),
            pending_questions: None,
            overview_wanted: true,
            overview_mcp_open: false,
            overview: overview::OverviewData::default(),
            sessions_drawer: None,
            left_rail_width: 0,
            right_rail_override: None,
            overview_before_sessions: None,
            pending_message_action: None,
            workspace_fold: overview::WorkspaceFold::Auto,
            chat_tasks_expanded: None,
            explorer_root: std::path::PathBuf::new(),
            explorer_expanded: std::collections::BTreeSet::new(),
            explorer_dirty: true,
            mentions: Vec::new(),
            change_log: crate::native::changes::ChangeLog::default(),
            draft_layout: None,
            caret_pos: (0, 0),
            frame_out: Vec::new(),
            last_model: String::new(),
            last_streaming: false,
            last_start_screen: false,
            start_hero_y: None,
            start_info: start::StartInfo::default(),
            available_update: None,
            update_rx: None,
            git_branch_cache: None,
            active_tool: None,
            stream_tool: None,
            task_epoch: Instant::now(),
            task_tick: 0,
            task_rows: Vec::new(),
            activity_row: None,
            header_rect: None,
            logo_rect: None,
            logo_clock: Instant::now(),
            logo_phase: 0,
            logo_was_active: false,
            permission_mode: Default::default(),
            default_permission_mode: Default::default(),
            default_permission_dirty: false,
            reply_metrics: Default::default(),
            animations: Default::default(),
            animations_forced_off: false,
            dialog_mode: DialogMode::Agent,
            recovery: false,
            temporary: false,
            approval_card: false,
            tab_bar: Vec::new(),
            resume_bg_poll: false,
            tab_clock: Instant::now(),
            tab_phase: 0,
            tab_marquee: false,
            tab_marquee_epoch: Instant::now(),
            tab_marquee_tick: 0,
            tab_bar_has_closed: false,
            tab_bar_scroll: 0,
            tab_bar_last_active: 0,
            tab_bar_manual_scroll: false,
            has_background_turns: false,
            hovered_id: None,
            hovered_user_msg: None,
            panel_hover: None,
            live_modal_stream: None,
            background_only: false,
            background_dirty: false,
            headless,
        }
    }

    fn is_hovered(&self, id: u64) -> bool {
        self.hovered_id == Some(id)
    }

    pub(super) fn update_panel_hover(&mut self, panel: &Panel, col: u16, row: u16) -> bool {
        if col == u16::MAX && row == u16::MAX {
            return false;
        }
        let next = match panel.classify(col, row) {
            PanelTarget::Close => Some(PanelTarget::Close),
            PanelTarget::FooterAction => Some(PanelTarget::FooterAction),
            PanelTarget::Row(r) => Some(PanelTarget::Row(r)),
            PanelTarget::Outside | PanelTarget::Frame => None,
        };
        if next != self.panel_hover {
            self.panel_hover = next;
            true
        } else {
            false
        }
    }

    pub(in crate::native) fn attach_live_modal_stream(&mut self, stream: LiveModalStream) {
        self.live_modal_stream = Some(stream);
    }

    pub(in crate::native) fn detach_live_modal_stream(&mut self) -> Option<LiveModalStream> {
        self.background_dirty = false;
        self.live_modal_stream.take()
    }

    pub(in crate::native) fn pump_live_modal_stream(&mut self) -> Result<bool> {
        let Some(mut tap) = self.live_modal_stream.take() else {
            return Ok(false);
        };
        let mut received = 0usize;
        if let Some(rx) = &tap.rx {
            while received < super::runtime::EVENT_BATCH_LIMIT {
                match rx.try_recv() {
                    Ok(env) => {
                        received += 1;
                        if env.key == tap.op_key {
                            match &env.payload {
                                super::runtime::Payload::Delta(
                                    super::provider::Delta::Content(text),
                                ) => {
                                    if !text.is_empty() {
                                        tap.output.push_str(text);
                                        tap.tool_label = None;
                                    }
                                }
                                super::runtime::Payload::Delta(
                                    super::provider::Delta::Reasoning(text),
                                ) => {
                                    if !text.is_empty() {
                                        tap.reasoning.push_str(text);
                                        const MAX_LIVE_REASONING: usize = 24 * 1024;
                                        const KEEP_LIVE_REASONING: usize = 16 * 1024;
                                        if tap.reasoning.len() > MAX_LIVE_REASONING {
                                            let mut cut = tap.reasoning.len() - KEEP_LIVE_REASONING;
                                            while cut < tap.reasoning.len()
                                                && !tap.reasoning.is_char_boundary(cut)
                                            {
                                                cut += 1;
                                            }
                                            tap.reasoning.drain(..cut);
                                        }
                                    }
                                }
                                super::runtime::Payload::Delta(
                                    super::provider::Delta::ToolStream { name, bytes },
                                ) => {
                                    tap.tool_label =
                                        Some(super::runtime::tool_stream_label(name, *bytes));
                                }
                                super::runtime::Payload::ToolPhase(label) => {
                                    tap.tool_label = Some(label.clone());
                                }
                                super::runtime::Payload::RequestDone(_)
                                | super::runtime::Payload::RequestError { .. }
                                | super::runtime::Payload::Cancelled => {
                                    tap.finished = true;
                                }
                                _ => {}
                            }
                        }
                        tap.buffered.push(env);
                    }
                    Err(_) => break,
                }
            }
        }
        let timer_tick = tap.last_draw.elapsed() >= Duration::from_millis(100);
        let should_draw = if received > 0 {
            true
        } else if tap.finished {
            !tap.final_drawn || (timer_tick && (self.has_background_turns || self.turn.is_some()))
        } else {
            timer_tick
        };
        if !should_draw {
            self.live_modal_stream = Some(tap);
            return Ok(false);
        }
        tap.last_draw = Instant::now();
        if tap.finished {
            tap.final_drawn = true;
        }
        self.set_stream_tool(tap.tool_label.as_deref());
        self.track(&tap.output, &tap.reasoning);
        let prev_bg_only = self.background_only;
        self.background_only = true;
        let draw_res = self.draw(
            &tap.history,
            Some((&tap.output, &tap.reasoning)),
            &tap.model,
            &tap.directory,
        );
        self.background_only = prev_bg_only;
        self.live_modal_stream = Some(tap);
        draw_res?;
        self.background_dirty = true;
        Ok(true)
    }

    pub(super) fn read_panel_event(&mut self, panel: &Panel) -> io::Result<Event> {
        let mut last_pump = Instant::now();
        loop {
            let live_active = self.live_modal_stream.is_some();
            if live_active {
                let wait = Duration::from_millis(80).saturating_sub(last_pump.elapsed());
                if wait.is_zero() || !poll_terminal_event(wait)? {
                    last_pump = Instant::now();
                    if self.pump_live_modal_stream().unwrap_or(false) {
                        return Ok(Event::Mouse(MouseEvent {
                            kind: MouseEventKind::Moved,
                            column: u16::MAX,
                            row: u16::MAX,
                            modifiers: KeyModifiers::NONE,
                        }));
                    }
                    if !poll_terminal_event(Duration::ZERO)? {
                        continue;
                    }
                }
            }
            let ev = read_terminal_event()?;
            if ignored_event(&ev) {
                continue;
            }
            if let Event::Mouse(MouseEvent {
                kind: MouseEventKind::Moved,
                column,
                row,
                ..
            }) = ev
            {
                if self.update_panel_hover(panel, column, row) {
                    return Ok(ev);
                }
                continue;
            }
            // Windows terminals often report Ctrl+V / Shift+Insert as key events
            // rather than bracketed paste. Convert them into Event::Paste inside
            // dialogs (keeping image-first clipboard paste in the chat composer).
            #[cfg(windows)]
            if is_paste_key(&ev)
                && let Ok(Some(text)) = selection::paste()
            {
                return Ok(Event::Paste(text));
            }
            return Ok(ev);
        }
    }

    fn update_hover(&mut self, col: u16, row: u16) -> bool {
        let next = self.hits.hit(col, row).map(|(id, _, _)| id);
        let next_user_msg = if self.selection.is_some()
            || self.picker.open
            || self.status.is_some()
            || self.sessions_drawer.is_some()
            || matches!(self.pending_questions, Some((_, false)))
        {
            None
        } else if let Some(view) = &self.viewport {
            let r = usize::from(row);
            let c = usize::from(col);
            if r >= view.top
                && r < view.top + view.rows.len()
                && c >= view.left
                && c < view.left + view.width
            {
                let abs_idx = view.start + (r - view.top);
                self.cache
                    .as_ref()
                    .and_then(|cache| cache.rows.get(abs_idx))
                    .filter(|hist_row| hist_row.is_user && !hist_row.line.is_blank())
                    .map(|hist_row| hist_row.message_id)
            } else {
                None
            }
        } else {
            None
        };
        if next != self.hovered_id || next_user_msg != self.hovered_user_msg {
            self.hovered_id = next;
            self.hovered_user_msg = next_user_msg;
            true
        } else {
            false
        }
    }

    pub(in crate::native) fn prune_user_pastes(&mut self, max_len: usize) {
        self.details.prune_user_pastes(max_len);
    }

    pub(in crate::native) fn sync_tabs(
        &mut self,
        items: Vec<super::tabs::TabBarItem>,
        has_closed: bool,
    ) {
        let active = items.iter().position(|t| t.active).unwrap_or(0);
        let titles_changed = active != self.tab_bar_last_active
            || items.len() != self.tab_bar.len()
            || self
                .tab_bar
                .iter()
                .zip(&items)
                .any(|(old, new)| old.title != new.title || old.queued != new.queued);
        if active != self.tab_bar_last_active || items.len() != self.tab_bar.len() {
            self.tab_bar_manual_scroll = false;
            self.tab_bar_last_active = active;
        }
        if titles_changed {
            self.tab_marquee_epoch = Instant::now();
            self.tab_marquee_tick = 0;
        }
        if !self.tab_bar.iter().any(|t| t.busy) && items.iter().any(|t| t.busy) {
            self.tab_clock = Instant::now();
        }
        self.tab_bar = items;
        self.tab_bar_has_closed = has_closed;
    }

    pub(in crate::native) fn set_temporary(&mut self, temporary: bool) {
        self.temporary = temporary;
    }

    pub(in crate::native) fn sync_mentions(&mut self, mentions: Vec<MentionSource>) {
        self.mentions = mentions;
    }

    pub(in crate::native) fn set_session_key(&mut self, key: u128) {
        self.session_key = key;
    }

    pub(in crate::native) fn take_tab_ui(&mut self) -> TabUiState {
        TabUiState {
            draft: std::mem::take(&mut self.draft),
            submitted_draft: self.submitted_draft.take(),
            saved_draft: self.saved_draft.take(),
            queued: self.queued.take(),
            queued_timing: std::mem::take(&mut self.queued_timing),
            submit_queued: std::mem::take(&mut self.submit_queued),
            deferred: self.deferred.take(),
            submitted: std::mem::take(&mut self.submitted),
            nav: self.nav.take(),
            selected: std::mem::take(&mut self.selected),
            menu_closed: std::mem::take(&mut self.menu_closed),
            picker: std::mem::take(&mut self.picker),
            pending_questions: self.pending_questions.take(),
            scroll: std::mem::take(&mut self.scroll),
            scroll_anchor: self.scroll_anchor.take(),
            details: std::mem::take(&mut self.details),
            commands: std::mem::take(&mut self.commands),
            history_focus: self.history_focus.take(),
            permission_mode: std::mem::take(&mut self.permission_mode),
            dialog_mode: self.dialog_mode,
            reasoning: self.reasoning,
            stats: std::mem::take(&mut self.stats),
            turn: self.turn.take(),
            change_log: std::mem::take(&mut self.change_log),
            notice: std::mem::take(&mut self.notice),
            session_key: self.session_key,
            context_limit: self.context_limit,
            input_limit: self.input_limit,
            output_limit: self.output_limit,
            input_estimate: self.input_estimate.take(),
            actual_context_tokens: self.actual_context_tokens.take(),
            cache: self.cache.take(),
            temporary: self.temporary,
        }
    }

    pub(in crate::native) fn load_tab_ui(&mut self, ui: TabUiState) {
        self.draft = ui.draft;
        self.submitted_draft = ui.submitted_draft;
        self.saved_draft = ui.saved_draft;
        self.queued = ui.queued;
        self.queued_timing = ui.queued_timing;
        self.submit_queued = ui.submit_queued;
        self.deferred = ui.deferred;
        self.task_epoch = Instant::now();
        self.submitted = ui.submitted;
        self.nav = ui.nav;
        self.selected = ui.selected;
        self.menu_closed = ui.menu_closed;
        self.picker = ui.picker;
        self.pending_questions = ui.pending_questions;
        self.scroll = ui.scroll;
        self.scroll_anchor = ui.scroll_anchor;
        self.details = ui.details;
        self.commands = ui.commands;
        self.commands_version = self.commands_version.wrapping_add(1);
        self.history_focus = ui.history_focus;
        self.permission_mode = ui.permission_mode;
        if !self.recovery {
            self.dialog_mode = ui.dialog_mode;
        }
        self.reasoning = ui.reasoning;
        self.stats = ui.stats;
        self.change_log = ui.change_log;
        self.notice = ui.notice;
        self.session_key = ui.session_key;
        self.context_limit = ui.context_limit;
        self.input_limit = ui.input_limit;
        self.output_limit = ui.output_limit;
        self.input_estimate = ui.input_estimate;
        self.actual_context_tokens = ui.actual_context_tokens;
        self.temporary = ui.temporary || self.recovery;
        self.turn = ui.turn;
        self.status = None;
        self.hints = Default::default();
        self.probe_status = None;
        self.history_actions.clear();
        self.last_details_key = None;
        self.last_summary_key = None;
        self.armed = false;
        self.cache = ui.cache;
        self.pending_cache = None;
        self.selection = None;
        self.viewport = None;
        self.panel_frame = None;
        self.hovered_id = None;
        self.hovered_user_msg = None;
        self.panel_hover = None;
        self.background.clear();
        self.hits.invalidate();
    }

    pub(in crate::native) fn confirm_close_busy_tab(&mut self) -> Result<bool> {
        let was_approval = std::mem::replace(&mut self.approval_card, true);
        let options = [
            tr!("Остановить", "Stop").into(),
            tr!("Вернуться", "Go back").into(),
        ];
        let picked = self.choose(
            tr!("Остановить активный запрос?", "Stop active request?"),
            &options,
        );
        self.approval_card = was_approval;
        Ok(picked? == Some(0))
    }

    pub(in crate::native) fn resolve_conflict(
        &mut self,
        conflict: &super::writes::Conflict,
    ) -> Result<ConflictAction> {
        if let Some(headless) = &self.headless {
            headless.declined(&conflict.to_string());
            return Ok(ConflictAction::Cancel);
        }
        let was_approval = std::mem::replace(&mut self.approval_card, true);
        let title = trf!(
            "Конфликт версий · {}",
            "Version conflict · {}",
            conflict.path.display()
        );
        let options = [
            tr!("Сравнить", "Compare").into(),
            tr!("Обновить правку", "Refresh edit").into(),
            tr!("Отменить", "Cancel").into(),
        ];
        let picked = self.choose(&title, &options);
        self.approval_card = was_approval;
        Ok(match picked? {
            Some(0) => ConflictAction::Compare,
            Some(1) => ConflictAction::Refresh,
            Some(2) => ConflictAction::Cancel,
            _ => ConflictAction::StopTurn,
        })
    }

    pub(in crate::native) fn busy_cd_menu(&mut self, target: &Path) -> Result<BusyCdAction> {
        if self.headless.is_some() {
            return Ok(BusyCdAction::Cancel);
        }
        let was_approval = std::mem::replace(&mut self.approval_card, true);
        let title = trf!(
            "Сменить папку во время работы? · {}",
            "Change folder while busy? · {}",
            crate::folders::display(target)
        );
        let options = [
            tr!(
                "Остановить работу и сменить папку",
                "Stop work and change folder"
            )
            .into(),
            tr!(
                "Дождаться завершения и сменить папку",
                "Wait for completion and change folder"
            )
            .into(),
            tr!("Открыть в новой вкладке", "Open in a new tab").into(),
            tr!("Отменить", "Cancel").into(),
        ];
        let picked = self.choose(&title, &options);
        self.approval_card = was_approval;
        Ok(match picked? {
            Some(0) => BusyCdAction::Stop,
            Some(1) => BusyCdAction::Wait,
            Some(2) => BusyCdAction::NewTab,
            _ => BusyCdAction::Cancel,
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub(in crate::native) fn wait_for_write_lease(
        &mut self,
        history: &[Message],
        model: &str,
        directory: &Path,
        writes: &super::writes::Writes,
        scope: super::writes::Scope,
        cancel: &std::sync::atomic::AtomicBool,
    ) -> Result<Option<super::writes::Lease>> {
        if let Some(lease) = writes.try_exclusive(scope.clone())? {
            return Ok(Some(lease));
        }
        if self.headless.is_some() {
            while !cancel.load(std::sync::atomic::Ordering::Relaxed) {
                if let Some(lease) = writes.try_exclusive(scope.clone())? {
                    return Ok(Some(lease));
                }
                std::thread::sleep(Duration::from_millis(25));
            }
            return Ok(None);
        }
        let started = Instant::now();
        let mut shown = false;
        let status = tr!(
            "Ожидаю освобождения области записи · Esc — отменить",
            "Waiting for write scope · Esc to cancel"
        )
        .to_owned();
        loop {
            if cancel.load(std::sync::atomic::Ordering::Relaxed) {
                self.probe_status = None;
                return Ok(None);
            }
            if let Some(lease) = writes.try_exclusive(scope.clone())? {
                self.probe_status = None;
                if shown {
                    self.draw(history, None, model, directory)?;
                }
                return Ok(Some(lease));
            }
            if !shown && started.elapsed() >= Duration::from_millis(super::events::PROBE_SHOW_MS) {
                shown = true;
                self.probe_status = Some(status.clone());
                self.draw(history, None, model, directory)?;
            }
            if !poll_terminal_event(Duration::from_millis(25))? {
                continue;
            }
            let ev = read_terminal_event()?;
            if ignored_event(&ev) {
                continue;
            }
            match ev {
                Event::Key(key) if key.kind != KeyEventKind::Release => {
                    let key = normalize_key(key);
                    if key.code == KeyCode::Esc
                        || (key.code == KeyCode::Char('c')
                            && key.modifiers == KeyModifiers::CONTROL)
                    {
                        cancel.store(true, std::sync::atomic::Ordering::Relaxed);
                        self.probe_status = None;
                        self.draw(history, None, model, directory)?;
                        return Ok(None);
                    }
                }
                Event::Resize(_, _) => {
                    self.hits.invalidate();
                    if shown {
                        self.draw(history, None, model, directory)?;
                    }
                }
                _ => {}
            }
        }
    }

    pub(in crate::native) fn set_background_active(&mut self, active: bool) {
        self.has_background_turns = active;
    }

    pub(in crate::native) fn set_start_info(&mut self, info: start::StartInfo) {
        self.start_info = info;
    }

    pub(in crate::native) fn set_available_update(&mut self, version: Option<String>) {
        self.available_update = version;
    }

    pub(in crate::native) fn attach_update_check(
        &mut self,
        rx: std::sync::mpsc::Receiver<Option<String>>,
    ) {
        self.update_rx = Some(rx);
    }

    fn poll_update_check(&mut self) -> bool {
        let Some(rx) = &self.update_rx else {
            return false;
        };
        match rx.try_recv() {
            Ok(ver) => {
                self.update_rx = None;
                if self.available_update != ver {
                    self.available_update = ver;
                    return true;
                }
                false
            }
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                self.update_rx = None;
                false
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => false,
        }
    }

    fn cached_git_branch(&mut self, directory: &Path) -> Option<String> {
        let branch = start::cached_git_branch(directory);
        self.git_branch_cache = Some((directory.to_path_buf(), branch.clone()));
        branch
    }

    pub(super) fn confirm_clear_conversation(&mut self) -> Result<bool> {
        let options = [
            tr!("Отмена", "Cancel").into(),
            tr!("Очистить историю и план", "Clear history and plan").into(),
        ];
        Ok(self.choose(tr!("Очистить диалог?", "Clear conversation?"), &options)? == Some(1))
    }

    fn queue_current_draft(&mut self) -> Result<()> {
        let timing = if let Some(old) = &self.queued {
            let preview = clip(&sanitize_text(&old.plain()), 40);
            let title = trf!(
                "Заменить сообщение в очереди? · {preview}",
                "Replace queued message? · {preview}"
            );
            let options = [
                tr!("Оставить оба как есть", "Keep both as they are").into(),
                tr!("Заменить (в очередь)", "Replace (after turn)").into(),
                tr!("Заменить (сразу после шага)", "Replace (after step)").into(),
            ];
            let was_approval = std::mem::replace(&mut self.approval_card, true);
            let picked = self.choose(&title, &options);
            self.approval_card = was_approval;
            match picked? {
                Some(1) => Some(QueueTiming::AfterTurn),
                Some(2) => Some(QueueTiming::AfterStep),
                _ => None,
            }
        } else {
            let preview = clip(&sanitize_text(&self.draft.plain()), 48);
            let title = trf!(
                "Поставить в очередь? · {preview}",
                "Queue next message? · {preview}"
            );
            let options = [
                tr!("Поставить в очередь", "Queue message").into(),
                tr!(
                    "Отправить сразу после шага",
                    "Send right after current step"
                )
                .into(),
                tr!("Оставить в черновике", "Keep in draft").into(),
            ];
            let was_approval = std::mem::replace(&mut self.approval_card, true);
            let picked = self.choose(&title, &options);
            self.approval_card = was_approval;
            match picked? {
                Some(0) => Some(QueueTiming::AfterTurn),
                Some(1) => Some(QueueTiming::AfterStep),
                _ => None,
            }
        };
        if let Some(timing) = timing {
            self.queued = Some(std::mem::take(&mut self.draft));
            self.queued_timing = timing;
            self.submit_queued = false;
            // The clickable banner is the single source of queue status. A
            // separate notice could outlive a failed or background request.
            self.notice.clear();
        }
        Ok(())
    }

    pub(in crate::native) fn has_after_step_queued(&self) -> bool {
        self.queued.is_some() && self.queued_timing == QueueTiming::AfterStep
    }

    /// Arms a previously confirmed queued draft to submit on the next idle `input()` call.
    /// Unconfirmed draft text in the editor is never auto-submitted.
    pub(in crate::native) fn arm_queued_for_send(&mut self) {
        if self.queued.is_some() {
            self.submit_queued = true;
        }
    }

    /// Returns any queued message back into the draft without clobbering newer draft text.
    pub(in crate::native) fn return_queued_to_draft(&mut self) -> bool {
        self.submit_queued = false;
        self.queued_timing = QueueTiming::AfterTurn;
        let Some(queued) = self.queued.take() else {
            return false;
        };
        self.draft.prepend_queued(queued);
        true
    }

    fn scroll_tab_bar(&mut self, delta: isize) {
        if delta < 0 {
            self.tab_bar_scroll = self.tab_bar_scroll.saturating_sub(delta.unsigned_abs());
        } else {
            self.tab_bar_scroll = self.tab_bar_scroll.saturating_add(delta as usize);
        }
        self.tab_bar_manual_scroll = true;
    }

    pub(super) fn pick_directory(
        &mut self,
        directory: &Path,
        root: &Path,
        recent: &crate::recent::RecentFolders,
    ) -> Result<Option<std::path::PathBuf>> {
        if self.headless.is_some() {
            return Ok(None);
        }
        #[cfg(not(windows))]
        if std::env::var_os("TERM").as_deref() == Some(std::ffi::OsStr::new("dumb")) {
            self.leave()?;
            let picked = crate::folders::pick(directory, root, recent);
            terminal::enable_raw_mode()?;
            enter()?;
            self.cache = None;
            self.background.clear();
            self.panel_frame = None;
            self.panel_hover = None;
            self.viewport = None;
            self.selection = None;
            return picked;
        }
        #[cfg(windows)]
        let _ = crate::folders::pick
            as fn(
                &Path,
                &Path,
                &crate::recent::RecentFolders,
            ) -> Result<Option<std::path::PathBuf>>;

        enum FolderEntry {
            ChooseCurrent,
            Parent,
            Recent,
            EnterPath,
            CreateFolder,
            ToggleHidden,
            Child(std::ffi::OsString),
        }

        let mut current = directory
            .canonicalize()
            .unwrap_or_else(|_| directory.to_path_buf());
        let mut show_hidden = false;
        let mut selected = 0usize;
        let mut scroll = 0usize;
        let mut click = PanelClick::default();

        loop {
            let children = crate::folders::list_subdirs(&current, show_hidden).unwrap_or_default();
            let recent_list = recent.available(root);
            let mut entries: Vec<(String, FolderEntry)> = Vec::new();
            entries.push((
                tr!("✓  Выбрать эту папку", "✓  Choose this folder").into(),
                FolderEntry::ChooseCurrent,
            ));
            if current.parent().is_some() {
                entries.push((
                    tr!(".. На уровень выше", ".. Parent folder").into(),
                    FolderEntry::Parent,
                ));
            }
            if !recent_list.is_empty() {
                entries.push((
                    trf!(
                        "◷  Недавние папки ({})",
                        "◷  Recent folders ({})",
                        recent_list.len()
                    ),
                    FolderEntry::Recent,
                ));
            }
            entries.push((
                tr!("✎  Ввести путь вручную…", "✎  Enter path…").into(),
                FolderEntry::EnterPath,
            ));
            entries.push((
                tr!("+  Создать папку…", "+  New folder…").into(),
                FolderEntry::CreateFolder,
            ));
            entries.push((
                if show_hidden {
                    tr!("◌  Скрытые папки: показаны", "◌  Hidden folders: shown").into()
                } else {
                    tr!("◌  Скрытые папки: скрыты", "◌  Hidden folders: hidden").into()
                },
                FolderEntry::ToggleHidden,
            ));
            for child in children {
                let name = child.to_string_lossy();
                entries.push((format!("▸  {name}/"), FolderEntry::Child(child)));
            }
            selected = selected.min(entries.len().saturating_sub(1));
            let visible = self.panel_visible_cap()?;
            if selected < scroll {
                scroll = selected;
            } else if selected >= scroll + visible {
                scroll = selected + 1 - visible;
            }
            scroll = scroll.min(entries.len().saturating_sub(visible));

            let lines: Vec<Line> = entries
                .iter()
                .enumerate()
                .map(|(idx, (label, _))| {
                    let mut row = Line::new();
                    if idx == selected {
                        row.push(" › ", Style::brand().with_bg(render::CHIP_BG).bold());
                        row.push(label, Style::brand().with_bg(render::CHIP_BG).bold());
                    } else {
                        row.push("   ", Style::plain());
                        row.push(label, Style::fg(render::FG));
                    }
                    row
                })
                .collect();

            let path_display = crate::folders::display(&current);
            let title_budget = self.panel_inner_width()?.saturating_sub(16).max(12);
            let title = trf!(
                "Папка · {}",
                "Folder · {}",
                render::tail(&path_display, title_budget)
            );
            let panel = self.draw_panel(
                &title,
                tr!(
                    "↑↓ выбор · Enter открыть · Backspace вверх · Esc отмена",
                    "↑↓ select · Enter open · Backspace up · Esc cancel"
                ),
                &lines,
                scroll,
                None,
            )?;

            let mut activate: Option<usize> = None;
            match self.read_panel_event(&panel)? {
                Event::Key(key) if key.kind != KeyEventKind::Release => {
                    let key = normalize_key(key);
                    match key.code {
                        KeyCode::Esc => return Ok(None),
                        KeyCode::Char('c') if key.modifiers == KeyModifiers::CONTROL => {
                            return Ok(None);
                        }
                        KeyCode::Up => selected = selected.saturating_sub(1),
                        KeyCode::Down => {
                            selected = (selected + 1).min(entries.len().saturating_sub(1));
                        }
                        KeyCode::Home => selected = 0,
                        KeyCode::End => selected = entries.len().saturating_sub(1),
                        KeyCode::PageUp => {
                            selected = selected.saturating_sub(panel.visible.max(1));
                        }
                        KeyCode::PageDown => {
                            selected = (selected + panel.visible.max(1))
                                .min(entries.len().saturating_sub(1));
                        }
                        KeyCode::Backspace | KeyCode::Left => {
                            if let Some(parent) = current.parent() {
                                current = parent.to_path_buf();
                                selected = 0;
                                scroll = 0;
                            }
                        }
                        KeyCode::Enter => activate = Some(selected),
                        KeyCode::Right => {
                            if matches!(entries.get(selected), Some((_, FolderEntry::Child(_)))) {
                                activate = Some(selected);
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
                    MouseEventKind::ScrollDown => {
                        selected = (selected + 1).min(entries.len().saturating_sub(1));
                    }
                    MouseEventKind::Down(MouseButton::Left) => {
                        if let PanelTarget::Row(row) = click.down(&panel, mouse.column, mouse.row)
                            && row < entries.len()
                        {
                            selected = row;
                        }
                    }
                    MouseEventKind::Drag(MouseButton::Left) => {
                        click.drag(&panel, mouse.column, mouse.row);
                    }
                    MouseEventKind::Up(MouseButton::Left) => {
                        match click.up(&panel, mouse.column, mouse.row) {
                            Some(PanelTarget::Close | PanelTarget::Outside) => return Ok(None),
                            Some(PanelTarget::Row(row)) if row < entries.len() => {
                                activate = Some(row);
                            }
                            _ => {}
                        }
                    }
                    _ => {}
                },
                Event::Resize(_, _) => click.invalidate(),
                _ => {}
            }

            if let Some(idx) = activate
                && let Some((_, entry)) = entries.get(idx)
            {
                match entry {
                    FolderEntry::ChooseCurrent => {
                        if let Err(error) = crate::folders::is_selectable(&current) {
                            self.notice(&error.to_string());
                        } else {
                            return Ok(Some(current));
                        }
                    }
                    FolderEntry::Parent => {
                        if let Some(parent) = current.parent() {
                            current = parent.to_path_buf();
                            selected = 0;
                            scroll = 0;
                        }
                    }
                    FolderEntry::Recent => {
                        let opts: Vec<String> = recent_list
                            .iter()
                            .map(|p| crate::folders::display(p))
                            .collect();
                        if let Some(pick) =
                            self.choose(tr!("Недавние папки", "Recent folders"), &opts)?
                            && let Some(chosen) = recent_list.get(pick)
                        {
                            return Ok(Some(chosen.clone()));
                        }
                    }
                    FolderEntry::EnterPath => {
                        if let Some(raw) =
                            self.ask_text(tr!("Путь к папке", "Folder path"), false)?
                        {
                            match crate::folders::resolve_directory(&current, &raw) {
                                Ok(path) => return Ok(Some(path)),
                                Err(error) => {
                                    self.report(
                                        tr!("Папка проекта", "Project folder"),
                                        &error.to_string(),
                                    )?;
                                }
                            }
                        }
                    }
                    FolderEntry::CreateFolder => {
                        if let Some(name) =
                            self.ask_text(tr!("Имя новой папки", "New folder name"), false)?
                        {
                            match crate::folders::create_child(&current, &name) {
                                Ok(created) => {
                                    current = created;
                                    selected = 0;
                                    scroll = 0;
                                }
                                Err(error) => {
                                    self.report(
                                        tr!("Создать папку", "Create folder"),
                                        &error.to_string(),
                                    )?;
                                }
                            }
                        }
                    }
                    FolderEntry::ToggleHidden => {
                        show_hidden = !show_hidden;
                    }
                    FolderEntry::Child(name) => {
                        let next = current.join(name);
                        if std::fs::read_dir(&next).is_ok() {
                            current = next;
                            selected = 0;
                            scroll = 0;
                        }
                    }
                }
            }
        }
    }

    /// Sets the context window of the active model, used by every ctx readout.
    pub fn set_limits(
        &mut self,
        context: u32,
        input: u32,
        output: u32,
        reasoning: super::Reasoning,
    ) {
        self.context_limit = context;
        self.input_limit = input;
        self.output_limit = output;
        self.reasoning = reasoning;
    }

    pub fn set_reasoning(&mut self, reasoning: super::Reasoning) {
        self.reasoning = reasoning;
    }

    #[cfg(windows)]
    pub fn desktop_active(&mut self, active: bool) {
        self.desktop_active = active;
    }

    pub fn set_input_estimate(&mut self, tokens: Option<u32>) {
        self.input_estimate = tokens;
        self.stats.breakdown = None;
        if tokens.is_none() {
            self.actual_context_tokens = None;
        }
    }

    #[cfg(test)]
    pub fn set_actual_context_tokens(&mut self, tokens: Option<u32>) {
        self.actual_context_tokens = tokens;
    }

    pub(in crate::native) fn actual_context_tokens(&self) -> Option<u32> {
        self.actual_context_tokens
    }

    pub(in crate::native) fn has_synced_context(&self) -> bool {
        self.stats.breakdown.is_some() || self.input_estimate.is_some()
    }

    pub(in crate::native) fn reset_last_request(&mut self) {
        self.stats.last = LastRequest::Unavailable;
        self.stats.request_extra_images = false;
        self.actual_context_tokens = None;
    }

    pub fn report(&mut self, title: &str, body: &str) -> Result<()> {
        if self.headless.is_some() {
            return Ok(());
        }
        let width = self.panel_inner_width()?;
        let mut lines = Vec::new();
        for paragraph in body.lines() {
            if paragraph.trim().is_empty() {
                lines.push(Line::new());
                continue;
            }
            let mut line = Line::new();
            line.push(paragraph, Style::fg(render::FG));
            lines.extend(render::wrap(&line, width));
        }
        self.overlay(title, lines)
    }

    pub(super) fn take_message_action(&mut self) -> Option<(usize, MessageAction)> {
        self.pending_message_action.take()
    }

    pub(super) fn after_history_truncate(&mut self) {
        self.scroll = 0;
        self.scroll_anchor = None;
        self.history_focus = None;
        self.selection = None;
        self.cache = None;
        self.pending_cache = None;
        self.pending_questions = None;
        self.actual_context_tokens = None;
        self.stats.breakdown = None;
        self.stats.last = LastRequest::Unavailable;
        self.stats.request_extra_images = false;
        self.finish_turn();
    }

    pub fn reset_conversation(&mut self) {
        self.permission_mode = self.default_permission_mode;
        self.dialog_mode = DialogMode::Agent;
        self.stats = Stats::default();
        self.status = None;
        self.hints = Default::default();
        self.turn = None;
        self.input_estimate = None;
        self.actual_context_tokens = None;
        self.notice.clear();
        self.probe_status = None;
        self.draft.clear();
        self.submitted_draft = None;
        self.saved_draft = None;
        self.queued = None;
        self.queued_timing = QueueTiming::AfterTurn;
        self.deferred = None;
        self.submit_queued = false;
        self.submitted.clear();
        self.nav = None;
        self.scroll = 0;
        self.scroll_anchor = None;
        self.details = details::Details::default();
        self.commands.clear();
        self.commands_version = self.commands_version.wrapping_add(1);
        self.history_actions.clear();
        self.history_focus = None;
        self.last_details_key = None;
        self.last_summary_key = None;
        self.selected = 0;
        self.menu_closed = false;
        self.picker.close();
        self.pending_questions = None;
        self.armed = false;
        self.cache = None;
        self.pending_cache = None;
        self.selection = None;
        self.viewport = None;
        self.panel_frame = None;
        self.hovered_id = None;
        self.hovered_user_msg = None;
        self.panel_hover = None;
        self.background.clear();
        self.change_log.clear();
        self.workspace_fold = overview::WorkspaceFold::Auto;
        self.chat_tasks_expanded = None;
    }

    pub(super) fn record_applied_batch(&mut self, undo: &super::changes::Batch) {
        self.change_log.record_applied(undo);
        self.overview.changes = self.change_log.entries();
        self.explorer_dirty = true;
    }

    pub(super) fn clear_change_log(&mut self) {
        self.change_log.clear();
        self.overview.changes.clear();
        self.explorer_dirty = true;
    }

    fn ensure_explorer_loaded(&mut self, directory: &Path) {
        if self.explorer_root != directory {
            self.explorer_root = directory.to_path_buf();
            self.explorer_expanded.clear();
            self.overview.files_scroll = 0;
            self.overview.project = directory
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| crate::folders::display(directory));
            self.explorer_dirty = true;
        }
        if self.explorer_dirty {
            self.explorer_dirty = false;
            self.overview.files = overview::scan_explorer(directory, &self.explorer_expanded);
        }
    }

    pub(super) fn sync_overview(&mut self, plan: &super::work_plan::WorkPlan, directory: &Path) {
        let project = directory
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| crate::folders::display(directory));
        let dir_changed = self.explorer_root != directory;
        if dir_changed {
            self.explorer_root = directory.to_path_buf();
            self.explorer_expanded.clear();
            self.overview.files_scroll = 0;
            self.explorer_dirty = true;
        }
        let files = if self.overview_wanted && self.explorer_dirty {
            self.explorer_dirty = false;
            overview::scan_explorer(directory, &self.explorer_expanded)
        } else if dir_changed {
            Vec::new()
        } else {
            std::mem::take(&mut self.overview.files)
        };
        let files_scroll = self
            .overview
            .files_scroll
            .min(files.len().saturating_sub(1));
        let steps = plan.step_summaries();
        if self
            .overview
            .steps
            .iter()
            .map(|s| &s.title)
            .ne(steps.iter().map(|s| &s.title))
        {
            self.task_epoch = Instant::now();
        }
        let mcp = std::mem::take(&mut self.overview.mcp);
        let mcp_open = self.overview_mcp_open;
        self.overview = overview::OverviewData {
            project,
            goal: plan.goal().to_owned(),
            steps,
            changes: self.change_log.entries(),
            mcp,
            mcp_open,
            files,
            files_scroll,
        };
    }

    pub(in crate::native) fn set_overview_mcp(&mut self, statuses: &[super::mcp::ServerStatus]) {
        self.overview.mcp = statuses
            .iter()
            .map(|status| overview::McpOverviewItem {
                name: status.name.clone(),
                running: status.running,
                tools: status.tools,
                pending: status.pending.is_some(),
                error: status.error.is_some(),
            })
            .collect();
        self.overview.mcp_open = self.overview_mcp_open;
    }

    pub(super) fn tasks_panel(&mut self) -> Result<()> {
        let body = if self.overview.steps.is_empty() {
            tr!(
                "В этом чате пока нет плана. Используй /plan, чтобы составить пошаговый план.",
                "This chat has no plan yet. Use /plan to create a step-by-step plan."
            )
            .to_owned()
        } else {
            let done = self.overview.steps.iter().filter(|s| s.done).count();
            let total = self.overview.steps.len();
            let mut lines = Vec::new();
            if !self.overview.goal.is_empty() {
                lines.push(self.overview.goal.clone());
                lines.push(String::new());
            }
            lines.push(trf!(
                "Выполнено: {done} из {total}",
                "Completed: {done} of {total}"
            ));
            lines.push(String::new());
            for s in &self.overview.steps {
                let mark = if s.done {
                    "✓"
                } else if s.active {
                    "◉"
                } else {
                    "○"
                };
                lines.push(format!("{mark}  {}", s.title));
            }
            lines.join("\n")
        };
        self.report(tr!("Задачи", "Tasks"), &body)
    }

    pub(super) fn toggle_overview(&mut self, model: &str, directory: &Path) -> Result<()> {
        if self.headless.is_some() {
            return Ok(());
        }
        let (cols, _) = terminal::size()?;
        if overview::visible(true, cols) {
            self.overview_wanted = !self.overview_wanted;
            return Ok(());
        }
        // Narrow terminal (<100 cols): open temporary overview panel while preserving user preference.
        let done = self.overview.steps.iter().filter(|s| s.done).count();
        let total = self.overview.steps.len();
        let ctx = self
            .live_context_usage(directory)
            .0
            .map_or("—".to_owned(), |p| format!("{}%", p.min(100)));
        let options = vec![
            trf!("Задачи  {done} / {total}", "Tasks  {done} / {total}"),
            trf!("Изменения  {}", "Changes  {}", self.overview.changes.len()),
            trf!("Контекст  {ctx}", "Context  {ctx}"),
        ];
        if let Some(pick) = self.choose(
            &trf!("Обзор · {}", "Overview · {}", self.overview.project),
            &options,
        )? {
            match pick {
                0 => self.tasks_panel()?,
                1 => self.open_diff_viewer(None)?,
                2 => self.status_panel(model, directory)?,
                _ => {}
            }
        }
        Ok(())
    }
    pub fn notice(&mut self, text: &str) {
        if let Some(headless) = &mut self.headless {
            headless.notice(text);
        }
        self.notice = Notice::Text(render::sanitize(text));
    }

    pub(super) fn localized_notice(&mut self, ru: &'static str, en: &'static str) {
        self.notice = Notice::Localized { ru, en };
    }

    pub(super) fn redraw_language(
        &mut self,
        history: &[Message],
        model: &str,
        directory: &Path,
    ) -> Result<()> {
        if matches!(self.notice, Notice::Text(_)) {
            self.notice.clear();
        }
        self.cache = None;
        self.draw(history, None, model, directory)
    }

    pub fn help(&mut self) -> Result<()> {
        let scope = super::catalog::Scope::for_screen(
            self.recovery,
            self.planning,
            super::catalog::Source::Help,
        );
        let entries = super::catalog::find("", scope);
        let lines = if self.recovery {
            entries
                .into_iter()
                .map(|entry| {
                    Line::of(
                        format!("{:<12} {}", entry.key, entry.hint),
                        Style::fg(render::FG),
                    )
                })
                .collect()
        } else {
            help_lines(&entries)
        };
        self.overlay(tr!("Команды и клавиши", "Commands and keys"), lines)
    }

    pub fn input(
        &mut self,
        history: &[Message],
        model: &str,
        directory: &Path,
        diagnose: bool,
    ) -> Result<Option<String>> {
        if let Some(headless) = &mut self.headless {
            return Ok(headless.input(history));
        }
        self.diagnose = diagnose;
        if let Some(command) = self.deferred.take() {
            return Ok(Some(command));
        }
        if std::mem::take(&mut self.submit_queued)
            && let Some(queued) = self.queued.take()
        {
            self.queued_timing = QueueTiming::AfterTurn;
            if let Some(command) = queued.slash_command() {
                if super::catalog::parse(&command).is_some_and(|(key, _)| key == "/status") {
                    self.status_panel(model, directory)?;
                } else {
                    self.submitted_draft = None;
                    return Ok(Some(command));
                }
            } else {
                self.submitted_draft = Some(queued);
                return Ok(Some(String::new()));
            }
        }
        if !self.resume_bg_poll {
            self.draw(history, None, model, directory)?;
        }
        self.resume_bg_poll = false;
        let mut redraw = false;
        let poll_started = Instant::now();
        loop {
            if self.poll_update_check() {
                redraw = true;
            }
            self.animate_tabs(history)?;
            self.animate_header()?;
            if redraw && !poll_terminal_event(Duration::ZERO)? {
                self.draw(history, None, model, directory)?;
                redraw = false;
            }
            if self.has_background_turns && !poll_terminal_event(Duration::from_millis(16))? {
                #[cfg(windows)]
                {
                    redraw |= self.check_image_chord();
                }
                if redraw || poll_started.elapsed() < Duration::from_millis(48) {
                    continue;
                }
                return Ok(Some(super::tabs::encode_control(
                    super::tabs::TabCommand::PollBg,
                )));
            }
            #[cfg(windows)]
            if wt_paste::enabled() && !poll_terminal_event(Duration::from_millis(12))? {
                redraw |= self.check_image_chord();
                continue;
            }
            let needs_fast_tick = !self.task_rows.is_empty()
                || (self.effective_animations() != super::settings::AnimationMode::Off
                    && (self.tab_marquee
                        || self
                            .tab_bar
                            .iter()
                            .any(|t| t.busy && !t.asking && !t.conflict)));
            if needs_fast_tick && !poll_terminal_event(Duration::from_millis(75))? {
                continue;
            }
            let poll_wait = match (self.header_poll_interval(), self.update_rx.is_some()) {
                (Some(wait), true) => Some(wait.min(Duration::from_millis(200))),
                (Some(wait), false) => Some(wait),
                (None, true) => Some(Duration::from_millis(200)),
                (None, false) => None,
            };
            if let Some(wait) = poll_wait
                && !poll_terminal_event(wait)?
            {
                continue;
            }
            let event = read_terminal_event()?;
            if self.status.is_some() {
                redraw |= self.handle_status_event(event);
                continue;
            }
            if ignored_event(&event) {
                #[cfg(windows)]
                {
                    redraw |= self.check_image_chord();
                }
                continue;
            }
            if let Event::Mouse(MouseEvent {
                kind: MouseEventKind::Moved,
                column,
                row,
                ..
            }) = event
            {
                if self.update_hover(column, row) {
                    redraw = true;
                }
                #[cfg(windows)]
                {
                    redraw |= self.check_image_chord();
                }
                continue;
            }
            redraw = true;
            let items = self.menu(directory);
            let count = items.len();
            self.focus = if self.picker.open || count > 0 {
                input::Focus::Picker
            } else {
                input::Focus::Editor
            };
            if let Some(action) = input::route(event.clone(), &self.layout, &mut self.focus) {
                match action {
                    input::UiAction::StopDesktop if self.desktop_active => {
                        return Ok(Some(super::desktop::STOP_COMMAND.into()));
                    }
                    input::UiAction::Resize(_, _) => {
                        self.hits.invalidate();
                        self.selection = None;
                        continue;
                    }
                    input::UiAction::OpenCommands => {
                        self.picker.open_over_draft();
                        self.selection = None;
                        self.armed = false;
                        continue;
                    }
                    input::UiAction::ToggleOverview => {
                        self.toggle_overview(model, directory)?;
                        continue;
                    }
                    input::UiAction::OpenAccess => {
                        self.access_menu()?;
                        continue;
                    }
                    input::UiAction::OpenModel => {
                        return Ok(Some("/model".into()));
                    }
                    input::UiAction::OpenReasoning => {
                        return Ok(Some("/reasoning".into()));
                    }
                    input::UiAction::ToggleDetails => {
                        self.selection = None;
                        self.toggle_latest_details();
                        continue;
                    }
                    input::UiAction::ToggleTools => {
                        self.selection = None;
                        self.toggle_latest_tools();
                        continue;
                    }
                    input::UiAction::ToggleReasoningSummary => {
                        self.selection = None;
                        self.toggle_latest_reasoning();
                        continue;
                    }
                    input::UiAction::TabNew => {
                        return Ok(Some(super::tabs::encode_control(
                            super::tabs::TabCommand::New,
                        )));
                    }
                    input::UiAction::TabClose => {
                        return Ok(Some(super::tabs::encode_control(
                            super::tabs::TabCommand::CloseActive,
                        )));
                    }
                    input::UiAction::TabRestore => {
                        return Ok(Some(super::tabs::encode_control(
                            super::tabs::TabCommand::Restore,
                        )));
                    }
                    input::UiAction::TabStep(delta) => {
                        return Ok(Some(super::tabs::encode_control(
                            super::tabs::TabCommand::Step(delta),
                        )));
                    }
                    input::UiAction::TabSelect(slot) => {
                        return Ok(Some(super::tabs::encode_control(
                            super::tabs::TabCommand::SelectSlot(slot),
                        )));
                    }
                    input::UiAction::ScrollTabs(delta) => {
                        self.scroll_tab_bar(if delta < 0 { -1 } else { 1 });
                        continue;
                    }
                    input::UiAction::ClosePicker => {
                        if self.picker.open {
                            self.picker.close();
                        } else if count > 0 {
                            self.menu_closed = true;
                        }
                        self.focus = input::Focus::Editor;
                        self.armed = false;
                        continue;
                    }
                    _ => {}
                }
            }
            match event {
                Event::Key(key) if key.kind != KeyEventKind::Release => {
                    let key = normalize_key(key);
                    if self.picker.open {
                        if let Some(command) =
                            self.handle_picker_key(key, false, model, directory)?
                        {
                            return Ok(Some(command));
                        }
                        continue;
                    }
                    let mut edited = false;
                    match key.code {
                        KeyCode::F(6) => {
                            self.access_menu()?;
                            continue;
                        }
                        _ if newline_key(key) => {
                            self.draft.insert("\n");
                            edited = true;
                        }
                        KeyCode::Tab if count == 0 => {
                            let prefix = self.draft.completion_prefix();
                            let scope = self.picker_scope(false);
                            let matches = menu_items_in_scope(&prefix, false, false, scope);
                            if let Some((name, _)) = matches.first() {
                                let token = prefix.split_whitespace().last().unwrap_or("");
                                self.draft.replace_tail_text(
                                    token.graphemes(true).count(),
                                    &format!("{name} "),
                                );
                                self.menu_closed = true;
                                self.history_focus = None;
                            } else {
                                self.cycle_history_focus(false);
                            }
                            continue;
                        }
                        KeyCode::BackTab if count == 0 => {
                            self.cycle_history_focus(true);
                            continue;
                        }
                        KeyCode::Enter | KeyCode::Tab if count > 0 => {
                            let picked = items[self.selected.min(count - 1)].clone();
                            if key.code == KeyCode::Tab && picked.key.starts_with('/') {
                                let prefix = self.draft.completion_prefix();
                                let token = prefix.split_whitespace().last().unwrap_or("");
                                self.draft.replace_tail_text(
                                    token.graphemes(true).count(),
                                    &format!("{} ", picked.key),
                                );
                                self.menu_closed = true;
                            } else if let Some(command) =
                                self.complete_menu_item(directory, &picked)
                            {
                                if super::catalog::parse(&command)
                                    .is_some_and(|(key, _)| key == "/status")
                                {
                                    self.status_panel(model, directory)?;
                                } else {
                                    self.submitted_draft = None;
                                    return Ok(Some(command));
                                }
                            }
                            self.selected = 0;
                            continue;
                        }
                        KeyCode::Enter => {
                            if let Some(target) = self.history_focus.clone() {
                                self.apply_history_target(target);
                                continue;
                            }
                            if self.draft.is_empty()
                                || (self.draft.chips() == 0 && self.draft.plain().trim().is_empty())
                            {
                                continue;
                            }
                            if let Some(command) = self.draft.slash_command()
                                && super::catalog::parse(&command)
                                    .is_some_and(|(key, _)| key == "/status")
                            {
                                self.draft.clear();
                                self.status_panel(model, directory)?;
                                continue;
                            }
                            return Ok(Some(self.submit_draft()));
                        }
                        KeyCode::F(8) if self.desktop_active => {
                            return Ok(Some(super::desktop::STOP_COMMAND.into()));
                        }
                        #[cfg(windows)]
                        KeyCode::F(7) => self.paste_clipboard(),
                        #[cfg(windows)]
                        _ if is_composer_paste_key(key) => {
                            self.paste_clipboard();
                        }
                        KeyCode::Esc => {
                            if self.draft.is_all_selected() {
                                self.draft.clear_selection();
                                continue;
                            }
                            if self.history_focus.take().is_some() {
                                self.focus = input::Focus::Editor;
                                continue;
                            }
                            if self.selection.take().is_some() {
                                continue;
                            }
                            if count > 0 {
                                self.menu_closed = true;
                            } else if !self.draft.is_empty() {
                                let cleared = std::mem::take(&mut self.draft);
                                if self.submitted.last() != Some(&cleared) {
                                    self.submitted.push(cleared);
                                }
                                self.saved_draft = None;
                                edited = true;
                            }
                            self.armed = false;
                        }
                        KeyCode::Char('c') if key.modifiers == KeyModifiers::CONTROL => {
                            if self.copy_selection() {
                                continue;
                            }
                            if self.draft.is_all_selected() {
                                let text = self.draft.plain();
                                match selection::copy(&text) {
                                    Ok(()) => self.notice(tr!("Скопировано.", "Copied.")),
                                    Err(error) => self.notice(&error.to_string()),
                                }
                                self.draft.clear_selection();
                                self.armed = false;
                                continue;
                            }
                            if !self.draft.is_empty() {
                                self.draft.clear();
                                self.saved_draft = None;
                                edited = true;
                            } else if self.armed {
                                return Ok(None);
                            } else {
                                self.armed = true;
                            }
                        }
                        KeyCode::Char('x') if key.modifiers == KeyModifiers::CONTROL => {
                            if self.draft.is_all_selected() {
                                let text = self.draft.plain();
                                match selection::copy(&text) {
                                    Ok(()) => self.notice(tr!("Вырезано.", "Cut.")),
                                    Err(error) => self.notice(&error.to_string()),
                                }
                                self.draft.clear();
                                self.saved_draft = None;
                                edited = true;
                                self.armed = false;
                            }
                        }
                        KeyCode::Char('d') if key.modifiers == KeyModifiers::CONTROL => {
                            if self.draft.is_empty() {
                                return Ok(None);
                            }
                        }
                        KeyCode::Up if key.modifiers.contains(KeyModifiers::SHIFT) => {
                            self.scroll_anchor = None;
                            self.scroll = self.scroll.saturating_add(5);
                        }
                        KeyCode::Down if key.modifiers.contains(KeyModifiers::SHIFT) => {
                            self.scroll_anchor = None;
                            self.scroll = self.scroll.saturating_sub(5);
                        }
                        KeyCode::Up => {
                            if count > 0 {
                                self.selected = (self.selected.min(count - 1) + count - 1) % count;
                            } else if self.draft.is_empty()
                                && !self.recovery
                                && let Some(last_idx) = last_user_prompt_index(history)
                            {
                                if let Some(action) = self.open_message_menu(history, last_idx)? {
                                    self.pending_message_action = Some(action);
                                    return Ok(Some(String::new()));
                                }
                            } else if self.draft.move_up(self.composer_content_width()) {
                                // Moved caret up within the multi-line/wrapped composer.
                            } else if !self.submitted.is_empty() {
                                if self.nav.is_none() {
                                    self.saved_draft = Some(self.draft.clone());
                                }
                                let next = self.nav.map_or(self.submitted.len() - 1, |index| {
                                    index.saturating_sub(1)
                                });
                                self.draft = self.submitted[next].clone();
                                self.draft.end();
                                self.nav = Some(next);
                                edited = true;
                            }
                        }
                        KeyCode::Down => {
                            if count > 0 {
                                self.selected = (self.selected.min(count - 1) + 1) % count;
                            } else if self.draft.move_down(self.composer_content_width()) {
                                // Moved caret down within the multi-line/wrapped composer.
                            } else if let Some(index) = self.nav {
                                if index + 1 < self.submitted.len() {
                                    self.draft = self.submitted[index + 1].clone();
                                    self.draft.end();
                                    self.nav = Some(index + 1);
                                } else {
                                    self.draft = self.saved_draft.take().unwrap_or_default();
                                    self.nav = None;
                                }
                                edited = true;
                            }
                        }
                        KeyCode::Left
                            if key.modifiers == KeyModifiers::CONTROL && !self.recovery =>
                        {
                            return Ok(Some("/sessions".into()));
                        }
                        KeyCode::Left
                            if key.modifiers == KeyModifiers::NONE
                                && !self.recovery
                                && count == 0
                                && self.draft.at_start() =>
                        {
                            return Ok(Some("/sessions".into()));
                        }
                        KeyCode::Left => self.draft.left(),
                        KeyCode::Right => self.draft.right(),
                        KeyCode::Home => self.draft.home(),
                        KeyCode::End => self.draft.end(),
                        KeyCode::Backspace => {
                            self.draft.backspace();
                            edited = true;
                        }
                        KeyCode::Delete => {
                            self.draft.delete();
                            edited = true;
                        }
                        KeyCode::Char('a') if key.modifiers == KeyModifiers::CONTROL => {
                            self.draft.select_all();
                        }
                        KeyCode::Char('e') if key.modifiers == KeyModifiers::CONTROL => {
                            self.draft.end();
                        }
                        KeyCode::Char('u') if key.modifiers == KeyModifiers::CONTROL => {
                            self.draft.kill_to_start();
                            edited = true;
                        }
                        KeyCode::Char('k') if key.modifiers == KeyModifiers::CONTROL => {
                            self.draft.kill_to_end();
                            edited = true;
                        }
                        KeyCode::Char('w') if key.modifiers == KeyModifiers::CONTROL => {
                            self.draft.kill_word();
                            edited = true;
                        }
                        KeyCode::F(2) => {
                            self.selection = None;
                            self.toggle_latest_details();
                        }
                        KeyCode::F(3) => {
                            self.selection = None;
                            self.toggle_latest_tools();
                        }
                        KeyCode::PageUp => {
                            self.scroll_anchor = None;
                            self.scroll = self.scroll.saturating_add(10);
                        }
                        KeyCode::PageDown => {
                            self.scroll_anchor = None;
                            self.scroll = self.scroll.saturating_sub(10);
                        }
                        KeyCode::Char('/') if text_key(key) && self.draft.is_empty() => {
                            self.picker.open_from_slash();
                            self.selection = None;
                            self.armed = false;
                            continue;
                        }
                        KeyCode::Char('/')
                            if text_key(key) && self.draft.can_start_inline_slash() =>
                        {
                            self.draft.insert("/");
                            self.picker.open_inline_slash("");
                            self.selection = None;
                            self.armed = false;
                            continue;
                        }
                        KeyCode::Char(character) if text_key(key) && !character.is_control() => {
                            let mut buf = [0u8; 4];
                            self.draft.insert(character.encode_utf8(&mut buf));
                            edited = true;
                        }
                        _ => {}
                    }
                    if edited {
                        self.history_focus = None;
                        self.selection = None;
                        self.selected = 0;
                        self.menu_closed = false;
                        self.armed = false;
                        if !matches!(key.code, KeyCode::Up | KeyCode::Down) {
                            self.nav = None;
                            self.saved_draft = None;
                        }
                    }
                }
                Event::Mouse(mouse) => {
                    if let Some(target) = self.chat_mouse(mouse, count) {
                        if let input::HitTarget::UserMessageMenu(msg_idx) = target {
                            if !self.recovery
                                && let Some(action) = self.open_message_menu(history, msg_idx)?
                            {
                                self.pending_message_action = Some(action);
                                return Ok(Some(String::new()));
                            }
                        } else if let Some(command) = self.handle_hit(target, directory, model)? {
                            return Ok(Some(command));
                        }
                    } else if matches!(mouse.kind, MouseEventKind::Down(MouseButton::Left))
                        && self
                            .header_rect
                            .is_some_and(|r| r.contains(mouse.column, mouse.row))
                    {
                        self.header_hidden = true;
                    }
                }
                Event::Resize(_, _) => {
                    self.hits.invalidate();
                    self.selection = None;
                }
                Event::Paste(text) => {
                    self.selection = None;
                    if self.picker.open {
                        for ch in text.chars() {
                            self.picker.push_char(ch);
                        }
                    } else {
                        self.handle_composer_paste(&text);
                        self.selected = 0;
                        self.menu_closed = false;
                        self.nav = None;
                    }
                    self.armed = false;
                }
                _ => {}
            }
        }
    }

    #[allow(dead_code)]
    pub fn streaming(
        &mut self,
        history: &[Message],
        output: &str,
        reasoning: &str,
        model: &str,
        directory: &Path,
    ) -> Result<StreamControl> {
        self.streaming_step(
            history,
            output,
            reasoning,
            model,
            directory,
            Duration::from_millis(40),
            true,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn streaming_step(
        &mut self,
        history: &[Message],
        output: &str,
        reasoning: &str,
        model: &str,
        directory: &Path,
        poll_timeout: Duration,
        redraw: bool,
    ) -> Result<StreamControl> {
        self.track(output, reasoning);
        if let Some(headless) = &mut self.headless {
            headless.progress(history);
            if !poll_timeout.is_zero() {
                std::thread::sleep(poll_timeout.min(Duration::from_millis(40)));
            }
            return Ok(StreamControl::Continue);
        }
        let mut pending_draw = redraw;
        if !redraw {
            if self.status.is_some() {
                let phase = self.spinner_phase();
                if phase != self.hints.phase {
                    self.hints.phase = phase;
                    pending_draw = true;
                }
            } else {
                self.animate_tabs(history)?;
                self.refresh_wait_line()?;
            }
        }
        #[cfg(windows)]
        if !poll_terminal_event(Duration::ZERO)? {
            pending_draw |= self.check_image_chord();
        }
        if pending_draw && !poll_terminal_event(Duration::ZERO)? {
            self.draw(history, Some((output, reasoning)), model, directory)?;
            pending_draw = false;
        }
        if poll_terminal_event(poll_timeout)? {
            let ev = read_terminal_event()?;
            // Must process Esc Release BEFORE `ignored_event(&ev)`, otherwise
            // `self.escape.held` stays stuck at `true` on Windows forever!
            if let Event::Key(key) = &ev
                && key.kind == KeyEventKind::Release
            {
                if key.code == KeyCode::Esc {
                    self.escape.held = false;
                }
                if pending_draw {
                    self.draw(history, Some((output, reasoning)), model, directory)?;
                }
                return Ok(StreamControl::Continue);
            }
            if self.status.is_some() {
                if self.handle_status_event(ev) || pending_draw {
                    self.draw(history, Some((output, reasoning)), model, directory)?;
                }
                return Ok(StreamControl::Continue);
            }
            if ignored_event(&ev) {
                #[cfg(windows)]
                {
                    pending_draw |= self.check_image_chord();
                }
                if pending_draw {
                    self.draw(history, Some((output, reasoning)), model, directory)?;
                }
                return Ok(StreamControl::Continue);
            }
            if let Event::Mouse(MouseEvent {
                kind: MouseEventKind::Moved,
                column,
                row,
                ..
            }) = ev
            {
                #[cfg(windows)]
                {
                    pending_draw |= self.check_image_chord();
                }
                if self.update_hover(column, row) || pending_draw {
                    self.draw(history, Some((output, reasoning)), model, directory)?;
                }
                return Ok(StreamControl::Continue);
            }
            let items = self.menu(directory);
            self.focus = if self.picker.open || !items.is_empty() {
                input::Focus::Picker
            } else {
                input::Focus::Editor
            };
            if let Some(action) = input::route(ev.clone(), &self.layout, &mut self.focus) {
                match action {
                    input::UiAction::StopDesktop if self.desktop_active => {
                        return Ok(StreamControl::Command(super::desktop::STOP_COMMAND.into()));
                    }
                    input::UiAction::Resize(_, _) => {
                        self.hits.invalidate();
                        self.selection = None;
                        self.draw(history, Some((output, reasoning)), model, directory)?;
                        return Ok(StreamControl::Continue);
                    }
                    input::UiAction::OpenCommands => {
                        self.picker.open_over_draft();
                        self.selection = None;
                        self.draw(history, Some((output, reasoning)), model, directory)?;
                        return Ok(StreamControl::Continue);
                    }
                    input::UiAction::ToggleOverview => {
                        self.toggle_overview(model, directory)?;
                        self.draw(history, Some((output, reasoning)), model, directory)?;
                        return Ok(StreamControl::Continue);
                    }
                    input::UiAction::OpenAccess => {
                        return Ok(StreamControl::Command("/permissions".into()));
                    }
                    input::UiAction::OpenModel => {
                        return Ok(StreamControl::Command("/model".into()));
                    }
                    input::UiAction::OpenReasoning => {
                        return Ok(StreamControl::Command("/reasoning".into()));
                    }
                    input::UiAction::ToggleDetails => {
                        self.selection = None;
                        self.toggle_latest_details();
                        self.draw(history, Some((output, reasoning)), model, directory)?;
                        return Ok(StreamControl::Continue);
                    }
                    input::UiAction::ToggleTools => {
                        self.selection = None;
                        self.toggle_latest_tools();
                        self.draw(history, Some((output, reasoning)), model, directory)?;
                        return Ok(StreamControl::Continue);
                    }
                    input::UiAction::ToggleReasoningSummary => {
                        self.selection = None;
                        self.toggle_latest_reasoning();
                        self.draw(history, Some((output, reasoning)), model, directory)?;
                        return Ok(StreamControl::Continue);
                    }
                    input::UiAction::TabClose => {
                        return Ok(StreamControl::OpenModal(LiveModalRequest::CloseBusyTab));
                    }
                    input::UiAction::TabNew => {
                        return Ok(StreamControl::Command(super::tabs::encode_control(
                            super::tabs::TabCommand::New,
                        )));
                    }
                    input::UiAction::TabRestore => {
                        return Ok(StreamControl::Command(super::tabs::encode_control(
                            super::tabs::TabCommand::Restore,
                        )));
                    }
                    input::UiAction::TabStep(delta) => {
                        return Ok(StreamControl::Command(super::tabs::encode_control(
                            super::tabs::TabCommand::Step(delta),
                        )));
                    }
                    input::UiAction::TabSelect(idx) => {
                        return Ok(StreamControl::Command(super::tabs::encode_control(
                            super::tabs::TabCommand::SelectSlot(idx),
                        )));
                    }
                    input::UiAction::ScrollTabs(delta) => {
                        self.scroll_tab_bar(if delta < 0 { -1 } else { 1 });
                        self.draw(history, Some((output, reasoning)), model, directory)?;
                        return Ok(StreamControl::Continue);
                    }
                    input::UiAction::ClosePicker if self.picker.open => {
                        self.picker.close();
                        self.focus = input::Focus::Editor;
                        self.draw(history, Some((output, reasoning)), model, directory)?;
                        return Ok(StreamControl::Continue);
                    }
                    _ => {}
                }
            }
            let is_key = matches!(ev, Event::Key(key) if key.code != KeyCode::Esc);
            match ev {
                Event::Key(key) if key.code == KeyCode::Esc && !self.picker.open => {
                    let release = cfg!(windows);
                    #[cfg(unix)]
                    let release = release || self.enhanced_keys;
                    if key.kind == KeyEventKind::Release {
                        self.escape.held = false;
                    }
                    if key.kind == KeyEventKind::Press
                        && (self.active_tool.is_some()
                            || self.escape.press(Instant::now(), release))
                    {
                        return Ok(StreamControl::Stop);
                    }
                }
                Event::Key(key) if key.kind != KeyEventKind::Release => {
                    let key = normalize_key(key);
                    if self.picker.open {
                        if let Some(command) =
                            self.handle_picker_key(key, true, model, directory)?
                        {
                            return Ok(StreamControl::Command(command));
                        }
                        self.draw(history, Some((output, reasoning)), model, directory)?;
                        return Ok(StreamControl::Continue);
                    }
                    match key.code {
                        KeyCode::F(8) if self.desktop_active => {
                            return Ok(StreamControl::Command(super::desktop::STOP_COMMAND.into()));
                        }
                        _ if newline_key(key) => {
                            self.draft.insert("\n");
                            self.menu_closed = false;
                            self.selected = 0;
                        }
                        #[cfg(windows)]
                        KeyCode::F(7) => self.paste_clipboard(),
                        #[cfg(windows)]
                        _ if is_composer_paste_key(key) => {
                            self.paste_clipboard();
                        }
                        KeyCode::F(6) => {
                            return Ok(StreamControl::Command("/permissions".into()));
                        }
                        KeyCode::F(2) => {
                            self.selection = None;
                            self.toggle_latest_details();
                        }
                        KeyCode::F(3) => {
                            self.selection = None;
                            self.toggle_latest_tools();
                        }
                        KeyCode::Tab if items.is_empty() => {
                            self.cycle_history_focus(false);
                        }
                        KeyCode::BackTab if items.is_empty() => {
                            self.cycle_history_focus(true);
                        }
                        KeyCode::Enter if items.is_empty() && self.history_focus.is_some() => {
                            if let Some(target) = self.history_focus.clone() {
                                self.apply_history_target(target);
                            }
                        }
                        KeyCode::Char('c') if key.modifiers == KeyModifiers::CONTROL => {
                            if self.copy_selection() {
                                // copied history selection
                            } else if self.draft.is_all_selected() {
                                let text = self.draft.plain();
                                match selection::copy(&text) {
                                    Ok(()) => self.notice(tr!("Скопировано.", "Copied.")),
                                    Err(error) => self.notice(&error.to_string()),
                                }
                                self.draft.clear_selection();
                            } else {
                                return Ok(StreamControl::Stop);
                            }
                        }
                        KeyCode::Char('x') if key.modifiers == KeyModifiers::CONTROL => {
                            if self.draft.is_all_selected() {
                                let text = self.draft.plain();
                                match selection::copy(&text) {
                                    Ok(()) => self.notice(tr!("Вырезано.", "Cut.")),
                                    Err(error) => self.notice(&error.to_string()),
                                }
                                self.draft.clear();
                            }
                        }
                        KeyCode::Enter | KeyCode::Tab if !items.is_empty() => {
                            let picked = items[self.selected.min(items.len() - 1)].clone();
                            if let Some(command) = self.complete_menu_item(directory, &picked) {
                                return Ok(StreamControl::Command(command));
                            }
                            self.selected = 0;
                        }
                        KeyCode::Enter if self.draft.slash_command().is_some() => {
                            let command = self.draft.slash_command().unwrap_or_default();
                            self.draft.clear();
                            return Ok(StreamControl::Command(command));
                        }
                        KeyCode::Enter
                            if !self.draft.is_empty() && key.modifiers == KeyModifiers::NONE =>
                        {
                            return Ok(StreamControl::OpenModal(LiveModalRequest::QueueDraft));
                        }
                        KeyCode::Up if !items.is_empty() && key.modifiers == KeyModifiers::NONE => {
                            self.selected = (self.selected + items.len() - 1) % items.len()
                        }
                        KeyCode::Down
                            if !items.is_empty() && key.modifiers == KeyModifiers::NONE =>
                        {
                            self.selected = (self.selected + 1) % items.len()
                        }
                        KeyCode::Up if key.modifiers == KeyModifiers::NONE => {
                            if self.draft.is_empty()
                                && !self.recovery
                                && let Some(last_idx) = last_user_prompt_index(history)
                            {
                                return Ok(StreamControl::OpenModal(
                                    LiveModalRequest::MessageMenu(last_idx),
                                ));
                            } else {
                                self.draft.move_up(self.composer_content_width());
                            }
                        }
                        KeyCode::Down if key.modifiers == KeyModifiers::NONE => {
                            self.draft.move_down(self.composer_content_width());
                        }
                        KeyCode::Up if key.modifiers.contains(KeyModifiers::SHIFT) => {
                            self.scroll_anchor = None;
                            self.scroll = self.scroll.saturating_add(5)
                        }
                        KeyCode::Down if key.modifiers.contains(KeyModifiers::SHIFT) => {
                            self.scroll_anchor = None;
                            self.scroll = self.scroll.saturating_sub(5)
                        }
                        KeyCode::PageUp => {
                            self.scroll_anchor = None;
                            self.scroll = self.scroll.saturating_add(10)
                        }
                        KeyCode::PageDown => {
                            self.scroll_anchor = None;
                            self.scroll = self.scroll.saturating_sub(10)
                        }
                        KeyCode::Left
                            if key.modifiers == KeyModifiers::CONTROL
                                && !self.recovery
                                && items.is_empty() =>
                        {
                            return Ok(StreamControl::Command("/sessions".into()));
                        }
                        KeyCode::Left
                            if key.modifiers == KeyModifiers::NONE
                                && !self.recovery
                                && items.is_empty()
                                && self.draft.at_start() =>
                        {
                            return Ok(StreamControl::Command("/sessions".into()));
                        }
                        KeyCode::Left => self.draft.left(),
                        KeyCode::Right => self.draft.right(),
                        KeyCode::Home => self.draft.home(),
                        KeyCode::End => self.draft.end(),
                        KeyCode::Backspace => {
                            self.draft.backspace();
                            self.selected = 0;
                            self.menu_closed = false;
                        }
                        KeyCode::Delete if self.draft.is_empty() && self.active_tool.is_some() => {
                            return Ok(StreamControl::Stop);
                        }
                        KeyCode::Delete => {
                            self.draft.delete();
                            self.selected = 0;
                            self.menu_closed = false;
                        }
                        KeyCode::Char('a') if key.modifiers == KeyModifiers::CONTROL => {
                            self.draft.select_all();
                        }
                        KeyCode::Char('e') if key.modifiers == KeyModifiers::CONTROL => {
                            self.draft.end();
                        }
                        KeyCode::Char('u') if key.modifiers == KeyModifiers::CONTROL => {
                            self.draft.kill_to_start();
                            self.selected = 0;
                            self.menu_closed = false;
                        }
                        KeyCode::Char('k') if key.modifiers == KeyModifiers::CONTROL => {
                            self.draft.kill_to_end();
                            self.selected = 0;
                            self.menu_closed = false;
                        }
                        KeyCode::Char('w') if key.modifiers == KeyModifiers::CONTROL => {
                            self.draft.kill_word();
                            self.selected = 0;
                            self.menu_closed = false;
                        }
                        KeyCode::Char('/') if text_key(key) && self.draft.is_empty() => {
                            self.picker.open_from_slash();
                            self.selection = None;
                        }
                        KeyCode::Char('/')
                            if text_key(key) && self.draft.can_start_inline_slash() =>
                        {
                            self.draft.insert("/");
                            self.picker.open_inline_slash("");
                            self.selection = None;
                        }
                        KeyCode::Char(character) if text_key(key) && !character.is_control() => {
                            let mut buf = [0u8; 4];
                            self.draft.insert(character.encode_utf8(&mut buf));
                            self.selected = 0;
                            self.menu_closed = false;
                        }
                        _ => {}
                    }
                }
                Event::Mouse(mouse) => {
                    if let Some(target) = self.chat_mouse(mouse, items.len()) {
                        match target {
                            input::HitTarget::UserMessageMenu(msg_idx) => {
                                if !self.recovery {
                                    return Ok(StreamControl::OpenModal(
                                        LiveModalRequest::MessageMenu(msg_idx),
                                    ));
                                }
                                self.draw(history, Some((output, reasoning)), model, directory)?;
                                return Ok(StreamControl::Continue);
                            }
                            input::HitTarget::CloseTab(index)
                                if self.tab_bar.get(index).is_some_and(|item| item.active) =>
                            {
                                return Ok(StreamControl::OpenModal(
                                    LiveModalRequest::CloseBusyTab,
                                ));
                            }
                            input::HitTarget::ComposerAdd => {
                                return Ok(StreamControl::OpenModal(LiveModalRequest::AttachMenu));
                            }
                            input::HitTarget::ComposerSubmit
                                if !self.draft.is_empty()
                                    && !(self.draft.chips() == 0
                                        && self.draft.plain().trim().is_empty())
                                    && self.draft.slash_command().is_none() =>
                            {
                                return Ok(StreamControl::OpenModal(LiveModalRequest::QueueDraft));
                            }
                            input::HitTarget::OverviewChanges => {
                                return Ok(StreamControl::OpenModal(LiveModalRequest::DiffViewer(
                                    None,
                                )));
                            }
                            input::HitTarget::OverviewChangeFile(index) => {
                                return Ok(StreamControl::OpenModal(LiveModalRequest::DiffViewer(
                                    Some(index),
                                )));
                            }
                            input::HitTarget::OverviewContextMenu { rel, is_dir } => {
                                return Ok(StreamControl::OpenModal(
                                    LiveModalRequest::OverviewContext { rel, is_dir },
                                ));
                            }
                            input::HitTarget::ChipInspect(part_index) => {
                                match self.draft.expand_paste(part_index) {
                                    Ok(true) => {
                                        self.selection = None;
                                        self.selected = 0;
                                        self.menu_closed = false;
                                        self.armed = false;
                                    }
                                    Ok(false) => {
                                        return Ok(StreamControl::OpenModal(
                                            LiveModalRequest::InspectChip(part_index),
                                        ));
                                    }
                                    Err((lines, bytes)) => {
                                        let kb = bytes.div_ceil(1024);
                                        self.notice(&trf!(
                                            "Вставка слишком большая для поля ввода ({lines} строк, {kb} КБ, лимит {} строк / {} КБ) — открыт просмотр.",
                                            "Paste is too large to expand inline ({lines} lines, {kb} KiB; limit {} lines / {} KiB) — opened preview.",
                                            super::draft::Draft::PASTE_EXPAND_MAX_LINES,
                                            super::draft::Draft::PASTE_EXPAND_MAX_BYTES / 1024
                                        ));
                                        return Ok(StreamControl::OpenModal(
                                            LiveModalRequest::InspectChip(part_index),
                                        ));
                                    }
                                }
                            }
                            other => {
                                if let Some(command) = self.handle_hit(other, directory, model)?
                                    && !command.is_empty()
                                {
                                    return Ok(StreamControl::Command(command));
                                }
                            }
                        }
                    }
                }
                Event::Resize(_, _) => {
                    self.hits.invalidate();
                    self.selection = None;
                }
                Event::Paste(text) => {
                    if self.picker.open {
                        for ch in text.chars() {
                            self.picker.push_char(ch);
                        }
                    } else {
                        self.handle_composer_paste(&text);
                        self.selected = 0;
                        self.menu_closed = false;
                    }
                }
                _ => {}
            }
            if !pending_draw && is_key && self.draw_composer_fast(directory)? {
                return Ok(StreamControl::Continue);
            }
            self.draw(history, Some((output, reasoning)), model, directory)?;
        } else if pending_draw {
            self.draw(history, Some((output, reasoning)), model, directory)?;
        }
        Ok(StreamControl::Continue)
    }

    pub(super) fn run_live_modal(
        &mut self,
        req: LiveModalRequest,
        history: &[Message],
        directory: &Path,
    ) -> Result<LiveModalOutcome> {
        match req {
            LiveModalRequest::MessageMenu(idx) => {
                if let Some((index, action)) = self.open_message_menu(history, idx)? {
                    return Ok(LiveModalOutcome::MessageAction { index, action });
                }
            }
            LiveModalRequest::QueueDraft => {
                self.queue_current_draft()?;
            }
            LiveModalRequest::CloseBusyTab => {
                if self.confirm_close_busy_tab()? {
                    return Ok(LiveModalOutcome::CloseActiveTab);
                }
            }
            LiveModalRequest::AttachMenu => {
                self.attach_menu(directory)?;
            }
            LiveModalRequest::InspectChip(part_index) => {
                self.inspect_chip(part_index)?;
            }
            LiveModalRequest::DiffViewer(idx) => {
                self.open_diff_viewer(idx)?;
            }
            LiveModalRequest::OverviewContext { rel, is_dir } => {
                if let Some(cmd) = self.overview_context_menu(directory, rel.as_deref(), is_dir)?
                    && !cmd.is_empty()
                {
                    return Ok(LiveModalOutcome::Command(cmd));
                }
            }
        }
        Ok(LiveModalOutcome::None)
    }

    fn submit_draft(&mut self) -> String {
        let taken = std::mem::take(&mut self.draft);
        if self.submitted.last() != Some(&taken) {
            self.submitted.push(taken.clone());
        }
        let command = taken.slash_command();
        self.submitted_draft = if command.is_some() { None } else { Some(taken) };
        self.saved_draft = None;
        self.nav = None;
        self.menu_closed = false;
        self.selected = 0;
        self.scroll = 0;
        self.scroll_anchor = None;
        self.history_focus = None;
        self.armed = false;
        self.last_paste = None;
        self.notice.clear();
        command.unwrap_or_default()
    }

    pub(super) fn take_draft(&mut self) -> Option<Draft> {
        self.submitted_draft.take()
    }

    pub(super) fn restore_draft(&mut self, draft: Draft) {
        self.draft.prepend_queued(draft);
    }

    fn paste_prompt(&mut self, text: &str) {
        if let Some((at, start_stop)) = self.last_paste
            && at.elapsed() <= Duration::from_millis(500)
            && self.draft.merge_recent_paste(start_stop, text)
        {
            self.last_paste = Some((Instant::now(), start_stop));
            self.notice.clear();
            return;
        }
        let normalized = super::draft::normalize_paste(text);
        let stripped = normalized.trim_end_matches('\n');
        let cleaned = if !stripped.is_empty() && !stripped.contains('\n') {
            stripped
        } else {
            &normalized
        };
        let start_stop = if self.draft.is_all_selected() {
            0
        } else {
            self.draft.caret_stop()
        };
        self.draft.paste(cleaned);
        self.last_paste = Some((Instant::now(), start_stop));
        self.notice.clear();
    }

    fn try_attach_pasted_image_path(&mut self, text: &str) -> bool {
        let trimmed = text.trim();
        if trimmed.is_empty() || trimmed.contains('\n') || trimmed.contains('\r') {
            return false;
        }
        let unquoted = trimmed
            .strip_prefix('"')
            .and_then(|s| s.strip_suffix('"'))
            .or_else(|| {
                trimmed
                    .strip_prefix('\'')
                    .and_then(|s| s.strip_suffix('\''))
            })
            .unwrap_or(trimmed);
        let decoded_uri;
        let path_candidate = if let Some(rest) = unquoted
            .strip_prefix("file:///")
            .or_else(|| unquoted.strip_prefix("FILE:///"))
        {
            #[cfg(windows)]
            {
                decoded_uri = rest.replace("%20", " ").replace('/', "\\");
            }
            #[cfg(not(windows))]
            {
                decoded_uri = format!("/{}", rest.replace("%20", " "));
            }
            decoded_uri.as_str()
        } else {
            unquoted
        };
        let path = Path::new(path_candidate);
        let is_img = path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|ext| {
                matches!(
                    ext.to_ascii_lowercase().as_str(),
                    "png" | "jpg" | "jpeg" | "webp" | "gif" | "bmp"
                )
            });
        if !is_img || !path.is_file() {
            return false;
        }
        let Ok(meta) = std::fs::metadata(path) else {
            return false;
        };
        if meta.len() > super::media::MAX_INPUT_BYTES as u64 {
            self.notice(tr!("Изображение превышает 8 МиБ.", "Image exceeds 8 MiB."));
            return true;
        }
        match std::fs::read(path).and_then(|raw| {
            super::media::decode_detailed(&raw)
                .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err.to_string()))
        }) {
            Ok(decoded) => {
                let label = path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| "image.png".to_owned());
                self.draft.insert_part(Part::Image(super::draft::ImagePart {
                    label,
                    path: Some(path_candidate.to_owned()),
                    decoded: Some(decoded),
                }));
                self.notice.clear();
                true
            }
            Err(error) => {
                self.notice(&error.to_string());
                true
            }
        }
    }

    fn handle_composer_paste(&mut self, text: &str) {
        #[cfg(windows)]
        if wt_paste::duplicate(true) {
            return;
        }
        #[cfg(windows)]
        if text.is_empty() {
            self.paste_clipboard();
            return;
        }
        if self.try_attach_pasted_image_path(text) {
            return;
        }
        // Browsers, Telegram and Discord often put BOTH an image (PNG/DIB) AND a single-line
        // URL or filename on the clipboard; Windows Terminal then injects the text while the
        // user actually copied an image. Prefer the image only for single-line URL/image hints
        // so normal text/table pastes remain unaffected.
        #[cfg(windows)]
        if is_mixed_clipboard_image_text(text)
            && selection::clipboard_has_image()
            && self.try_attach_clipboard_image(false)
        {
            return;
        }
        self.paste_prompt(text);
    }

    #[cfg(windows)]
    fn paste_clipboard(&mut self) {
        if wt_paste::duplicate(false) {
            return;
        }
        self.read_clipboard(false);
    }

    #[cfg(windows)]
    fn check_image_chord(&mut self) -> bool {
        if self.picker.open
            || self.status.is_some()
            || self.sessions_drawer.is_some()
            || matches!(self.pending_questions, Some((_, false)))
            || !wt_paste::pressed()
        {
            return false;
        }
        self.read_clipboard(true);
        true
    }

    #[cfg(windows)]
    fn try_attach_clipboard_image(&mut self, image_only: bool) -> bool {
        match selection::paste_image() {
            Ok(Some((label, decoded))) => {
                wt_paste::attached(image_only);
                self.draft.insert_part(Part::Image(super::draft::ImagePart {
                    label,
                    path: None,
                    decoded: Some(decoded),
                }));
                self.selection = None;
                self.selected = 0;
                self.menu_closed = false;
                self.armed = false;
                self.nav = None;
                self.notice.clear();
                true
            }
            Err(error) => {
                self.notice(&error.to_string());
                true
            }
            Ok(None) => false,
        }
    }

    #[cfg(windows)]
    fn read_clipboard(&mut self, image_only: bool) {
        if self.try_attach_clipboard_image(image_only) || image_only {
            return;
        }
        match selection::paste() {
            Ok(Some(text)) => {
                self.paste_prompt(&text);
                self.selection = None;
                self.selected = 0;
                self.menu_closed = false;
                self.armed = false;
                self.nav = None;
            }
            Ok(None) => self.notice(tr!(
                "В буфере обмена нет текста или изображения.",
                "There is no text or image on the clipboard."
            )),
            Err(error) => self.notice(&error.to_string()),
        }
    }

    pub(super) fn vision_unsupported_menu(&mut self, labels: &[String]) -> Result<Option<usize>> {
        let joined = labels.join(", ");
        let options = [
            tr!("Выбрать другую модель", "Choose another model").into(),
            trf!("Убрать изображения ({joined})", "Remove images ({joined})"),
            tr!("Вернуться к черновику", "Back to draft").into(),
        ];
        self.choose(
            tr!("Модель принимает только текст", "Model accepts text only"),
            &options,
        )
    }

    pub(super) fn set_reply_metrics(&mut self, mode: super::settings::ReplyMetricsMode) {
        if self.reply_metrics != mode {
            self.reply_metrics = mode;
            self.cache = None;
        }
    }

    pub(super) fn set_animations(&mut self, mode: super::settings::AnimationMode) {
        self.animations = mode;
    }

    pub(super) fn disable_animations(&mut self) {
        self.animations_forced_off = true;
    }

    pub(super) fn effective_animations(&self) -> super::settings::AnimationMode {
        if self.headless.is_some()
            || self.recovery
            || self.animations_forced_off
            || motion::env_disables_animations()
        {
            super::settings::AnimationMode::Off
        } else {
            self.animations
        }
    }

    fn current_logo_phase(&self) -> u64 {
        (self.logo_clock.elapsed().as_millis() / motion::LOGO_TICK_MS) as u64
    }

    fn can_animate_header(&self) -> bool {
        self.effective_animations() == super::settings::AnimationMode::Full
            && self.logo_rect.is_some()
            && self.status.is_none()
            && self.panel_frame.is_none()
            && self.selection.is_none()
            && self.sessions_drawer.is_none()
            && !self.picker.open
            && self.pending_questions.is_none()
            && !self.last_streaming
    }

    fn header_poll_interval(&self) -> Option<Duration> {
        self.can_animate_header()
            .then(|| motion::logo_poll_interval(self.current_logo_phase()))
    }

    fn animate_header(&mut self) -> Result<()> {
        if !self.can_animate_header() {
            return Ok(());
        }
        let Some((x, y, large)) = self.logo_rect else {
            return Ok(());
        };
        let phase = self.current_logo_phase();
        if phase == self.logo_phase {
            return Ok(());
        }
        let active = motion::logo_shimmer_active(phase);
        self.logo_phase = phase;
        if !active && !self.logo_was_active {
            return Ok(());
        }
        self.logo_was_active = active;
        let (mark_lines, mark_w) = if large {
            (render::logo_large_at(active.then_some(phase)), 24usize)
        } else {
            (render::logo_at(active.then_some(phase)), 16usize)
        };
        self.frame_out.clear();
        queue!(self.frame_out, BeginSynchronizedUpdate, Hide)?;
        for (row, mark_line) in mark_lines.iter().enumerate() {
            put_line(&mut self.frame_out, x, y + row, mark_line, mark_w)?;
        }
        queue!(self.frame_out, Hide, EndSynchronizedUpdate)?;
        let mut stdout = io::stdout().lock();
        stdout.write_all(&self.frame_out)?;
        stdout.flush()?;
        Ok(())
    }

    pub(super) fn set_stream_tool(&mut self, label: Option<&str>) {
        if self.stream_tool.as_deref() != label {
            self.stream_tool = label.map(str::to_owned);
        }
    }

    pub(super) fn begin_turn(&mut self, started: Instant) {
        self.stream_tool = None;
        self.notice.clear();
        self.turn = Some(Turn {
            started,
            input: 0,
            output: 0,
            cached: 0,
            reasoning: 0,
            rounds: 0,
            last_round_context: 0,
            model: None,
            estimated: false,
            first: None,
            request_seconds: 0.0,
            writing: false,
            mode: self.dialog_mode,
        });
    }

    pub(super) fn set_turn_model(&mut self, model: &str) {
        if let Some(turn) = &mut self.turn
            && !model.is_empty()
        {
            turn.model = Some(model.to_owned());
        }
    }

    pub(super) fn track(&mut self, output: &str, reasoning: &str) {
        if let Some(turn) = &mut self.turn {
            if !output.is_empty() || !reasoning.is_empty() {
                turn.first.get_or_insert_with(Instant::now);
            }
            turn.writing = !output.is_empty();
        }
    }

    pub(super) fn record_reply(&mut self, input: u32, output: u32, estimated: bool, elapsed: f32) {
        if let Some(turn) = &mut self.turn {
            turn.record(
                Measurement {
                    input,
                    output,
                    input_estimated: estimated,
                    output_estimated: estimated,
                    seconds: elapsed,
                    ..Default::default()
                },
                None,
            );
        }
    }

    pub(super) fn finish_turn(&mut self) -> Option<Receipt> {
        let turn = self.turn.take()?;
        if matches!(self.stats.last, LastRequest::Pending(_)) {
            self.stats.last = LastRequest::Unavailable;
        }
        Some(turn.receipt(self.stats.last.measured()))
    }

    fn picker_scope(&self, streaming: bool) -> super::catalog::Scope {
        super::catalog::Scope::for_screen(
            self.recovery,
            self.planning,
            if streaming {
                super::catalog::Source::Streaming
            } else {
                super::catalog::Source::Input
            },
        )
    }

    fn handle_picker_key(
        &mut self,
        key: KeyEvent,
        streaming: bool,
        model: &str,
        directory: &Path,
    ) -> Result<Option<String>> {
        let out = self.handle_picker_key_inner(key, streaming, model, directory);
        if !self.picker.open {
            self.focus = input::Focus::Editor;
        }
        out
    }

    fn handle_picker_key_inner(
        &mut self,
        key: KeyEvent,
        streaming: bool,
        model: &str,
        directory: &Path,
    ) -> Result<Option<String>> {
        let scope = self.picker_scope(streaming);
        let matches = self.picker.matches(scope);
        let rows = terminal::size().map_or(30, |(_, h)| h);
        self.picker.sync(rows, matches.len());
        match key.code {
            KeyCode::Esc => {
                self.picker.close();
                Ok(None)
            }
            KeyCode::Char('c') if key.modifiers == KeyModifiers::CONTROL => {
                self.picker.close();
                Ok(None)
            }
            KeyCode::Up => {
                self.picker.step_wrap(-1);
                Ok(None)
            }
            KeyCode::Down => {
                self.picker.step_wrap(1);
                Ok(None)
            }
            KeyCode::PageUp => {
                self.picker.advance(-self.picker.page_size());
                Ok(None)
            }
            KeyCode::PageDown => {
                self.picker.advance(self.picker.page_size());
                Ok(None)
            }
            KeyCode::Home => {
                self.picker.home();
                Ok(None)
            }
            KeyCode::End => {
                self.picker.end();
                Ok(None)
            }
            KeyCode::Backspace => {
                if self.picker.inline_draft {
                    self.draft.backspace();
                    if let Some((_, query)) = self.draft.slash_context_at_caret() {
                        self.picker.sync_inline_query(&query);
                    } else {
                        self.picker.close();
                    }
                } else if !self.picker.backspace() {
                    self.picker.close();
                }
                Ok(None)
            }
            KeyCode::Left if self.picker.inline_draft => {
                self.picker.close();
                self.draft.left();
                Ok(None)
            }
            KeyCode::Right if self.picker.inline_draft => {
                self.picker.close();
                self.draft.right();
                Ok(None)
            }
            KeyCode::Char('u' | 'w') if key.modifiers == KeyModifiers::CONTROL => {
                if self.picker.inline_draft {
                    if let Some((tail_len, _)) = self.draft.slash_context_at_caret() {
                        self.draft.replace_tail_text(tail_len, "");
                    }
                    self.picker.close();
                } else if !self.picker.clear_query() {
                    self.picker.close();
                }
                Ok(None)
            }
            KeyCode::Tab => {
                if let Some(entry) = matches.get(self.picker.selected)
                    && self.picker.from_slash
                {
                    let key_text = entry.key;
                    let is_inline = self.picker.inline_draft;
                    self.picker.close();
                    if is_inline {
                        if let Some((tail_len, _)) = self.draft.slash_context_at_caret() {
                            self.draft
                                .replace_tail_text(tail_len, &format!("{key_text} "));
                        } else {
                            self.draft.insert(&format!("{key_text} "));
                        }
                    } else {
                        self.draft.insert(&format!("{key_text} "));
                    }
                } else {
                    self.picker.step_wrap(1);
                }
                Ok(None)
            }
            KeyCode::Enter => {
                if self.picker.inline_draft {
                    if let Some(entry) = matches.get(self.picker.selected) {
                        let key_text = entry.key;
                        self.picker.close();
                        if let Some((tail_len, _)) = self.draft.slash_context_at_caret() {
                            self.draft
                                .replace_tail_text(tail_len, &format!("{key_text} "));
                        } else {
                            self.draft.insert(&format!("{key_text} "));
                        }
                    } else {
                        self.picker.close();
                    }
                    return Ok(None);
                }
                let Some(entry) = matches.get(self.picker.selected) else {
                    return Ok(None);
                };
                let cmd = entry.key.to_owned();
                self.picker.close();
                if cmd == "/status" && !streaming {
                    self.status_panel(model, directory)?;
                    return Ok(None);
                }
                self.submitted_draft = None;
                Ok(Some(cmd))
            }
            KeyCode::Char(' ') if text_key(key) && self.picker.from_slash => {
                if self.picker.inline_draft {
                    self.picker.close();
                    self.draft.insert(" ");
                } else {
                    let typed = format!("/{} ", self.picker.query);
                    self.picker.close();
                    self.draft.insert(&typed);
                }
                Ok(None)
            }
            KeyCode::Char('/')
                if text_key(key) && self.picker.from_slash && !self.picker.query.is_empty() =>
            {
                if self.picker.inline_draft {
                    self.picker.close();
                    self.draft.insert("/");
                } else {
                    let typed = format!("/{}/", self.picker.query);
                    self.picker.close();
                    self.draft.insert(&typed);
                }
                Ok(None)
            }
            #[cfg(windows)]
            _ if is_paste_key_event(key) => {
                if let Ok(Some(text)) = selection::paste() {
                    if self.picker.inline_draft {
                        self.picker.close();
                        self.draft.paste(&text);
                    } else {
                        for ch in text.chars() {
                            self.picker.push_char(ch);
                        }
                    }
                }
                Ok(None)
            }
            KeyCode::Char(ch) if text_key(key) && !ch.is_control() => {
                if self.picker.inline_draft {
                    let mut buf = [0u8; 4];
                    self.draft.insert(ch.encode_utf8(&mut buf));
                    if let Some((_, query)) = self.draft.slash_context_at_caret() {
                        self.picker.sync_inline_query(&query);
                    } else {
                        self.picker.close();
                    }
                } else {
                    self.picker.push_char(ch);
                }
                Ok(None)
            }
            _ => Ok(None),
        }
    }

    fn menu(&self, directory: &Path) -> Vec<MenuItem> {
        if self.picker.open || self.menu_closed || self.nav.is_some() {
            return Vec::new();
        }
        let prefix = self.draft.completion_prefix();
        if !self.recovery
            && let Some(query) = super::attachment_prefix(prefix.rsplit('\n').next().unwrap_or(""))
        {
            return self.at_mentions(directory, query);
        }
        Vec::new()
    }

    fn at_mentions(&self, directory: &Path, query: &str) -> Vec<MenuItem> {
        let mut out = Vec::new();
        let raw_q = query.trim_start_matches('"');
        let path_mode = query.starts_with('"') || raw_q.contains('/');
        let needle = raw_q.to_lowercase();

        if !path_mode {
            let mut matched_mentions: Vec<(u8, u8, MenuItem)> = Vec::new();
            for src in &self.mentions {
                let name_lower = src.name.to_lowercase();
                let desc_lower = src.description.to_lowercase();
                let rank = if needle.is_empty() || name_lower == needle {
                    0
                } else if name_lower.starts_with(&needle) {
                    1
                } else if name_lower.contains(&needle) {
                    2
                } else if desc_lower.contains(&needle) {
                    3
                } else {
                    continue;
                };
                let (kind_order, glyph, badge, kind) = match src.kind {
                    MentionKind::Skill => (
                        0u8,
                        "✦",
                        tr!("Скилл", "Skill").to_owned(),
                        MenuKind::Skill(src.name.clone()),
                    ),
                    MentionKind::Tool => (
                        1u8,
                        "⚙",
                        tr!("Инструмент", "Tool").to_owned(),
                        MenuKind::Tool(src.name.clone()),
                    ),
                    MentionKind::McpTool => (
                        2u8,
                        "⚙",
                        "MCP".to_owned(),
                        MenuKind::McpTool(src.name.clone()),
                    ),
                };
                matched_mentions.push((
                    rank,
                    kind_order,
                    MenuItem {
                        key: format!("{glyph} @{}", src.name),
                        badge,
                        detail: src.description.clone(),
                        kind,
                    },
                ));
            }
            matched_mentions.sort_by(|a, b| {
                a.0.cmp(&b.0)
                    .then_with(|| a.1.cmp(&b.1))
                    .then_with(|| a.2.key.to_lowercase().cmp(&b.2.key.to_lowercase()))
            });
            out.extend(matched_mentions.into_iter().map(|(_, _, item)| item));
        }

        for (path, label) in super::attachment_choices(directory, query) {
            out.push(MenuItem {
                key: path,
                badge: label.to_owned(),
                detail: String::new(),
                kind: MenuKind::File,
            });
        }
        out
    }

    fn complete_menu_item(&mut self, directory: &Path, item: &MenuItem) -> Option<String> {
        let prefix = self.draft.completion_prefix();
        match &item.kind {
            MenuKind::Skill(name) => {
                if let Some(query) =
                    super::attachment_prefix(prefix.rsplit('\n').next().unwrap_or(""))
                {
                    let remove = query.graphemes(true).count() + 1;
                    self.draft
                        .replace_tail_part(remove, Part::Skill { name: name.clone() });
                    self.menu_closed = true;
                }
                None
            }
            MenuKind::Tool(name) | MenuKind::McpTool(name) => {
                if let Some(query) =
                    super::attachment_prefix(prefix.rsplit('\n').next().unwrap_or(""))
                {
                    let remove = query.graphemes(true).count() + 1;
                    self.draft
                        .replace_tail_part(remove, Part::Tool { name: name.clone() });
                    self.menu_closed = true;
                }
                None
            }
            MenuKind::File => self.complete(directory, &item.key),
        }
    }

    fn complete(&mut self, directory: &Path, item: &str) -> Option<String> {
        let prefix = self.draft.completion_prefix();
        if let Some(rest) = item.strip_prefix('@') {
            if let Some(query) = super::attachment_prefix(prefix.rsplit('\n').next().unwrap_or(""))
            {
                let remove = query.graphemes(true).count() + 1;
                if item.ends_with('/') {
                    self.draft.replace_tail_text(remove, item);
                    self.menu_closed = false;
                } else {
                    let clean = rest.trim_matches('"').to_owned();
                    match super::files::inspect(directory, &clean) {
                        Ok(super::files::Kind::Directory) => {
                            let dir_token = if clean.contains(char::is_whitespace) {
                                format!("@\"{clean}/")
                            } else {
                                format!("@{clean}/")
                            };
                            self.draft.replace_tail_text(remove, &dir_token);
                            self.menu_closed = false;
                        }
                        Ok(super::files::Kind::Large(size)) => {
                            let part = if self.dialog_mode() == DialogMode::Agent {
                                Part::Reference { path: clean, size }
                            } else {
                                Part::File(clean)
                            };
                            self.draft.replace_tail_part(remove, part);
                            self.menu_closed = true;
                        }
                        Ok(super::files::Kind::Binary(size)) => {
                            self.draft
                                .replace_tail_part(remove, Part::Reference { path: clean, size });
                            self.menu_closed = true;
                        }
                        Ok(super::files::Kind::Text) => {
                            self.draft.replace_tail_part(remove, Part::File(clean));
                            self.menu_closed = true;
                        }
                        Ok(super::files::Kind::Image) => {
                            let label = Path::new(&clean)
                                .file_name()
                                .map(|n| n.to_string_lossy().into_owned())
                                .unwrap_or_else(|| clean.clone());
                            self.draft.replace_tail_part(
                                remove,
                                Part::Image(super::draft::ImagePart {
                                    label,
                                    path: Some(clean),
                                    decoded: None,
                                }),
                            );
                            self.menu_closed = true;
                        }
                        Err(error) => {
                            self.notice(&error.to_string());
                            self.menu_closed = true;
                        }
                    }
                }
            }
            return None;
        }
        let token = prefix.split_whitespace().last().unwrap_or("");
        self.draft
            .replace_tail_text(token.graphemes(true).count(), "");
        self.menu_closed = true;
        Some(item.to_owned())
    }

    fn chat_mouse(&mut self, mouse: MouseEvent, menu_count: usize) -> Option<input::HitTarget> {
        match mouse.kind {
            MouseEventKind::ScrollUp | MouseEventKind::ScrollDown => {
                match input::route(Event::Mouse(mouse), &self.layout, &mut self.focus) {
                    Some(input::UiAction::ScrollPicker(delta)) => {
                        if self.picker.open {
                            self.picker.advance(if delta < 0 { -1 } else { 1 });
                        } else if menu_count > 0 {
                            if delta < 0 {
                                self.selected = (self.selected.min(menu_count - 1) + menu_count
                                    - 1)
                                    % menu_count;
                            } else {
                                self.selected =
                                    (self.selected.min(menu_count - 1) + 1) % menu_count;
                            }
                        }
                    }
                    Some(input::UiAction::ScrollTabs(delta)) => {
                        self.scroll_tab_bar(if delta < 0 { -1 } else { 1 });
                    }
                    Some(input::UiAction::ScrollRail(delta)) => {
                        let step = usize::from(delta.unsigned_abs()).max(2);
                        let max_scroll = self.overview.files.len().saturating_sub(1);
                        if delta < 0 {
                            self.overview.files_scroll =
                                self.overview.files_scroll.saturating_sub(step);
                        } else {
                            self.overview.files_scroll = self
                                .overview
                                .files_scroll
                                .saturating_add(step)
                                .min(max_scroll);
                        }
                    }
                    Some(input::UiAction::ScrollHistory(delta)) => {
                        let step = usize::from(delta.unsigned_abs()).max(3);
                        self.scroll_anchor = None;
                        if delta < 0 {
                            self.scroll = self.scroll.saturating_add(step);
                        } else {
                            self.scroll = self.scroll.saturating_sub(step);
                        }
                    }
                    _ => {}
                }
                None
            }
            MouseEventKind::Down(MouseButton::Right) => {
                if let Some((_, _, target)) = self.hits.hit(mouse.column, mouse.row) {
                    match target.clone() {
                        input::HitTarget::OverviewFolder
                        | input::HitTarget::OverviewToggleWorkspace => {
                            return Some(input::HitTarget::OverviewContextMenu {
                                rel: None,
                                is_dir: true,
                            });
                        }
                        input::HitTarget::OverviewToggleDir(rel)
                        | input::HitTarget::OverviewAttachDir(rel) => {
                            return Some(input::HitTarget::OverviewContextMenu {
                                rel: Some(rel),
                                is_dir: true,
                            });
                        }
                        input::HitTarget::OverviewAttachFile(rel) => {
                            return Some(input::HitTarget::OverviewContextMenu {
                                rel: Some(rel),
                                is_dir: false,
                            });
                        }
                        _ => {}
                    }
                }
                if let Some(view) = &self.viewport {
                    let row = usize::from(mouse.row);
                    let col = usize::from(mouse.column);
                    if row >= view.top
                        && row < view.top + view.rows.len()
                        && col >= view.left
                        && col < view.left + view.width
                    {
                        let abs_idx = view.start + (row - view.top);
                        if let Some(hist_row) =
                            self.cache.as_ref().and_then(|c| c.rows.get(abs_idx))
                            && !hist_row.line.is_blank()
                        {
                            return Some(input::HitTarget::UserMessageMenu(hist_row.message_id));
                        }
                    }
                }
                None
            }
            MouseEventKind::Down(MouseButton::Left) => {
                if self.hits.mouse_down(mouse.column, mouse.row) {
                    self.selection = None;
                } else if self.layout.text.contains(mouse.column, mouse.row) {
                    self.selection = None;
                    self.history_focus = None;
                    self.focus = input::Focus::Editor;
                    self.place_caret_at(mouse.column, mouse.row);
                } else {
                    self.selection = self.viewport.as_ref().and_then(|view| view.begin(mouse));
                    if self.selection.is_some() {
                        self.hovered_user_msg = None;
                    }
                }
                None
            }
            MouseEventKind::Up(MouseButton::Left) => {
                if let Some(target) = self.hits.mouse_up(mouse.column, mouse.row) {
                    self.last_left_click = None;
                    return Some(target);
                }
                if let (Some(view), Some(selection)) = (&self.viewport, &mut self.selection) {
                    let url = selection.release_link(view, mouse);
                    selection.extend(view, mouse);
                    if let Some(url) = url {
                        self.selection = None;
                        self.last_left_click = None;
                        if let Err(error) = selection::open_url(&url) {
                            self.notice(&error.to_string());
                        }
                    } else if selection.is_empty() {
                        // A plain click without dragging must not leave a zero-width selection
                        // that blocks live activity-row timer redraws.
                        self.selection = None;
                        if let Some(toggle) =
                            self.double_click_reasoning_target(mouse.column, mouse.row)
                        {
                            return Some(toggle);
                        }
                    } else {
                        self.last_left_click = None;
                    }
                }
                None
            }
            MouseEventKind::Drag(MouseButton::Left) => {
                self.hits.mouse_drag(mouse.column, mouse.row);
                if let (Some(view), Some(selection)) = (&self.viewport, &mut self.selection) {
                    selection.extend(view, mouse);
                    if usize::from(mouse.row) <= view.top {
                        self.scroll = self.scroll.saturating_add(1);
                    } else if usize::from(mouse.row) >= view.top + view.rows.len().saturating_sub(1)
                    {
                        self.scroll = self.scroll.saturating_sub(1);
                    }
                }
                None
            }
            _ => None,
        }
    }

    fn reasoning_target_at(&self, col: u16, row: u16) -> Option<input::HitTarget> {
        let view = self.viewport.as_ref()?;
        let r = usize::from(row);
        let c = usize::from(col);
        if r < view.top
            || r >= view.top + view.rows.len()
            || c < view.left
            || c >= view.left + view.width
        {
            return None;
        }
        let abs_idx = view.start + (r - view.top);
        if let Some(target) = self
            .cache
            .as_ref()
            .and_then(|cache| cache.rows.get(abs_idx))
            .and_then(|hr| hr.reasoning_toggle.clone())
        {
            return Some(target);
        }
        if let Some((start, end)) = self.live_reasoning_rows
            && abs_idx >= start
            && abs_idx < end
        {
            return Some(input::HitTarget::LiveReasoningToggle);
        }
        None
    }

    fn double_click_reasoning_target(&mut self, col: u16, row: u16) -> Option<input::HitTarget> {
        let now = Instant::now();
        let Some(target) = self.reasoning_target_at(col, row) else {
            self.last_left_click = None;
            return None;
        };
        let is_double = self
            .last_left_click
            .is_some_and(|(prev_at, prev_col, prev_row)| {
                now.saturating_duration_since(prev_at) <= Duration::from_millis(400)
                    && prev_col.abs_diff(col) <= 2
                    && prev_row.abs_diff(row) <= 2
            });
        if is_double {
            self.last_left_click = None;
            Some(target)
        } else {
            self.last_left_click = Some((now, col, row));
            None
        }
    }

    fn copy_selection(&mut self) -> bool {
        let (Some(view), Some(selection)) = (&self.viewport, &self.selection) else {
            return false;
        };
        let cached = self
            .cache
            .as_ref()
            .map_or(&[][..], |cache| cache.rows.as_slice());
        let live = view
            .rows
            .iter()
            .enumerate()
            .map(|(i, line)| (view.start + i, line))
            .filter(|(row, _)| *row >= cached.len());
        let Some(text) = selection.text(
            cached
                .iter()
                .enumerate()
                .map(|(i, r)| (i, &r.line))
                .chain(live),
        ) else {
            return false;
        };
        match selection::copy(&text) {
            Ok(()) => self.notice(tr!("Скопировано.", "Copied.")),
            Err(error) => self.notice(&error.to_string()),
        }
        self.armed = false;
        true
    }

    fn place_caret_at(&mut self, col: u16, row: u16) {
        let Some((content_x, first_row, layout)) = &self.draft_layout else {
            return;
        };
        if layout.lines.is_empty() {
            return;
        }
        let vis_row = if row < *first_row {
            0
        } else {
            usize::from(row - *first_row).min(layout.lines.len().saturating_sub(1))
        };
        let target_col = usize::from(col.saturating_sub(*content_x));
        if let Some(stop) = layout.stop_at(vis_row, target_col) {
            self.draft.set_caret(stop);
        }
    }

    fn inspect_chip(&mut self, part_index: usize) -> Result<()> {
        let Some(part) = self.draft.part(part_index).cloned() else {
            return Ok(());
        };
        let (title, text) = match part {
            Part::Paste(body) => {
                let count = body.lines().count().max(1);
                (trf!("Вставка · {} строк", "Paste · {} lines", count), body)
            }
            Part::File(path) => (tr!("Файл", "File").to_owned(), path),
            Part::Directory(path) => (
                tr!("Папка", "Folder").to_owned(),
                format!("{}/", path.trim_end_matches('/')),
            ),
            Part::Skill { name } => (tr!("Скилл", "Skill").to_owned(), name),
            Part::Tool { name } => (tr!("Инструмент", "Tool").to_owned(), name),
            Part::Reference { path, size } => (
                tr!("Ссылка на файл", "File reference").to_owned(),
                format!("{path}\n{}", super::draft::human_bytes(size)),
            ),
            Part::Image(image) => (
                tr!("Изображение", "Image").to_owned(),
                image.path.unwrap_or(image.label),
            ),
            Part::Text(_) => return Ok(()),
        };
        let width = usize::from(terminal::size()?.0)
            .saturating_sub(8)
            .clamp(36, 96)
            .saturating_sub(4);
        let mut lines = Vec::new();
        for raw in text.lines() {
            if raw.is_empty() {
                lines.push(Line::new());
            } else {
                lines.extend(render::wrap(&Line::of(raw, Style::fg(render::FG)), width));
            }
        }
        if lines.is_empty() {
            lines.push(Line::new());
        }
        self.overlay(&title, lines)
    }

    fn handle_hit(
        &mut self,
        target: input::HitTarget,
        directory: &Path,
        model: &str,
    ) -> Result<Option<String>> {
        match target {
            input::HitTarget::TabScroll(delta) => {
                self.scroll_tab_bar(isize::from(delta));
                Ok(None)
            }
            input::HitTarget::Tab(index) => Ok(Some(super::tabs::encode_control(
                super::tabs::TabCommand::Switch(index),
            ))),
            input::HitTarget::CloseTab(index) => {
                if self.last_streaming {
                    let is_active = self.tab_bar.get(index).is_some_and(|item| item.active);
                    if is_active {
                        if self.confirm_close_busy_tab()? {
                            return Ok(Some(super::tabs::encode_control(
                                super::tabs::TabCommand::CloseActive,
                            )));
                        }
                        return Ok(None);
                    }
                }
                Ok(Some(super::tabs::encode_control(
                    super::tabs::TabCommand::Close(index),
                )))
            }
            input::HitTarget::NewTab => Ok(Some(super::tabs::encode_control(
                super::tabs::TabCommand::New,
            ))),
            input::HitTarget::RestoreTab => Ok(Some(super::tabs::encode_control(
                super::tabs::TabCommand::Restore,
            ))),
            input::HitTarget::ComposerAdd => {
                self.attach_menu(directory)?;
                Ok(None)
            }
            input::HitTarget::ComposerSubmit => {
                if self.draft.is_empty()
                    || (self.draft.chips() == 0 && self.draft.plain().trim().is_empty())
                {
                    return Ok(None);
                }
                if self.last_streaming && self.draft.slash_command().is_none() {
                    self.queue_current_draft()?;
                    return Ok(None);
                }
                if let Some(command) = self.draft.slash_command()
                    && super::catalog::parse(&command).is_some_and(|(key, _)| key == "/status")
                {
                    self.draft.clear();
                    if self.last_streaming {
                        return Ok(Some(command));
                    }
                    self.status_panel(model, directory)?;
                    return Ok(None);
                }
                Ok(Some(self.submit_draft()))
            }
            input::HitTarget::ChipInspect(part_index) => {
                match self.draft.expand_paste(part_index) {
                    Ok(true) => {
                        self.selection = None;
                        self.selected = 0;
                        self.menu_closed = false;
                        self.armed = false;
                    }
                    Ok(false) => {
                        self.inspect_chip(part_index)?;
                    }
                    Err((lines, bytes)) => {
                        let kb = bytes.div_ceil(1024);
                        self.notice(&trf!(
                            "Вставка слишком большая для поля ввода ({lines} строк, {kb} КБ, лимит {} строк / {} КБ) — открыт просмотр.",
                            "Paste is too large to expand inline ({lines} lines, {kb} KiB; limit {} lines / {} KiB) — opened preview.",
                            super::draft::Draft::PASTE_EXPAND_MAX_LINES,
                            super::draft::Draft::PASTE_EXPAND_MAX_BYTES / 1024
                        ));
                        self.inspect_chip(part_index)?;
                    }
                }
                Ok(None)
            }
            input::HitTarget::ChipRemove(part_index) => {
                if self.draft.remove_part(part_index) {
                    self.selection = None;
                    self.selected = 0;
                    self.menu_closed = false;
                    self.armed = false;
                }
                Ok(None)
            }
            input::HitTarget::ModelButton => Ok(Some("/model".into())),
            input::HitTarget::ReasoningButton => Ok(Some("/reasoning".into())),
            input::HitTarget::AccessButton => {
                if self.last_streaming {
                    return Ok(Some("/permissions".into()));
                }
                self.access_menu()?;
                Ok(None)
            }
            input::HitTarget::OverviewToggle => {
                self.toggle_overview(model, directory)?;
                Ok(None)
            }
            input::HitTarget::OverviewTasks => Ok(Some("/tasks".into())),
            input::HitTarget::OverviewChanges => {
                self.open_diff_viewer(None)?;
                Ok(None)
            }
            input::HitTarget::OverviewChangeFile(index) => {
                self.open_diff_viewer(Some(index))?;
                Ok(None)
            }
            input::HitTarget::OverviewToggleMcp => {
                self.overview_mcp_open = !self.overview_mcp_open;
                self.overview.mcp_open = self.overview_mcp_open;
                self.hits.invalidate();
                Ok(None)
            }
            input::HitTarget::OverviewMcp => Ok(Some("/mcp".into())),
            input::HitTarget::OverviewFolder => Ok(Some("/cd".into())),
            input::HitTarget::OverviewToggleWorkspace => {
                let currently_collapsed = self
                    .layout
                    .rail
                    .map(|r| {
                        overview::plan_rail(r.h, &self.overview, self.workspace_fold)
                            .workspace_collapsed
                    })
                    .unwrap_or(self.workspace_fold == overview::WorkspaceFold::ManualCollapsed);
                self.workspace_fold = if currently_collapsed {
                    overview::WorkspaceFold::ManualExpanded
                } else {
                    overview::WorkspaceFold::ManualCollapsed
                };
                self.hits.invalidate();
                Ok(None)
            }
            input::HitTarget::ToggleChatTasks => {
                let auto_expand = self.overview.steps.len() <= 4;
                let current = self.chat_tasks_expanded.unwrap_or(auto_expand);
                self.chat_tasks_expanded = Some(!current);
                self.hits.invalidate();
                Ok(None)
            }
            input::HitTarget::CancelCompaction => Ok(None),
            input::HitTarget::OverviewToggleDir(rel) => {
                if !self.explorer_expanded.remove(&rel) {
                    self.explorer_expanded.insert(rel);
                }
                self.overview.files = overview::scan_explorer(directory, &self.explorer_expanded);
                self.overview.files_scroll = self
                    .overview
                    .files_scroll
                    .min(self.overview.files.len().saturating_sub(1));
                self.hits.invalidate();
                Ok(None)
            }
            input::HitTarget::OverviewAttachDir(rel) => {
                self.attach_explorer_entry(directory, &rel);
                Ok(None)
            }
            input::HitTarget::OverviewAttachFile(rel) => {
                self.attach_explorer_entry(directory, &rel);
                Ok(None)
            }
            input::HitTarget::OverviewContextMenu { rel, is_dir } => {
                self.overview_context_menu(directory, rel.as_deref(), is_dir)
            }
            input::HitTarget::OverviewContext | input::HitTarget::ContextHint => {
                self.status_panel(model, directory)?;
                Ok(None)
            }
            input::HitTarget::DesktopPause => Ok(self
                .desktop_active
                .then(|| super::desktop::PAUSE_COMMAND.to_owned())),
            input::HitTarget::DesktopStop => Ok(self
                .desktop_active
                .then(|| super::desktop::STOP_COMMAND.to_owned())),
            input::HitTarget::DetailsHint => {
                self.selection = None;
                self.toggle_latest_details();
                Ok(None)
            }
            input::HitTarget::McpStatusButton => {
                let (cols, _) = terminal::size()?;
                if overview::visible(true, cols) {
                    if !self.overview_wanted {
                        self.overview_wanted = true;
                        self.overview_mcp_open = true;
                    } else {
                        self.overview_mcp_open = !self.overview_mcp_open;
                    }
                    self.overview.mcp_open = self.overview_mcp_open;
                    self.hits.invalidate();
                    Ok(None)
                } else {
                    Ok(Some("/mcp".into()))
                }
            }
            input::HitTarget::DismissNotice => {
                self.notice.clear();
                Ok(None)
            }
            input::HitTarget::StartAction(cmd) => Ok(Some(cmd.to_owned())),
            input::HitTarget::RetractQueued => {
                if self.return_queued_to_draft() {
                    self.notice(tr!(
                        "Сообщение возвращено из очереди в черновик.",
                        "Queued message returned to draft."
                    ));
                }
                Ok(None)
            }
            input::HitTarget::CommandsButton => {
                self.picker.open_over_draft();
                self.selection = None;
                Ok(None)
            }
            input::HitTarget::PickerClose => {
                self.picker.close();
                Ok(None)
            }
            input::HitTarget::PickerItem(index) => {
                if self.picker.open {
                    let scope = self.picker_scope(self.last_streaming);
                    let matches = self.picker.matches(scope);
                    if let Some(entry) = matches.get(index) {
                        let command = entry.key.to_owned();
                        let is_inline = self.picker.inline_draft;
                        self.picker.close();
                        if is_inline {
                            if let Some((tail_len, _)) = self.draft.slash_context_at_caret() {
                                self.draft
                                    .replace_tail_text(tail_len, &format!("{command} "));
                            } else {
                                self.draft.insert(&format!("{command} "));
                            }
                            return Ok(None);
                        }
                        if command == "/status" {
                            self.status_panel(model, directory)?;
                            return Ok(None);
                        }
                        self.submitted_draft = None;
                        return Ok(Some(command));
                    }
                    return Ok(None);
                }
                let items = self.menu(directory);
                if let Some(picked) = items.get(index).cloned()
                    && let Some(command) = self.complete_menu_item(directory, &picked)
                {
                    if super::catalog::parse(&command).is_some_and(|(key, _)| key == "/status") {
                        self.status_panel(model, directory)?;
                        return Ok(None);
                    }
                    self.submitted_draft = None;
                    return Ok(Some(command));
                }
                self.selected = 0;
                Ok(None)
            }
            input::HitTarget::DetailsToggle(_)
            | input::HitTarget::ReasoningToggle(_)
            | input::HitTarget::LiveReasoningToggle
            | input::HitTarget::ToolsToggle(_)
            | input::HitTarget::ToolItemToggle(_)
            | input::HitTarget::UserPasteToggle(_)
            | input::HitTarget::ScrollLatest => {
                self.selection = None;
                self.apply_history_target(target);
                Ok(None)
            }
            _ => Ok(None),
        }
    }

    fn attach_explorer_entry(&mut self, directory: &Path, rel: &str) {
        let clean = rel.trim_end_matches('/').to_owned();
        if clean.is_empty() {
            return;
        }
        match super::files::inspect(directory, &clean) {
            Ok(super::files::Kind::Directory) => {
                self.draft.insert_part(Part::Directory(clean));
                self.focus = input::Focus::Editor;
                self.selection = None;
                self.menu_closed = true;
                self.armed = false;
            }
            Ok(super::files::Kind::Text) => {
                self.draft.insert_part(Part::File(clean));
                self.focus = input::Focus::Editor;
                self.selection = None;
                self.menu_closed = true;
                self.armed = false;
            }
            Ok(super::files::Kind::Large(size)) => {
                let part = if self.dialog_mode() == DialogMode::Agent {
                    Part::Reference { path: clean, size }
                } else {
                    Part::File(clean)
                };
                self.draft.insert_part(part);
                self.focus = input::Focus::Editor;
                self.selection = None;
                self.menu_closed = true;
                self.armed = false;
            }
            Ok(super::files::Kind::Binary(size)) => {
                self.draft
                    .insert_part(Part::Reference { path: clean, size });
                self.focus = input::Focus::Editor;
                self.selection = None;
                self.menu_closed = true;
                self.armed = false;
            }
            Ok(super::files::Kind::Image) => {
                let label = Path::new(&clean)
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| clean.clone());
                self.draft.insert_part(Part::Image(super::draft::ImagePart {
                    label,
                    path: Some(clean),
                    decoded: None,
                }));
                self.focus = input::Focus::Editor;
                self.selection = None;
                self.menu_closed = true;
                self.armed = false;
            }
            Err(error) => {
                self.notice(&error.to_string());
            }
        }
    }

    fn overview_context_menu(
        &mut self,
        directory: &Path,
        rel: Option<&str>,
        is_dir: bool,
    ) -> Result<Option<String>> {
        let title = match rel {
            Some(path) if is_dir => format!("{}/", path.trim_end_matches('/')),
            Some(path) => path.to_owned(),
            None => self.overview.project.clone(),
        };
        let options: Vec<String> = match (rel, is_dir) {
            (None, _) => vec![
                tr!("Открыть в проводнике", "Open in Explorer").into(),
                tr!(
                    "Сменить рабочую папку (/cd)",
                    "Change workspace folder (/cd)"
                )
                .into(),
            ],
            (Some(_), true) => vec![
                tr!("Открыть в проводнике", "Open in Explorer").into(),
                tr!("Вставить папку в чат", "Attach folder to chat").into(),
                tr!("Раскрыть / свернуть", "Expand / collapse").into(),
            ],
            (Some(_), false) => vec![
                tr!("Показать в проводнике", "Reveal in Explorer").into(),
                tr!("Вставить файл в чат", "Attach file to chat").into(),
            ],
        };
        let Some(pick) = self.choose(&title, &options)? else {
            return Ok(None);
        };
        match (rel, is_dir, pick) {
            (None, _, 0) => match super::files::reveal_in_explorer(directory, None, false) {
                Ok(()) => self.notice(tr!("Открыто в проводнике.", "Opened in Explorer.")),
                Err(error) => self.notice(&error.to_string()),
            },
            (None, _, 1) => return Ok(Some("/cd".into())),
            (Some(path), true, 0) => {
                match super::files::reveal_in_explorer(directory, Some(path), false) {
                    Ok(()) => self.notice(tr!("Открыто в проводнике.", "Opened in Explorer.")),
                    Err(error) => self.notice(&error.to_string()),
                }
            }
            (Some(path), true, 1) => {
                self.attach_explorer_entry(directory, path);
            }
            (Some(path), true, 2) => {
                if !self.explorer_expanded.remove(path) {
                    self.explorer_expanded.insert(path.to_owned());
                }
                self.overview.files = overview::scan_explorer(directory, &self.explorer_expanded);
                self.overview.files_scroll = self
                    .overview
                    .files_scroll
                    .min(self.overview.files.len().saturating_sub(1));
                self.hits.invalidate();
            }
            (Some(path), false, 0) => {
                match super::files::reveal_in_explorer(directory, Some(path), true) {
                    Ok(()) => self.notice(tr!("Открыто в проводнике.", "Opened in Explorer.")),
                    Err(error) => self.notice(&error.to_string()),
                }
            }
            (Some(path), false, 1) => {
                self.attach_explorer_entry(directory, path);
            }
            _ => {}
        }
        Ok(None)
    }

    fn attach_menu(&mut self, directory: &Path) -> Result<()> {
        let mut options: Vec<String> = Vec::new();
        let mut actions: Vec<Option<String>> = Vec::new();
        #[cfg(windows)]
        {
            options.push(
                tr!(
                    "Вставить из буфера · Ctrl+V / Alt+V / F7",
                    "Paste from clipboard · Ctrl+V / Alt+V / F7"
                )
                .into(),
            );
            actions.push(Some("__clipboard__".into()));
        }
        options.push(
            tr!(
                "Выбрать скилл, инструмент или файл через @…",
                "Pick a skill, tool, or file with @…"
            )
            .into(),
        );
        actions.push(Some("__at__".into()));
        let suggestions = super::attachment_choices(directory, "");
        for (name, _) in suggestions.into_iter().take(6) {
            if !name.ends_with('/') {
                options.push(name.clone());
                actions.push(Some(name));
            }
        }
        let Some(pick) = self.choose(tr!("Добавить в сообщение", "Attach to message"), &options)?
        else {
            return Ok(());
        };
        match actions.get(pick).and_then(|a| a.as_deref()) {
            #[cfg(windows)]
            Some("__clipboard__") => self.paste_clipboard(),
            Some("__at__") => {
                let prefix = self.draft.completion_prefix();
                if !prefix.is_empty() && !prefix.ends_with(char::is_whitespace) {
                    self.draft.insert(" @");
                } else {
                    self.draft.insert("@");
                }
                self.menu_closed = false;
                self.selected = 0;
            }
            Some(at_item) => {
                let prefix = self.draft.completion_prefix();
                if !prefix.is_empty() && !prefix.ends_with(char::is_whitespace) {
                    self.draft.insert(" @");
                } else {
                    self.draft.insert("@");
                }
                let _ = self.complete(directory, at_item);
            }
            None => {}
        }
        Ok(())
    }

    fn toggle_latest_details(&mut self) {
        if let Some(key) = self.last_details_key {
            self.details.toggle_group(key);
        } else {
            self.notice(tr!(
                "Пока нет подробностей для раскрытия.",
                "No details to expand yet."
            ));
        }
    }

    fn toggle_latest_tools(&mut self) {
        if let Some(key) = self.last_details_key {
            self.details.toggle_tools(key);
        } else {
            self.notice(tr!(
                "Пока нет инструментов для раскрытия.",
                "No tools to expand yet."
            ));
        }
    }

    fn toggle_latest_reasoning(&mut self) {
        if self.last_streaming && self.live_reasoning_active {
            self.live_reasoning_open = !self.live_reasoning_open;
            return;
        }
        if let Some(key) = self.last_summary_key {
            self.details.toggle_reasoning(key);
        } else {
            self.notice(tr!(
                "У этого ответа нет рассуждений.",
                "This response has no reasoning."
            ));
        }
    }

    fn apply_history_target(&mut self, target: input::HitTarget) {
        match target {
            input::HitTarget::DetailsToggle(key) => self.details.toggle_group(key),
            input::HitTarget::ReasoningToggle(key) => self.details.toggle_reasoning(key),
            input::HitTarget::LiveReasoningToggle => {
                self.live_reasoning_open = !self.live_reasoning_open;
            }
            input::HitTarget::ToolsToggle(key) => self.details.toggle_tools(key),
            input::HitTarget::ToolItemToggle(key) => self.details.toggle_tool(key),
            input::HitTarget::UserPasteToggle(idx) => self.details.toggle_user_paste(idx),
            input::HitTarget::ScrollLatest => {
                self.scroll = 0;
                self.scroll_anchor = None;
            }
            _ => {}
        }
    }

    fn cycle_history_focus(&mut self, backwards: bool) {
        if self.history_actions.is_empty() {
            self.history_focus = None;
            return;
        }
        let next = match &self.history_focus {
            None => {
                if backwards {
                    self.history_actions.len() - 1
                } else {
                    0
                }
            }
            Some(current) => match self.history_actions.iter().position(|t| t == current) {
                Some(idx) if backwards => {
                    if idx == 0 {
                        self.history_focus = None;
                        return;
                    }
                    idx - 1
                }
                Some(idx) => {
                    if idx + 1 >= self.history_actions.len() {
                        self.history_focus = None;
                        return;
                    }
                    idx + 1
                }
                None => 0,
            },
        };
        self.history_focus = self.history_actions.get(next).cloned();
    }

    fn composer_content_width(&self) -> usize {
        let ed_w = usize::from(self.layout.editor.w);
        if ed_w < 8 {
            72
        } else {
            ed_w.saturating_sub(8).max(4)
        }
    }

    pub(in crate::native) fn draw_draft(&mut self, layout: &layout::Layout) -> Result<()> {
        let ed = layout.editor;
        if ed.w < 6 || ed.h < 5 {
            return Ok(());
        }
        let border_style = Style::fg(render::LINE);
        let input_bg = Style::plain().with_bg(render::INPUT_BG);
        let input_fg = Style::fg(render::INPUT_FG).with_bg(render::INPUT_BG);
        let dim_input = Style::dim().with_bg(render::INPUT_BG);
        let focus_input = Style::brand().with_bg(render::INPUT_BG);
        let frame = self
            .appearance
            .as_ref()
            .map_or(super::appearance::Border::default(), |a| a.layout().border)
            .frame();
        let inner_w = usize::from(ed.w).saturating_sub(2);
        let content_x = ed.x.saturating_add(4);
        let content_w = inner_w.saturating_sub(6).max(1);
        let text_rows = usize::from(layout.text.h).max(1);

        // Top border
        let mut top = Line::of(frame.tl, border_style);
        if self.planning {
            top.push(frame.line, border_style);
            top.push(
                tr!(" ПЛАН ", " PLAN "),
                Style::fg(render::BG).with_bg(render::BRAND).bold(),
            );
        }
        if let Some((q, true)) = &self.pending_questions {
            let badge = trf!(
                " Вопросы {}/{} › ",
                " Questions {}/{} › ",
                q.answered_count(),
                q.len()
            );
            let badge_w = badge.width();
            if top.width() + badge_w + 3 <= usize::from(ed.w) {
                top.push(frame.line, border_style);
                let badge_x = ed.x + top.width() as u16;
                top.push(
                    badge,
                    if self.is_hovered(1050) {
                        Style::fg(render::BG).with_bg(render::BRAND).bold()
                    } else {
                        Style::brand().with_bg(render::CHIP_BG).bold()
                    },
                );
                self.hits.push(
                    layout::Rect::new(badge_x, ed.y, badge_w as u16, 1),
                    1050,
                    input::HitTarget::QuestionsBadge,
                );
            }
        }
        top.push(
            frame
                .line
                .repeat(usize::from(ed.w).saturating_sub(top.width() + 1)),
            border_style,
        );
        top.push(frame.tr, border_style);
        put_line(
            &mut self.frame_out,
            usize::from(ed.x),
            usize::from(ed.y),
            &top,
            usize::from(ed.w),
        )?;

        // Text + chips rows inside INPUT_BG
        let inline = self.draft.layout_inline(content_w, text_rows);
        let first_text_row = if inline.total_lines <= 1 && layout.text.h >= 3 {
            layout.caret_row
        } else {
            layout.text.y
        };
        let is_empty = self.draft.is_empty();
        let can_submit =
            !is_empty && (self.draft.chips() > 0 || !self.draft.plain().trim().is_empty());

        for offset in 0..layout.text.h {
            let screen_row = layout.text.y + offset;
            let mut row = Line::of(frame.side, border_style);
            let is_primary = screen_row == first_text_row;
            if is_primary {
                let add_hov = self.is_hovered(1001);
                if add_hov {
                    row.push(" + ", Style::fg(render::BG).with_bg(render::BRAND).bold());
                } else {
                    row.push(" ", input_bg);
                    row.push("+", focus_input);
                    row.push(" ", input_bg);
                }
                self.hits.push(
                    layout::Rect::new(ed.x + 1, screen_row, 3, 1),
                    1001,
                    input::HitTarget::ComposerAdd,
                );
            } else {
                row.push("   ", input_bg);
            }

            let line_idx = screen_row.checked_sub(first_text_row).map(usize::from);
            if self.picker.open && is_empty && is_primary {
                let q = format!("/{}▏", self.picker.query);
                row.push(clip(&q, content_w), focus_input.bold());
            } else if is_empty && is_primary {
                row.push("▏", focus_input.bold());
                row.push(" ", input_bg);
                let placeholder = tr!("Напиши сообщение…", "Write a message…");
                row.push(clip(placeholder, content_w.saturating_sub(2)), dim_input);
            } else if let Some(idx) = line_idx
                && let Some(line) = inline.lines.get(idx)
            {
                let all_selected = self.draft.is_all_selected();
                let cmd_stops = self.draft.command_highlight_stops();
                let cmd_style = Style::brand().with_bg(render::CHIP_BG).bold();
                let mut used = 0usize;
                for span in &line.spans {
                    match span.kind {
                        super::draft::InlineKind::Text { stop } => {
                            let is_caret = !all_selected && stop == inline.caret_stop;
                            if is_caret && span.text == " " {
                                row.push("▏", focus_input.bold());
                            } else {
                                let style = if all_selected || is_caret {
                                    Style::fg(render::BG).with_bg(render::BRAND)
                                } else if cmd_stops.contains(&stop) {
                                    cmd_style
                                } else {
                                    input_fg
                                };
                                row.push(span.text.as_str(), style);
                            }
                        }
                        super::draft::InlineKind::ChipBody { part, stop } => {
                            let body_id = 2000 + (part as u64) * 2;
                            let hovered = self.is_hovered(body_id);
                            let style = if hovered {
                                Style::fg(render::BG).with_bg(render::BRAND).bold()
                            } else if all_selected || stop == inline.caret_stop {
                                Style::fg(render::BG).with_bg(render::BRAND)
                            } else {
                                Style::brand().with_bg(render::CHIP_BG)
                            };
                            row.push(span.text.as_str(), style);
                            self.hits.push(
                                layout::Rect::new(
                                    content_x + span.col as u16,
                                    screen_row,
                                    span.width as u16,
                                    1,
                                ),
                                body_id,
                                input::HitTarget::ChipInspect(part),
                            );
                        }
                        super::draft::InlineKind::ChipClose { part, .. } => {
                            let close_id = 2001 + (part as u64) * 2;
                            let style = if self.is_hovered(close_id) {
                                Style::fg(render::BG).with_bg(render::WARN).bold()
                            } else if all_selected {
                                Style::fg(render::BG).with_bg(render::BRAND)
                            } else {
                                Style::dim().with_bg(render::CHIP_BG)
                            };
                            row.push(span.text.as_str(), style);
                            self.hits.push(
                                layout::Rect::new(
                                    content_x + span.col as u16,
                                    screen_row,
                                    span.width as u16,
                                    1,
                                ),
                                close_id,
                                input::HitTarget::ChipRemove(part),
                            );
                        }
                    }
                    used += span.width;
                }
                // Thin caret marker when caret is at end of this line
                if !all_selected
                    && idx == inline.caret_row
                    && inline.caret_col == used
                    && used < content_w
                {
                    row.push("▏", focus_input.bold());
                }
            }

            let target_before_submit = 1 + 3 + content_w;
            if row.width() > target_before_submit {
                row = row.truncate(target_before_submit);
            }
            row.pad_to(target_before_submit, input_bg);

            if is_primary {
                let sub_hov = self.is_hovered(1002);
                if sub_hov {
                    row.push(
                        " ↵ ",
                        if can_submit {
                            Style::fg(render::BG).with_bg(render::BRAND).bold()
                        } else {
                            Style::fg(render::FG).with_bg(render::CHIP_BG)
                        },
                    );
                } else {
                    row.push(" ", input_bg);
                    row.push(
                        "↵",
                        if can_submit {
                            focus_input
                        } else {
                            Style::fg(render::LINE).with_bg(render::INPUT_BG)
                        },
                    );
                    row.push(" ", input_bg);
                }
                self.hits.push(
                    layout::Rect::new(ed.right().saturating_sub(4), screen_row, 3, 1),
                    1002,
                    input::HitTarget::ComposerSubmit,
                );
            } else {
                row.push("   ", input_bg);
            }
            row.push(frame.side, border_style);
            put_line(
                &mut self.frame_out,
                usize::from(ed.x),
                usize::from(screen_row),
                &row,
                usize::from(ed.w),
            )?;
        }

        // Caret position for terminal cursor
        let caret_y = if is_empty {
            first_text_row
        } else {
            (first_text_row + inline.caret_row as u16).min(layout.text.bottom().saturating_sub(1))
        };
        let caret_x = if is_empty {
            content_x
        } else {
            content_x + (inline.caret_col.min(content_w.saturating_sub(1)) as u16)
        };
        self.caret_pos = (caret_x, caret_y);
        self.draft_layout = Some((content_x, first_text_row, inline));

        // Thin divider line between input and settings (inset 2 cells from borders, inert)
        let mut div = Line::of(frame.side, border_style);
        let pad = if inner_w >= 6 { 2 } else { 1 };
        div.push(" ".repeat(pad), input_bg);
        div.push(
            "─".repeat(inner_w.saturating_sub(pad * 2)),
            Style::fg(render::DIVIDER).with_bg(render::INPUT_BG),
        );
        div.push(" ".repeat(pad), input_bg);
        div.push(frame.side, border_style);
        put_line(
            &mut self.frame_out,
            usize::from(ed.x),
            usize::from(layout.divider_row),
            &div,
            usize::from(ed.w),
        )?;

        // Settings row inside SETTINGS_BG: bold model ▾ · focus reasoning ▾ ... [Access ▾]
        let set_bg = Style::plain().with_bg(render::SETTINGS_BG);
        let set_dim = Style::dim().with_bg(render::SETTINGS_BG);
        let set_model = Style::fg(render::FG).with_bg(render::SETTINGS_BG).bold();
        let set_focus = Style::brand().with_bg(render::SETTINGS_BG).bold();
        let badge_style = Style::brand().with_bg(render::CHIP_BG).bold();
        let mode_label = self.permission_mode.label();
        let badge_text = format!(" {mode_label} ▾ ");
        let badge_w = badge_text.width();
        let left_pad = if inner_w >= 48 { 2 } else { 1 };
        let left_budget = inner_w.saturating_sub(badge_w + left_pad + 3);

        let short_model = self
            .last_model
            .rsplit(" / ")
            .next()
            .unwrap_or(&self.last_model);
        let model_name = clip(short_model, left_budget.saturating_sub(16).max(8));
        let model_w = model_name.width() + 2;

        let reason_label = match self.reasoning {
            super::Reasoning::Off => tr!("выкл", "off"),
            super::Reasoning::ProviderDefault => tr!("по умолчанию", "default"),
            other => other.label(),
        };
        let reason_text = format!("{reason_label} ▾");
        let reason_w = reason_text.width();

        let mut settings_line = Line::of(frame.side, border_style);
        settings_line.push(" ".repeat(left_pad), set_bg);
        let model_x = ed.x + 1 + left_pad as u16;
        let model_hov = self.is_hovered(1010);
        if model_hov {
            settings_line.push(
                format!("{model_name} ▾"),
                Style::brand().with_bg(render::CHIP_BG).bold(),
            );
        } else {
            settings_line.push(&model_name, set_model);
            settings_line.push(" ▾", set_dim);
        }
        self.hits.push(
            layout::Rect::new(model_x, layout.settings.y, model_w as u16, 1),
            1010,
            input::HitTarget::ModelButton,
        );
        if model_w + 5 + reason_w <= left_budget {
            settings_line.push(
                "  ·  ",
                Style::fg(render::LINE).with_bg(render::SETTINGS_BG),
            );
            let reason_x = model_x + model_w as u16 + 5;
            let reason_hov = self.is_hovered(1011);
            settings_line.push(
                &reason_text,
                if reason_hov {
                    Style::brand().with_bg(render::CHIP_BG).bold()
                } else {
                    set_focus
                },
            );
            self.hits.push(
                layout::Rect::new(reason_x, layout.settings.y, reason_w as u16, 1),
                1011,
                input::HitTarget::ReasoningButton,
            );
        }
        // Explicitly show special modes only (never "Agent"/"Агент" in normal mode).
        let special = if self.recovery {
            Some(tr!("Восстановление", "Recovery"))
        } else if self.planning {
            Some(tr!("План", "Plan"))
        } else if self.dialog_mode() == DialogMode::Chat {
            Some(tr!("Только чат", "Chat only"))
        } else if self.diagnose {
            Some(tr!("Диагностика", "Diagnose"))
        } else {
            None
        };
        if let Some(tag) = special {
            let extra = format!("  ·  {tag}");
            if settings_line.width() + extra.width() <= 1 + left_budget {
                settings_line.push(extra, Style::fg(render::WARN).with_bg(render::SETTINGS_BG));
            }
        }
        let target_before_badge = usize::from(ed.w).saturating_sub(badge_w + 2);
        if settings_line.width() > target_before_badge {
            settings_line = settings_line.truncate(target_before_badge);
        }
        settings_line.pad_to(target_before_badge, set_bg);
        let badge_x = ed.x + target_before_badge as u16;
        let badge_hov = self.is_hovered(1012);
        settings_line.push(
            &badge_text,
            if badge_hov {
                Style::fg(render::BG).with_bg(render::BRAND).bold()
            } else {
                badge_style
            },
        );
        self.hits.push(
            layout::Rect::new(badge_x, layout.settings.y, badge_w as u16, 1),
            1012,
            input::HitTarget::AccessButton,
        );
        settings_line.push(" ", set_bg);
        settings_line.push(frame.side, border_style);
        put_line(
            &mut self.frame_out,
            usize::from(ed.x),
            usize::from(layout.settings.y),
            &settings_line,
            usize::from(ed.w),
        )?;

        // Bottom border (embeds /query, pos/total, and × when command picker is open)
        let bottom_y = ed.bottom().saturating_sub(1);
        let mut foot = Line::of(frame.bl, border_style);
        if self.picker.open {
            let scope = self.picker_scope(self.last_streaming);
            let total = self.picker.matches(scope).len();
            let pos = if total == 0 {
                0
            } else {
                self.picker.selected.min(total - 1) + 1
            };
            let counter = format!(" {pos}/{total} ");
            let close = " × ";
            let right_w = counter.width() + close.width() + 2;
            let left_budget = inner_w.saturating_sub(right_w + 3);
            if !self.draft.is_empty() && !self.picker.inline_draft && left_budget >= 4 {
                foot.push(frame.line.repeat(2), border_style);
                let q = format!(" /{}▏ ", self.picker.query);
                foot.push(clip(&q, left_budget), Style::brand().bold());
            }
            let target_counter = usize::from(ed.w).saturating_sub(right_w + 1);
            if foot.width() < target_counter {
                foot.push(
                    frame.line.repeat(target_counter - foot.width()),
                    border_style,
                );
            }
            foot.push(&counter, Style::dim());
            let close_x = ed.x + foot.width() as u16;
            foot.push(
                close,
                if self.is_hovered(1040) {
                    Style::fg(render::BG).with_bg(render::BRAND).bold()
                } else {
                    Style::brand().bold()
                },
            );
            self.hits.push(
                layout::Rect::new(close_x, bottom_y, close.width() as u16, 1),
                1040,
                input::HitTarget::PickerClose,
            );
            let rem = usize::from(ed.w).saturating_sub(foot.width() + 1);
            if rem > 0 {
                foot.push(frame.line.repeat(rem), border_style);
            }
            foot.push(frame.br, border_style);
        } else {
            foot.push(frame.line.repeat(inner_w), border_style);
            foot.push(frame.br, border_style);
        }
        put_line(
            &mut self.frame_out,
            usize::from(ed.x),
            usize::from(bottom_y),
            &foot,
            usize::from(ed.w),
        )?;
        Ok(())
    }

    fn draw_questions_panel(&mut self, layout: &layout::Layout) -> Result<()> {
        let Some((q, false)) = self.pending_questions.clone() else {
            return Ok(());
        };
        let ed = layout.editor;
        if ed.w < 12 || ed.h < 5 {
            return Ok(());
        }
        let border_style = Style::fg(render::LINE);
        let frame = self
            .appearance
            .as_ref()
            .map_or(super::appearance::Border::default(), |a| a.layout().border)
            .frame();
        let inner_w = usize::from(ed.w).saturating_sub(2);
        let inner_h = usize::from(ed.h).saturating_sub(2);
        let box_w = usize::from(ed.w);

        // Clean unbroken top border (Cancel & Collapse live cleanly inside Row 0)
        let mut top = Line::of(frame.tl, border_style);
        top.push(frame.line.repeat(inner_w), border_style);
        top.push(frame.tr, border_style);
        put_line(
            &mut self.frame_out,
            usize::from(ed.x),
            usize::from(ed.y),
            &top,
            box_w,
        )?;

        let compact_sep = inner_h < 10;
        let QuestionsPanelRows {
            top: sticky_top,
            body: body_rows,
            focus_range,
            bottom: sticky_bottom,
        } = build_questions_panel_rows(&q, ed.x, inner_w, compact_sep, self.hovered_id);

        let top_len = sticky_top.len().min(inner_h);
        let bottom_len = sticky_bottom.len().min(inner_h.saturating_sub(top_len));
        let body_cap = inner_h.saturating_sub(top_len + bottom_len);
        let max_scroll = body_rows.len().saturating_sub(body_cap);
        let mut scroll = q.body_scroll.min(max_scroll);
        if !q.body_scroll_manual
            && body_cap > 0
            && let Some((f_start, f_end)) = focus_range
        {
            if f_start < scroll {
                scroll = f_start;
            } else if f_end > scroll + body_cap {
                scroll = f_end.saturating_sub(body_cap).min(f_start);
            }
            scroll = scroll.min(max_scroll);
        }
        if let Some((q_mut, false)) = &mut self.pending_questions {
            q_mut.body_scroll = scroll;
        }

        let above = scroll;
        let below = body_rows.len().saturating_sub(scroll + body_cap);

        let mut final_rows: Vec<QRow> = Vec::with_capacity(inner_h);
        final_rows.extend(sticky_top.into_iter().take(top_len));
        final_rows.extend(body_rows.into_iter().skip(scroll).take(body_cap));
        while final_rows.len() + bottom_len < inner_h {
            final_rows.push(QRow::plain(Line::new()));
        }
        final_rows.extend(sticky_bottom.into_iter().take(bottom_len));

        // Render inner rows inside box borders
        for offset in 0..inner_h {
            let y = ed.y + 1 + offset as u16;
            let mut row_line = Line::of(frame.side, border_style);
            if let Some(qrow) = final_rows.get(offset) {
                let mut body = qrow.line.clone();
                if body.width() > inner_w {
                    body = body.truncate(inner_w);
                }
                body.pad_to(inner_w, Style::plain());
                row_line.extend(body);
                if let Some((hx, hw, hid, target)) = &qrow.row_hit {
                    self.hits
                        .push(layout::Rect::new(*hx, y, *hw, 1), *hid, target.clone());
                }
                for (hx, hw, hid, target) in &qrow.inline_hits {
                    self.hits
                        .push(layout::Rect::new(*hx, y, *hw, 1), *hid, target.clone());
                }
            } else {
                row_line.push(" ".repeat(inner_w), Style::plain());
            }
            row_line.push(frame.side, border_style);
            put_line(
                &mut self.frame_out,
                usize::from(ed.x),
                usize::from(y),
                &row_line,
                box_w,
            )?;
        }

        // Bottom border with optional scroll indicator when body overflows viewport
        let bottom_y = ed.bottom().saturating_sub(1);
        let mut foot = Line::of(frame.bl, border_style);
        let scroll_badge = match (above > 0, below > 0) {
            (true, true) => Some(format!(" ↑ {above} · ↓ {below} ")),
            (true, false) => Some(format!(" ↑ {above} ")),
            (false, true) => Some(format!(" ↓ {below} ")),
            (false, false) => None,
        };
        if let Some(badge) = scroll_badge
            && badge.width() + 4 <= inner_w
        {
            let left_fill = inner_w.saturating_sub(badge.width() + 2);
            foot.push(frame.line.repeat(left_fill), border_style);
            foot.push(badge, Style::brand());
            foot.push(frame.line.repeat(2), border_style);
        } else {
            foot.push(frame.line.repeat(inner_w), border_style);
        }
        foot.push(frame.br, border_style);
        put_line(
            &mut self.frame_out,
            usize::from(ed.x),
            usize::from(bottom_y),
            &foot,
            box_w,
        )?;
        Ok(())
    }

    pub(super) fn ask_questions(
        &mut self,
        history: &[Message],
        model: &str,
        directory: &Path,
        questions: super::questions::Questions,
    ) -> Result<QuestionOutcome> {
        if let Some(headless) = &self.headless {
            let title = questions
                .items()
                .first()
                .map_or("Questions", |q| q.title.as_str());
            headless.declined(title);
            return Ok(QuestionOutcome::Answer(questions.cancel()));
        }
        self.pending_questions.get_or_insert((questions, false));
        loop {
            self.draw(history, None, model, directory)?;
            let collapsed = self.pending_questions.as_ref().is_some_and(|(_, c)| *c);
            #[cfg(windows)]
            if collapsed && wt_paste::enabled() && !poll_terminal_event(Duration::from_millis(12))?
            {
                while !self.check_image_chord() && !poll_terminal_event(Duration::from_millis(12))?
                {
                }
                continue;
            }
            let ev = read_ui_event()?;
            match ev {
                Event::Resize(_, _) => {
                    self.hits.invalidate();
                    self.selection = None;
                }
                Event::Key(key) if key.kind != KeyEventKind::Release => {
                    use super::tabs::TabCommand;
                    use input::UiAction;
                    let action =
                        input::route(Event::Key(key), &self.layout, &mut input::Focus::Editor);
                    let switch = match action {
                        Some(UiAction::TabNew) => Some(TabCommand::New),
                        Some(UiAction::TabRestore) => Some(TabCommand::Restore),
                        Some(UiAction::TabStep(n)) => Some(TabCommand::Step(n)),
                        Some(UiAction::TabSelect(i)) => Some(TabCommand::SelectSlot(i)),
                        _ => None,
                    };
                    if let Some(cmd) = switch {
                        return Ok(QuestionOutcome::Switch(cmd));
                    }
                    let key = normalize_key(key);
                    match key.code {
                        KeyCode::F(4) => {
                            self.toggle_overview(model, directory)?;
                            continue;
                        }
                        KeyCode::Char('s' | 'S' | 'ы' | 'Ы')
                            if key.modifiers == KeyModifiers::ALT =>
                        {
                            self.toggle_overview(model, directory)?;
                            continue;
                        }
                        KeyCode::F(6) => {
                            self.access_menu()?;
                            continue;
                        }
                        KeyCode::Char('a' | 'A' | 'ф' | 'Ф')
                            if key.modifiers == KeyModifiers::ALT =>
                        {
                            self.access_menu()?;
                            continue;
                        }
                        KeyCode::F(2) => {
                            self.selection = None;
                            self.toggle_latest_details();
                            continue;
                        }
                        KeyCode::Char('d' | 'D' | 'в' | 'В')
                            if key.modifiers == KeyModifiers::ALT =>
                        {
                            self.selection = None;
                            self.toggle_latest_details();
                            continue;
                        }
                        KeyCode::F(3) => {
                            self.selection = None;
                            self.toggle_latest_tools();
                            continue;
                        }
                        KeyCode::Char('e' | 'E' | 'у' | 'У')
                            if key.modifiers == KeyModifiers::ALT =>
                        {
                            self.selection = None;
                            self.toggle_latest_tools();
                            continue;
                        }
                        KeyCode::Char('r' | 'R' | 'к' | 'К')
                            if key.modifiers == KeyModifiers::CONTROL =>
                        {
                            self.selection = None;
                            self.toggle_latest_reasoning();
                            continue;
                        }
                        KeyCode::F(9) => {
                            if let Some((_, c)) = &mut self.pending_questions {
                                *c = false;
                            }
                            continue;
                        }
                        KeyCode::Char('q' | 'Q' | 'й' | 'Й')
                            if key.modifiers == KeyModifiers::ALT =>
                        {
                            if let Some((_, c)) = &mut self.pending_questions {
                                *c = false;
                            }
                            continue;
                        }
                        KeyCode::PageUp => {
                            self.scroll_anchor = None;
                            self.scroll = self.scroll.saturating_add(10);
                            continue;
                        }
                        KeyCode::PageDown => {
                            self.scroll_anchor = None;
                            self.scroll = self.scroll.saturating_sub(10);
                            continue;
                        }
                        KeyCode::Up if key.modifiers.contains(KeyModifiers::SHIFT) => {
                            self.scroll_anchor = None;
                            self.scroll = self.scroll.saturating_add(5);
                            continue;
                        }
                        KeyCode::Down if key.modifiers.contains(KeyModifiers::SHIFT) => {
                            self.scroll_anchor = None;
                            self.scroll = self.scroll.saturating_sub(5);
                            continue;
                        }
                        _ => {}
                    }

                    if collapsed {
                        // Draft editing works freely while collapsed, but input is held without sending!
                        match key.code {
                            KeyCode::Esc => {
                                if self.history_focus.take().is_none() {
                                    let _ = self.selection.take();
                                }
                            }
                            KeyCode::Enter => {
                                if self.draft.is_empty() {
                                    if let Some((_, c)) = &mut self.pending_questions {
                                        *c = false;
                                    }
                                } else {
                                    self.notice(tr!(
                                        "Сначала ответь на вопросы (Alt+Q / F9). Черновик сохранён.",
                                        "Answer the questions first (Alt+Q / F9). Your draft is saved."
                                    ));
                                }
                            }
                            _ if newline_key(key) => self.draft.insert("\n"),
                            #[cfg(windows)]
                            KeyCode::F(7) => self.paste_clipboard(),
                            #[cfg(windows)]
                            _ if is_composer_paste_key(key) => {
                                self.paste_clipboard();
                            }
                            KeyCode::Up => {
                                self.draft.move_up(self.composer_content_width());
                            }
                            KeyCode::Down => {
                                self.draft.move_down(self.composer_content_width());
                            }
                            KeyCode::Left => self.draft.left(),
                            KeyCode::Right => self.draft.right(),
                            KeyCode::Home => self.draft.home(),
                            KeyCode::End => self.draft.end(),
                            KeyCode::Backspace => self.draft.backspace(),
                            KeyCode::Delete => self.draft.delete(),
                            KeyCode::Char('a') if key.modifiers == KeyModifiers::CONTROL => {
                                self.draft.select_all();
                            }
                            KeyCode::Char('e') if key.modifiers == KeyModifiers::CONTROL => {
                                self.draft.end();
                            }
                            KeyCode::Char('u') if key.modifiers == KeyModifiers::CONTROL => {
                                self.draft.kill_to_start();
                            }
                            KeyCode::Char('k') if key.modifiers == KeyModifiers::CONTROL => {
                                self.draft.kill_to_end();
                            }
                            KeyCode::Char('w') if key.modifiers == KeyModifiers::CONTROL => {
                                self.draft.kill_word();
                            }
                            KeyCode::Char('c') if key.modifiers == KeyModifiers::CONTROL => {
                                if !self.copy_selection() && self.draft.is_all_selected() {
                                    let _ = selection::copy(&self.draft.plain());
                                    self.draft.clear_selection();
                                }
                            }
                            KeyCode::Char('x') if key.modifiers == KeyModifiers::CONTROL => {
                                if self.draft.is_all_selected() {
                                    let _ = selection::copy(&self.draft.plain());
                                    self.draft.clear();
                                }
                            }
                            KeyCode::Char(ch) if text_key(key) && !ch.is_control() => {
                                let mut buf = [0u8; 4];
                                self.draft.insert(ch.encode_utf8(&mut buf));
                            }
                            _ => {}
                        }
                        continue;
                    }

                    // Expanded Questions / Summary panel key handling
                    let Some((q, c)) = &mut self.pending_questions else {
                        break;
                    };
                    match key.code {
                        KeyCode::Esc => {
                            *c = true;
                        }
                        KeyCode::Char('x') if key.modifiers == KeyModifiers::CONTROL => {
                            let cancelled = q.cancel();
                            self.pending_questions = None;
                            return Ok(QuestionOutcome::Answer(cancelled));
                        }
                        KeyCode::Char('c') if key.modifiers == KeyModifiers::CONTROL => {
                            if !self.copy_selection()
                                && let Some((q, _)) = self.pending_questions.take()
                            {
                                return Ok(QuestionOutcome::Answer(q.cancel()));
                            }
                        }
                        KeyCode::Tab => {
                            q.step_tab(1);
                        }
                        KeyCode::BackTab => {
                            q.step_tab(-1);
                        }
                        _ if q.is_summary() => {
                            let total = q.len();
                            match key.code {
                                KeyCode::Up => {
                                    q.summary_row = (q.summary_row + total) % (total + 1);
                                    q.body_scroll_manual = false;
                                }
                                KeyCode::Down => {
                                    q.summary_row = (q.summary_row + 1) % (total + 1);
                                    q.body_scroll_manual = false;
                                }
                                KeyCode::Left => q.step_tab(-1),
                                KeyCode::Right => q.step_tab(1),
                                KeyCode::Char(d @ '1'..='9') if text_key(key) => {
                                    let idx = usize::from(d as u8 - b'1');
                                    if idx < total {
                                        q.edit_from_summary(idx);
                                    }
                                }
                                KeyCode::Enter => {
                                    if q.summary_row < total {
                                        let idx = q.summary_row;
                                        q.edit_from_summary(idx);
                                    } else if let Ok(payload) = q.confirm() {
                                        self.pending_questions = None;
                                        self.notice.clear();
                                        return Ok(QuestionOutcome::Answer(payload));
                                    } else if let Some(gap) = q.first_unanswered() {
                                        q.switch_tab(gap);
                                        self.notice(tr!(
                                            "Ответь на все вопросы перед подтверждением.",
                                            "Answer all questions before confirming."
                                        ));
                                    }
                                }
                                _ => {}
                            }
                        }
                        _ => {
                            let q_idx = q.tab;
                            let rows = q.row_count(q_idx);
                            let sel = q.selected_row(q_idx);
                            let custom_idx = q.custom_index(q_idx);
                            let is_multi = q.is_multi(q_idx);
                            match key.code {
                                KeyCode::Up => {
                                    q.set_selected_row(q_idx, (sel + rows - 1) % rows);
                                }
                                KeyCode::Down => {
                                    q.set_selected_row(q_idx, (sel + 1) % rows);
                                }
                                KeyCode::Left if sel != custom_idx => q.step_tab(-1),
                                KeyCode::Right if sel != custom_idx => q.step_tab(1),
                                KeyCode::Left if sel == custom_idx => q.custom_left(q_idx),
                                KeyCode::Right if sel == custom_idx => q.custom_right(q_idx),
                                KeyCode::Home if sel == custom_idx => q.custom_home(q_idx),
                                KeyCode::End if sel == custom_idx => q.custom_end(q_idx),
                                KeyCode::Delete if sel == custom_idx => q.custom_delete(q_idx),
                                KeyCode::Backspace if sel == custom_idx => {
                                    q.pop_custom_char(q_idx);
                                }
                                KeyCode::Char('a')
                                    if sel == custom_idx
                                        && key.modifiers == KeyModifiers::CONTROL =>
                                {
                                    q.custom_home(q_idx);
                                }
                                KeyCode::Char('e')
                                    if sel == custom_idx
                                        && key.modifiers == KeyModifiers::CONTROL =>
                                {
                                    q.custom_end(q_idx);
                                }
                                KeyCode::Char('w')
                                    if sel == custom_idx
                                        && key.modifiers == KeyModifiers::CONTROL =>
                                {
                                    q.custom_kill_word(q_idx);
                                }
                                KeyCode::Char('u')
                                    if sel == custom_idx
                                        && key.modifiers == KeyModifiers::CONTROL =>
                                {
                                    q.clear_custom_draft(q_idx);
                                }
                                KeyCode::Char(' ')
                                    if is_multi && sel != custom_idx && text_key(key) =>
                                {
                                    q.toggle_option(q_idx, sel);
                                    self.notice.clear();
                                }
                                KeyCode::Char(d @ '1'..='9')
                                    if sel != custom_idx && text_key(key) =>
                                {
                                    let opt = usize::from(d as u8 - b'1');
                                    if opt < custom_idx {
                                        if is_multi {
                                            q.toggle_option(q_idx, opt);
                                        } else {
                                            q.choose_row(q_idx, opt);
                                        }
                                        self.notice.clear();
                                    } else if opt == custom_idx {
                                        q.set_selected_row(q_idx, custom_idx);
                                    }
                                }
                                #[cfg(windows)]
                                _ if sel == custom_idx && is_paste_key_event(key) => {
                                    if let Ok(Some(text)) = selection::paste() {
                                        for ch in text.chars() {
                                            if !ch.is_control() {
                                                q.push_custom_char(q_idx, ch);
                                            }
                                        }
                                    }
                                }
                                KeyCode::Char(ch)
                                    if sel == custom_idx && text_key(key) && !ch.is_control() =>
                                {
                                    q.push_custom_char(q_idx, ch);
                                }
                                KeyCode::Enter => {
                                    if is_multi {
                                        if q.checked_count(q_idx) > 0 {
                                            q.commit_multi(q_idx);
                                            self.notice.clear();
                                        } else if sel < custom_idx {
                                            q.toggle_option(q_idx, sel);
                                            self.notice(tr!(
                                                "Отмечено. Пробел/клик — ещё варианты, Enter — далее.",
                                                "Checked. Space/click for more options, Enter to continue."
                                            ));
                                        } else {
                                            self.notice(tr!(
                                                "Выбери хотя бы один вариант или введи ответ.",
                                                "Select at least one option or enter an answer."
                                            ));
                                        }
                                    } else if q.choose_row(q_idx, sel) {
                                        self.notice.clear();
                                    } else {
                                        self.notice(tr!(
                                            "Введи непустой ответ.",
                                            "Enter a non-empty answer."
                                        ));
                                    }
                                }
                                _ => {}
                            }
                        }
                    }
                }
                Event::Paste(text) => {
                    if collapsed {
                        self.handle_composer_paste(&text);
                    } else if let Some((q, false)) = &mut self.pending_questions
                        && !q.is_summary()
                    {
                        let q_idx = q.tab;
                        if q.selected_row(q_idx) == q.custom_index(q_idx) {
                            for ch in text.chars() {
                                if !ch.is_control() {
                                    q.push_custom_char(q_idx, ch);
                                }
                            }
                        }
                    }
                }
                Event::Mouse(mouse) => {
                    if matches!(mouse.kind, MouseEventKind::Moved) {
                        let _ = self.update_hover(mouse.column, mouse.row);
                        continue;
                    }
                    if !collapsed
                        && matches!(
                            mouse.kind,
                            MouseEventKind::ScrollUp | MouseEventKind::ScrollDown
                        )
                        && self.layout.editor.contains(mouse.column, mouse.row)
                    {
                        if let Some((q, false)) = &mut self.pending_questions {
                            if matches!(mouse.kind, MouseEventKind::ScrollUp) {
                                q.body_scroll = q.body_scroll.saturating_sub(2);
                            } else {
                                q.body_scroll = q.body_scroll.saturating_add(2);
                            }
                            q.body_scroll_manual = true;
                        }
                        continue;
                    }
                    if let Some(target) = self.chat_mouse(mouse, 0) {
                        match target {
                            input::HitTarget::Tab(index) => {
                                return Ok(QuestionOutcome::Switch(
                                    super::tabs::TabCommand::Switch(index),
                                ));
                            }
                            input::HitTarget::NewTab => {
                                return Ok(QuestionOutcome::Switch(super::tabs::TabCommand::New));
                            }
                            input::HitTarget::RestoreTab => {
                                return Ok(QuestionOutcome::Switch(
                                    super::tabs::TabCommand::Restore,
                                ));
                            }
                            input::HitTarget::QuestionsBadge => {
                                if let Some((_, c)) = &mut self.pending_questions {
                                    *c = false;
                                }
                            }
                            input::HitTarget::QuestionCollapse => {
                                if let Some((_, c)) = &mut self.pending_questions {
                                    *c = true;
                                }
                            }
                            input::HitTarget::QuestionCancel => {
                                if let Some((q, _)) = self.pending_questions.take() {
                                    return Ok(QuestionOutcome::Answer(q.cancel()));
                                }
                            }
                            input::HitTarget::QuestionPrev => {
                                if let Some((q, false)) = &mut self.pending_questions {
                                    q.step_tab(-1);
                                }
                            }
                            input::HitTarget::QuestionNext => {
                                if let Some((q, false)) = &mut self.pending_questions {
                                    q.step_tab(1);
                                }
                            }
                            input::HitTarget::QuestionTab(k) => {
                                if let Some((q, false)) = &mut self.pending_questions {
                                    if q.is_summary() && k < q.len() {
                                        q.edit_from_summary(k);
                                    } else {
                                        q.switch_tab(k);
                                    }
                                }
                            }
                            input::HitTarget::QuestionOption(opt) => {
                                if let Some((q, false)) = &mut self.pending_questions
                                    && !q.is_summary()
                                {
                                    let q_idx = q.tab;
                                    let custom_idx = q.custom_index(q_idx);
                                    let is_multi = q.is_multi(q_idx);
                                    if opt == custom_idx {
                                        if q.selected_row(q_idx) == custom_idx
                                            && !q.custom_draft(q_idx).trim().is_empty()
                                        {
                                            if is_multi {
                                                q.toggle_option(q_idx, opt);
                                            } else {
                                                q.choose_row(q_idx, opt);
                                            }
                                            self.notice.clear();
                                        } else {
                                            q.set_selected_row(q_idx, custom_idx);
                                        }
                                    } else if is_multi {
                                        q.toggle_option(q_idx, opt);
                                        self.notice.clear();
                                    } else {
                                        q.choose_row(q_idx, opt);
                                        self.notice.clear();
                                    }
                                }
                            }
                            input::HitTarget::QuestionMultiNext => {
                                if let Some((q, false)) = &mut self.pending_questions
                                    && !q.is_summary()
                                {
                                    let q_idx = q.tab;
                                    if q.commit_multi(q_idx) {
                                        self.notice.clear();
                                    } else {
                                        self.notice(tr!(
                                            "Выбери хотя бы один вариант.",
                                            "Select at least one option."
                                        ));
                                    }
                                }
                            }
                            input::HitTarget::QuestionConfirm => {
                                if let Some((q, false)) = &mut self.pending_questions {
                                    if let Ok(payload) = q.confirm() {
                                        self.pending_questions = None;
                                        self.notice.clear();
                                        return Ok(QuestionOutcome::Answer(payload));
                                    } else if let Some(gap) = q.first_unanswered() {
                                        q.switch_tab(gap);
                                        self.notice(tr!(
                                            "Ответь на все вопросы перед подтверждением.",
                                            "Answer all questions before confirming."
                                        ));
                                    }
                                }
                            }
                            other => {
                                let _ = self.handle_hit(other, directory, model)?;
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        Ok(QuestionOutcome::Answer(
            serde_json::json!({"cancelled": true}),
        ))
    }

    /// Fast path that repaints only the composer box (~350 bytes) when a keystroke changes draft
    /// text without altering layout, picker, or history — cutting key-to-screen latency sharply.
    fn draw_tabs(
        &mut self,
        frame: layout::Layout,
        history: &[Message],
        streaming: bool,
    ) -> Result<()> {
        self.tab_phase = (self.tab_clock.elapsed().as_millis() / 100) as u64;
        // Single top tab bar (y = 0) across left column on SURFACE fill (#1D2025),
        // matching overview.png & KarryCode-Full-Preview.py:544-565.
        if frame.tabs.h > 0 {
            let fallback_items;
            let items: &[super::tabs::TabBarItem] = if self.tab_bar.is_empty() {
                fallback_items = [super::tabs::TabBarItem {
                    title: if self.temporary && history.is_empty() {
                        tr!("Временный чат", "Temporary").to_owned()
                    } else {
                        super::tabs::session_title(history)
                    },
                    active: true,
                    busy: streaming,
                    asking: self.pending_questions.is_some(),
                    conflict: false,
                    queued: false,
                    done: false,
                    temporary: self.temporary,
                }];
                &fallback_items
            } else {
                &self.tab_bar
            };
            let active_idx = items.iter().position(|t| t.active).unwrap_or(0);
            let tab_w = usize::from(frame.tabs.w);
            let slot_w = if tab_w >= 60 { 20usize } else { 16usize };
            let cap = (tab_w.saturating_sub(13) / slot_w).max(1);
            let max_first = items.len().saturating_sub(cap);
            if !self.tab_bar_manual_scroll {
                if active_idx < self.tab_bar_scroll {
                    self.tab_bar_scroll = active_idx;
                } else if active_idx >= self.tab_bar_scroll + cap {
                    self.tab_bar_scroll = active_idx + 1 - cap;
                }
            }
            self.tab_bar_scroll = self.tab_bar_scroll.min(max_first);
            let first = self.tab_bar_scroll;
            let last = (first + cap).min(items.len());

            let bar_bg = Style::plain().with_bg(render::SURFACE);
            let mut tabs = Line::of(" ", bar_bg);
            if first > 0 {
                let lx = frame.tabs.x + tabs.width() as u16;
                tabs.push(
                    " ‹ ",
                    if self.is_hovered(6900) {
                        Style::brand().with_bg(render::CHIP_BG).bold()
                    } else {
                        Style::dim().with_bg(render::SURFACE)
                    },
                );
                self.hits.push(
                    layout::Rect::new(lx, frame.tabs.y, 3, 1),
                    6900,
                    input::HitTarget::TabScroll(-1),
                );
            }
            let anim = self.effective_animations();
            let anim_tabs = anim != super::settings::AnimationMode::Off;
            let marquee_tick = self.tab_marquee_epoch.elapsed().as_millis() / 125;
            let mut any_marquee = false;
            let raw_p = theme::raw_palette();
            let peak = motion::shimmer_peak(&raw_p);
            for (j, item) in items.iter().enumerate().take(last).skip(first) {
                let tab_hit_id = 6000 + j as u64 * 2;
                let close_hit_id = tab_hit_id + 1;
                let tab_hov = self.is_hovered(tab_hit_id);
                let close_hov = self.is_hovered(close_hit_id);
                let bg = if item.active || tab_hov {
                    render::CHIP_BG
                } else {
                    render::SURFACE
                };
                let raw_bg = if item.active || tab_hov {
                    raw_p.chip_bg
                } else {
                    raw_p.surface
                };
                let asking = item.asking || (item.active && self.pending_questions.is_some());
                let mark = tab_mark_for(
                    item.conflict,
                    asking,
                    item.busy,
                    item.done,
                    self.tab_phase,
                    anim_tabs,
                );
                let body_w = slot_w.saturating_sub(3).max(4);
                let raw_title = if j == active_idx && item.title.is_empty() {
                    if item.temporary && history.is_empty() {
                        tr!("Временный чат", "Temporary").to_owned()
                    } else {
                        super::tabs::session_title(history)
                    }
                } else {
                    item.title.clone()
                };
                let prefix = if item.queued {
                    tr!("↳ Очередь ", "↳ Queued ")
                } else if item.temporary {
                    "◌ "
                } else {
                    ""
                };
                let title_w = body_w.saturating_sub(3).max(1);
                let full_title = format!("{prefix}{raw_title}");
                let overflows = full_title.width() > title_w;
                if overflows {
                    any_marquee = true;
                }
                let shown = if overflows && anim_tabs {
                    overview::task_label(&full_title, title_w, marquee_tick)
                } else {
                    clip(&full_title, title_w)
                };
                let text_style = if item.conflict {
                    Style::fg(render::WARN).with_bg(bg).bold()
                } else if item.temporary && mark == " " {
                    let s = Style::fg(render::WARN).with_bg(bg);
                    if item.active || tab_hov { s.bold() } else { s }
                } else if mark != " " {
                    let s = Style::brand().with_bg(bg);
                    if item.active || tab_hov { s.bold() } else { s }
                } else if item.active {
                    Style::fg(render::FG).with_bg(bg).bold()
                } else if tab_hov {
                    Style::fg(render::FG).with_bg(bg)
                } else {
                    Style::dim().with_bg(bg)
                };
                let mark_style = if item.busy && !item.conflict && !asking && anim_tabs {
                    motion::breathing_style(
                        self.tab_phase,
                        16,
                        raw_p.focus,
                        peak,
                        Some(raw_bg),
                        item.active || tab_hov,
                    )
                } else {
                    text_style
                };
                let tab_x = frame.tabs.x + tabs.width() as u16;
                let mut cell = Line::of(format!(" {shown}"), text_style);
                cell.pad_to(body_w - 1, Style::plain().with_bg(bg));
                cell.push(mark, mark_style);
                tabs.extend(cell);
                self.hits.push(
                    layout::Rect::new(tab_x, frame.tabs.y, body_w as u16, 1),
                    tab_hit_id,
                    input::HitTarget::Tab(j),
                );

                let close_x = frame.tabs.x + tabs.width() as u16;
                let close_style = if close_hov {
                    Style::fg(render::BG).with_bg(render::BRAND).bold()
                } else if item.active {
                    Style::brand().with_bg(render::CHIP_BG)
                } else {
                    Style::dim().with_bg(render::SURFACE)
                };
                tabs.push(" × ", close_style);
                self.hits.push(
                    layout::Rect::new(close_x, frame.tabs.y, 3, 1),
                    close_hit_id,
                    input::HitTarget::CloseTab(j),
                );
            }
            if last < items.len() {
                let rx = frame.tabs.x + tabs.width() as u16;
                tabs.push(
                    " › ",
                    if self.is_hovered(6901) {
                        Style::brand().with_bg(render::CHIP_BG).bold()
                    } else {
                        Style::dim().with_bg(render::SURFACE)
                    },
                );
                self.hits.push(
                    layout::Rect::new(rx, frame.tabs.y, 3, 1),
                    6901,
                    input::HitTarget::TabScroll(1),
                );
            }
            if tabs.width() + 4 <= tab_w {
                tabs.push(" ", bar_bg);
                let plus_x = frame.tabs.x + tabs.width() as u16;
                tabs.push(
                    " + ",
                    if self.is_hovered(6902) {
                        Style::fg(render::BG).with_bg(render::BRAND).bold()
                    } else {
                        Style::brand().with_bg(render::SURFACE).bold()
                    },
                );
                self.hits.push(
                    layout::Rect::new(plus_x, frame.tabs.y, 3, 1),
                    6902,
                    input::HitTarget::NewTab,
                );
            }
            if self.tab_bar_has_closed && tabs.width() + 4 <= tab_w {
                tabs.push(" ", bar_bg);
                let restore_x = frame.tabs.x + tabs.width() as u16;
                tabs.push(
                    " ↶ ",
                    if self.is_hovered(6903) {
                        Style::fg(render::BG).with_bg(render::BRAND).bold()
                    } else {
                        Style::dim().with_bg(render::SURFACE)
                    },
                );
                self.hits.push(
                    layout::Rect::new(restore_x, frame.tabs.y, 3, 1),
                    6903,
                    input::HitTarget::RestoreTab,
                );
            }
            let right_label = if frame.rail.is_none() {
                tr!(" Обзор ▸ ", " Overview ▸ ")
            } else {
                ""
            };
            if !right_label.is_empty() && tabs.width() + right_label.width() + 2 <= tab_w {
                let right_start = tab_w.saturating_sub(right_label.width() + 1);
                tabs.pad_to(right_start, bar_bg);
                tabs.push(
                    right_label,
                    if self.is_hovered(1020) {
                        Style::brand().with_bg(render::CHIP_BG).bold()
                    } else {
                        Style::brand().with_bg(render::SURFACE)
                    },
                );
                self.hits.push(
                    layout::Rect::new(
                        frame.tabs.x + right_start as u16,
                        frame.tabs.y,
                        right_label.width() as u16,
                        1,
                    ),
                    1020,
                    input::HitTarget::OverviewToggle,
                );
            }
            tabs.pad_to(tab_w, bar_bg);
            put_line(
                &mut self.frame_out,
                usize::from(frame.tabs.x),
                usize::from(frame.tabs.y),
                &tabs,
                tab_w,
            )?;
            self.tab_marquee = any_marquee;
            self.tab_marquee_tick = marquee_tick;
        } else {
            self.tab_marquee = false;
        }

        Ok(())
    }

    fn animate_tasks(&mut self) -> Result<()> {
        let Some(rail) = self.layout.rail else {
            return Ok(());
        };
        let tick = self.task_epoch.elapsed().as_millis() / 125;
        if self.task_rows.is_empty()
            || tick == self.task_tick
            || self.status.is_some()
            || self.panel_frame.is_some()
        {
            return Ok(());
        }
        self.task_tick = tick;
        let anim_active = self.effective_animations() != super::settings::AnimationMode::Off;
        let raw_p = theme::raw_palette();
        let width = usize::from(rail.w).saturating_sub(7);
        self.frame_out.clear();
        queue!(self.frame_out, BeginSynchronizedUpdate, Hide)?;
        for &item in &self.task_rows {
            if item.active_pulse && anim_active {
                let (glyph, color) = motion::task_spinner(tick as u64, &raw_p);
                let glyph_style = if theme::detect_color_depth() == theme::ColorDepth::Ansi16 {
                    Style::brand().with_bg(render::SURFACE).bold()
                } else {
                    Style {
                        fg: Some(color),
                        bg: Some(raw_p.surface),
                        bold: true,
                        literal_colors: true,
                        ..Style::plain()
                    }
                };
                put_line(
                    &mut self.frame_out,
                    usize::from(rail.x) + 3,
                    usize::from(item.y),
                    &Line::of(glyph, glyph_style),
                    1,
                )?;
            }
            if item.marquee
                && let Some(step) = self.overview.steps.get(item.idx)
            {
                let mut row = Line::of(overview::task_label(&step.title, width, tick), item.style);
                row.pad_to(width, item.style);
                put_line(
                    &mut self.frame_out,
                    usize::from(rail.x) + 6,
                    usize::from(item.y),
                    &row,
                    width,
                )?;
            }
        }
        queue!(self.frame_out, Hide, EndSynchronizedUpdate)?;
        let mut stdout = io::stdout().lock();
        stdout.write_all(&self.frame_out)?;
        stdout.flush()?;
        Ok(())
    }

    fn animate_tabs(&mut self, history: &[Message]) -> Result<()> {
        self.animate_tasks()?;
        if self.effective_animations() == super::settings::AnimationMode::Off
            || self.layout.tabs.h == 0
            || self.status.is_some()
            || self.panel_frame.is_some()
        {
            return Ok(());
        }
        let busy_due = self
            .tab_bar
            .iter()
            .any(|t| t.busy && !t.asking && !t.conflict)
            && self.tab_phase != (self.tab_clock.elapsed().as_millis() / 100) as u64;
        let marquee_due = self.tab_marquee
            && self.tab_marquee_tick != self.tab_marquee_epoch.elapsed().as_millis() / 125;
        if !busy_due && !marquee_due {
            return Ok(());
        }
        self.hits.remove_row(self.layout.tabs.y);
        self.frame_out.clear();
        queue!(self.frame_out, BeginSynchronizedUpdate, Hide)?;
        self.draw_tabs(self.layout, history, self.last_streaming)?;
        queue!(self.frame_out, Hide, EndSynchronizedUpdate)?;
        let mut stdout = io::stdout().lock();
        stdout.write_all(&self.frame_out)?;
        stdout.flush()?;
        Ok(())
    }

    fn draw_composer_fast(&mut self, directory: &Path) -> Result<bool> {
        if self.headless.is_some()
            || self.status.is_some()
            || self.background.is_empty()
            || self.picker.open
            || self.pending_questions.is_some()
            || self.compaction.is_some()
            || !self.menu(directory).is_empty()
        {
            return Ok(false);
        }
        let frame = self.layout;
        let (pct, tokens, over) = self.live_context_usage(directory);
        if pct != self.hints.pct
            || over != self.hints.over
            || (frame.rail.is_some()
                && tokens.map(render::human) != self.hints.tokens.map(render::human))
        {
            return Ok(false);
        }
        if frame.editor.w == 0 || frame.editor.h == 0 || frame.picker.is_some() {
            return Ok(false);
        }
        let content_w = usize::from(frame.text.w).saturating_sub(6).max(4);
        let wrapped_lines = self.draft.wrapped_line_count(content_w);
        let expected = if self.last_start_screen {
            let Some(start) = layout::compute_start(
                frame.cols,
                frame.rows,
                self.overview_wanted,
                wrapped_lines,
                0,
            ) else {
                return Ok(false);
            };
            start.frame
        } else {
            layout::compute(
                frame.cols,
                frame.rows,
                self.overview_wanted,
                wrapped_lines,
                0,
            )
        };
        if expected != frame {
            return Ok(false);
        }
        self.frame_out.clear();
        for r in frame.editor.y..frame.editor.bottom() {
            self.hits.remove_row(r);
        }
        queue!(self.frame_out, BeginSynchronizedUpdate, Hide)?;
        self.draw_draft(&frame)?;
        queue!(self.frame_out, Hide, EndSynchronizedUpdate)?;
        let mut stdout = io::stdout().lock();
        stdout.write_all(&self.frame_out)?;
        stdout.flush()?;
        Ok(true)
    }

    fn draw(
        &mut self,
        history: &[Message],
        pending: Option<(&str, &str)>,
        model: &str,
        directory: &Path,
    ) -> Result<()> {
        if self.headless.is_some() {
            return Ok(());
        }
        let (terminal_width, terminal_height) = terminal::size()?;
        let width = usize::from(terminal_width);
        let height = usize::from(terminal_height);
        if !self.background_only {
            self.panel_frame = None;
            self.panel_hover = None;
        }
        self.viewport = None;
        self.header_rect = None;
        self.logo_rect = None;
        self.last_model = model.to_owned();
        let streaming = pending.is_some();
        self.last_streaming = streaming;
        self.task_rows.clear();
        self.activity_row = None;
        self.task_tick = self.task_epoch.elapsed().as_millis() / 125;
        self.frame_out.clear();

        queue!(self.frame_out, BeginSynchronizedUpdate, Hide)?;
        fill_canvas(&mut self.frame_out, width, height)?;
        if width < 40 || height < 14 {
            self.hints = Default::default();
            put_line(
                &mut self.frame_out,
                0,
                0,
                &Line::of(
                    tr!(
                        "Увеличь окно: нужно минимум 40×14",
                        "Enlarge the window: at least 40×14"
                    ),
                    Style::dim(),
                ),
                width,
            )?;
            queue!(self.frame_out, Hide)?;
            self.background.clone_from(&self.frame_out);
            if self.background_only {
                return Ok(());
            }
            queue!(self.frame_out, EndSynchronizedUpdate)?;
            let mut stdout = io::stdout().lock();
            stdout.write_all(&self.frame_out)?;
            stdout.flush()?;
            return Ok(());
        }

        let questions_expanded = self
            .pending_questions
            .as_ref()
            .is_some_and(|(_, collapsed)| !*collapsed);
        let picker_entries = if self.picker.open && !questions_expanded {
            self.picker.matches(self.picker_scope(streaming))
        } else {
            Vec::new()
        };
        let menu = if self.picker.open || questions_expanded {
            Vec::new()
        } else {
            self.menu(directory)
        };
        let choices = if questions_expanded {
            0
        } else if self.picker.open {
            self.picker.sync(terminal_height, picker_entries.len())
        } else if menu.is_empty() {
            0
        } else {
            picker::height(terminal_height, menu.len())
        };
        let ext_header = self
            .appearance
            .as_ref()
            .and_then(|appearance| appearance.layout().header);
        let use_start_screen = history.is_empty()
            && !streaming
            && !questions_expanded
            && self.compaction.is_none()
            && self.queued.is_none()
            && !matches!(ext_header, Some(super::appearance::Header::Hidden));
        let left_w = self.left_rail_width;
        let right_w = self
            .right_rail_override
            .unwrap_or_else(|| layout::overview_target_width(terminal_width, self.overview_wanted));
        let mut start_layout = None;
        let frame = if let Some((q, false)) = &self.pending_questions {
            let panel_w =
                layout::compute_with_rails(terminal_width, terminal_height, left_w, right_w, 1, 0)
                    .editor
                    .w;
            let wanted_h = wanted_questions_height(q, panel_w, terminal_height);
            layout::compute_panel_box(
                terminal_width,
                terminal_height,
                self.overview_wanted && right_w > 0,
                wanted_h,
            )
        } else {
            let approx = if use_start_screen {
                layout::compute_start_with_rails(
                    terminal_width,
                    terminal_height,
                    left_w,
                    right_w,
                    1,
                    choices,
                )
                .map(|sl| sl.frame)
            } else {
                None
            }
            .unwrap_or_else(|| {
                layout::compute_with_rails(
                    terminal_width,
                    terminal_height,
                    left_w,
                    right_w,
                    1,
                    choices,
                )
            });
            let content_w = usize::from(approx.text.w).saturating_sub(6).max(4);
            let wrapped_lines = self.draft.wrapped_line_count(content_w);
            if use_start_screen
                && let Some(sl) = layout::compute_start_with_rails(
                    terminal_width,
                    terminal_height,
                    left_w,
                    right_w,
                    wrapped_lines,
                    choices,
                )
            {
                let f = sl.frame;
                start_layout = Some(sl);
                f
            } else {
                layout::compute_with_rails(
                    terminal_width,
                    terminal_height,
                    left_w,
                    right_w,
                    wrapped_lines,
                    choices,
                )
            }
        };
        self.last_start_screen = start_layout.is_some();
        self.start_hero_y = start_layout.map(|sl| usize::from(sl.hero.y));
        let frame_changed = self.layout != frame;
        if self.layout.rail != frame.rail {
            self.task_epoch = Instant::now();
        }
        self.layout = frame;
        self.hits.begin_frame(frame_changed);

        self.draw_tabs(frame, history, streaming)?;

        // Optional compact header: hidden by default until `/header`, or explicit extension pack header.
        let show_header = start_layout.is_none()
            && match ext_header {
                Some(super::appearance::Header::Hidden) => false,
                Some(super::appearance::Header::Full | super::appearance::Header::Compact) => {
                    !self.header_hidden || self.appearance.is_some()
                }
                None => !self.header_hidden,
            };
        let mut hist_y = usize::from(frame.history.y);
        let mut hist_h = usize::from(frame.history.h);
        let hist_x = usize::from(frame.history.x);
        let hist_w = usize::from(frame.history.w);
        if show_header && hist_h >= 6 {
            let show_mark = matches!(ext_header, None | Some(super::appearance::Header::Full))
                && hist_w >= 70
                && hist_h >= 12;
            let header_h = if show_mark { 9 } else { 4 };
            if hist_h > header_h + 1 {
                self.header_at(hist_x, hist_y, hist_w, model, directory, show_mark)?;
                self.header_rect = Some(layout::Rect::new(
                    frame.history.x,
                    frame.history.y,
                    frame.history.w,
                    header_h as u16,
                ));
                hist_y += header_h;
                hist_h = hist_h.saturating_sub(header_h);
            }
        }

        // Single-line notice, pinned non-dismissible temporary-chat banner, or probe status
        // sits inside the bottom row of history without shifting the composer frame.
        let (notice, notice_dismissible, notice_warn) = if let Some(probe) = &self.probe_status {
            (probe.clone(), false, true)
        } else if self.temporary {
            let transient = self.notice.text();
            if transient.is_empty() {
                (
                    tr!(
                        "◌ Временный чат · История не сохраняется",
                        "◌ Temporary chat · History will not be saved"
                    )
                    .to_owned(),
                    false,
                    true,
                )
            } else {
                (
                    trf!(
                        "◌ Временный чат · {transient}",
                        "◌ Temporary chat · {transient}"
                    ),
                    true,
                    true,
                )
            }
        } else {
            let text = self.notice.text().to_owned();
            let dismissible = !text.is_empty();
            (text, dismissible, false)
        };
        let notice_y = if start_layout.is_some() {
            let row = usize::from(frame.hints.y).saturating_sub(1);
            if !notice.is_empty()
                && frame.picker.is_none()
                && row >= usize::from(frame.editor.bottom())
            {
                Some(row)
            } else {
                None
            }
        } else if !notice.is_empty() && hist_h >= 2 {
            hist_h -= 1;
            Some(hist_y + hist_h)
        } else {
            None
        };
        let queued_y = if start_layout.is_none() && self.queued.is_some() && hist_h >= 2 {
            hist_h -= 1;
            Some(hist_y + hist_h)
        } else {
            None
        };
        // Pre-plan right Overview rail so Tasks overflow into the chat dock stays in sync
        // on the exact same frame with zero duplication.
        if frame.rail.is_some() {
            self.ensure_explorer_loaded(directory);
        }
        let rail_plan = frame
            .rail
            .map(|r| overview::plan_rail(r.h, &self.overview, self.workspace_fold));
        let tasks_overflow_to_chat = !self.overview.steps.is_empty()
            && self.compaction.is_none()
            && rail_plan.is_none_or(|p| p.tasks_overflow);

        let compaction_band = if self.compaction.is_some() {
            if hist_h >= 6 {
                hist_h -= 2;
                Some((hist_y + hist_h, 2usize))
            } else if hist_h >= 2 {
                hist_h -= 1;
                Some((hist_y + hist_h, 1usize))
            } else {
                None
            }
        } else {
            None
        };
        let chat_tasks_band = if tasks_overflow_to_chat && hist_h >= 2 {
            let total = self.overview.steps.len();
            let auto_expand = total <= 4 && hist_h >= 10;
            let expanded = self.chat_tasks_expanded.unwrap_or(auto_expand) && hist_h >= 8;
            let wanted = if !expanded {
                1usize
            } else if total <= 4 {
                1 + total
            } else {
                5usize
            };
            let rows = wanted.min(hist_h.saturating_sub(2).max(1));
            hist_h -= rows;
            Some((hist_y + hist_h, rows, expanded))
        } else {
            None
        };

        if let Some(sl) = start_layout {
            let branch = self.cached_git_branch(directory);
            let phase = self.current_logo_phase();
            let animate_logo = self.effective_animations() == super::settings::AnimationMode::Full;
            let logo_rect = start::draw_hero(
                &mut self.frame_out,
                &start::HeroContext {
                    layout: sl,
                    directory,
                    branch: branch.as_deref(),
                    info: &self.start_info,
                    appearance: self.appearance.as_ref(),
                    phase,
                    animate_logo,
                    planning: self.planning,
                    diagnose: self.diagnose,
                    recovery: self.recovery,
                    temporary: self.temporary,
                    available_update: self.available_update.as_deref(),
                    hovered_id: self.hovered_id,
                },
                &mut self.hits,
            )?;
            self.logo_rect = logo_rect;
            if logo_rect.is_some() {
                self.logo_phase = phase;
                self.logo_was_active = animate_logo && motion::logo_shimmer_active(phase);
            }
            if let Some(chips_y) = sl.chips_y
                && notice_y != Some(usize::from(chips_y))
            {
                start::draw_chips(
                    &mut self.frame_out,
                    sl.hero,
                    chips_y,
                    self.recovery,
                    self.planning,
                    self.hovered_id,
                    &mut self.hits,
                )?;
            }
        } else if hist_h > 0 && hist_w > 0 {
            let receipts_sig = history
                .iter()
                .enumerate()
                .fold(0u64, |acc, (idx, message)| match &message.receipt {
                    Some(r) => {
                        acc.wrapping_mul(0x100000001b3)
                            .wrapping_add((idx as u64) + 1)
                            ^ (u64::from(r.input) << 32)
                            ^ u64::from(r.output)
                            ^ u64::from(r.duration.to_bits())
                    }
                    None => acc,
                });
            let op_sig = history.iter().enumerate().fold(0u64, |acc, (idx, m)| {
                let op_part = m.op_key.map_or(0u64, |k| {
                    (k.turn.rotate_left(17)) ^ k.op.wrapping_mul(0x9e3779b97f4a7c15)
                });
                let fail_part = match m.tool_failed {
                    Some(true) => 3u64,
                    Some(false) => 2u64,
                    None => 1u64,
                };
                acc.wrapping_mul(0x100000001b3).wrapping_add(idx as u64 + 1) ^ op_part ^ fail_part
            });
            let key = CacheKey {
                messages: history.len(),
                bytes: history.iter().map(|message| message.content.len()).sum(),
                summary_bytes: history
                    .iter()
                    .map(|message| {
                        message
                            .public_summary
                            .as_deref()
                            .map_or(0, |summary| summary.len())
                    })
                    .sum(),
                reasoning_bytes: history
                    .iter()
                    .map(|message| message.reasoning.as_deref().map_or(0, str::len))
                    .sum(),
                receipts_sig,
                op_sig,
                reply_metrics: self.reply_metrics,
                render_generation: self.render_generation,
                details_version: self.details.version(),
                commands_version: self.commands_version,
                session_key: self.session_key,
                focused: self.history_focus.clone(),
                width: hist_w,
            };
            if self.cache.as_ref().map(|cache| &cache.key) != Some(&key) {
                let (rows, last_details, last_summary) = details::render_history_with_metrics(
                    history,
                    hist_w,
                    self.session_key,
                    &self.details,
                    &self.commands,
                    self.history_focus.as_ref(),
                    self.reply_metrics,
                );
                self.cache = Some(Cache {
                    key,
                    rows,
                    last_details,
                    last_summary,
                });
            }
            if let Some(cache) = &self.cache {
                self.last_details_key = cache.last_details;
                self.last_summary_key = cache.last_summary;
                self.history_actions = cache.rows.iter().filter_map(|r| r.action.clone()).collect();
                if let Some(focused) = &self.history_focus
                    && !self.history_actions.contains(focused)
                {
                    self.history_focus = None;
                }
            }
            let live_reasoning = pending.map(|(_, r)| r).unwrap_or("");
            if let Some((text, _)) = pending
                && !text.is_empty()
            {
                let tail_hash = hash_tail(text);
                let cache_hit = self.pending_cache.as_ref().is_some_and(|pc| {
                    pc.width == hist_w && pc.len == text.len() && pc.tail_hash == tail_hash
                });
                if !cache_hit {
                    self.pending_cache = Some(PendingCache {
                        width: hist_w,
                        len: text.len(),
                        tail_hash,
                        lines: render::assistant(text, hist_w),
                    });
                }
            } else {
                self.pending_cache = None;
            }
            let cached_len = self.cache.as_ref().map_or(0, |cache| cache.rows.len());
            let waiting = streaming
                && self.turn.is_some()
                && self.pending_cache.is_none()
                && self.pending_questions.is_none();
            let mut pending_rows: Vec<(Line, Option<input::HitTarget>)> = Vec::new();
            let has_live_rows = self.pending_cache.is_some() || waiting;
            let sep_offset = if has_live_rows
                && cached_len > 0
                && self
                    .cache
                    .as_ref()
                    .and_then(|c| c.rows.last())
                    .is_some_and(|r| !r.line.is_blank())
            {
                pending_rows.push((Line::new(), None));
                1usize
            } else {
                0usize
            };
            self.live_reasoning_rows = None;
            if let Some(pc) = &self.pending_cache {
                self.live_reasoning_active = false;
                pending_rows.extend(pc.lines.iter().cloned().map(|l| (l, None)));
            } else if waiting {
                pending_rows.push((self.activity_line(hist_w), None));
                if self.active_tool.is_none()
                    && self.stream_tool.is_none()
                    && !live_reasoning.trim().is_empty()
                {
                    self.live_reasoning_active = true;
                    let r_start = cached_len + pending_rows.len();
                    pending_rows.extend(live_reasoning_preview(
                        live_reasoning,
                        hist_w,
                        self.live_reasoning_open,
                    ));
                    let r_end = cached_len + pending_rows.len();
                    if r_end > r_start {
                        self.live_reasoning_rows = Some((r_start, r_end));
                    }
                } else {
                    self.live_reasoning_active = false;
                }
            } else {
                self.live_reasoning_active = false;
            }
            let total = cached_len + pending_rows.len();
            let max_scroll = total.saturating_sub(hist_h);
            let start = if self.scroll > 0 {
                if let Some(anchor) = self.scroll_anchor
                    && let Some(cache) = &self.cache
                    && let Some(anchor_idx) = details::find_anchor(&cache.rows, anchor)
                {
                    let clamped_start = anchor_idx.min(max_scroll);
                    self.scroll = max_scroll.saturating_sub(clamped_start);
                    clamped_start
                } else {
                    let scroll = self.scroll.min(max_scroll);
                    self.scroll = scroll;
                    (total - scroll).saturating_sub(hist_h)
                }
            } else {
                self.scroll_anchor = None;
                total.saturating_sub(hist_h)
            };
            if self.scroll > 0 {
                if let Some(cache) = &self.cache {
                    self.scroll_anchor =
                        cache.rows.get(start).map(|r| (r.message_id, r.line_offset));
                }
            } else {
                self.scroll_anchor = None;
            }
            let activity_idx = cached_len + sep_offset;
            if waiting && (start..start + hist_h).contains(&activity_idx) {
                self.activity_row = Some((hist_x, hist_y + activity_idx - start, hist_w));
            }
            if let Some(cache) = &self.cache {
                let viewport = Viewport {
                    top: hist_y,
                    left: hist_x,
                    width: hist_w,
                    start,
                    rows: cache
                        .rows
                        .iter()
                        .map(|r| &r.line)
                        .chain(pending_rows.iter().map(|(l, _)| l))
                        .skip(start)
                        .take(hist_h)
                        .cloned()
                        .collect(),
                };
                if self
                    .selection
                    .as_ref()
                    .is_some_and(|range| range.width() != hist_w)
                {
                    self.selection = None;
                }
                for (row, line) in viewport.rows.iter().enumerate() {
                    let abs_idx = start + row;
                    let hist_row = cache.rows.get(abs_idx);
                    if let Some(highlight) = self
                        .selection
                        .as_ref()
                        .and_then(|range| range.highlight(abs_idx, line))
                    {
                        put_line(
                            &mut self.frame_out,
                            hist_x,
                            hist_y + row,
                            &highlight,
                            hist_w,
                        )?;
                    } else if self.selection.is_none()
                        && let Some(hr) = hist_row
                        && hr.is_user
                        && !hr.line.is_blank()
                        && self.hovered_user_msg == Some(hr.message_id)
                    {
                        let hovered = hover_user_line(line, hist_w, hr.line_offset == 0);
                        put_line(&mut self.frame_out, hist_x, hist_y + row, &hovered, hist_w)?;
                    } else {
                        put_line(&mut self.frame_out, hist_x, hist_y + row, line, hist_w)?;
                    }
                    let target = hist_row.and_then(|hr| hr.action.as_ref()).or_else(|| {
                        abs_idx
                            .checked_sub(cached_len)
                            .and_then(|pi| pending_rows.get(pi))
                            .and_then(|(_, action)| action.as_ref())
                    });
                    if let Some(target) = target {
                        self.hits.push(
                            layout::Rect::new(
                                frame.history.x,
                                (hist_y + row) as u16,
                                frame.history.w,
                                1,
                            ),
                            history_hit_id(target),
                            target.clone(),
                        );
                    }
                }
                self.viewport = Some(viewport);
            }
            if start > 0 {
                let hint = Line::of(format!("↑ {start}"), Style::dim());
                let used = hint.width();
                put_line(
                    &mut self.frame_out,
                    hist_x + hist_w.saturating_sub(used),
                    hist_y,
                    &hint,
                    used,
                )?;
            }
            if self.scroll > 0 {
                let label = tr!(" ↓ К концу ", " ↓ Latest ");
                let pill_style = if self.is_hovered(0x50_0000_0000) {
                    Style::fg(render::BG).with_bg(render::BRAND).bold()
                } else {
                    Style::brand().with_bg(render::CHIP_BG).bold()
                };
                let pill = Line::of(label, pill_style);
                let used = pill.width().min(hist_w);
                let pill_x = hist_x + hist_w.saturating_sub(used);
                let pill_y = hist_y + hist_h.saturating_sub(1);
                put_line(&mut self.frame_out, pill_x, pill_y, &pill, used)?;
                self.hits.push(
                    layout::Rect::new(pill_x as u16, pill_y as u16, used as u16, 1),
                    0x50_0000_0000,
                    input::HitTarget::ScrollLatest,
                );
            }
        }

        if let Some((y, rows)) = compaction_band
            && let Some(banner) = self.compaction.clone()
        {
            self.draw_compaction_banner(hist_x, y, hist_w, rows, &banner)?;
        }

        if let Some((y, rows, expanded)) = chat_tasks_band {
            self.draw_chat_tasks_dock(hist_x, y, hist_w, rows, expanded)?;
        }

        if let Some(y) = queued_y
            && let Some(queued) = &self.queued
        {
            let q_hov = self.is_hovered(1029);
            let preview = clip(
                &sanitize_text(&queued.plain()),
                hist_w.saturating_sub(24).max(10),
            );
            let label = match self.queued_timing {
                QueueTiming::AfterTurn => trf!(
                    " ↳ В очереди: «{preview}»  × вернуть ",
                    " ↳ Queued: \"{preview}\"  × retract "
                ),
                QueueTiming::AfterStep => trf!(
                    " ↳ После шага: «{preview}»  × вернуть ",
                    " ↳ After step: \"{preview}\"  × retract "
                ),
            };
            let style = if q_hov {
                Style::fg(render::BG).with_bg(render::BRAND).bold()
            } else {
                Style::brand().with_bg(render::CHIP_BG)
            };
            let mut line = Line::of(label, style);
            if line.width() > hist_w {
                line = line.truncate(hist_w.saturating_sub(1));
                line.push("…", style);
            }
            let qw = line.width();
            put_line(&mut self.frame_out, hist_x, y, &line, hist_w)?;
            if qw > 0 {
                self.hits.push(
                    layout::Rect::new(hist_x as u16, y as u16, qw as u16, 1),
                    1029,
                    input::HitTarget::RetractQueued,
                );
            }
        }

        if let Some(y) = notice_y {
            let notice_is_mcp = notice_dismissible && notice.starts_with("MCP:");
            let notice_hov = notice_dismissible && self.is_hovered(1028);
            let mut line = Line::of(
                notice,
                if notice_is_mcp && notice_hov {
                    Style::brand().with_bg(render::CHIP_BG).bold()
                } else if notice_is_mcp && self.overview_mcp_open && frame.rail.is_some() {
                    Style::brand()
                } else if notice_warn && !notice_hov {
                    Style::fg(render::WARN)
                } else if notice_hov {
                    Style::fg(render::FG).with_bg(render::CHIP_BG)
                } else {
                    Style::dim()
                },
            );
            if line.width() > hist_w {
                line = line.truncate(hist_w.saturating_sub(1));
                line.push("…", Style::dim());
            }
            let nw = line.width();
            put_line(&mut self.frame_out, hist_x, y, &line, hist_w)?;
            if notice_dismissible && nw > 0 {
                self.hits.push(
                    layout::Rect::new(hist_x as u16, y as u16, nw as u16, 1),
                    1028,
                    if notice_is_mcp {
                        input::HitTarget::McpStatusButton
                    } else {
                        input::HitTarget::DismissNotice
                    },
                );
            }
        }

        // Composer frame (or inline Questions / Summary panel when active & expanded)
        if questions_expanded {
            self.draw_questions_panel(&frame)?;
        } else {
            self.draw_draft(&frame)?;
        }

        // Right overview rail on wide screens (>= 100 cols)
        let (live_ctx_pct, live_ctx_tokens, live_ctx_over) = self.live_context_usage(directory);
        let animate_tasks = self.effective_animations() != super::settings::AnimationMode::Off;
        if let Some(rail) = frame.rail {
            overview::draw_rail(
                &mut self.frame_out,
                rail,
                &self.overview,
                rail_plan.unwrap_or_default(),
                live_ctx_pct,
                live_ctx_tokens,
                live_ctx_over,
                self.hovered_id,
                &mut self.hits,
                self.task_tick,
                animate_tasks,
                &mut self.task_rows,
            )?;
        }

        // Left slide-in Sessions drawer when open or animating
        if let Some(left_rect) = frame.left_rail
            && let Some(drawer) = &self.sessions_drawer
        {
            let animate = self.effective_animations() != super::settings::AnimationMode::Off;
            sessions::draw(
                &mut self.frame_out,
                left_rect,
                drawer,
                self.hovered_id,
                &mut self.hits,
                self.tab_phase,
                animate,
            )?;
        }

        // Picker or @ attachment list directly below composer
        if let Some(picker_rect) = frame.picker {
            let visible = usize::from(picker_rect.h);
            let pw = usize::from(picker_rect.w);
            if self.picker.open {
                if picker_entries.is_empty() {
                    let mut line = Line::of(
                        format!("  {}", tr!("Нет совпадений", "No matches")),
                        Style::dim().with_bg(render::SURFACE),
                    );
                    line.pad_to(pw, Style::plain().with_bg(render::SURFACE));
                    put_line(
                        &mut self.frame_out,
                        usize::from(picker_rect.x),
                        usize::from(picker_rect.y),
                        &line,
                        pw,
                    )?;
                } else {
                    let thumb = self.picker.scrollbar_thumb();
                    let has_bar = thumb.is_some();
                    let text_w = pw.saturating_sub(usize::from(has_bar) * 2);
                    for (row_idx, (index, entry)) in picker_entries
                        .iter()
                        .enumerate()
                        .skip(self.picker.first)
                        .take(visible)
                        .enumerate()
                    {
                        let hit_id = 3000 + index as u64;
                        let selected = index == self.picker.selected;
                        let hovered = self.is_hovered(hit_id);
                        let row_bg = if selected || hovered {
                            render::CHIP_BG
                        } else {
                            render::SURFACE
                        };
                        let bg = Style::plain().with_bg(row_bg);
                        let mut line = Line::new();
                        line.push(
                            if selected { " › " } else { "   " },
                            if selected {
                                Style::brand().with_bg(row_bg).bold()
                            } else {
                                bg
                            },
                        );
                        line.push(
                            format!("{:<15}", entry.key),
                            if selected {
                                Style::brand().with_bg(row_bg).bold()
                            } else if hovered {
                                Style::brand().with_bg(row_bg)
                            } else {
                                Style::fg(render::FG).with_bg(row_bg)
                            },
                        );
                        let shortcut_str = entry.shortcut.unwrap_or("");
                        let shortcut_reserve = if shortcut_str.is_empty() || text_w < 46 {
                            0
                        } else {
                            shortcut_str.width() + 2
                        };
                        let hint_budget = text_w.saturating_sub(line.width() + shortcut_reserve);
                        if hint_budget > 0 {
                            line.push(
                                clip(entry.hint, hint_budget),
                                if selected || hovered {
                                    Style::fg(render::FG).with_bg(row_bg)
                                } else {
                                    Style::dim().with_bg(row_bg)
                                },
                            );
                        }
                        if shortcut_reserve > 0 {
                            let target_sc = text_w.saturating_sub(shortcut_str.width() + 1);
                            if line.width() < target_sc {
                                line.pad_to(target_sc, bg);
                            }
                            line.push(shortcut_str, Style::dim().with_bg(row_bg));
                        }
                        line.pad_to(text_w, bg);
                        if let Some(thumb_row) = thumb {
                            line.push(" ", bg);
                            if row_idx == thumb_row {
                                line.push("┃", Style::brand().with_bg(row_bg));
                            } else {
                                line.push("│", Style::fg(render::LINE).with_bg(row_bg));
                            }
                        }
                        let y = picker_rect.y + row_idx as u16;
                        put_line(
                            &mut self.frame_out,
                            usize::from(picker_rect.x),
                            usize::from(y),
                            &line,
                            pw,
                        )?;
                        self.hits.push(
                            layout::Rect::new(picker_rect.x, y, picker_rect.w, 1),
                            hit_id,
                            input::HitTarget::PickerItem(index),
                        );
                    }
                }
            } else {
                let window = self.selected.saturating_sub(visible.saturating_sub(1));
                let has_bar = menu.len() > visible && visible > 0;
                let text_w = if has_bar { pw.saturating_sub(2) } else { pw };
                let thumb = has_bar.then(|| {
                    let max_scroll = menu.len().saturating_sub(visible).max(1);
                    let denom = visible.saturating_sub(1);
                    if denom == 0 {
                        0
                    } else {
                        (window * denom + max_scroll / 2) / max_scroll
                    }
                });
                let key_col = text_w.min(28).max(text_w.min(16));
                for (row_idx, (index, item)) in menu
                    .iter()
                    .enumerate()
                    .skip(window)
                    .take(visible)
                    .enumerate()
                {
                    let hit_id = 3000 + index as u64;
                    let selected = index == self.selected;
                    let hovered = self.is_hovered(hit_id);
                    let row_bg = if selected || hovered {
                        render::CHIP_BG
                    } else {
                        render::SURFACE
                    };
                    let bg = Style::plain().with_bg(row_bg);
                    let mut line = Line::new();
                    line.push(
                        if selected { " › " } else { "   " },
                        if selected {
                            Style::brand().with_bg(row_bg).bold()
                        } else {
                            bg
                        },
                    );
                    let key_style = if selected {
                        Style::brand().with_bg(row_bg).bold()
                    } else if hovered || matches!(item.kind, MenuKind::Skill(_)) {
                        Style::brand().with_bg(row_bg)
                    } else {
                        Style::fg(render::FG).with_bg(row_bg)
                    };
                    line.push(clip(&item.key, key_col.saturating_sub(2)), key_style);
                    if line.width() < 3 + key_col {
                        line.pad_to(3 + key_col, bg);
                    } else {
                        line.push("  ", bg);
                    }
                    let info = if item.detail.is_empty() {
                        item.badge.clone()
                    } else {
                        format!("{} · {}", item.badge, item.detail)
                    };
                    let info_budget = text_w.saturating_sub(line.width() + 1);
                    if info_budget > 0 {
                        line.push(
                            clip(&info, info_budget),
                            if selected || hovered {
                                Style::fg(render::FG).with_bg(row_bg)
                            } else {
                                Style::dim().with_bg(row_bg)
                            },
                        );
                    }
                    line.pad_to(text_w, bg);
                    if let Some(thumb_row) = thumb {
                        line.push(" ", bg);
                        if row_idx == thumb_row {
                            line.push("┃", Style::brand().with_bg(row_bg));
                        } else {
                            line.push("│", Style::fg(render::LINE).with_bg(row_bg));
                        }
                    }
                    let y = picker_rect.y + row_idx as u16;
                    put_line(
                        &mut self.frame_out,
                        usize::from(picker_rect.x),
                        usize::from(y),
                        &line,
                        pw,
                    )?;
                    self.hits.push(
                        layout::Rect::new(picker_rect.x, y, picker_rect.w, 1),
                        hit_id,
                        input::HitTarget::PickerItem(index),
                    );
                }
            }
        }

        self.hints = status::HintFrame {
            offset: self.frame_out.len(),
            phase: self.spinner_phase(),
            pct: live_ctx_pct,
            tokens: live_ctx_tokens,
            over: live_ctx_over,
        };
        self.draw_hints(streaming)?;

        // Always keep the terminal's hardware cursor hidden so only our single crisp `▏`
        // caret is shown (never a blinking white terminal cursor behind `/` or beside `▏`).
        queue!(self.frame_out, Hide)?;
        self.background.clone_from(&self.frame_out);
        if self.background_only {
            return Ok(());
        }
        queue!(self.frame_out, EndSynchronizedUpdate)?;
        if self.status.is_some() {
            return self.paint_status(directory);
        }
        let mut stdout = io::stdout().lock();
        stdout.write_all(&self.frame_out)?;
        stdout.flush()?;
        Ok(())
    }

    fn draw_hints(&mut self, streaming: bool) -> Result<()> {
        let frame = self.layout;
        // Bottom context hints bar (y = rows - 1): real shortcuts only
        if frame.hints.h > 0 {
            let hint_w = usize::from(frame.hints.w);
            let mut hints = Line::new();
            hints.push(" ", Style::plain());
            if let Some((q, false)) = &self.pending_questions {
                let help = if q.is_summary() {
                    if hint_w >= 62 {
                        tr!(
                            "↑↓ строка   Enter править/подтвердить   Esc свернуть   Ctrl+C отмена",
                            "↑↓ row   Enter edit/confirm   Esc hide   Ctrl+C cancel"
                        )
                    } else {
                        tr!("↑↓  Enter  Esc  Ctrl+C", "↑↓  Enter  Esc  Ctrl+C")
                    }
                } else if q.selected_row(q.tab) == q.custom_index(q.tab) {
                    if hint_w >= 62 {
                        tr!(
                            "Введи ответ и Enter   Tab вкладка   Esc свернуть   Ctrl+C отмена",
                            "Type answer + Enter   Tab next   Esc hide   Ctrl+C cancel"
                        )
                    } else {
                        tr!("Введи + Enter  Esc  Ctrl+C", "Type + Enter  Esc  Ctrl+C")
                    }
                } else if q.is_multi(q.tab) {
                    if hint_w >= 74 {
                        tr!(
                            "↑↓ строка   Пробел/1–9 отметить   Enter далее   Tab вкладка   Esc свернуть   Ctrl+C отмена",
                            "↑↓ row   Space/1–9 toggle   Enter next   Tab tab   Esc hide   Ctrl+C cancel"
                        )
                    } else {
                        tr!("↑↓  Пробел  Enter  Esc", "↑↓  Space  Enter  Esc")
                    }
                } else if hint_w >= 68 {
                    tr!(
                        "↑↓ выбрать   1–9 ответить   Tab вкладка   Esc свернуть   Ctrl+C отмена",
                        "↑↓ pick   1–9 answer   Tab next   Esc hide   Ctrl+C cancel"
                    )
                } else {
                    tr!("↑↓  Tab  Esc  Ctrl+C", "↑↓  Tab  Esc  Ctrl+C")
                };
                hints.push(clip(help, hint_w.saturating_sub(2)), Style::dim());
                put_line(
                    &mut self.frame_out,
                    usize::from(frame.hints.x),
                    usize::from(frame.hints.y),
                    &hints,
                    hint_w,
                )?;
            } else if self.picker.open {
                let help = if hint_w >= 44 {
                    tr!(
                        "↑↓ выбор   Enter открыть   Esc назад",
                        "↑↓ select   Enter open   Esc back"
                    )
                } else {
                    tr!("↑↓ выбор  ↵  Esc", "↑↓ pick  ↵  Esc")
                };
                hints.push(help, Style::dim());
                let page_hint = "PgUp / PgDn ";
                if hints.width() + page_hint.width() + 2 <= hint_w {
                    hints.pad_to(hint_w.saturating_sub(page_hint.width()), Style::plain());
                    hints.push(page_hint, Style::dim());
                }
                put_line(
                    &mut self.frame_out,
                    usize::from(frame.hints.x),
                    usize::from(frame.hints.y),
                    &hints,
                    hint_w,
                )?;
            } else {
                if streaming && self.escape.active(Instant::now()) {
                    hints.push(
                        tr!(
                            "Esc ещё раз — прервать ответ",
                            "Press Esc again to stop the reply"
                        ),
                        Style::fg(render::WARN),
                    );
                } else if self.desktop_active {
                    for (id, label, target) in [
                        (
                            1040,
                            tr!("[Пауза]", "[Pause]"),
                            input::HitTarget::DesktopPause,
                        ),
                        (
                            1041,
                            tr!("[F8 Стоп]", "[F8 Stop]"),
                            input::HitTarget::DesktopStop,
                        ),
                        (
                            1042,
                            tr!("[F2 Подробнее]", "[F2 Details]"),
                            input::HitTarget::DetailsHint,
                        ),
                    ] {
                        if hints.width() + label.width() > hint_w {
                            break;
                        }
                        let x = frame.hints.x + hints.width() as u16;
                        let style = if self.is_hovered(id) {
                            Style::brand().with_bg(render::CHIP_BG)
                        } else {
                            Style::fg(render::WARN)
                        };
                        hints.push(label, style.bold());
                        self.hits.push(
                            layout::Rect::new(x, frame.hints.y, label.width() as u16, 1),
                            id,
                            target,
                        );
                        hints.push(" ", Style::plain());
                    }
                    if hints.width() + 13 < hint_w {
                        hints.push("Computer Use", Style::dim());
                    }
                } else if streaming {
                    hints.extend(self.spinner_line(hint_w.saturating_sub(12)));
                } else if self.armed {
                    hints.push(
                        tr!(
                            "Нажми Ctrl-C ещё раз, чтобы выйти",
                            "Press Ctrl-C again to exit"
                        ),
                        Style::fg(render::WARN),
                    );
                } else {
                    let show_ctx_in_hints = frame.rail.is_none();
                    let ctx_reserve = if show_ctx_in_hints { 11 } else { 1 };
                    let update_badge = (!self.last_start_screen)
                        .then_some(self.available_update.as_deref())
                        .flatten()
                        .map(|ver| {
                            let full =
                                trf!("↑ Обновление {ver} · /update", "↑ Update {ver} · /update");
                            let mid = format!("↑ {ver} · /update");
                            let short = "↑ /update".to_owned();
                            (full, mid, short)
                        });
                    let update_min_reserve = update_badge
                        .as_ref()
                        .map_or(0, |(_, _, short)| short.width() + 3);
                    let right_reserve = ctx_reserve + update_min_reserve;
                    let hovered_id = self.hovered_id;
                    let hint_style = |id: u64| {
                        if hovered_id == Some(id) {
                            Style::brand().with_bg(render::CHIP_BG).bold()
                        } else {
                            Style::dim()
                        }
                    };
                    let cmd_label = tr!("/ Команды", "/ Commands");
                    let cmd_x = frame.hints.x + 1;
                    hints.push(cmd_label, hint_style(1030));
                    self.hits.push(
                        layout::Rect::new(cmd_x, frame.hints.y, cmd_label.width() as u16, 1),
                        1030,
                        input::HitTarget::CommandsButton,
                    );
                    let ov_label = if frame.rail.is_some() {
                        tr!("Alt+S Лента", "Alt+S Feed")
                    } else {
                        tr!("Alt+S Обзор", "Alt+S Overview")
                    };
                    if hints.width() + 3 + ov_label.width() + right_reserve <= hint_w {
                        hints.push("   ", Style::plain());
                        let ov_x = frame.hints.x + hints.width() as u16;
                        hints.push(ov_label, hint_style(1031));
                        self.hits.push(
                            layout::Rect::new(ov_x, frame.hints.y, ov_label.width() as u16, 1),
                            1031,
                            input::HitTarget::OverviewToggle,
                        );
                    }
                    let extra_items = [
                        (
                            tr!("Alt+D Подробности", "Alt+D Details"),
                            1032u64,
                            input::HitTarget::DetailsHint,
                        ),
                        (
                            tr!("Alt+A Доступ", "Alt+A Access"),
                            1033u64,
                            input::HitTarget::AccessButton,
                        ),
                    ];
                    let extra_reserve = ctx_reserve
                        + update_badge
                            .as_ref()
                            .map_or(0, |(full, _, _)| full.width() + 3);
                    for (extra, id, target) in extra_items {
                        if hints.width() + 3 + extra.width() + extra_reserve <= hint_w {
                            hints.push("   ", Style::plain());
                            let ex_x = frame.hints.x + hints.width() as u16;
                            hints.push(extra, hint_style(id));
                            self.hits.push(
                                layout::Rect::new(ex_x, frame.hints.y, extra.width() as u16, 1),
                                id,
                                target,
                            );
                        }
                    }
                    if let Some((full, mid, short)) = update_badge {
                        let ctx_w = if show_ctx_in_hints {
                            render::context_indicator(self.hints.pct, self.hints.over).width() + 2
                        } else {
                            1
                        };
                        let avail = hint_w.saturating_sub(hints.width() + 2 + ctx_w);
                        let chosen = if full.width() <= avail {
                            Some(full)
                        } else if mid.width() <= avail {
                            Some(mid)
                        } else if short.width() <= avail {
                            Some(short)
                        } else {
                            None
                        };
                        if let Some(badge_text) = chosen {
                            let badge_w = badge_text.width();
                            let badge_start = hint_w.saturating_sub(ctx_w + badge_w);
                            if badge_start > hints.width() {
                                hints.pad_to(badge_start, Style::plain());
                            } else {
                                hints.push("  ", Style::plain());
                            }
                            let badge_x = frame.hints.x + hints.width() as u16;
                            let style = if hovered_id == Some(1045) {
                                Style::fg(render::BG).with_bg(render::WARN).bold()
                            } else {
                                Style::fg(render::WARN).bold()
                            };
                            hints.push(badge_text, style);
                            self.hits.push(
                                layout::Rect::new(badge_x, frame.hints.y, badge_w as u16, 1),
                                1045,
                                input::HitTarget::StartAction("/update"),
                            );
                        }
                    }
                }
                // Only show ctx % in the bottom hints bar when the Overview rail is hidden
                // (avoids duplicating Context % right under the rail, matching overview.png).
                if frame.rail.is_none() {
                    let indicator = render::context_indicator(self.hints.pct, self.hints.over);
                    let ind_w = indicator.width();
                    if hints.width() + ind_w < hint_w {
                        let ind_start = hint_w.saturating_sub(ind_w);
                        hints.pad_to(ind_start, Style::plain());
                        if self.is_hovered(1034) {
                            for span in indicator.spans() {
                                hints.push(
                                    span.text.as_str(),
                                    Style::brand().with_bg(render::CHIP_BG).bold(),
                                );
                            }
                        } else {
                            hints.extend(indicator);
                        }
                        self.hits.push(
                            layout::Rect::new(
                                frame.hints.x + ind_start as u16,
                                frame.hints.y,
                                ind_w as u16,
                                1,
                            ),
                            1034,
                            input::HitTarget::ContextHint,
                        );
                    }
                }
                put_line(
                    &mut self.frame_out,
                    usize::from(frame.hints.x),
                    usize::from(frame.hints.y),
                    &hints,
                    hint_w,
                )?;
            }
        }
        Ok(())
    }

    fn header_at(
        &mut self,
        margin: usize,
        top_row: usize,
        content: usize,
        model: &str,
        directory: &Path,
        mark: bool,
    ) -> io::Result<()> {
        let path = render::tail(&crate::folders::display(directory), content);
        let hint = if self.desktop_active {
            tr!(
                "F8 · остановить управление окном",
                "F8 · stop window control"
            )
        } else {
            tr!(
                "/header — скрыть шапку · / команды · Ctrl+C выйти",
                "/header to hide · / commands · Ctrl+C to quit"
            )
        };
        let brand = self.brand_line();
        let model_line = self.model_line(model);
        if !mark {
            put_line(&mut self.frame_out, margin, top_row, &brand, content)?;
            put_line(
                &mut self.frame_out,
                margin,
                top_row + 1,
                &model_line,
                content,
            )?;
            put_line(
                &mut self.frame_out,
                margin,
                top_row + 2,
                &Line::of(path, Style::dim()),
                content,
            )?;
            put_line(
                &mut self.frame_out,
                margin,
                top_row + 3,
                &Line::of(hint, Style::dim()),
                content,
            )?;
            return Ok(());
        }
        let path_line = Line::of(
            render::tail(&path, content.saturating_sub(20)),
            Style::dim(),
        );
        let hint_line = Line::of(hint, Style::dim());
        let info = |row: usize| match row {
            2 => Some(&brand),
            3 => Some(&model_line),
            4 => Some(&path_line),
            6 => Some(&hint_line),
            _ => None,
        };
        let logos = self
            .appearance
            .as_ref()
            .map(|appearance| &appearance.layout().logo);
        let mark_lines = if let Some(rows) = logos.filter(|rows| !rows.is_empty()) {
            self.logo_rect = None;
            (0..8)
                .map(|index| Line::of(rows.get(index).map_or("", String::as_str), Style::brand()))
                .collect()
        } else {
            self.logo_rect = Some((margin, top_row, false));
            let phase = self.current_logo_phase();
            let active = self.effective_animations() == super::settings::AnimationMode::Full
                && motion::logo_shimmer_active(phase);
            self.logo_phase = phase;
            self.logo_was_active = active;
            render::logo_at(active.then_some(phase))
        };
        for (row, mark_line) in mark_lines.iter().enumerate() {
            put_line(&mut self.frame_out, margin, top_row + row, mark_line, 16)?;
            if let Some(line) = info(row) {
                put_line(
                    &mut self.frame_out,
                    margin + 18,
                    top_row + row,
                    line,
                    content.saturating_sub(18),
                )?;
            }
        }
        Ok(())
    }

    fn brand_line(&self) -> Line {
        let mut line = Line::new();
        line.push("Karry", Style::fg(render::FG).bold());
        line.push("Code", Style::fg(render::BRAND).bold());
        line.push(format!(" v{}", crate::RELEASE_VERSION), Style::dim());
        line
    }

    fn model_line(&self, model: &str) -> Line {
        let mut line = Line::new();
        line.push(model, Style::dim());
        if self.context_limit > 0 {
            line.push(
                format!(
                    " · ctx {} · in {} · out {}",
                    render::human(self.context_limit),
                    render::human(self.input_limit),
                    render::human(self.output_limit)
                ),
                Style::dim(),
            );
        }
        if !matches!(
            self.reasoning,
            super::Reasoning::Off | super::Reasoning::ProviderDefault
        ) {
            line.push(
                format!(" · r {}", self.reasoning.label()),
                Style::fg(render::BRAND),
            );
        }
        if self.diagnose {
            line.push(
                tr!(" · диагностика", " · diagnose"),
                Style::fg(render::BRAND),
            );
        }
        if self
            .turn
            .as_ref()
            .map_or(self.dialog_mode, |turn| turn.mode)
            == DialogMode::Chat
        {
            line.push(format!(" · {}", DialogMode::Chat.label()), Style::dim());
        }
        line
    }

    fn effective_context_base(&self) -> Option<u32> {
        self.actual_context_tokens.or(self.input_estimate)
    }

    fn context_percent_for(&self, used: u32) -> u64 {
        if used == 0 {
            return 0;
        }
        (u64::from(used) * 100)
            .div_ceil(u64::from(self.input_limit.max(1)))
            .max(1)
    }

    #[cfg(test)]
    fn input_percentage(&self) -> Option<u64> {
        self.effective_context_base()
            .map(|used| self.context_percent_for(used))
    }

    fn live_context_usage(&self, directory: &Path) -> (Option<u64>, Option<u32>, bool) {
        let Some(base) = self.effective_context_base() else {
            return (None, None, false);
        };
        let extra = self.draft.estimated_extra_tokens(directory);
        let used = base.saturating_add(extra);
        let pct = self.context_percent_for(used);
        (Some(pct), Some(used), used > self.input_limit)
    }

    #[cfg(test)]
    fn footer(&self, model: &str, width: usize, streaming: bool) -> Line {
        if self.armed && !streaming {
            return self.status_line(model, width);
        }
        let over_limit = self
            .input_estimate
            .is_some_and(|used| used > self.input_limit);
        let indicator = render::context_indicator(self.input_percentage(), over_limit);
        let indicator_start = width.saturating_sub(indicator.width());
        let left_width = indicator_start.saturating_sub(2);
        let mut line = if streaming {
            self.spinner_line(left_width)
        } else if self
            .appearance
            .as_ref()
            .is_some_and(|appearance| appearance.layout().compact_status)
        {
            Line::of(model, Style::dim()).truncate(left_width)
        } else {
            self.status_line(model, left_width)
        };
        line.pad_to(indicator_start, Style::plain());
        line.extend(indicator);
        line.truncate(width)
    }

    #[cfg(test)]
    fn status_line(&self, model: &str, width: usize) -> Line {
        let model = if width < 60 {
            model.rsplit(" / ").next().unwrap_or(model)
        } else {
            model
        };
        if self.armed {
            let mut line = Line::new();
            line.push("  ", Style::plain());
            line.push(
                tr!(
                    "Нажми Ctrl-C ещё раз, чтобы выйти",
                    "Press Ctrl-C again to exit"
                ),
                Style::dim(),
            );
            return line.truncate(width);
        }
        let mut segments: Vec<Line> = Vec::new();
        let mut head = Line::new();
        head.push("  ", Style::plain());
        head.push("● ", Style::brand());
        head.push(model, Style::fg(render::FG));
        segments.push(head);
        if !matches!(
            self.reasoning,
            super::Reasoning::Off | super::Reasoning::ProviderDefault
        ) {
            segments.push(Line::of(
                format!("r {}", self.reasoning.label()),
                Style::dim(),
            ));
        }
        if self.scroll > 0 {
            segments.push(Line::of(format!("↑{}", self.scroll), Style::dim()));
        }
        join_segments(&segments, width)
    }

    pub(super) fn reset_stream_escape(&mut self) {
        self.escape = EscapeGate::default();
    }

    fn activity_line(&self, width: usize) -> Line {
        use super::settings::AnimationMode;
        let anim = self.effective_animations();
        let phase = self.spinner_phase();
        let elapsed = render::dur(self.turn_elapsed_secs());
        let label = format!(
            "{}…",
            self.active_tool
                .as_deref()
                .or(self.stream_tool.as_deref())
                .unwrap_or(tr!("Думаю", "Thinking"))
        );
        let mut row = Line::new();
        match anim {
            AnimationMode::Off => {
                row.push("●", Style::brand().bold());
                row.push(format!("  {label}"), Style::brand());
            }
            AnimationMode::Subtle => {
                let p = theme::raw_palette();
                let spin_style = motion::breathing_style(
                    phase,
                    16,
                    p.focus,
                    motion::shimmer_peak(&p),
                    None,
                    true,
                );
                row.push(
                    render::SPIN[phase as usize % render::SPIN.len()],
                    spin_style,
                );
                row.push(format!("  {label}"), Style::brand());
            }
            AnimationMode::Full => {
                let p = theme::raw_palette();
                let peak = motion::shimmer_peak(&p);
                let spin_style = motion::breathing_style(phase, 16, p.focus, peak, None, true);
                row.push(
                    render::SPIN[phase as usize % render::SPIN.len()],
                    spin_style,
                );
                row.push("  ", Style::plain());
                row.extend(motion::shimmer_text(&label, phase, p.focus, peak, true));
            }
        }
        row.push(format!("  {elapsed}"), Style::dim());
        row.truncate(width)
    }

    fn spinner_line(&self, width: usize) -> Line {
        use super::settings::AnimationMode;
        let Some(turn) = &self.turn else {
            return Line::of(tr!("  Думаю…", "  Thinking…"), Style::brand());
        };
        let anim = self.effective_animations();
        let phase = self.spinner_phase();
        let elapsed = render::dur(self.turn_elapsed_secs());
        let stage = if self.active_tool.is_some() {
            tr!("Работаю", "Working")
        } else if turn.writing || self.stream_tool.is_some() {
            tr!("Пишу", "Writing")
        } else {
            tr!("Думаю", "Thinking")
        };
        let stage_text = format!("{stage}…");
        let p = theme::raw_palette();
        let peak = motion::shimmer_peak(&p);
        let (frame, frame_style) = if anim == AnimationMode::Off {
            ("●", Style::brand().bold())
        } else {
            (
                render::SPIN[phase as usize % render::SPIN.len()],
                motion::breathing_style(phase, 16, p.focus, peak, None, true),
            )
        };
        let mut line = Line::of("  ", Style::plain());
        line.push(frame, frame_style);
        line.push(" ", Style::plain());
        if self.active_tool.is_some() {
            if anim == AnimationMode::Full {
                line.extend(motion::shimmer_text(
                    &stage_text,
                    phase,
                    p.focus,
                    peak,
                    true,
                ));
            } else {
                line.push(&stage_text, Style::brand());
            }
            line.push(
                trf!(" {elapsed} · Esc — прервать", " {elapsed} · Esc to stop"),
                Style::dim(),
            );
            return line.truncate(width);
        }
        if width < 58 {
            if anim == AnimationMode::Full {
                line.extend(motion::shimmer_text(
                    &stage_text,
                    phase,
                    p.focus,
                    peak,
                    false,
                ));
            } else {
                line.push(&stage_text, Style::dim());
            }
            line.push(format!(" {elapsed} · Esc ×2"), Style::dim());
            return line.truncate(width);
        }
        if anim == AnimationMode::Full {
            line.extend(motion::shimmer_text(
                &stage_text,
                phase,
                p.focus,
                peak,
                true,
            ));
        } else {
            line.push(&stage_text, Style::brand());
        }
        line.push(
            trf!(
                " ({elapsed} · Esc ×2 — прервать)",
                " ({elapsed} · Esc twice to interrupt)"
            ),
            Style::dim(),
        );
        line
    }

    fn open_diff_viewer(&mut self, initial_file: Option<usize>) -> Result<()> {
        if self.headless.is_some() {
            return Ok(());
        }
        let entries = self.change_log.entries();
        if entries.is_empty() {
            return self.report(
                tr!("Изменения", "Changes"),
                tr!("Изменений пока нет.", "No changes yet."),
            );
        }
        let total = entries.len();
        let mut active = initial_file.unwrap_or(0).min(total - 1);
        let mut scroll = 0usize;
        let mut click = PanelClick::default();

        loop {
            let width = self.panel_inner_width()?;
            let Some(view) = self.change_log.file_diff(active) else {
                return Ok(());
            };
            let kind_label = match view.kind {
                super::changes::FileChangeKind::Created => tr!("создан", "created"),
                super::changes::FileChangeKind::Modified => tr!("изменён", "modified"),
                super::changes::FileChangeKind::Deleted => tr!("удалён", "deleted"),
            };
            let title = if total > 1 {
                format!(
                    "{} · {}/{total} · {} ({kind_label})  +{} −{}",
                    tr!("Изменения", "Changes"),
                    active + 1,
                    view.path.display(),
                    view.added,
                    view.removed
                )
            } else {
                format!(
                    "{} · {} ({kind_label})  +{} −{}",
                    tr!("Изменения", "Changes"),
                    view.path.display(),
                    view.added,
                    view.removed
                )
            };

            let mut body: Vec<Line> = Vec::new();
            let mut file_chip_ranges: Vec<(usize, usize, usize, usize)> = Vec::new();
            if total > 1 {
                let mut tab_row = Line::new();
                let mut row_idx = 0usize;
                for (idx, (path, counts)) in entries.iter().enumerate() {
                    let name = path
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_else(|| path.display().to_string());
                    let label = if let Some((p, m)) = counts {
                        format!(" {} +{p}/−{m} ", clip(&name, 22))
                    } else {
                        format!(" {} ", clip(&name, 26))
                    };
                    let w = label.width();
                    if tab_row.width() > 0 && tab_row.width() + 1 + w > width {
                        body.push(tab_row);
                        tab_row = Line::new();
                        row_idx += 1;
                    }
                    if tab_row.width() > 0 {
                        tab_row.push(" ", Style::plain());
                    }
                    let start_col = tab_row.width();
                    let style = if idx == active {
                        Style::fg(render::BG).with_bg(render::BRAND).bold()
                    } else {
                        Style::dim().with_bg(render::CHIP_BG)
                    };
                    tab_row.push(&label, style);
                    file_chip_ranges.push((row_idx, start_col, start_col + w, idx));
                }
                if !tab_row.is_blank() {
                    body.push(tab_row);
                }
                body.push(Line::of(
                    "─".repeat(width.min(200)),
                    Style::fg(render::DIVIDER),
                ));
            }

            let max_ln = view
                .rows
                .iter()
                .filter_map(|r| match r {
                    super::changes::DiffRow::Context { old, new, .. } => Some((*old).max(*new)),
                    super::changes::DiffRow::Added { new, .. } => Some(*new),
                    super::changes::DiffRow::Removed { old, .. } => Some(*old),
                    _ => None,
                })
                .max()
                .unwrap_or(1);
            let ln_w = max_ln.to_string().len().max(3);
            let show_dual_gutter = width >= ln_w * 2 + 16;
            let gutter_w = if show_dual_gutter {
                ln_w * 2 + 5
            } else {
                ln_w + 4
            };
            let code_w = width.saturating_sub(gutter_w).max(8);

            let push_diff_text = |out: &mut Vec<Line>,
                                  old_s: String,
                                  new_s: String,
                                  sign: &str,
                                  sign_style: Style,
                                  text: &str,
                                  text_style: Style| {
                let mut wrapped = render::wrap(&Line::of(text, text_style), code_w);
                if wrapped.is_empty() {
                    wrapped.push(Line::new());
                }
                for (wi, chunk) in wrapped.into_iter().enumerate() {
                    let mut line = Line::new();
                    if wi == 0 {
                        if show_dual_gutter {
                            line.push(format!("{old_s:>ln_w$} {new_s:>ln_w$} "), Style::dim());
                        } else {
                            let primary = if !new_s.trim().is_empty() {
                                &new_s
                            } else {
                                &old_s
                            };
                            line.push(format!("{primary:>ln_w$} "), Style::dim());
                        }
                        line.push("│", Style::fg(render::DIVIDER));
                        line.push(sign, sign_style);
                    } else {
                        if show_dual_gutter {
                            line.push(" ".repeat(ln_w * 2 + 2), Style::plain());
                        } else {
                            line.push(" ".repeat(ln_w + 1), Style::plain());
                        }
                        line.push("│", Style::fg(render::DIVIDER));
                        line.push("  ", sign_style);
                    }
                    line.extend(chunk);
                    out.push(line.truncate(width));
                }
            };

            for diff_row in &view.rows {
                match diff_row {
                    super::changes::DiffRow::HunkHeader(h) => {
                        if !body.is_empty()
                            && !body.last().is_some_and(Line::is_blank)
                            && body.len() > 2
                        {
                            body.push(Line::new());
                        }
                        let mut hl = Line::of(
                            format!(" {h} "),
                            Style::brand().with_bg(render::SURFACE).bold(),
                        );
                        hl.pad_to(width, Style::plain().with_bg(render::SURFACE));
                        body.push(hl.truncate(width));
                    }
                    super::changes::DiffRow::Context { old, new, text } => {
                        push_diff_text(
                            &mut body,
                            old.to_string(),
                            new.to_string(),
                            "  ",
                            Style::dim(),
                            text,
                            Style::dim(),
                        );
                    }
                    super::changes::DiffRow::Added { new, text } => {
                        push_diff_text(
                            &mut body,
                            String::new(),
                            new.to_string(),
                            "+ ",
                            Style::fg(render::ADD).bold(),
                            text,
                            Style::fg(render::ADD),
                        );
                    }
                    super::changes::DiffRow::Removed { old, text } => {
                        push_diff_text(
                            &mut body,
                            old.to_string(),
                            String::new(),
                            "- ",
                            Style::fg(render::DEL).bold(),
                            text,
                            Style::fg(render::DEL),
                        );
                    }
                    super::changes::DiffRow::Note(note) => {
                        body.extend(render::wrap(&Line::of(note, Style::dim()), width));
                    }
                }
            }

            let hint = if total > 1 {
                tr!(
                    "←→ / Tab файлы · ↑↓ / PgUp/PgDn прокрутка · Esc закрыть",
                    "←→ / Tab files · ↑↓ / PgUp/PgDn scroll · Esc close"
                )
            } else {
                tr!(
                    "↑↓ / PgUp/PgDn прокрутка · Esc закрыть",
                    "↑↓ / PgUp/PgDn scroll · Esc close"
                )
            };

            let panel = self.draw_panel(&title, hint, &body, scroll, None)?;
            scroll = scroll.min(body.len().saturating_sub(panel.visible));
            match self.read_panel_event(&panel)? {
                Event::Key(key) if key.kind != KeyEventKind::Release => {
                    let key = normalize_key(key);
                    match key.code {
                        KeyCode::Esc | KeyCode::Char('q') => return Ok(()),
                        KeyCode::Char('c') if key.modifiers == KeyModifiers::CONTROL => {
                            return Ok(());
                        }
                        KeyCode::Left | KeyCode::BackTab if total > 1 => {
                            active = (active + total - 1) % total;
                            scroll = 0;
                        }
                        KeyCode::Right | KeyCode::Tab if total > 1 => {
                            active = (active + 1) % total;
                            scroll = 0;
                        }
                        KeyCode::Char(c @ '1'..='9') if total > 1 => {
                            let idx = (c as u8 - b'1') as usize;
                            if idx < total {
                                active = idx;
                                scroll = 0;
                            }
                        }
                        KeyCode::Up => scroll = scroll.saturating_sub(1),
                        KeyCode::Down => scroll = scroll.saturating_add(1),
                        KeyCode::PageUp => {
                            scroll = scroll.saturating_sub(panel.visible.max(1).saturating_sub(2))
                        }
                        KeyCode::PageDown => {
                            scroll = scroll.saturating_add(panel.visible.max(1).saturating_sub(2))
                        }
                        KeyCode::Home => scroll = 0,
                        KeyCode::End => scroll = body.len(),
                        _ => {}
                    }
                }
                Event::Mouse(mouse) => match mouse.kind {
                    MouseEventKind::Moved => {
                        self.update_panel_hover(&panel, mouse.column, mouse.row);
                    }
                    MouseEventKind::ScrollUp => scroll = scroll.saturating_sub(3),
                    MouseEventKind::ScrollDown => scroll = scroll.saturating_add(3),
                    MouseEventKind::Down(MouseButton::Left) => {
                        let _ = click.down(&panel, mouse.column, mouse.row);
                    }
                    MouseEventKind::Drag(MouseButton::Left) => {
                        click.drag(&panel, mouse.column, mouse.row);
                    }
                    MouseEventKind::Up(MouseButton::Left) => {
                        match click.up(&panel, mouse.column, mouse.row) {
                            Some(PanelTarget::Close | PanelTarget::Outside) => return Ok(()),
                            Some(PanelTarget::Row(body_row)) if total > 1 => {
                                let col = usize::from(mouse.column).saturating_sub(panel.left);
                                if let Some(&(_, _, _, file_idx)) = file_chip_ranges
                                    .iter()
                                    .find(|&&(r, c0, c1, _)| r == body_row && col >= c0 && col < c1)
                                {
                                    active = file_idx;
                                    scroll = 0;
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

    fn overlay(&mut self, title: &str, body: Vec<Line>) -> Result<()> {
        if self.headless.is_some() {
            return Ok(());
        }
        let mut scroll = 0usize;
        let mut click = PanelClick::default();
        loop {
            let panel = self.draw_panel(
                title,
                tr!("Esc / Enter — закрыть", "Esc / Enter — close"),
                &body,
                scroll,
                None,
            )?;
            scroll = scroll.min(body.len().saturating_sub(panel.visible));
            match self.read_panel_event(&panel)? {
                Event::Key(key) if key.kind != KeyEventKind::Release => {
                    let key = normalize_key(key);
                    match key.code {
                        KeyCode::Esc | KeyCode::Enter | KeyCode::Char('q') => return Ok(()),
                        KeyCode::Up => scroll = scroll.saturating_sub(1),
                        KeyCode::Down => scroll = scroll.saturating_add(1),
                        KeyCode::PageUp => scroll = scroll.saturating_sub(10),
                        KeyCode::PageDown => scroll = scroll.saturating_add(10),
                        KeyCode::Home => scroll = 0,
                        KeyCode::End => scroll = body.len(),
                        KeyCode::Char('c') if key.modifiers == KeyModifiers::CONTROL => {
                            return Ok(());
                        }
                        _ => {}
                    }
                }
                Event::Mouse(mouse) => match mouse.kind {
                    MouseEventKind::Moved => {
                        self.update_panel_hover(&panel, mouse.column, mouse.row);
                    }
                    MouseEventKind::ScrollUp => scroll = scroll.saturating_sub(3),
                    MouseEventKind::ScrollDown => scroll = scroll.saturating_add(3),
                    MouseEventKind::Down(MouseButton::Left) => {
                        let _ = click.down(&panel, mouse.column, mouse.row);
                    }
                    MouseEventKind::Drag(MouseButton::Left) => {
                        click.drag(&panel, mouse.column, mouse.row);
                    }
                    MouseEventKind::Up(MouseButton::Left) => {
                        if matches!(
                            click.up(&panel, mouse.column, mouse.row),
                            Some(PanelTarget::Close | PanelTarget::Outside)
                        ) {
                            return Ok(());
                        }
                    }
                    _ => {}
                },
                Event::Resize(_, _) => click.invalidate(),
                _ => {}
            }
        }
    }
}

/// Geometry of a bottom-docked inline panel (replaces the composer in the left column).
pub(super) struct Panel {
    pub(super) visible: usize,
    pub(super) left: usize,
    pub(super) body_top: usize,
    pub(super) width: usize,
    pub(super) scroll: usize,
    pub(super) close_rect: layout::Rect,
    pub(super) footer_action_rect: Option<layout::Rect>,
    pub(super) box_rect: layout::Rect,
}

impl Panel {
    pub(super) fn hit(&self, column: u16, row: u16) -> Option<usize> {
        let column = usize::from(column).checked_sub(self.left)?;
        let row = usize::from(row).checked_sub(self.body_top)?;
        (column > 0 && column < self.width.saturating_sub(1) && row < self.visible)
            .then_some(self.scroll + row)
    }

    pub(super) fn classify(&self, column: u16, row: u16) -> PanelTarget {
        if self.close_rect.contains(column, row) {
            PanelTarget::Close
        } else if self
            .footer_action_rect
            .is_some_and(|rect| rect.contains(column, row))
        {
            PanelTarget::FooterAction
        } else if let Some(idx) = self.hit(column, row) {
            PanelTarget::Row(idx)
        } else if !self.box_rect.contains(column, row) {
            PanelTarget::Outside
        } else {
            PanelTarget::Frame
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PanelTarget {
    Row(usize),
    Close,
    FooterAction,
    Outside,
    Frame,
}

/// Reliable press-release click tracker for inline panels (tolerates 0–1 cell Windows Terminal jitter).
#[derive(Default)]
pub(super) struct PanelClick {
    epoch: u64,
    active: Option<(u64, PanelTarget, (u16, u16))>,
}

impl PanelClick {
    pub(super) fn invalidate(&mut self) {
        self.epoch = self.epoch.wrapping_add(1);
        self.active = None;
    }

    pub(super) fn down(&mut self, panel: &Panel, col: u16, row: u16) -> PanelTarget {
        let target = panel.classify(col, row);
        self.active = (target != PanelTarget::Frame).then_some((self.epoch, target, (col, row)));
        target
    }

    pub(super) fn drag(&mut self, panel: &Panel, col: u16, row: u16) {
        if let Some((_, target, origin)) = self.active {
            let still = panel.classify(col, row) == target;
            if !still || row != origin.1 || col.abs_diff(origin.0) > 1 {
                self.active = None;
            }
        }
    }

    pub(super) fn up(&mut self, panel: &Panel, col: u16, row: u16) -> Option<PanelTarget> {
        let (e, target, _) = self.active.take()?;
        (e == self.epoch && panel.classify(col, row) == target).then_some(target)
    }
}

struct PanelFrame {
    size: (u16, u16),
    left: usize,
    top: usize,
    width: usize,
    rows: Vec<Line>,
    cursor: Option<(usize, usize)>,
}

impl Screen {
    pub(super) fn panel_inner_width(&self) -> Result<usize> {
        let (tw, th) = terminal::size()?;
        let overview = !self.background.is_empty() && self.overview_wanted;
        let ed = layout::compute_panel_box(tw, th, overview, 10).editor;
        Ok(usize::from(ed.w).max(12).saturating_sub(4).max(4))
    }

    pub(super) fn panel_visible_cap(&self) -> Result<usize> {
        let (tw, th) = terminal::size()?;
        let overview = !self.background.is_empty() && self.overview_wanted;
        let compact = th < 19;
        let max_h = usize::from(th).saturating_sub(3) as u16;
        let ed = layout::compute_panel_box(tw, th, overview, max_h.max(7)).editor;
        let gap_row = usize::from(!compact && ed.h >= 7);
        Ok(usize::from(ed.h).saturating_sub(4 + gap_row).max(2))
    }

    fn draw_panel(
        &mut self,
        title: &str,
        footer: &str,
        body: &[Line],
        scroll: usize,
        cursor: Option<(usize, usize)>,
    ) -> Result<Panel> {
        self.draw_panel_with_action(title, footer, None, body, scroll, cursor)
    }

    pub(super) fn draw_panel_with_action(
        &mut self,
        title: &str,
        footer: &str,
        footer_action: Option<&str>,
        body: &[Line],
        scroll: usize,
        cursor: Option<(usize, usize)>,
    ) -> Result<Panel> {
        // Panels wait for keys; reaching one headless means a prompt was missed.
        anyhow::ensure!(
            self.headless.is_none(),
            "{}",
            tr!(
                "Это действие требует интерактивного терминала.",
                "This action needs an interactive terminal."
            )
        );
        let (terminal_width, terminal_height) = terminal::size()?;
        let height = usize::from(terminal_height);
        // Bottom-docked inline panel inside the left column (never overlaps Overview rail),
        // matching access.png & KarryCode-Full-Preview.py:639-770.
        let compact = terminal_height < 19;
        let has_footer = !footer.trim().is_empty() || footer_action.is_some();
        let footer_rows = usize::from(has_footer);
        let gap_needed = usize::from(!compact);
        let wanted_h =
            (body.len() + 3 + gap_needed + footer_rows).min(height.saturating_sub(3)) as u16;
        let box_layout = if self.background.is_empty() {
            // During first-run onboarding (before chat draws), center cleanly in left column.
            layout::compute_panel_box(terminal_width, terminal_height, false, wanted_h.max(7))
        } else {
            layout::compute_panel_box(
                terminal_width,
                terminal_height,
                self.overview_wanted,
                wanted_h.max(7),
            )
        };
        let ed = box_layout.editor;
        let panel_width = usize::from(ed.w).max(12);
        let panel_height = usize::from(ed.h).max(5);
        let left = usize::from(ed.x);
        let top = usize::from(ed.y);
        let inner = panel_width.saturating_sub(4).max(4);
        let gap_row = usize::from(!compact && panel_height >= 7);
        let visible = panel_height
            .saturating_sub(2 + 1 + gap_row + footer_rows)
            .max(1);
        let scroll = scroll.min(body.len().saturating_sub(visible));
        let body_top = top + 2 + gap_row;

        // Always use the calm neutral border (#71869F), never an orange box border.
        let border = Style::fg(render::LINE);
        let frame = self
            .appearance
            .as_ref()
            .map_or(super::appearance::Border::default(), |appearance| {
                appearance.layout().border
            })
            .frame();

        let mut rows = Vec::with_capacity(panel_height);
        // Top border: clean ╭───...───╮
        let mut top_border = Line::of(frame.tl, border);
        top_border.push(frame.line.repeat(panel_width.saturating_sub(2)), border);
        top_border.push(frame.tr, border);
        rows.push(top_border);

        // Title row inside box: bold title left + clickable × right
        let title_style = if self.approval_card {
            Style::fg(render::WARN).bold()
        } else {
            Style::fg(render::FG).bold()
        };
        let mut title_row = Line::of(frame.side, border);
        title_row.push("  ", Style::plain());
        let close_w = 3usize; // " × "
        let title_budget = panel_width.saturating_sub(6 + close_w).max(4);
        title_row.push(clip(title, title_budget), title_style);
        let close_start = panel_width.saturating_sub(2 + close_w);
        if title_row.width() > close_start {
            title_row = title_row.truncate(close_start);
        }
        title_row.pad_to(close_start, Style::plain());
        let close_x = left + title_row.width();
        title_row.push(
            " × ",
            if self.panel_hover == Some(PanelTarget::Close) {
                Style::fg(render::BG).with_bg(render::BRAND).bold()
            } else {
                Style::dim()
            },
        );
        title_row.push(" ", Style::plain());
        title_row.push(frame.side, border);
        rows.push(title_row);

        if gap_row > 0 {
            let mut gap = Line::of(frame.side, border);
            gap.push(" ".repeat(panel_width.saturating_sub(2)), Style::plain());
            gap.push(frame.side, border);
            rows.push(gap);
        }

        // Body rows on clean canvas BG (preserving CHIP_BG/INPUT_BG on styled rows, SURFACE on hover)
        for row in 0..visible {
            let mut line = Line::of(frame.side, border);
            line.push(" ", Style::plain());
            if let Some(source) = body.get(scroll + row) {
                let row_fill_bg = source
                    .spans()
                    .first()
                    .and_then(|s| s.style.bg)
                    .filter(|bg| *bg == render::CHIP_BG || *bg == render::INPUT_BG);
                let row_hovered = row_fill_bg.is_none()
                    && self.panel_hover == Some(PanelTarget::Row(scroll + row));
                let fill_style = match row_fill_bg {
                    Some(bg) => Style::plain().with_bg(bg),
                    None if row_hovered => Style::plain().with_bg(render::SURFACE),
                    None => Style::plain(),
                };
                let clipped = if source.width() > inner && inner > 1 {
                    let mut c = source.truncate(inner - 1);
                    c.push("…", Style::dim());
                    c
                } else {
                    source.clone()
                };
                if row_hovered {
                    for span in clipped.spans() {
                        let st = if span.style.bg.is_none() {
                            span.style.with_bg(render::SURFACE)
                        } else {
                            span.style
                        };
                        line.push(span.text.as_str(), st);
                    }
                } else {
                    line.extend(clipped);
                }
                line.pad_to(panel_width.saturating_sub(2), fill_style);
            } else {
                line.pad_to(panel_width.saturating_sub(2), Style::plain());
            }
            line.push(" ", Style::plain());
            line.push(frame.side, border);
            rows.push(line);
        }

        // Optional hint row inside the bottom of the panel (with optional right-aligned action chip)
        let mut footer_action_rect = None;
        if has_footer {
            let hint_y = top + rows.len();
            let mut hint_row = Line::of(frame.side, border);
            hint_row.push("  ", Style::plain());
            if let Some(action_label) = footer_action {
                let chip_text = clip(action_label, inner.saturating_sub(2).max(4));
                let chip_w = chip_text.width();
                let hint_budget = inner.saturating_sub(chip_w + 2);
                if hint_budget >= 4 && !footer.trim().is_empty() {
                    hint_row.push(clip(footer.trim(), hint_budget), Style::dim());
                }
                let chip_start = panel_width.saturating_sub(2 + chip_w);
                if hint_row.width() > chip_start {
                    hint_row = hint_row.truncate(chip_start);
                }
                hint_row.pad_to(chip_start, Style::plain());
                let chip_x = left + hint_row.width();
                let chip_style = if self.panel_hover == Some(PanelTarget::FooterAction) {
                    Style::fg(render::BG).with_bg(render::BRAND).bold()
                } else {
                    Style::brand().with_bg(render::CHIP_BG).bold()
                };
                hint_row.push(chip_text, chip_style);
                hint_row.push(" ", Style::plain());
                hint_row.push(frame.side, border);
                footer_action_rect = Some(layout::Rect::new(
                    chip_x as u16,
                    hint_y as u16,
                    chip_w as u16,
                    1,
                ));
            } else {
                hint_row.push(clip(footer.trim(), inner.saturating_sub(1)), Style::dim());
                hint_row.pad_to(panel_width.saturating_sub(1), Style::plain());
                hint_row.push(frame.side, border);
            }
            rows.push(hint_row);
        }

        // Bottom border: clean ╰───...───╯
        let mut bot_border = Line::of(frame.bl, border);
        bot_border.push(frame.line.repeat(panel_width.saturating_sub(2)), border);
        bot_border.push(frame.br, border);
        rows.push(bot_border);

        let cursor = cursor.and_then(|(row, column)| {
            let row = row.checked_sub(scroll)?;
            (row < visible).then_some((
                left + 2 + column.min(inner.saturating_sub(1)),
                body_top + row,
            ))
        });
        let size = (terminal_width, terminal_height);
        let bg_dirty = std::mem::take(&mut self.background_dirty);
        let status_already_open = self.status.as_ref().is_some_and(status::View::is_open);
        let opening_fresh = self.panel_frame.is_none() && !status_already_open;
        let previous = if bg_dirty {
            None
        } else {
            self.panel_frame.as_ref().filter(|previous| {
                previous.size == size
                    && previous.left == left
                    && previous.top == top
                    && previous.width == panel_width
                    && previous.rows.len() == rows.len()
            })
        };
        let changed = |row: usize| previous.is_none_or(|frame| frame.rows[row] != rows[row]);
        if (0..rows.len()).any(changed) || previous.is_none_or(|frame| frame.cursor != cursor) {
            let mut out = io::BufWriter::with_capacity(64 * 1024, io::stdout().lock());
            if previous.is_none() {
                if self.background.is_empty()
                    || self
                        .panel_frame
                        .as_ref()
                        .is_some_and(|frame| frame.size != size)
                {
                    queue!(out, BeginSynchronizedUpdate, Hide)?;
                    fill_canvas(
                        &mut out,
                        usize::from(terminal_width),
                        usize::from(terminal_height),
                    )?;
                } else {
                    // `self.background` already opens with `BeginSynchronizedUpdate, Hide`
                    // and omits `EndSynchronizedUpdate`, keeping background + panel in one atomic frame.
                    out.write_all(&self.background)?;
                    // Clear the entire old composer + hints zone in the center column so zero scraps
                    // of the composer or slash-picker hints bleed around/under the inline panel.
                    let clear_x = usize::from(box_layout.tabs.x);
                    let clear_w = usize::from(box_layout.tabs.w);
                    let mut clear_top = top.min(usize::from(self.layout.editor.y));
                    if let Some(hero_y) = self.start_hero_y
                        && top < usize::from(self.layout.editor.y)
                    {
                        clear_top = clear_top.min(hero_y);
                    }
                    let clear_bottom =
                        usize::from(box_layout.hints.bottom()).min(usize::from(terminal_height));
                    let blank = Line::of(" ".repeat(clear_w), Style::plain());
                    for y in clear_top..clear_bottom {
                        put_line(&mut out, clear_x, y, &blank, clear_w)?;
                    }
                }
                // Fast 3-frame bottom-up reveal (~54 ms total) on fresh panel open in Full mode;
                // immediately skipped if any input event is already waiting or arrives mid-reveal.
                if opening_fresh
                    && self.effective_animations() == super::settings::AnimationMode::Full
                    && rows.len() >= 5
                    && !poll_terminal_event(Duration::ZERO)?
                {
                    let total_h = rows.len();
                    let bottom = top + total_h;
                    let mut prev_h = 0usize;
                    for pct in [45usize, 75, 92] {
                        if poll_terminal_event(Duration::ZERO)? {
                            break;
                        }
                        let step_h = ((total_h * pct) / 100).max(3).min(total_h - 1);
                        if step_h <= prev_h {
                            continue;
                        }
                        prev_h = step_h;
                        let step_top = bottom - step_h;
                        put_line(&mut out, left, step_top, &rows[0], panel_width)?;
                        for (r, row) in rows.iter().enumerate().take(step_h - 1).skip(1) {
                            put_line(&mut out, left, step_top + r, row, panel_width)?;
                        }
                        put_line(&mut out, left, bottom - 1, &rows[total_h - 1], panel_width)?;
                        queue!(out, Hide, EndSynchronizedUpdate)?;
                        out.flush()?;
                        if poll_terminal_event(Duration::from_millis(18))? {
                            queue!(out, BeginSynchronizedUpdate)?;
                            break;
                        }
                        queue!(out, BeginSynchronizedUpdate)?;
                    }
                }
            } else {
                queue!(out, BeginSynchronizedUpdate)?;
            }
            for (row, line) in rows.iter().enumerate().filter(|(row, _)| changed(*row)) {
                put_line(&mut out, left, top + row, line, panel_width)?;
            }
            if let Some((x, y)) = cursor {
                queue!(out, MoveTo(x as u16, y as u16), Show)?;
            } else {
                queue!(out, Hide)?;
            }
            queue!(out, EndSynchronizedUpdate)?;
            out.flush()?;
            self.panel_frame = Some(PanelFrame {
                size,
                left,
                top,
                width: panel_width,
                rows,
                cursor,
            });
        }
        Ok(Panel {
            visible,
            left,
            body_top,
            width: panel_width,
            scroll,
            close_rect: layout::Rect::new(close_x as u16, (top + 1) as u16, close_w as u16, 1),
            footer_action_rect,
            box_rect: ed,
        })
    }

    pub(super) fn drain_pending_stop(&mut self) -> Result<bool> {
        if self.headless.is_some() {
            return Ok(false);
        }
        let release = cfg!(windows);
        #[cfg(unix)]
        let release = release || self.enhanced_keys;
        while poll_terminal_event(Duration::ZERO)? {
            let ev = read_terminal_event()?;
            if let Event::Key(key) = ev {
                if key.kind == KeyEventKind::Release {
                    if key.code == KeyCode::Esc {
                        self.escape.held = false;
                    }
                    continue;
                }
                let key = normalize_key(key);
                if key.code == KeyCode::Esc && self.escape.press(Instant::now(), release) {
                    return Ok(true);
                }
                if key.code == KeyCode::Char('c') && key.modifiers == KeyModifiers::CONTROL {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }

    /// Yes/no panel for destructive or privileged actions outside a turn.
    pub fn confirm(&mut self, title: &str, body: &str) -> Result<bool> {
        self.review_card_with_default(title, body, false, true)
    }

    pub(super) fn confirm_in_turn(&mut self, title: &str, body: &str) -> Result<ReviewOutcome> {
        self.review_in_turn(title, body)
    }
}

impl Screen {
    /// A transient panel for a bounded provider or MCP request.
    pub fn busy(&mut self, text: &str) -> Result<()> {
        if self.headless.is_some() {
            return Ok(());
        }
        self.busy_frame(text, "", Instant::now(), 0)
    }

    fn busy_frame(&mut self, text: &str, footer: &str, started: Instant, phase: u64) -> Result<()> {
        use super::settings::AnimationMode;
        if self.headless.is_some() {
            return Ok(());
        }
        let inner = self.panel_inner_width()?;
        let anim = self.effective_animations();
        let p = theme::raw_palette();
        let peak = motion::shimmer_peak(&p);
        let secs = started.elapsed().as_secs_f32();
        let elapsed = trf!("{secs:.1} с", "{secs:.1}s");

        let mut status_line = Line::of("  ", Style::plain());
        let (spin, spin_style) = if anim == AnimationMode::Off {
            ("●", Style::brand().bold())
        } else {
            (
                render::SPIN[phase as usize % render::SPIN.len()],
                motion::breathing_style(phase, 16, p.focus, peak, None, true),
            )
        };
        status_line.push(spin, spin_style);
        status_line.push(" ", Style::plain());
        let label_budget = inner.saturating_sub(elapsed.width() + 7).max(4);
        let label = clip(text, label_budget);
        if anim == AnimationMode::Full {
            status_line.extend(motion::shimmer_text(&label, phase, p.focus, peak, true));
        } else {
            status_line.push(label, Style::fg(render::FG));
        }
        status_line.push(format!(" · {elapsed}"), Style::dim());

        let bar_w = inner.saturating_sub(6).clamp(8, 44).min(inner);
        let bar_pad = inner.saturating_sub(bar_w) / 2;
        let mut bar_line = Line::of(" ".repeat(bar_pad), Style::plain());
        if anim == AnimationMode::Off {
            bar_line.push("─".repeat(bar_w), Style::fg(render::LINE));
        } else {
            bar_line.extend(motion::progress_bar(bar_w, phase, &p));
        }

        let body = [status_line, bar_line];
        self.draw_panel(tr!("Выполняется", "Working"), footer, &body, 0, None)?;
        Ok(())
    }
}

pub enum McpAction {
    Close,
    Restart,
    Approve(usize),
    Import(Vec<usize>),
}

impl Screen {
    pub(super) fn defer_command(&mut self, input: String) {
        if super::catalog::parse(&input).is_none() {
            self.notice(tr!(
                "Неизвестная команда. /help — справка.",
                "Unknown command. See /help."
            ));
            return;
        }
        let cmd_name = input.split_whitespace().next().unwrap_or_default();
        if self.deferred.as_deref() == Some(input.trim()) {
            self.notice(&trf!(
                "Команда {} уже откроется после ответа.",
                "{} is already scheduled after the reply.",
                cmd_name
            ));
            return;
        }
        let replaced = self.deferred.is_some();
        self.deferred = Some(input.trim().to_owned());
        if replaced {
            self.notice(&trf!(
                "Отложенная команда обновлена: после ответа откроется {}",
                "Pending command updated: after reply {}",
                cmd_name
            ));
        } else {
            self.notice(&trf!(
                "После ответа откроется {}",
                "After reply: {}",
                cmd_name
            ));
        }
    }

    /// Do not overwrite an explicitly confirmed message with a deferred command.
    pub fn stage_input(&mut self, input: String) -> bool {
        if self.queued.is_some() {
            self.draft.prepend_queued(Draft::from_text(&input));
            self.notice(tr!(
                "Очередь занята. Команда оставлена в поле ввода.",
                "Queue occupied. Command kept in the editor."
            ));
            return false;
        }
        if self.deferred.is_some() {
            self.draft.prepend_queued(Draft::from_text(&input));
            return false;
        }
        self.deferred = Some(input);
        true
    }

    pub fn ask_text(&mut self, title: &str, secret: bool) -> Result<Option<String>> {
        if let Some(headless) = &self.headless {
            headless.declined(title);
            return Ok(None);
        }
        let mut editor = Editor::new();
        let mut click = PanelClick::default();
        loop {
            let inner_w = self.panel_inner_width()?;
            let (mut shown, caret) = editor.view(inner_w.max(1));
            if secret {
                shown = "•".repeat(shown.width());
            }
            let mut line = Line::new();
            let text_style = if editor.is_all_selected() {
                Style::fg(render::BG).with_bg(render::BRAND)
            } else {
                Style::fg(render::FG)
            };
            line.push(shown, text_style);
            let panel = self.draw_panel(
                title,
                tr!("Enter — принять · Esc — назад", "Enter accept · Esc back"),
                &[line],
                0,
                (!editor.is_all_selected()).then_some((0, caret)),
            )?;
            match self.read_panel_event(&panel)? {
                Event::Key(key) if key.kind != KeyEventKind::Release => {
                    let key = normalize_key(key);
                    match key.code {
                        KeyCode::Esc => {
                            if editor.is_all_selected() {
                                editor.clear_selection();
                            } else {
                                return Ok(None);
                            }
                        }
                        KeyCode::Char('c') if key.modifiers == KeyModifiers::CONTROL => {
                            if editor.is_all_selected() && !secret {
                                let _ = selection::copy(&editor.text());
                                editor.clear_selection();
                            } else {
                                return Ok(None);
                            }
                        }
                        KeyCode::Char('x') if key.modifiers == KeyModifiers::CONTROL => {
                            if editor.is_all_selected() && !secret {
                                let _ = selection::copy(&editor.text());
                                editor.clear();
                            }
                        }
                        KeyCode::Enter if !editor.text().trim().is_empty() => {
                            return Ok(Some(editor.text()));
                        }
                        KeyCode::Left => editor.left(),
                        KeyCode::Right => editor.right(),
                        KeyCode::Home => editor.home(),
                        KeyCode::End => editor.end(),
                        KeyCode::Backspace => editor.backspace(),
                        KeyCode::Delete => editor.delete(),
                        KeyCode::Char('a') if key.modifiers == KeyModifiers::CONTROL => {
                            editor.select_all();
                        }
                        KeyCode::Char('e') if key.modifiers == KeyModifiers::CONTROL => {
                            editor.end();
                        }
                        KeyCode::Char('u') if key.modifiers == KeyModifiers::CONTROL => {
                            editor.kill_to_start();
                        }
                        KeyCode::Char('k') if key.modifiers == KeyModifiers::CONTROL => {
                            editor.kill_to_end();
                        }
                        KeyCode::Char('w') if key.modifiers == KeyModifiers::CONTROL => {
                            editor.kill_word();
                        }
                        KeyCode::Char(c)
                            if text_key(key) && !c.is_control() && editor.buffer.len() < 2048 =>
                        {
                            editor.insert([c]);
                        }
                        _ => {}
                    }
                }
                Event::Mouse(mouse) => match mouse.kind {
                    MouseEventKind::Moved => {
                        self.update_panel_hover(&panel, mouse.column, mouse.row);
                    }
                    MouseEventKind::Down(MouseButton::Left) => {
                        let _ = click.down(&panel, mouse.column, mouse.row);
                    }
                    MouseEventKind::Drag(MouseButton::Left) => {
                        click.drag(&panel, mouse.column, mouse.row);
                    }
                    MouseEventKind::Up(MouseButton::Left) => {
                        if matches!(
                            click.up(&panel, mouse.column, mouse.row),
                            Some(PanelTarget::Close)
                        ) {
                            return Ok(None);
                        }
                    }
                    _ => {}
                },
                Event::Resize(_, _) => click.invalidate(),
                Event::Paste(text) => {
                    let room = 2048usize.saturating_sub(editor.buffer.len());
                    editor.insert(text.chars().filter(|c| !c.is_control()).take(room));
                }
                _ => {}
            }
        }
    }

    fn drain_live_modal_envelopes(&mut self) -> bool {
        let Some(tap) = self.live_modal_stream.as_mut() else {
            return false;
        };
        let Some(rx) = tap.rx.as_ref() else {
            return false;
        };
        let op_key = tap.op_key;
        let output = &mut tap.output;
        let reasoning = &mut tap.reasoning;
        let tool_label = &mut tap.tool_label;
        let finished = &mut tap.finished;
        let buffered = &mut tap.buffered;
        let mut received = 0usize;
        while received < super::runtime::EVENT_BATCH_LIMIT {
            match rx.try_recv() {
                Ok(env) => {
                    received += 1;
                    if env.key == op_key {
                        match &env.payload {
                            super::runtime::Payload::Delta(super::provider::Delta::Content(
                                text,
                            )) => {
                                if !text.is_empty() {
                                    output.push_str(text);
                                    *tool_label = None;
                                }
                            }
                            super::runtime::Payload::Delta(super::provider::Delta::Reasoning(
                                text,
                            )) => {
                                if !text.is_empty() {
                                    reasoning.push_str(text);
                                    const MAX_LIVE_REASONING: usize = 24 * 1024;
                                    const KEEP_LIVE_REASONING: usize = 16 * 1024;
                                    if reasoning.len() > MAX_LIVE_REASONING {
                                        let mut cut = reasoning.len() - KEEP_LIVE_REASONING;
                                        while cut < reasoning.len()
                                            && !reasoning.is_char_boundary(cut)
                                        {
                                            cut += 1;
                                        }
                                        reasoning.drain(..cut);
                                    }
                                }
                            }
                            super::runtime::Payload::Delta(
                                super::provider::Delta::ToolStream { name, bytes },
                            ) => {
                                *tool_label = Some(super::runtime::tool_stream_label(name, *bytes));
                            }
                            super::runtime::Payload::ToolPhase(label) => {
                                *tool_label = Some(label.clone());
                            }
                            super::runtime::Payload::RequestDone(_)
                            | super::runtime::Payload::RequestError { .. }
                            | super::runtime::Payload::Cancelled => {
                                *finished = true;
                            }
                            _ => {}
                        }
                    }
                    buffered.push(env);
                }
                Err(_) => break,
            }
        }
        received > 0
    }

    fn draw_sessions_frame(
        &mut self,
        history: &[Message],
        model: &str,
        directory: &Path,
    ) -> Result<()> {
        if let Some(tap) = self.live_modal_stream.take() {
            self.set_stream_tool(tap.tool_label.as_deref());
            self.track(&tap.output, &tap.reasoning);
            let res = self.draw(
                history,
                Some((&tap.output, &tap.reasoning)),
                model,
                directory,
            );
            self.live_modal_stream = Some(tap);
            res
        } else {
            self.draw(history, None, model, directory)
        }
    }

    fn animate_sessions_slide(
        &mut self,
        history: &[Message],
        model: &str,
        directory: &Path,
        left_range: (u16, u16),
        right_range: (u16, u16),
    ) -> Result<()> {
        let (from_left, to_left) = left_range;
        let (from_right, to_right) = right_range;
        let lerp_u16 = |a: u16, b: u16, pct: u32| -> u16 {
            let a = i32::from(a);
            let b = i32::from(b);
            let val = a + ((b - a) * pct as i32 + 50) / 100;
            val.max(0) as u16
        };
        let animate = self.effective_animations() == super::settings::AnimationMode::Full
            && !poll_terminal_event(Duration::ZERO)?;
        if animate {
            for pct in [28u32, 58, 84, 100] {
                self.left_rail_width = lerp_u16(from_left, to_left, pct);
                self.right_rail_override = Some(lerp_u16(from_right, to_right, pct));
                self.draw_sessions_frame(history, model, directory)?;
                if pct < 100 && poll_terminal_event(Duration::from_millis(18))? {
                    break;
                }
            }
        }
        self.left_rail_width = to_left;
        self.right_rail_override = if to_left > 0 { Some(to_right) } else { None };
        self.draw_sessions_frame(history, model, directory)?;
        Ok(())
    }

    pub(super) fn open_sessions_drawer(
        &mut self,
        history: &[Message],
        model: &str,
        directory: &Path,
        mut state: sessions::DrawerState,
    ) -> Result<()> {
        if self.headless.is_some() {
            return Ok(());
        }
        let (cols, rows) = terminal::size()?;
        let target_left = layout::sessions_sidebar_width(cols);
        let start_right = layout::overview_target_width(cols, self.overview_wanted);
        self.overview_before_sessions = Some(self.overview_wanted);
        state.clamp();
        let list_h = sessions::list_height(layout::Rect::new(0, 0, target_left, rows));
        state.ensure_visible(list_h);
        self.sessions_drawer = Some(state);
        self.selection = None;
        self.hovered_id = None;
        self.hovered_user_msg = None;
        self.animate_sessions_slide(
            history,
            model,
            directory,
            (0, target_left),
            (start_right, 0),
        )
    }

    pub(super) fn update_sessions_drawer(&mut self, mut state: sessions::DrawerState) {
        state.clamp();
        if let Some(rect) = self.layout.left_rail {
            state.ensure_visible(sessions::list_height(rect));
        }
        self.sessions_drawer = Some(state);
    }

    pub(super) fn refresh_sessions_entries(
        &mut self,
        entries: Vec<sessions::SessionEntry>,
        archived_count: usize,
        other_projects_count: usize,
    ) {
        if let Some(drawer) = &mut self.sessions_drawer {
            // Preserve selection and pending delete confirmation by stable `session_id`
            // so background turn completions re-sorting the list never shift delete onto another session.
            let was_archive_selected =
                drawer.archived_count > 0 && drawer.selected == drawer.entries.len();
            let selected_sid = drawer.entries.get(drawer.selected).map(|e| e.session_id);
            let pending_del_sid = drawer
                .pending_delete
                .and_then(|idx| drawer.entries.get(idx))
                .map(|e| e.session_id);

            drawer.entries = entries;
            drawer.archived_count = archived_count;
            drawer.other_projects_count = other_projects_count;

            if was_archive_selected && drawer.archived_count > 0 {
                drawer.selected = drawer.entries.len();
            } else if let Some(sid) = selected_sid
                && let Some(pos) = drawer.entries.iter().position(|e| e.session_id == sid)
            {
                drawer.selected = pos;
            }
            drawer.pending_delete = pending_del_sid
                .and_then(|sid| drawer.entries.iter().position(|e| e.session_id == sid));
            drawer.clamp();
            if let Some(rect) = self.layout.left_rail {
                drawer.ensure_visible(sessions::list_height(rect));
            }
        }
    }

    /// Closes the Sessions drawer without playing the slide-out animation on stale history
    /// (used right before switching to another session/tab).
    pub(super) fn close_sessions_drawer_instant(&mut self) {
        if let Some(restore_overview) = self.overview_before_sessions.take() {
            self.overview_wanted = restore_overview;
        }
        self.sessions_drawer = None;
        self.left_rail_width = 0;
        self.right_rail_override = None;
        self.hovered_id = None;
    }

    pub(super) fn close_sessions_drawer(
        &mut self,
        history: &[Message],
        model: &str,
        directory: &Path,
    ) -> Result<()> {
        if self.headless.is_some() {
            self.sessions_drawer = None;
            self.left_rail_width = 0;
            self.right_rail_override = None;
            self.overview_before_sessions = None;
            return Ok(());
        }
        let (cols, _) = terminal::size()?;
        let from_left = self.left_rail_width;
        let restore_overview = self
            .overview_before_sessions
            .take()
            .unwrap_or(self.overview_wanted);
        self.overview_wanted = restore_overview;
        let to_right = layout::overview_target_width(cols, restore_overview);
        if from_left > 0 {
            self.animate_sessions_slide(history, model, directory, (from_left, 0), (0, to_right))?;
        }
        self.sessions_drawer = None;
        self.left_rail_width = 0;
        self.right_rail_override = None;
        self.hovered_id = None;
        self.draw_sessions_frame(history, model, directory)?;
        Ok(())
    }

    pub(super) fn poll_sessions_drawer(
        &mut self,
        history: &[Message],
        model: &str,
        directory: &Path,
    ) -> Result<sessions::DrawerAction> {
        if self.headless.is_some() || self.sessions_drawer.is_none() {
            return Ok(sessions::DrawerAction::Close);
        }
        loop {
            self.tab_phase = (self.tab_clock.elapsed().as_millis() / 100) as u64;
            self.draw_sessions_frame(history, model, directory)?;
            let needs_tick = self.live_modal_stream.is_some()
                || self.has_background_turns
                || self.tab_bar.iter().any(|t| t.busy)
                || self
                    .sessions_drawer
                    .as_ref()
                    .is_some_and(|d| d.entries.iter().any(|e| e.is_busy));
            if needs_tick && !poll_terminal_event(Duration::from_millis(55))? {
                let _ = self.drain_live_modal_envelopes();
                self.tab_phase = (self.tab_clock.elapsed().as_millis() / 100) as u64;
                return Ok(sessions::DrawerAction::Tick);
            }
            let ev = read_terminal_event()?;
            if ignored_event(&ev) {
                continue;
            }
            match ev {
                Event::Resize(cols, rows) => {
                    self.left_rail_width = layout::sessions_sidebar_width(cols);
                    self.right_rail_override = Some(0);
                    self.hits.invalidate();
                    if let Some(drawer) = &mut self.sessions_drawer {
                        let list_h = sessions::list_height(layout::Rect::new(
                            0,
                            0,
                            self.left_rail_width,
                            rows,
                        ));
                        drawer.ensure_visible(list_h);
                    }
                }
                Event::Mouse(mouse) => {
                    let (col, row) = (mouse.column, mouse.row);
                    match mouse.kind {
                        MouseEventKind::Moved => {
                            let _ = self.update_hover(col, row);
                        }
                        MouseEventKind::ScrollUp | MouseEventKind::ScrollDown => {
                            if let Some(left_rect) = self.layout.left_rail
                                && left_rect.contains(col, row)
                                && let Some(drawer) = &mut self.sessions_drawer
                            {
                                let delta = if matches!(mouse.kind, MouseEventKind::ScrollUp) {
                                    -3
                                } else {
                                    3
                                };
                                drawer.scroll_by(delta, sessions::list_height(left_rect));
                            }
                        }
                        MouseEventKind::Down(MouseButton::Left) => {
                            let inside =
                                self.layout.left_rail.is_some_and(|r| r.contains(col, row));
                            if !inside {
                                return Ok(sessions::DrawerAction::Close);
                            }
                            let _ = self.hits.mouse_down(col, row);
                        }
                        MouseEventKind::Drag(MouseButton::Left) => {
                            self.hits.mouse_drag(col, row);
                        }
                        MouseEventKind::Up(MouseButton::Left) => {
                            if let Some(target) = self.hits.mouse_up(col, row) {
                                match target {
                                    input::HitTarget::SessionsClose => {
                                        return Ok(sessions::DrawerAction::Close);
                                    }
                                    input::HitTarget::SessionsNew => {
                                        return Ok(sessions::DrawerAction::NewSession);
                                    }
                                    input::HitTarget::SessionsArchive => {
                                        return Ok(sessions::DrawerAction::OpenArchive);
                                    }
                                    input::HitTarget::SessionsScopeToggle => {
                                        return Ok(sessions::DrawerAction::ToggleScope);
                                    }
                                    input::HitTarget::SessionSelect(idx) => {
                                        if let Some(drawer) = &mut self.sessions_drawer {
                                            drawer.pending_delete = None;
                                            drawer.selected = idx;
                                        }
                                        return Ok(sessions::DrawerAction::Open(idx));
                                    }
                                    input::HitTarget::SessionDelete(idx) => {
                                        if let Some(drawer) = &mut self.sessions_drawer
                                            && idx < drawer.entries.len()
                                        {
                                            drawer.selected = idx;
                                            drawer.pending_delete = Some(idx);
                                        }
                                    }
                                    input::HitTarget::SessionDeleteConfirm(confirm) => {
                                        if let Some(drawer) = &mut self.sessions_drawer {
                                            let target_idx = drawer.pending_delete.take();
                                            if confirm && let Some(idx) = target_idx {
                                                return Ok(sessions::DrawerAction::Delete(idx));
                                            }
                                        }
                                    }
                                    _ => {}
                                }
                            }
                        }
                        _ => {}
                    }
                }
                Event::Key(key) if key.kind != KeyEventKind::Release => {
                    let key = normalize_key(key);
                    let list_h = self.layout.left_rail.map_or(10, sessions::list_height);
                    let Some(drawer) = &mut self.sessions_drawer else {
                        return Ok(sessions::DrawerAction::Close);
                    };
                    if let Some(del_idx) = drawer.pending_delete {
                        match key.code {
                            KeyCode::Enter | KeyCode::Char('y' | 'Y' | 'д' | 'Д') => {
                                drawer.pending_delete = None;
                                return Ok(sessions::DrawerAction::Delete(del_idx));
                            }
                            KeyCode::Esc | KeyCode::Char('n' | 'N' | 'н' | 'Н') => {
                                drawer.pending_delete = None;
                            }
                            KeyCode::Char('c') if key.modifiers == KeyModifiers::CONTROL => {
                                drawer.pending_delete = None;
                            }
                            _ => {}
                        }
                        continue;
                    }
                    let total = drawer.total_rows();
                    match key.code {
                        KeyCode::Esc | KeyCode::Right => {
                            return Ok(sessions::DrawerAction::Close);
                        }
                        KeyCode::Left if key.modifiers == KeyModifiers::CONTROL => {
                            return Ok(sessions::DrawerAction::Close);
                        }
                        KeyCode::Char('c') if key.modifiers == KeyModifiers::CONTROL => {
                            return Ok(sessions::DrawerAction::Close);
                        }
                        KeyCode::Tab => {
                            return Ok(sessions::DrawerAction::ToggleScope);
                        }
                        KeyCode::Up if total > 0 => {
                            drawer.selected = (drawer.selected + total - 1) % total;
                            drawer.ensure_visible(list_h);
                        }
                        KeyCode::Down if total > 0 => {
                            drawer.selected = (drawer.selected + 1) % total;
                            drawer.ensure_visible(list_h);
                        }
                        KeyCode::Home if total > 0 => {
                            drawer.selected = 0;
                            drawer.ensure_visible(list_h);
                        }
                        KeyCode::End if total > 0 => {
                            drawer.selected = total - 1;
                            drawer.ensure_visible(list_h);
                        }
                        KeyCode::PageUp if total > 0 => {
                            drawer.selected = drawer.selected.saturating_sub(list_h);
                            drawer.ensure_visible(list_h);
                        }
                        KeyCode::PageDown if total > 0 => {
                            drawer.selected = (drawer.selected + list_h).min(total - 1);
                            drawer.ensure_visible(list_h);
                        }
                        KeyCode::Enter if total > 0 => {
                            let idx = drawer.selected;
                            if idx < drawer.entries.len() {
                                return Ok(sessions::DrawerAction::Open(idx));
                            } else if drawer.archived_count > 0 {
                                return Ok(sessions::DrawerAction::OpenArchive);
                            }
                        }
                        KeyCode::Delete
                        | KeyCode::Backspace
                        | KeyCode::Char('d' | 'D' | 'в' | 'В')
                            if drawer.selected < drawer.entries.len() =>
                        {
                            drawer.pending_delete = Some(drawer.selected);
                        }
                        KeyCode::Char('n' | 'N' | '+' | 'т' | 'Т') => {
                            return Ok(sessions::DrawerAction::NewSession);
                        }
                        _ => {}
                    }
                }
                _ => {}
            }
        }
    }

    fn open_message_menu(
        &mut self,
        history: &[Message],
        msg_idx: usize,
    ) -> Result<Option<(usize, MessageAction)>> {
        if self.headless.is_some() {
            return Ok(None);
        }
        let Some(msg) = history.get(msg_idx).filter(|m| is_user_prompt(m)) else {
            return Ok(None);
        };
        let orig_text = message_editable_text(msg);
        let preview_raw: String = orig_text
            .chars()
            .map(|c| if c.is_control() { ' ' } else { c })
            .collect::<String>()
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        let preview = clip(&preview_raw, 36);
        let title = trf!("Сообщение · «{preview}»", "Message · “{preview}”");
        let rows: Vec<(String, String)> = vec![
            (
                tr!("Изменить сообщение", "Edit message").into(),
                tr!("редактор · перезапуск", "editor · resend").into(),
            ),
            (
                tr!("Удалить сообщение", "Delete message").into(),
                tr!("откатить запрос и ответы ИИ", "truncate prompt & replies").into(),
            ),
            (
                tr!("Ответвить (/fork)", "Fork (/fork)").into(),
                tr!("новая вкладка после ответа", "new tab after reply").into(),
            ),
            (
                tr!("Вставить текст в поле", "Copy to composer").into(),
                tr!("без изменения истории", "keep history unchanged").into(),
            ),
        ];
        match self.choose_columns(&title, &rows)? {
            Some(0) => {
                if let Some(edited) = self.edit_message_modal(&orig_text)? {
                    Ok(Some((msg_idx, MessageAction::Edit(edited))))
                } else {
                    Ok(None)
                }
            }
            Some(1) => Ok(Some((msg_idx, MessageAction::Delete))),
            Some(2) => Ok(Some((msg_idx, MessageAction::Fork))),
            Some(3) => {
                self.draft = Draft::from_text(&orig_text);
                self.draft.end();
                self.nav = None;
                self.saved_draft = None;
                Ok(None)
            }
            _ => Ok(None),
        }
    }

    fn edit_message_modal(&mut self, initial: &str) -> Result<Option<String>> {
        if self.headless.is_some() {
            return Ok(None);
        }
        let mut editor = Draft::from_text(initial);
        editor.end();
        let mut error_note: Option<&'static str> = None;
        let mut click = PanelClick::default();
        loop {
            let inner = self.panel_inner_width()?.max(12);
            let field_w = inner.saturating_sub(4).max(8);
            let max_vis_rows = self.panel_visible_cap()?.saturating_sub(2).clamp(3, 12);
            let inline_layout = editor.layout_inline(field_w, max_vis_rows);
            let mut lines: Vec<Line> = Vec::with_capacity(inline_layout.lines.len() + 2);
            let input_style = Style::fg(render::INPUT_FG).with_bg(render::INPUT_BG);
            let sel_style = Style::fg(render::BG).with_bg(render::BRAND);
            let all_sel = editor.is_all_selected();
            let text_style = if all_sel { sel_style } else { input_style };
            let bg_fill = Style::plain().with_bg(render::INPUT_BG);

            if inline_layout.lines.is_empty() {
                let mut l = Line::of("  ", Style::plain());
                l.push(" ".repeat(field_w), bg_fill);
                lines.push(l);
            } else {
                for il in &inline_layout.lines {
                    let mut l = Line::of("  ", Style::plain());
                    let mut used = 0usize;
                    for span in &il.spans {
                        l.push(&span.text, text_style);
                        used += span.width;
                    }
                    if used < field_w {
                        l.push(" ".repeat(field_w - used), bg_fill);
                    }
                    lines.push(l);
                }
            }
            if let Some(err) = error_note {
                let mut e_line = Line::of("  ", Style::plain());
                e_line.push(err, Style::fg(render::WARN));
                lines.push(e_line);
            }
            let cursor_col = 2 + inline_layout.caret_col.min(field_w.saturating_sub(1));
            let cursor_row = inline_layout
                .caret_row
                .min(inline_layout.lines.len().saturating_sub(1));
            let panel = self.draw_panel(
                tr!("Изменить сообщение", "Edit message"),
                tr!(
                    "Enter — сохранить и отправить · Shift+Enter — перенос · Esc — отмена",
                    "Enter save & send · Shift+Enter newline · Esc cancel"
                ),
                &lines,
                0,
                Some((cursor_row, cursor_col)),
            )?;
            match self.read_panel_event(&panel)? {
                Event::Key(key) if key.kind != KeyEventKind::Release => {
                    let key = normalize_key(key);
                    error_note = None;
                    match key.code {
                        KeyCode::Esc => return Ok(None),
                        KeyCode::Char('c') if key.modifiers == KeyModifiers::CONTROL => {
                            return Ok(None);
                        }
                        _ if newline_key(key) => editor.insert("\n"),
                        KeyCode::Enter => {
                            let text = editor.plain();
                            let trimmed = text.trim();
                            if trimmed.is_empty() {
                                error_note = Some(tr!(
                                    "Сообщение не может быть пустым.",
                                    "Message cannot be empty."
                                ));
                            } else {
                                return Ok(Some(trimmed.to_owned()));
                            }
                        }
                        KeyCode::Up => {
                            let _ = editor.move_up(field_w);
                        }
                        KeyCode::Down => {
                            let _ = editor.move_down(field_w);
                        }
                        KeyCode::Left => editor.left(),
                        KeyCode::Right => editor.right(),
                        KeyCode::Home => editor.home(),
                        KeyCode::End => editor.end(),
                        KeyCode::Backspace => editor.backspace(),
                        KeyCode::Delete => editor.delete(),
                        KeyCode::Char('a') if key.modifiers == KeyModifiers::CONTROL => {
                            editor.select_all();
                        }
                        KeyCode::Char('e') if key.modifiers == KeyModifiers::CONTROL => {
                            editor.end();
                        }
                        KeyCode::Char('u') if key.modifiers == KeyModifiers::CONTROL => {
                            editor.kill_to_start();
                        }
                        KeyCode::Char('k') if key.modifiers == KeyModifiers::CONTROL => {
                            editor.kill_to_end();
                        }
                        KeyCode::Char('w') if key.modifiers == KeyModifiers::CONTROL => {
                            editor.kill_word();
                        }
                        #[cfg(windows)]
                        KeyCode::F(7) => {
                            if let Ok(Some(text)) = selection::paste() {
                                editor.insert(&text);
                            }
                        }
                        #[cfg(windows)]
                        _ if is_paste_key_event(key) => {
                            if let Ok(Some(text)) = selection::paste() {
                                editor.insert(&text);
                            }
                        }
                        KeyCode::Char(ch) if text_key(key) && !ch.is_control() => {
                            let mut buf = [0u8; 4];
                            editor.insert(ch.encode_utf8(&mut buf));
                        }
                        _ => {}
                    }
                }
                Event::Paste(text) => {
                    error_note = None;
                    editor.insert(&text);
                }
                Event::Mouse(mouse) => match mouse.kind {
                    MouseEventKind::Moved => {
                        self.update_panel_hover(&panel, mouse.column, mouse.row);
                    }
                    MouseEventKind::Down(MouseButton::Left) => {
                        let target = click.down(&panel, mouse.column, mouse.row);
                        if let PanelTarget::Row(r) = target
                            && r < inline_layout.lines.len()
                        {
                            let rel_col = usize::from(mouse.column).saturating_sub(panel.left + 4);
                            if let Some(stop) = inline_layout.stop_at(r, rel_col) {
                                editor.set_caret(stop);
                            }
                        }
                    }
                    MouseEventKind::Drag(MouseButton::Left) => {
                        click.drag(&panel, mouse.column, mouse.row);
                    }
                    MouseEventKind::Up(MouseButton::Left) => {
                        if matches!(
                            click.up(&panel, mouse.column, mouse.row),
                            Some(PanelTarget::Close | PanelTarget::Outside)
                        ) {
                            return Ok(None);
                        }
                    }
                    _ => {}
                },
                Event::Resize(_, _) => click.invalidate(),
                _ => {}
            }
        }
    }

    pub fn choose(&mut self, title: &str, options: &[String]) -> Result<Option<usize>> {
        if let Some(headless) = &self.headless {
            headless.declined(title);
            return Ok(None);
        }
        if options.is_empty() {
            return Ok(None);
        }
        let mut selected = options
            .iter()
            .position(|option| option.starts_with('●'))
            .unwrap_or(0);
        let mut click = PanelClick::default();
        loop {
            let lines: Vec<_> = options
                .iter()
                .enumerate()
                .map(|(index, option)| {
                    let mut row = Line::new();
                    if index == selected {
                        row.push(" › ", Style::brand().with_bg(render::CHIP_BG).bold());
                        row.push(option, Style::brand().with_bg(render::CHIP_BG).bold());
                    } else {
                        row.push("   ", Style::plain());
                        row.push(option, Style::fg(render::FG));
                    }
                    row
                })
                .collect();
            let visible = self.panel_visible_cap()?;
            let scroll = selected.saturating_add(1).saturating_sub(visible);
            let panel = self.draw_panel(
                title,
                tr!(
                    "↑↓ — выбор · Enter — открыть · Esc — назад",
                    "↑↓ select · Enter open · Esc back"
                ),
                &lines,
                scroll,
                None,
            )?;
            match self.read_panel_event(&panel)? {
                Event::Key(key) if key.kind != KeyEventKind::Release => {
                    let key = normalize_key(key);
                    match key.code {
                        KeyCode::Up => {
                            selected = (selected + options.len() - 1) % options.len();
                        }
                        KeyCode::Down => selected = (selected + 1) % options.len(),
                        KeyCode::Home => selected = 0,
                        KeyCode::End => selected = options.len() - 1,
                        KeyCode::PageUp => selected = selected.saturating_sub(panel.visible.max(1)),
                        KeyCode::PageDown => {
                            selected = (selected + panel.visible.max(1)).min(options.len() - 1)
                        }
                        KeyCode::Char(c @ '1'..='9') => {
                            let idx = (c as u8 - b'1') as usize;
                            if idx < options.len() {
                                return Ok(Some(idx));
                            }
                        }
                        KeyCode::Enter => return Ok(Some(selected)),
                        KeyCode::Esc => return Ok(None),
                        KeyCode::Char('c') if key.modifiers == KeyModifiers::CONTROL => {
                            return Ok(None);
                        }
                        _ => {}
                    }
                }
                Event::Mouse(mouse) => match mouse.kind {
                    MouseEventKind::Moved => {
                        self.update_panel_hover(&panel, mouse.column, mouse.row);
                    }
                    MouseEventKind::ScrollUp => selected = selected.saturating_sub(1),
                    MouseEventKind::ScrollDown => selected = (selected + 1).min(options.len() - 1),
                    MouseEventKind::Down(MouseButton::Left) => {
                        if let PanelTarget::Row(row) = click.down(&panel, mouse.column, mouse.row)
                            && row < options.len()
                        {
                            selected = row;
                        }
                    }
                    MouseEventKind::Drag(MouseButton::Left) => {
                        click.drag(&panel, mouse.column, mouse.row);
                    }
                    MouseEventKind::Up(MouseButton::Left) => {
                        match click.up(&panel, mouse.column, mouse.row) {
                            Some(PanelTarget::Row(row)) if row < options.len() => {
                                return Ok(Some(row));
                            }
                            Some(PanelTarget::Close | PanelTarget::Outside) => return Ok(None),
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

    pub fn choose_columns(
        &mut self,
        title: &str,
        rows: &[(String, String)],
    ) -> Result<Option<usize>> {
        if let Some(headless) = &self.headless {
            headless.declined(title);
            return Ok(None);
        }
        if rows.is_empty() {
            return Ok(None);
        }
        let mut selected = rows
            .iter()
            .position(|(left, _)| left.starts_with('●'))
            .unwrap_or(0);
        let mut scroll = 0usize;
        let mut click = PanelClick::default();
        loop {
            let visible_cap = self.panel_visible_cap()?.max(1);
            scroll = scroll
                .min(selected)
                .max(selected.saturating_add(1).saturating_sub(visible_cap))
                .min(rows.len().saturating_sub(visible_cap));
            let inner = self.panel_inner_width()?;
            let lines: Vec<_> = rows
                .iter()
                .enumerate()
                .map(|(index, (left, right))| {
                    let on = index == selected;
                    let pad_style = if on {
                        Style::plain().with_bg(render::CHIP_BG)
                    } else {
                        Style::plain()
                    };
                    let right_clip = if right.is_empty() || inner < 18 {
                        String::new()
                    } else {
                        clip(right, (inner / 3).max(8))
                    };
                    let right_w = right_clip.width();
                    let left_cap =
                        inner.saturating_sub(3 + if right_w > 0 { right_w + 2 } else { 0 });
                    let left_text = clip(left, left_cap.max(4));
                    let mut row = Line::new();
                    if on {
                        row.push(" › ", Style::brand().with_bg(render::CHIP_BG).bold());
                        row.push(&left_text, Style::brand().with_bg(render::CHIP_BG).bold());
                    } else {
                        row.push("   ", Style::plain());
                        row.push(&left_text, Style::fg(render::FG));
                    }
                    if right_w > 0 {
                        let target = inner.saturating_sub(right_w);
                        if row.width() < target {
                            row.pad_to(target, pad_style);
                        } else {
                            row.push("  ", pad_style);
                        }
                        let right_style = if right_clip.starts_with('●') {
                            if on {
                                Style::fg(render::ADD).with_bg(render::CHIP_BG).bold()
                            } else {
                                Style::fg(render::ADD).bold()
                            }
                        } else if right_clip.starts_with('○') {
                            if on {
                                Style::fg(render::WARN).with_bg(render::CHIP_BG)
                            } else {
                                Style::fg(render::WARN)
                            }
                        } else if on {
                            Style::fg(render::FG).with_bg(render::CHIP_BG)
                        } else {
                            Style::dim()
                        };
                        row.push(&right_clip, right_style);
                    }
                    if on && row.width() < inner {
                        row.pad_to(inner, pad_style);
                    }
                    row
                })
                .collect();
            let panel = self.draw_panel(
                title,
                tr!(
                    "↑↓ — выбор · Enter — открыть · Esc — назад",
                    "↑↓ select · Enter open · Esc back"
                ),
                &lines,
                scroll,
                None,
            )?;
            scroll = panel.scroll;
            match self.read_panel_event(&panel)? {
                Event::Key(key) if key.kind != KeyEventKind::Release => {
                    let key = normalize_key(key);
                    match key.code {
                        KeyCode::Up => {
                            selected = (selected + rows.len() - 1) % rows.len();
                        }
                        KeyCode::Down => selected = (selected + 1) % rows.len(),
                        KeyCode::Home => selected = 0,
                        KeyCode::End => selected = rows.len() - 1,
                        KeyCode::PageUp => selected = selected.saturating_sub(panel.visible.max(1)),
                        KeyCode::PageDown => {
                            selected = (selected + panel.visible.max(1)).min(rows.len() - 1)
                        }
                        KeyCode::Char(c @ '1'..='9') => {
                            let idx = (c as u8 - b'1') as usize;
                            if idx < rows.len() {
                                return Ok(Some(idx));
                            }
                        }
                        KeyCode::Enter => return Ok(Some(selected)),
                        KeyCode::Esc => return Ok(None),
                        KeyCode::Char('c') if key.modifiers == KeyModifiers::CONTROL => {
                            return Ok(None);
                        }
                        _ => {}
                    }
                }
                Event::Mouse(mouse) => match mouse.kind {
                    MouseEventKind::Moved => {
                        self.update_panel_hover(&panel, mouse.column, mouse.row);
                    }
                    MouseEventKind::ScrollUp => selected = selected.saturating_sub(1),
                    MouseEventKind::ScrollDown => selected = (selected + 1).min(rows.len() - 1),
                    MouseEventKind::Down(MouseButton::Left) => {
                        if let PanelTarget::Row(row) = click.down(&panel, mouse.column, mouse.row)
                            && row < rows.len()
                        {
                            selected = row;
                        }
                    }
                    MouseEventKind::Drag(MouseButton::Left) => {
                        click.drag(&panel, mouse.column, mouse.row);
                    }
                    MouseEventKind::Up(MouseButton::Left) => {
                        match click.up(&panel, mouse.column, mouse.row) {
                            Some(PanelTarget::Row(row)) if row < rows.len() => {
                                return Ok(Some(row));
                            }
                            Some(PanelTarget::Close | PanelTarget::Outside) => return Ok(None),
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

    pub fn tool_background(
        &mut self,
        history: &[Message],
        model: &str,
        directory: &Path,
    ) -> Result<()> {
        if let Some(headless) = &mut self.headless {
            headless.progress(history);
            return Ok(());
        }
        self.draw(history, None, model, directory)
    }

    pub(super) fn apply_command_event(
        &mut self,
        key: super::events::OpKey,
        event: super::events::CommandEvent,
    ) {
        match event {
            super::events::CommandEvent::Started(cmd) => {
                // Stream updates invalidate the output cache, never the user's disclosure state.
                self.commands
                    .insert(key, details::CommandStream::started(cmd));
            }
            other => {
                if let Some(stream) = self.commands.get_mut(&key) {
                    stream.apply(other);
                }
            }
        }
        self.commands_version = self.commands_version.wrapping_add(1);
    }

    pub fn wait_for_tool<T>(
        &mut self,
        label: &str,
        cancel: &std::sync::atomic::AtomicBool,
        worker: std::thread::ScopedJoinHandle<'_, T>,
    ) -> Result<T> {
        let footer = tr!(
            "F6 — разрешения · Esc — остановить",
            "F6 permissions · Esc to stop"
        );
        let started = Instant::now();
        let mut last_phase = 0u64;
        self.busy_frame(label, footer, started, 0)?;
        while !worker.is_finished() {
            if self.poll_tool_stop(label, footer, started, &mut last_phase)? {
                cancel.store(true, std::sync::atomic::Ordering::Relaxed);
            }
        }
        worker
            .join()
            .map_err(|_| anyhow::anyhow!(tr!("Инструмент остановился", "Tool worker stopped")))
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn wait_for_compaction<T: Send>(
        &mut self,
        history: &[Message],
        model: &str,
        directory: &Path,
        banner: CompactionBanner,
        cancel: &std::sync::atomic::AtomicBool,
        progress_rx: std::sync::mpsc::Receiver<super::compact::CompactEvent>,
        delta_rx: std::sync::mpsc::Receiver<super::provider::Delta>,
        worker: std::thread::ScopedJoinHandle<'_, T>,
    ) -> Result<T> {
        if self.headless.is_some() {
            return worker.join().map_err(|_| {
                anyhow::anyhow!(tr!("Сжатие остановилось", "Compaction worker stopped"))
            });
        }
        self.compaction = Some(banner);
        self.draw(history, None, model, directory)?;
        let mut last_draw = Instant::now();
        while !worker.is_finished() {
            let mut dirty = false;
            while let Ok(ev) = progress_rx.try_recv() {
                if let Some(b) = &mut self.compaction {
                    match ev {
                        super::compact::CompactEvent::PartStarted { index, total } => {
                            b.part = index;
                            b.total_parts = total.max(1);
                            b.streamed_bytes = 0;
                            b.phase = CompactionPhase::Summarizing;
                        }
                        super::compact::CompactEvent::Applying => {
                            b.phase = CompactionPhase::Applying;
                        }
                    }
                }
                dirty = true;
            }
            while let Ok(delta) = delta_rx.try_recv() {
                let bytes = match &delta {
                    super::provider::Delta::Content(s) | super::provider::Delta::Reasoning(s) => {
                        s.len()
                    }
                    super::provider::Delta::ToolStream { .. } => 0,
                };
                if let Some(b) = &mut self.compaction {
                    b.streamed_bytes = b.streamed_bytes.saturating_add(bytes);
                }
                dirty = true;
            }
            if poll_terminal_event(Duration::from_millis(45))? {
                match read_terminal_event()? {
                    Event::Key(key) if key.kind == KeyEventKind::Release => {
                        if key.code == KeyCode::Esc {
                            self.escape.held = false;
                        }
                    }
                    Event::Key(key) => {
                        let key = normalize_key(key);
                        if key.code == KeyCode::Esc
                            || (key.code == KeyCode::Char('c')
                                && key.modifiers == KeyModifiers::CONTROL)
                        {
                            cancel.store(true, std::sync::atomic::Ordering::Relaxed);
                            dirty = true;
                        }
                    }
                    Event::Mouse(mouse) => match mouse.kind {
                        MouseEventKind::Moved => {
                            if self.update_hover(mouse.column, mouse.row) {
                                dirty = true;
                            }
                        }
                        MouseEventKind::Down(MouseButton::Left) => {
                            self.hits.mouse_down(mouse.column, mouse.row);
                        }
                        MouseEventKind::Drag(MouseButton::Left) => {
                            self.hits.mouse_drag(mouse.column, mouse.row);
                        }
                        MouseEventKind::Up(MouseButton::Left)
                            if self.hits.mouse_up(mouse.column, mouse.row)
                                == Some(input::HitTarget::CancelCompaction) =>
                        {
                            cancel.store(true, std::sync::atomic::Ordering::Relaxed);
                            dirty = true;
                        }
                        _ => {}
                    },
                    Event::Resize(_, _) => {
                        self.hits.invalidate();
                        dirty = true;
                    }
                    _ => {}
                }
            }
            if dirty || last_draw.elapsed() >= Duration::from_millis(85) {
                self.tick = self.tick.wrapping_add(1);
                self.draw(history, None, model, directory)?;
                last_draw = Instant::now();
            }
        }
        worker
            .join()
            .map_err(|_| anyhow::anyhow!(tr!("Сжатие остановилось", "Compaction worker stopped")))
    }

    pub(super) fn finish_compaction_banner(
        &mut self,
        history: &[Message],
        model: &str,
        directory: &Path,
        after_tokens: u32,
        after_pct: u64,
        auto: bool,
    ) -> Result<()> {
        if self.headless.is_some() {
            self.compaction = None;
            return Ok(());
        }
        if let Some(banner) = &mut self.compaction {
            banner.phase = CompactionPhase::Done {
                after_tokens,
                after_pct,
            };
        }
        self.draw(history, None, model, directory)?;
        let hold = Duration::from_millis(if auto { 550 } else { 1050 });
        let until = Instant::now() + hold;
        while Instant::now() < until {
            let slice = until
                .saturating_duration_since(Instant::now())
                .min(Duration::from_millis(40));
            if poll_terminal_event(slice)? {
                // Leave the user's key/click in the queue and dismiss the beat immediately.
                break;
            }
        }
        self.compaction = None;
        Ok(())
    }

    pub(super) fn clear_compaction_banner(&mut self) {
        self.compaction = None;
    }

    fn format_compaction_lines(
        banner: &CompactionBanner,
        tick: usize,
        width: usize,
        rows: usize,
        cancel_hovered: bool,
    ) -> (Vec<Line>, Option<(usize, usize)>) {
        let surf = Style::plain().with_bg(render::SURFACE);
        let fg = Style::fg(render::FG).with_bg(render::SURFACE);
        let dim = Style::dim().with_bg(render::SURFACE);
        let brand = Style::brand().with_bg(render::SURFACE);
        let add = Style::fg(render::ADD).with_bg(render::SURFACE);
        let warn = Style::fg(render::WARN).with_bg(render::SURFACE);
        let track = Style::fg(render::LINE).with_bg(render::SURFACE);

        let is_done = matches!(banner.phase, CompactionPhase::Done { .. });
        let bar_accent = if is_done { add } else { brand };
        let elapsed = format!(
            "{:.1}{}",
            banner.started.elapsed().as_secs_f32().max(0.1),
            tr!("с", "s")
        );

        if rows <= 1 {
            let mut line = Line::of("┃ ", bar_accent.bold());
            let mut cancel_span = None;
            if let CompactionPhase::Done {
                after_tokens,
                after_pct,
            } = banner.phase
            {
                let saved = banner.before_tokens.saturating_sub(after_tokens);
                line.push("✓ ", add.bold());
                line.push(
                    trf!(
                        "Сжато {}%→{}% · −{} ток",
                        "Compacted {}%→{}% · −{} tok",
                        banner.before_pct,
                        after_pct,
                        render::human(saved)
                    ),
                    add,
                );
            } else {
                let spin = render::SPIN[(tick / 2) % render::SPIN.len()];
                line.push(spin, brand.bold());
                line.push(" ", surf);
                let part_txt = if banner.total_parts > 1 {
                    format!(" {}/{}", banner.part, banner.total_parts)
                } else {
                    String::new()
                };
                let compact_label = if banner.before_pct > banner.target_pct {
                    trf!(
                        "Сжатие {}%→~{}%{} · {elapsed}",
                        "Compacting {}%→~{}%{} · {elapsed}",
                        banner.before_pct,
                        banner.target_pct,
                        part_txt
                    )
                } else {
                    trf!(
                        "Сжатие {} ток{} · {elapsed}",
                        "Compacting {} tok{} · {elapsed}",
                        render::human(banner.before_tokens),
                        part_txt
                    )
                };
                line.push(compact_label, fg);
                let cancel_label = " Esc × ";
                let cw = cancel_label.width();
                if width > cw + 12 {
                    let target = width.saturating_sub(cw);
                    if line.width() > target {
                        line = line.truncate(target.saturating_sub(1));
                        line.push("…", dim);
                    }
                    line.pad_to(target, surf);
                    let x0 = line.width();
                    let style = if cancel_hovered {
                        Style::fg(render::BG).with_bg(render::WARN).bold()
                    } else {
                        dim
                    };
                    line.push(cancel_label, style);
                    cancel_span = Some((x0, cw));
                }
            }
            line = line.truncate(width);
            line.pad_to(width, surf);
            return (vec![line], cancel_span);
        }

        // Row 1: Spinner / ✓ · Title · message count · part · elapsed · [Esc ×]
        let mut row1 = Line::of("┃ ", bar_accent.bold());
        let mut cancel_span = None;
        if is_done {
            row1.push("✓ ", add.bold());
            row1.push(tr!("Контекст сжат", "Context compacted"), add.bold());
            row1.push(
                trf!(
                    " · {} сообщ. → сводка · сохранено {}",
                    " · {} msgs → summary · {} kept",
                    banner.cut_messages,
                    banner.kept_messages
                ),
                dim,
            );
            let right = format!(" {elapsed} ");
            let rw = right.width();
            if width > rw + 16 {
                let target = width.saturating_sub(rw);
                if row1.width() > target {
                    row1 = row1.truncate(target.saturating_sub(1));
                    row1.push("…", dim);
                }
                row1.pad_to(target, surf);
                row1.push(right, dim);
            }
        } else {
            let spin = render::SPIN[(tick / 2) % render::SPIN.len()];
            row1.push(spin, brand.bold());
            row1.push(" ", surf);
            let title = match banner.trigger {
                super::compact::Trigger::Auto => {
                    tr!("Авто-сжатие контекста", "Auto-compacting context")
                }
                super::compact::Trigger::Manual => {
                    tr!("Сжатие контекста", "Compacting context")
                }
            };
            row1.push(title, fg.bold());
            let stage_note = if banner.phase == CompactionPhase::Applying {
                tr!(" · применяю…", " · applying…").to_owned()
            } else if banner.total_parts > 1 {
                trf!(
                    " · {} сообщ. · часть {}/{}",
                    " · {} msgs · part {}/{}",
                    banner.cut_messages,
                    banner.part,
                    banner.total_parts
                )
            } else {
                trf!(
                    " · {} сообщ. → сводка",
                    " · {} msgs → summary",
                    banner.cut_messages
                )
            };
            row1.push(stage_note, dim);

            let cancel_label = " Esc × ";
            let right_time = format!(" {elapsed} ");
            let right_total = right_time.width() + cancel_label.width();
            if width > right_total + 18 {
                let target = width.saturating_sub(right_total);
                if row1.width() > target {
                    row1 = row1.truncate(target.saturating_sub(1));
                    row1.push("…", dim);
                }
                row1.pad_to(target, surf);
                row1.push(right_time, dim);
                let x0 = row1.width();
                let c_style = if cancel_hovered {
                    Style::fg(render::BG).with_bg(render::WARN).bold()
                } else {
                    dim
                };
                row1.push(cancel_label, c_style);
                cancel_span = Some((x0, cancel_label.width()));
            }
        }
        row1 = row1.truncate(width);
        row1.pad_to(width, surf);

        // Row 2: Live compaction progress bar (0% → 100%) + context tokens / % change
        let mut row2 = Line::of("┃   ", bar_accent);
        let bar_w = width.saturating_sub(42).clamp(10, 26);
        match banner.phase {
            CompactionPhase::Done {
                after_tokens,
                after_pct,
            } => {
                let saved = banner.before_tokens.saturating_sub(after_tokens);
                if banner.before_pct > after_pct {
                    row2.push(format!("{}%", banner.before_pct), dim);
                    row2.push(" → ", dim);
                    row2.push(format!("{after_pct}%  "), add.bold());
                } else {
                    row2.push(
                        format!(
                            "{} → {}  ",
                            render::human(banner.before_tokens),
                            render::human(after_tokens)
                        ),
                        add.bold(),
                    );
                }
                row2.push("━".repeat(bar_w), add);
                row2.push("  ", surf);
                if saved > 0 {
                    row2.push(trf!("−{} ток", "−{} tok", render::human(saved)), add.bold());
                    if banner.before_pct > after_pct {
                        row2.push(
                            trf!(" ({} ток)", " ({} tok)", render::human(after_tokens)),
                            dim,
                        );
                    }
                } else {
                    row2.push(trf!("{} ток", "{} tok", render::human(after_tokens)), dim);
                }
            }
            CompactionPhase::Summarizing | CompactionPhase::Applying => {
                let frac = banner.progress_fraction();
                let pct_done = (frac * 100.0).round() as u64;
                if banner.before_pct > banner.target_pct {
                    row2.push(
                        format!("{}%", banner.before_pct),
                        if banner.before_pct >= 85 { warn } else { dim },
                    );
                    row2.push(" → ", dim);
                    row2.push(format!("~{}%  ", banner.target_pct), brand);
                } else {
                    row2.push(
                        trf!("{} ток  ", "{} tok  ", render::human(banner.before_tokens)),
                        dim,
                    );
                }

                // Fill bar smoothly left-to-right according to real compaction progress (0% → 100%).
                let filled = ((frac * bar_w as f32).round() as usize).clamp(1, bar_w);
                let solid = filled.saturating_sub(1);
                if solid > 0 {
                    row2.push("━".repeat(solid), brand);
                }
                let head = ["▓", "▒", "▓", "━"][(tick / 2) % 4];
                row2.push(head, brand.bold());
                let empty = bar_w.saturating_sub(filled);
                if empty > 0 {
                    row2.push("─".repeat(empty), track);
                }

                row2.push("  ", surf);
                row2.push(format!("{pct_done}%"), fg.bold());
                if banner.before_pct > banner.target_pct {
                    row2.push(
                        trf!(
                            " · {} ток",
                            " · {} tok",
                            render::human(banner.before_tokens)
                        ),
                        dim,
                    );
                } else {
                    row2.push(
                        if banner.phase == CompactionPhase::Applying {
                            tr!(" · применяю…", " · applying…")
                        } else {
                            tr!(" · сжимаю…", " · compacting…")
                        },
                        dim,
                    );
                }
            }
        }
        row2 = row2.truncate(width);
        row2.pad_to(width, surf);
        (vec![row1, row2], cancel_span)
    }

    fn draw_compaction_banner(
        &mut self,
        x: usize,
        y: usize,
        width: usize,
        rows: usize,
        banner: &CompactionBanner,
    ) -> io::Result<()> {
        if width < 8 || rows == 0 {
            return Ok(());
        }
        let cancel_hovered = self.is_hovered(1031);
        let (lines, cancel_span) =
            Self::format_compaction_lines(banner, self.tick, width, rows, cancel_hovered);
        for (i, line) in lines.iter().enumerate() {
            put_line(&mut self.frame_out, x, y + i, line, width)?;
        }
        if let Some((cx, cw)) = cancel_span {
            self.hits.push(
                layout::Rect::new((x + cx) as u16, y as u16, cw as u16, 1),
                1031,
                input::HitTarget::CancelCompaction,
            );
        }
        Ok(())
    }

    fn format_chat_tasks_lines(
        steps: &[super::work_plan::StepSummary],
        width: usize,
        rows: usize,
        expanded: bool,
        toggle_hovered: bool,
        open_hovered: bool,
    ) -> ChatTasksRendered {
        let surf = Style::plain().with_bg(render::SURFACE);
        let fg = Style::fg(render::FG).with_bg(render::SURFACE);
        let dim = Style::dim().with_bg(render::SURFACE);
        let brand = Style::brand().with_bg(render::SURFACE);
        let add = Style::fg(render::ADD).with_bg(render::SURFACE);
        let track = Style::fg(render::LINE).with_bg(render::SURFACE);
        let hover_brand = Style::brand().with_bg(render::CHIP_BG).bold();
        let hover_inv = Style::fg(render::BG).with_bg(render::BRAND).bold();

        let total = steps.len();
        let done = steps.iter().filter(|s| s.done).count();
        let active_idx = steps
            .iter()
            .position(|s| s.active)
            .or_else(|| steps.iter().position(|s| !s.done))
            .unwrap_or(total.saturating_sub(1));

        let open_label = " /tasks ";
        let open_w = open_label.width();
        let fold_glyph = if expanded && rows > 1 {
            " ▾ "
        } else {
            " ▸ "
        };
        let fold_w = fold_glyph.width();

        if !expanded || rows <= 1 {
            let mut line = Line::of("┃ ", brand.bold());
            let (glyph, g_style, cur_title) = if done == total {
                (
                    "✓",
                    add.bold(),
                    tr!("Все задачи выполнены", "All tasks done").to_owned(),
                )
            } else {
                let st = &steps[active_idx];
                (
                    if st.active { "◉" } else { "○" },
                    if st.active { brand.bold() } else { dim },
                    st.title.clone(),
                )
            };
            line.push(glyph, g_style);
            line.push(" ", surf);
            line.push(
                trf!("Задачи {done}/{total}", "Tasks {done}/{total}"),
                if toggle_hovered {
                    hover_brand
                } else {
                    fg.bold()
                },
            );
            // Mini progress bar when wide enough
            if width >= 46 {
                line.push("  ", surf);
                let segs = 6usize;
                let filled = (done * segs).div_ceil(total.max(1)).min(segs);
                if filled > 0 {
                    line.push("━".repeat(filled), add);
                }
                if segs > filled {
                    line.push("─".repeat(segs - filled), track);
                }
            }
            let right_w = fold_w + open_w;
            let title_room = width.saturating_sub(line.width() + right_w + 3);
            if title_room >= 8 {
                line.push("  ", surf);
                line.push(clip(&cur_title, title_room), fg);
            }
            let mut toggle_span = None;
            let mut open_span = None;
            if width > right_w + 10 {
                let target = width.saturating_sub(right_w);
                line = line.truncate(target);
                line.pad_to(target, surf);
                toggle_span = Some((0, target + fold_w));
                line.push(fold_glyph, if toggle_hovered { hover_brand } else { dim });
                let ox = line.width();
                line.push(open_label, if open_hovered { hover_inv } else { brand });
                open_span = Some((ox, open_w));
            }
            line = line.truncate(width);
            line.pad_to(width, surf);
            return ChatTasksRendered {
                lines: vec![line],
                toggle_span,
                open_span,
            };
        }

        // Expanded compact card (header + up to 3–4 steps, strictly <= 5 rows)
        let mut out_lines = Vec::with_capacity(rows);
        let mut head = Line::of("┃ ", brand.bold());
        head.push(
            trf!("Задачи · {done}/{total}", "Tasks · {done}/{total}"),
            if toggle_hovered {
                hover_brand
            } else {
                fg.bold()
            },
        );
        if width >= 44 {
            head.push("  ", surf);
            let bar_w = 10usize;
            let filled = (done * bar_w).div_ceil(total.max(1)).min(bar_w);
            if filled > 0 {
                head.push("━".repeat(filled), add);
            }
            if bar_w > filled {
                head.push("─".repeat(bar_w - filled), track);
            }
        }
        let right_w = fold_w + open_w;
        let mut toggle_span = None;
        let mut open_span = None;
        if width > right_w + 10 {
            let target = width.saturating_sub(right_w);
            head = head.truncate(target);
            head.pad_to(target, surf);
            toggle_span = Some((0, target + fold_w));
            head.push(fold_glyph, if toggle_hovered { hover_brand } else { dim });
            let ox = head.width();
            head.push(open_label, if open_hovered { hover_inv } else { brand });
            open_span = Some((ox, open_w));
        }
        head = head.truncate(width);
        head.pad_to(width, surf);
        out_lines.push(head);

        let body_rows = rows.saturating_sub(1);
        let need_more_row = total > body_rows;
        let visible_steps = if need_more_row {
            body_rows.saturating_sub(1).max(1)
        } else {
            total.min(body_rows)
        };
        let win_start = if total <= visible_steps {
            0
        } else {
            active_idx
                .saturating_sub(visible_steps / 2)
                .min(total.saturating_sub(visible_steps))
        };
        for step in steps.iter().skip(win_start).take(visible_steps) {
            let (glyph, g_style, t_style) = if step.done {
                ("✓", add, dim)
            } else if step.active {
                ("◉", brand.bold(), fg.bold())
            } else {
                ("○", dim, dim)
            };
            let mut row = Line::of("┃   ", brand);
            row.push(glyph, g_style);
            row.push("  ", surf);
            row.push(clip(&step.title, width.saturating_sub(7)), t_style);
            row = row.truncate(width);
            row.pad_to(width, surf);
            out_lines.push(row);
        }
        if need_more_row && out_lines.len() < rows {
            let hidden = total.saturating_sub(visible_steps);
            let mut more = Line::of("┃   ", brand);
            more.push(
                clip(
                    &trf!(
                        "… ещё {} · открой /tasks для полного списка",
                        "… +{} more · open /tasks for full list",
                        hidden
                    ),
                    width.saturating_sub(4),
                ),
                dim,
            );
            more = more.truncate(width);
            more.pad_to(width, surf);
            out_lines.push(more);
        }
        ChatTasksRendered {
            lines: out_lines,
            toggle_span,
            open_span,
        }
    }

    fn draw_chat_tasks_dock(
        &mut self,
        x: usize,
        y: usize,
        width: usize,
        rows: usize,
        expanded: bool,
    ) -> io::Result<()> {
        if width < 10 || rows == 0 || self.overview.steps.is_empty() {
            return Ok(());
        }
        let toggle_hov = self.is_hovered(1032);
        let open_hov = self.is_hovered(1033);
        let ChatTasksRendered {
            lines,
            toggle_span,
            open_span,
        } = Self::format_chat_tasks_lines(
            &self.overview.steps,
            width,
            rows,
            expanded,
            toggle_hov,
            open_hov,
        );
        for (i, line) in lines.iter().enumerate() {
            put_line(&mut self.frame_out, x, y + i, line, width)?;
        }
        if let Some((tx, tw)) = toggle_span {
            self.hits.push(
                layout::Rect::new((x + tx) as u16, y as u16, tw as u16, 1),
                1032,
                input::HitTarget::ToggleChatTasks,
            );
        }
        if let Some((ox, ow)) = open_span {
            self.hits.push(
                layout::Rect::new((x + ox) as u16, y as u16, ow as u16, 1),
                1033,
                input::HitTarget::OverviewTasks,
            );
        }
        if lines.len() > 1 {
            self.hits.push(
                layout::Rect::new(
                    x as u16,
                    (y + 1) as u16,
                    width as u16,
                    (lines.len() - 1) as u16,
                ),
                1033,
                input::HitTarget::OverviewTasks,
            );
        }
        Ok(())
    }

    pub(super) fn wait_for_web<T: Send + 'static>(
        &mut self,
        label: &str,
        task: impl FnOnce(&std::sync::atomic::AtomicBool) -> Result<T> + Send + 'static,
    ) -> Result<Option<Result<T>>> {
        self.wait_for_web_with_timeout(label, super::web::TIMEOUT, task)
    }

    pub(super) fn wait_for_web_with_timeout<T: Send + 'static>(
        &mut self,
        label: &str,
        timeout: Duration,
        task: impl FnOnce(&std::sync::atomic::AtomicBool) -> Result<T> + Send + 'static,
    ) -> Result<Option<Result<T>>> {
        use std::sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        };

        let footer = tr!(
            "F6 — разрешения · Esc — отменить",
            "F6 permissions · Esc to cancel"
        );
        let started = Instant::now();
        let mut last_phase = 0u64;
        self.busy_frame(label, footer, started, 0)?;
        let cancel = Arc::new(AtomicBool::new(false));
        let worker_cancel = Arc::clone(&cancel);
        let worker = std::thread::spawn(move || task(&worker_cancel));
        while !worker.is_finished() {
            let stop = self.poll_tool_stop(label, footer, started, &mut last_phase);
            if !matches!(stop, Ok(false)) {
                cancel.store(true, Ordering::Relaxed);
                return stop.map(|_| None);
            }
            if started.elapsed() >= timeout && !worker.is_finished() {
                cancel.store(true, Ordering::Relaxed);
                return Ok(Some(Err(anyhow::anyhow!(tr!(
                    "Веб-запрос занял слишком много времени. Проверь соединение и настройку /search.",
                    "The web request timed out. Check your connection and /search settings."
                )))));
            }
        }
        Ok(Some(worker.join().unwrap_or_else(|_| {
            Err(anyhow::anyhow!(tr!(
                "Веб-запрос остановился",
                "Web worker stopped"
            )))
        })))
    }

    fn poll_tool_stop(
        &mut self,
        label: &str,
        footer: &str,
        started: Instant,
        last_phase: &mut u64,
    ) -> Result<bool> {
        if self.headless.is_some() {
            std::thread::sleep(Duration::from_millis(55));
            return Ok(false);
        }
        let current_phase = |anim: super::settings::AnimationMode| {
            if anim == super::settings::AnimationMode::Off {
                started.elapsed().as_secs()
            } else {
                (started.elapsed().as_millis() / 80) as u64
            }
        };
        if !poll_terminal_event(Duration::from_millis(55))? {
            let next_phase = current_phase(self.effective_animations());
            if next_phase != *last_phase {
                *last_phase = next_phase;
                self.busy_frame(label, footer, started, next_phase)?;
            }
            return Ok(false);
        }
        match read_terminal_event()? {
            Event::Key(key) if key.kind == KeyEventKind::Press => {
                let key = normalize_key(key);
                if key.code == KeyCode::F(6) {
                    self.access_menu()?;
                    let next_phase = current_phase(self.effective_animations());
                    *last_phase = next_phase;
                    self.busy_frame(label, footer, started, next_phase)?;
                }
                return Ok(key.code == KeyCode::Esc
                    || (key.code == KeyCode::Char('c') && key.modifiers == KeyModifiers::CONTROL));
            }
            Event::Resize(_, _) => {
                let next_phase = current_phase(self.effective_animations());
                *last_phase = next_phase;
                self.busy_frame(label, footer, started, next_phase)?;
            }
            _ => {}
        }
        Ok(false)
    }

    pub fn permission_mode(&self) -> super::permissions::Mode {
        self.permission_mode
    }

    pub(super) fn set_permission_mode(&mut self, mode: super::permissions::Mode) {
        self.permission_mode = mode;
    }

    pub(super) fn set_default_permission_mode(&mut self, mode: super::permissions::Mode) {
        self.default_permission_mode = mode;
    }

    pub(super) fn take_default_permission_changed(&mut self) -> Option<super::permissions::Mode> {
        std::mem::take(&mut self.default_permission_dirty).then_some(self.default_permission_mode)
    }

    pub(super) fn dialog_mode(&self) -> DialogMode {
        if self.recovery {
            DialogMode::Chat
        } else {
            self.dialog_mode
        }
    }

    pub(super) fn set_dialog_mode(&mut self, mode: DialogMode) {
        if !self.recovery {
            self.dialog_mode = mode;
        }
    }

    pub(super) fn set_recovery(&mut self) {
        self.recovery = true;
        self.dialog_mode = DialogMode::Chat;
    }

    /// Direct 3-row Access mode menu opened by F6 or clicking the mode badge.
    /// Changing access mode never approves an already pending operation.
    pub fn access_menu(&mut self) -> Result<()> {
        if self.recovery {
            self.localized_notice(
                "Безопасный запуск работает в режиме «Только чат».",
                "Recovery mode uses Chat only.",
            );
            return Ok(());
        }
        if self.headless.is_some() {
            return Ok(());
        }
        self.access_menu_inner()
    }

    fn access_menu_inner(&mut self) -> Result<()> {
        use super::permissions::Mode;
        let modes = Mode::ALL;
        let mut selected = modes
            .iter()
            .position(|&m| m == self.permission_mode)
            .unwrap_or(1);
        let mut click = PanelClick::default();
        loop {
            let (tw, th) = terminal::size()?;
            let overview = !self.background.is_empty() && self.overview_wanted;
            let panel_box = layout::compute_panel_box(tw, th, overview, 12).editor;
            let box_w = usize::from(panel_box.w);
            let inner_w = box_w.saturating_sub(4).max(4);
            let show_desc = box_w >= 63 && th >= 19;
            let mut lines = Vec::new();
            let mut row_to_mode = Vec::new();
            for (index, &mode) in modes.iter().enumerate() {
                let on = index == selected;
                let is_default = mode == self.default_permission_mode;
                let default_tag = if is_default {
                    tr!("  ★ по умолч.", "  ★ default")
                } else {
                    ""
                };
                let mut row = Line::new();
                if on {
                    row.push(" › ", Style::brand().with_bg(render::CHIP_BG).bold());
                    row.push(
                        if mode == self.permission_mode {
                            "●  "
                        } else {
                            "○  "
                        },
                        Style::brand().with_bg(render::CHIP_BG),
                    );
                    row.push(mode.label(), Style::brand().with_bg(render::CHIP_BG).bold());
                    if !default_tag.is_empty() {
                        row.push(
                            default_tag,
                            Style::fg(render::WARN).with_bg(render::CHIP_BG),
                        );
                    }
                } else {
                    row.push("   ", Style::plain());
                    row.push(
                        if mode == self.permission_mode {
                            "●  "
                        } else {
                            "○  "
                        },
                        Style::dim(),
                    );
                    row.push(mode.label(), Style::fg(render::FG));
                    if !default_tag.is_empty() {
                        row.push(default_tag, Style::dim());
                    }
                }
                lines.push(row);
                row_to_mode.push(index);
                if show_desc {
                    let mut desc = Line::of("      ", Style::plain());
                    desc.push(
                        clip(mode.short_description(), inner_w.saturating_sub(6)),
                        Style::dim(),
                    );
                    lines.push(desc);
                    row_to_mode.push(index);
                }
            }
            let footer = if show_desc {
                tr!(
                    "↑↓ выбрать · 1–3 · Enter применить · Пробел по умолч. · Esc",
                    "↑↓ select · 1–3 · Enter apply · Space default · Esc"
                )
            } else {
                modes[selected].short_description()
            };
            let panel =
                self.draw_panel(tr!("Режим доступа", "Access mode"), footer, &lines, 0, None)?;
            let apply_choice = |screen: &mut Self, mode: Mode, as_default: bool| -> Result<bool> {
                if mode != Mode::Full {
                    screen.permission_mode = mode;
                    if as_default {
                        screen.default_permission_mode = mode;
                        screen.default_permission_dirty = true;
                        screen.notice(&trf!(
                            "Режим по умолчанию: {}",
                            "Default access mode: {}",
                            mode.label()
                        ));
                    } else {
                        screen.notice.clear();
                    }
                    return Ok(true);
                }
                let was_approval = std::mem::replace(&mut screen.approval_card, true);
                let approved =
                    screen.review_card_with_default(mode.label(), mode.description(), false, false);
                screen.approval_card = was_approval;
                if approved? {
                    screen.permission_mode = mode;
                    if as_default {
                        screen.default_permission_mode = mode;
                        screen.default_permission_dirty = true;
                        screen.notice(&trf!(
                            "Режим по умолчанию: {}",
                            "Default access mode: {}",
                            mode.label()
                        ));
                    } else {
                        screen.notice.clear();
                    }
                    return Ok(true);
                }
                Ok(false)
            };
            match self.read_panel_event(&panel)? {
                Event::Key(key) if key.kind != KeyEventKind::Release => {
                    let key = normalize_key(key);
                    match key.code {
                        KeyCode::Up => selected = (selected + modes.len() - 1) % modes.len(),
                        KeyCode::Down => selected = (selected + 1) % modes.len(),
                        KeyCode::Home => selected = 0,
                        KeyCode::End => selected = modes.len() - 1,
                        KeyCode::Char(c @ '1'..='3') => {
                            let idx = (c as u8 - b'1') as usize;
                            if apply_choice(self, modes[idx], false)? {
                                return Ok(());
                            }
                        }
                        KeyCode::Char(' ') => {
                            let _ = apply_choice(self, modes[selected], true)?;
                        }
                        KeyCode::Enter => {
                            if apply_choice(self, modes[selected], false)? {
                                return Ok(());
                            }
                        }
                        KeyCode::Esc => return Ok(()),
                        KeyCode::Char('c') if key.modifiers == KeyModifiers::CONTROL => {
                            return Ok(());
                        }
                        _ => {}
                    }
                }
                Event::Mouse(mouse) => match mouse.kind {
                    MouseEventKind::Moved => {
                        self.update_panel_hover(&panel, mouse.column, mouse.row);
                    }
                    MouseEventKind::ScrollUp => {
                        selected = (selected + modes.len() - 1) % modes.len();
                    }
                    MouseEventKind::ScrollDown => {
                        selected = (selected + 1) % modes.len();
                    }
                    MouseEventKind::Down(MouseButton::Left) => {
                        if let PanelTarget::Row(row) = click.down(&panel, mouse.column, mouse.row)
                            && let Some(&idx) = row_to_mode.get(row)
                        {
                            selected = idx;
                        }
                    }
                    MouseEventKind::Drag(MouseButton::Left) => {
                        click.drag(&panel, mouse.column, mouse.row);
                    }
                    MouseEventKind::Up(MouseButton::Left) => {
                        match click.up(&panel, mouse.column, mouse.row) {
                            Some(PanelTarget::Row(row)) => {
                                if let Some(&idx) = row_to_mode.get(row)
                                    && apply_choice(self, modes[idx], false)?
                                {
                                    return Ok(());
                                }
                            }
                            Some(PanelTarget::Close | PanelTarget::Outside) => return Ok(()),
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

    pub fn permissions_menu(&mut self) -> Result<()> {
        if self.recovery {
            self.localized_notice(
                "Безопасный запуск работает в режиме «Только чат».",
                "Recovery mode uses Chat only.",
            );
            return Ok(());
        }
        self.edit_permissions()
    }

    fn edit_permissions(&mut self) -> Result<()> {
        use super::permissions::Mode;
        #[derive(Clone, Copy)]
        enum PermChoice {
            Dialog(DialogMode),
            Access(Mode),
        }
        let choices = [
            PermChoice::Dialog(DialogMode::Agent),
            PermChoice::Dialog(DialogMode::Chat),
            PermChoice::Access(Mode::Ask),
            PermChoice::Access(Mode::Auto),
            PermChoice::Access(Mode::Full),
        ];
        let mut selected = 2 + Mode::ALL
            .iter()
            .position(|&m| m == self.permission_mode)
            .unwrap_or(1);
        let mut click = PanelClick::default();
        loop {
            let inner_w = self.panel_inner_width()?;
            let mut lines: Vec<Line> = Vec::new();
            let mut row_to_choice: Vec<Option<usize>> = Vec::new();

            lines.push(Line::of(
                tr!("  Режим диалога", "  Conversation mode"),
                Style::dim().bold(),
            ));
            row_to_choice.push(None);
            for (idx, dialog) in DialogMode::ALL.iter().copied().enumerate() {
                let on = idx == selected;
                let active = dialog == self.dialog_mode;
                let desc = match dialog {
                    DialogMode::Agent => {
                        tr!("Инструменты, файлы и команды", "Tools, files, and commands")
                    }
                    DialogMode::Chat => {
                        tr!("Только переписка без инструментов", "Chat only, no tools")
                    }
                };
                let mut row = Line::new();
                if on {
                    row.push(" › ", Style::brand().with_bg(render::CHIP_BG).bold());
                    row.push(
                        if active { "●  " } else { "○  " },
                        Style::brand().with_bg(render::CHIP_BG),
                    );
                    row.push(
                        dialog.label(),
                        Style::brand().with_bg(render::CHIP_BG).bold(),
                    );
                    row.push("  ·  ", Style::dim().with_bg(render::CHIP_BG));
                    row.push(
                        clip(desc, inner_w.saturating_sub(row.width())),
                        Style::fg(render::FG).with_bg(render::CHIP_BG),
                    );
                } else {
                    row.push("   ", Style::plain());
                    row.push(if active { "●  " } else { "○  " }, Style::dim());
                    row.push(dialog.label(), Style::fg(render::FG));
                    row.push("  ·  ", Style::dim());
                    row.push(
                        clip(desc, inner_w.saturating_sub(row.width())),
                        Style::dim(),
                    );
                }
                lines.push(row);
                row_to_choice.push(Some(idx));
            }

            lines.push(Line::new());
            row_to_choice.push(None);
            lines.push(Line::of(
                tr!("  Режим доступа (Alt+A / F6)", "  Access mode (Alt+A / F6)"),
                Style::dim().bold(),
            ));
            row_to_choice.push(None);
            for (offset, mode) in Mode::ALL.iter().copied().enumerate() {
                let idx = 2 + offset;
                let on = idx == selected;
                let active = mode == self.permission_mode;
                let is_default = mode == self.default_permission_mode;
                let mut row = Line::new();
                if on {
                    row.push(" › ", Style::brand().with_bg(render::CHIP_BG).bold());
                    row.push(
                        if active { "●  " } else { "○  " },
                        Style::brand().with_bg(render::CHIP_BG),
                    );
                    row.push(mode.label(), Style::brand().with_bg(render::CHIP_BG).bold());
                    if is_default {
                        row.push(" ★", Style::fg(render::WARN).with_bg(render::CHIP_BG));
                    }
                    row.push("  ·  ", Style::dim().with_bg(render::CHIP_BG));
                    row.push(
                        clip(
                            mode.short_description(),
                            inner_w.saturating_sub(row.width()),
                        ),
                        Style::fg(render::FG).with_bg(render::CHIP_BG),
                    );
                } else {
                    row.push("   ", Style::plain());
                    row.push(if active { "●  " } else { "○  " }, Style::dim());
                    row.push(mode.label(), Style::fg(render::FG));
                    if is_default {
                        row.push(" ★", Style::dim());
                    }
                    row.push("  ·  ", Style::dim());
                    row.push(
                        clip(
                            mode.short_description(),
                            inner_w.saturating_sub(row.width()),
                        ),
                        Style::dim(),
                    );
                }
                lines.push(row);
                row_to_choice.push(Some(idx));
            }

            let panel = self.draw_panel(
                tr!("Режим и доступ", "Mode & access"),
                tr!(
                    "↑↓ · 1–5 · Enter применить · Пробел по умолч. · Esc",
                    "↑↓ · 1–5 · Enter apply · Space default · Esc"
                ),
                &lines,
                0,
                None,
            )?;

            let apply = |screen: &mut Self, pick: usize, as_default: bool| -> Result<bool> {
                match choices[pick] {
                    PermChoice::Dialog(mode) => {
                        screen.dialog_mode = mode;
                        if screen
                            .turn
                            .as_ref()
                            .is_some_and(|turn| turn.mode != screen.dialog_mode)
                        {
                            screen.notice(&trf!(
                                "{} · со следующего сообщения.",
                                "{} · applies to the next message.",
                                screen.dialog_mode.label()
                            ));
                        } else {
                            screen.notice.clear();
                        }
                        Ok(true)
                    }
                    PermChoice::Access(mode) => {
                        if mode != Mode::Full {
                            screen.permission_mode = mode;
                            if as_default {
                                screen.default_permission_mode = mode;
                                screen.default_permission_dirty = true;
                                screen.notice(&trf!(
                                    "Режим по умолчанию: {}",
                                    "Default access mode: {}",
                                    mode.label()
                                ));
                            } else {
                                screen.notice.clear();
                            }
                            return Ok(true);
                        }
                        let was_approval = std::mem::replace(&mut screen.approval_card, true);
                        let approved = screen.review_card_with_default(
                            mode.label(),
                            mode.description(),
                            false,
                            false,
                        );
                        screen.approval_card = was_approval;
                        if approved? {
                            screen.permission_mode = mode;
                            if as_default {
                                screen.default_permission_mode = mode;
                                screen.default_permission_dirty = true;
                                screen.notice(&trf!(
                                    "Режим по умолчанию: {}",
                                    "Default access mode: {}",
                                    mode.label()
                                ));
                            } else {
                                screen.notice.clear();
                            }
                            return Ok(true);
                        }
                        Ok(false)
                    }
                }
            };

            match self.read_panel_event(&panel)? {
                Event::Key(key) if key.kind != KeyEventKind::Release => {
                    let key = normalize_key(key);
                    match key.code {
                        KeyCode::Up => selected = (selected + choices.len() - 1) % choices.len(),
                        KeyCode::Down => selected = (selected + 1) % choices.len(),
                        KeyCode::Home => selected = 0,
                        KeyCode::End => selected = choices.len() - 1,
                        KeyCode::Char(c @ '1'..='5') => {
                            let idx = (c as u8 - b'1') as usize;
                            selected = idx;
                            let _ = apply(self, idx, false)?;
                        }
                        KeyCode::Char(' ') => {
                            let _ = apply(self, selected, true)?;
                        }
                        KeyCode::Enter => {
                            let _ = apply(self, selected, false)?;
                        }
                        KeyCode::Esc => return Ok(()),
                        KeyCode::Char('c') if key.modifiers == KeyModifiers::CONTROL => {
                            return Ok(());
                        }
                        _ => {}
                    }
                }
                Event::Mouse(mouse) => match mouse.kind {
                    MouseEventKind::Moved => {
                        self.update_panel_hover(&panel, mouse.column, mouse.row);
                    }
                    MouseEventKind::ScrollUp => {
                        selected = (selected + choices.len() - 1) % choices.len();
                    }
                    MouseEventKind::ScrollDown => {
                        selected = (selected + 1) % choices.len();
                    }
                    MouseEventKind::Down(MouseButton::Left) => {
                        if let PanelTarget::Row(row) = click.down(&panel, mouse.column, mouse.row)
                            && let Some(Some(idx)) = row_to_choice.get(row)
                        {
                            selected = *idx;
                        }
                    }
                    MouseEventKind::Drag(MouseButton::Left) => {
                        click.drag(&panel, mouse.column, mouse.row);
                    }
                    MouseEventKind::Up(MouseButton::Left) => {
                        match click.up(&panel, mouse.column, mouse.row) {
                            Some(PanelTarget::Close | PanelTarget::Outside) => return Ok(()),
                            Some(PanelTarget::Row(row)) => {
                                if let Some(Some(idx)) = row_to_choice.get(row) {
                                    selected = *idx;
                                    let _ = apply(self, *idx, false)?;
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

    pub(super) fn request_permission(
        &mut self,
        mode: super::permissions::Mode,
        reason: &str,
    ) -> Result<ReviewOutcome> {
        let detail = format!(
            "{} → {}\n{}\n\n{}",
            self.permission_mode.label(),
            mode.label(),
            mode.description(),
            reason
        );
        let outcome = self.review_in_turn(
            tr!("Агент запрашивает разрешение", "Agent requests permission"),
            &detail,
        )?;
        if outcome == ReviewOutcome::Confirm {
            self.permission_mode = mode;
        }
        Ok(outcome)
    }

    pub(super) fn choose_theme(&mut self, current: theme::Theme) -> Result<Option<theme::Theme>> {
        let mut selected = theme::Theme::ALL
            .iter()
            .position(|&item| item == current)
            .unwrap_or_default();
        let mut scroll = 0usize;
        let mut click = PanelClick::default();
        let label_col = theme::Theme::ALL
            .iter()
            .map(|item| UnicodeWidthStr::width(item.label()))
            .max()
            .unwrap_or(18)
            .max(18);
        loop {
            let visible_cap = self.panel_visible_cap()?.max(1);
            scroll = scroll
                .min(selected)
                .max(selected.saturating_add(1).saturating_sub(visible_cap))
                .min(theme::Theme::ALL.len().saturating_sub(visible_cap));
            let active_chip_bg = theme::raw_palette().chip_bg;
            let rows: Vec<_> = theme::Theme::ALL
                .iter()
                .enumerate()
                .map(|(index, &item)| {
                    let on = index == selected;
                    let row_plain = if on {
                        Style::plain().with_bg(render::CHIP_BG)
                    } else {
                        Style::plain()
                    };
                    let mut line = if on {
                        Line::of(" › ", Style::brand().with_bg(render::CHIP_BG).bold())
                    } else {
                        Line::of("   ", Style::plain())
                    };
                    let dot = if item == current { "● " } else { "  " };
                    line.push(
                        dot,
                        if on {
                            Style::brand().with_bg(render::CHIP_BG)
                        } else {
                            Style::dim()
                        },
                    );
                    let p = item.palette();
                    let label = item.label();
                    let label_style = Style {
                        fg: Some(p.focus),
                        bg: on.then_some(active_chip_bg),
                        bold: true,
                        literal_colors: true,
                        ..Style::plain()
                    };
                    line.push(label, label_style);
                    let pad = label_col
                        .saturating_sub(UnicodeWidthStr::width(label))
                        .saturating_add(2);
                    line.push(" ".repeat(pad), row_plain);
                    let swatch = |fg, bg| Style {
                        fg: Some(fg),
                        bg,
                        literal_colors: true,
                        ..Style::plain()
                    };
                    line.push(" Aa ", swatch(p.fg, Some(p.bg)));
                    line.push(" ", row_plain);
                    line.push("██", swatch(p.focus, on.then_some(active_chip_bg)));
                    line.push("██", swatch(p.warn, on.then_some(active_chip_bg)));
                    line.push("██", swatch(p.add, on.then_some(active_chip_bg)));
                    line.push("██", swatch(p.del, on.then_some(active_chip_bg)));
                    line.push(" ", row_plain);
                    line.push(
                        " code ",
                        item.preview(Style::fg(render::CODEFG).with_bg(render::CODE)),
                    );
                    line
                })
                .collect();
            let panel = self.draw_panel(
                tr!("Тема агента", "Agent theme"),
                tr!(
                    "↑↓ Выбор · Enter Применить · Esc Назад",
                    "↑↓ Select · Enter Apply · Esc Back"
                ),
                &rows,
                scroll,
                None,
            )?;
            scroll = panel.scroll;
            match self.read_panel_event(&panel)? {
                Event::Key(key) if key.kind != KeyEventKind::Release => {
                    let key = normalize_key(key);
                    let len = theme::Theme::ALL.len();
                    match key.code {
                        KeyCode::Up => selected = (selected + len - 1) % len,
                        KeyCode::Down => selected = (selected + 1) % len,
                        KeyCode::Home => selected = 0,
                        KeyCode::End => selected = len - 1,
                        KeyCode::PageUp => selected = selected.saturating_sub(panel.visible.max(1)),
                        KeyCode::PageDown => {
                            selected = (selected + panel.visible.max(1)).min(len - 1);
                        }
                        KeyCode::Enter => return Ok(Some(theme::Theme::ALL[selected])),
                        KeyCode::Esc => return Ok(None),
                        KeyCode::Char('c') if key.modifiers == KeyModifiers::CONTROL => {
                            return Ok(None);
                        }
                        _ => {}
                    }
                }
                Event::Mouse(mouse) => match mouse.kind {
                    MouseEventKind::Moved => {
                        self.update_panel_hover(&panel, mouse.column, mouse.row);
                    }
                    MouseEventKind::ScrollUp => selected = selected.saturating_sub(1),
                    MouseEventKind::ScrollDown => {
                        selected = (selected + 1).min(theme::Theme::ALL.len() - 1);
                    }
                    MouseEventKind::Down(MouseButton::Left) => {
                        if let PanelTarget::Row(row) = click.down(&panel, mouse.column, mouse.row)
                            && row < theme::Theme::ALL.len()
                        {
                            selected = row;
                        }
                    }
                    MouseEventKind::Drag(MouseButton::Left) => {
                        click.drag(&panel, mouse.column, mouse.row);
                    }
                    MouseEventKind::Up(MouseButton::Left) => {
                        match click.up(&panel, mouse.column, mouse.row) {
                            Some(PanelTarget::Row(row)) if row < theme::Theme::ALL.len() => {
                                return Ok(Some(theme::Theme::ALL[row]));
                            }
                            Some(PanelTarget::Close | PanelTarget::Outside) => return Ok(None),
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

    pub(super) fn set_theme(&mut self, selected: theme::Theme) {
        if self.theme == selected {
            return;
        }
        self.theme = selected;
        theme::set(selected);
        self.render_generation = self.render_generation.wrapping_add(1);
        self.cache = None;
        self.background.clear();
        self.panel_frame = None;
    }

    pub(super) fn set_appearance(
        &mut self,
        appearance: Option<super::appearance::Appearance>,
        custom_locale: bool,
    ) -> Result<()> {
        if appearance.is_none() && self.appearance.is_none() && self.custom_locale == custom_locale
        {
            return Ok(());
        }
        if let Some(next) = &appearance
            && custom_locale
        {
            next.apply_language()?;
        } else {
            crate::language::set_dictionary(None)?;
        }
        theme::set_overlay(
            appearance
                .as_ref()
                .map_or([None; 7], |appearance| appearance.palette),
        );
        self.appearance = appearance;
        self.custom_locale = custom_locale;
        self.render_generation = self.render_generation.wrapping_add(1);
        self.cache = None;
        self.panel_frame = None;
        Ok(())
    }

    pub(super) fn preview_appearance(
        &mut self,
        appearance: &super::appearance::Appearance,
        details: &str,
    ) -> Result<bool> {
        let before = self.appearance.clone();
        let original_locale = self.custom_locale;
        self.set_appearance(Some(appearance.clone()), true)?;
        let sample = format!(
            "{details}\n\n{}\n{}",
            appearance.layout().logo.join("\n"),
            tr!(
                "Текст ответа · статус · поле ввода",
                "Reply text · status · composer"
            )
        );
        let result = self.custom_panel(
            tr!("Предпросмотр оформления", "Appearance preview"),
            &sample,
            &[tr!("Применить оформление", "Apply appearance").into()],
        );
        self.set_appearance(before, original_locale)?;
        Ok(result?.is_some())
    }

    pub(super) fn custom_panel(
        &mut self,
        title: &str,
        text: &str,
        actions: &[String],
    ) -> Result<Option<usize>> {
        let mut selected = 0usize;
        let mut scroll = 0usize;
        let mut click = PanelClick::default();
        loop {
            let width = self.panel_inner_width()?;
            let mut lines = text
                .lines()
                .flat_map(|text| render::wrap(&Line::of(text, Style::fg(render::FG)), width))
                .collect::<Vec<_>>();
            let action_start = lines.len();
            for (index, action) in actions.iter().enumerate() {
                if index == selected {
                    lines.push(Line::of(
                        format!(" › {action}"),
                        Style::brand().with_bg(render::CHIP_BG).bold(),
                    ));
                } else {
                    lines.push(Line::of(format!("   {action}"), Style::dim()));
                }
            }
            let panel = self.draw_panel(
                title,
                tr!(
                    "Tab / ↑↓ выбор · Enter действие · PgUp/PgDn прокрутка · Esc назад",
                    "Tab / ↑↓ select · Enter act · PgUp/PgDn scroll · Esc back"
                ),
                &lines,
                scroll,
                None,
            )?;
            match self.read_panel_event(&panel)? {
                Event::Key(key) if key.kind != KeyEventKind::Release => {
                    let key = normalize_key(key);
                    match key.code {
                        KeyCode::Esc => return Ok(None),
                        KeyCode::Char('c') if key.modifiers == KeyModifiers::CONTROL => {
                            return Ok(None);
                        }
                        KeyCode::Enter => return Ok((!actions.is_empty()).then_some(selected)),
                        KeyCode::Up if key.modifiers.contains(KeyModifiers::SHIFT) => {
                            scroll = scroll.saturating_sub(3);
                        }
                        KeyCode::Down if key.modifiers.contains(KeyModifiers::SHIFT) => {
                            scroll = (scroll + 3).min(lines.len().saturating_sub(panel.visible));
                        }
                        KeyCode::Down | KeyCode::Tab if !actions.is_empty() => {
                            selected = (selected + 1) % actions.len();
                            scroll = (action_start + selected + 1).saturating_sub(panel.visible);
                        }
                        KeyCode::Up | KeyCode::BackTab if !actions.is_empty() => {
                            selected = (selected + actions.len() - 1) % actions.len();
                            scroll = (action_start + selected + 1).saturating_sub(panel.visible);
                        }
                        KeyCode::PageUp | KeyCode::Up => {
                            scroll = scroll.saturating_sub(panel.visible.max(1))
                        }
                        KeyCode::PageDown | KeyCode::Down => {
                            scroll = (scroll + panel.visible)
                                .min(lines.len().saturating_sub(panel.visible))
                        }
                        _ => {}
                    }
                }
                Event::Mouse(mouse) => match mouse.kind {
                    MouseEventKind::Moved => {
                        self.update_panel_hover(&panel, mouse.column, mouse.row);
                    }
                    MouseEventKind::ScrollUp => scroll = scroll.saturating_sub(3),
                    MouseEventKind::ScrollDown => {
                        scroll = (scroll + 3).min(lines.len().saturating_sub(panel.visible));
                    }
                    MouseEventKind::Down(MouseButton::Left) => {
                        if let PanelTarget::Row(row) = click.down(&panel, mouse.column, mouse.row)
                            && let Some(idx) = row.checked_sub(action_start)
                            && idx < actions.len()
                        {
                            selected = idx;
                        }
                    }
                    MouseEventKind::Drag(MouseButton::Left) => {
                        click.drag(&panel, mouse.column, mouse.row);
                    }
                    MouseEventKind::Up(MouseButton::Left) => {
                        match click.up(&panel, mouse.column, mouse.row) {
                            Some(PanelTarget::Row(row)) => {
                                if let Some(idx) = row.checked_sub(action_start)
                                    && idx < actions.len()
                                {
                                    return Ok(Some(idx));
                                }
                            }
                            Some(PanelTarget::Close | PanelTarget::Outside) => return Ok(None),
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

    pub(super) fn toggle_header(&mut self) {
        self.header_hidden = !self.header_hidden;
        self.cache = None;
    }

    pub(super) fn set_planning(&mut self, planning: bool) {
        self.planning = planning;
    }

    pub(super) fn review_plan(&mut self, text: &str) -> Result<bool> {
        let title = tr!("Перейти к реализации?", "Switch to coding mode?");
        self.review_card(title, text, false)
    }

    pub fn review(&mut self, title: &str, text: &str) -> Result<bool> {
        let was_approval = std::mem::replace(&mut self.approval_card, true);
        let result = self.review_card(title, text, true);
        self.approval_card = was_approval;
        result
    }

    pub(super) fn review_in_turn(&mut self, title: &str, text: &str) -> Result<ReviewOutcome> {
        self.review_command_in_turn(title, text, None)
    }

    pub(super) fn review_command_in_turn(
        &mut self,
        title: &str,
        text: &str,
        always_pattern: Option<&str>,
    ) -> Result<ReviewOutcome> {
        let was_approval = std::mem::replace(&mut self.approval_card, true);
        let result = self.review_card_inner(title, text, true, true, true, always_pattern);
        self.approval_card = was_approval;
        result
    }

    fn review_card(&mut self, title: &str, text: &str, permissions_shortcut: bool) -> Result<bool> {
        self.review_card_with_default(title, text, permissions_shortcut, true)
    }

    /// Scrollable review/confirmation panel with vertical ↑↓ navigation.
    /// When `default_accept` is `false` (e.g. Full Access), initial focus stays on Back.
    fn review_card_with_default(
        &mut self,
        title: &str,
        text: &str,
        permissions_shortcut: bool,
        default_accept: bool,
    ) -> Result<bool> {
        Ok(self.review_card_inner(
            title,
            text,
            permissions_shortcut,
            default_accept,
            false,
            None,
        )? == ReviewOutcome::Confirm)
    }

    fn review_card_inner(
        &mut self,
        title: &str,
        text: &str,
        permissions_shortcut: bool,
        default_accept: bool,
        in_turn: bool,
        always_pattern: Option<&str>,
    ) -> Result<ReviewOutcome> {
        if let Some(headless) = &self.headless {
            headless.declined(title);
            return Ok(ReviewOutcome::DeclineStep);
        }
        // Drain stale buffered events without discarding an Esc/Ctrl+C stop request!
        while poll_terminal_event(Duration::ZERO)? {
            let ev = read_terminal_event()?;
            if in_turn && let Event::Key(key) = ev {
                if key.kind == KeyEventKind::Release {
                    if key.code == KeyCode::Esc {
                        self.escape.held = false;
                    }
                    continue;
                }
                let key = normalize_key(key);
                if key.code == KeyCode::Esc
                    || (key.code == KeyCode::Char('c') && key.modifiers == KeyModifiers::CONTROL)
                {
                    return Ok(ReviewOutcome::StopTurn);
                }
            }
        }
        let choices: Vec<(ReviewOutcome, String, bool)> = if in_turn {
            let mut list = vec![(
                ReviewOutcome::Confirm,
                tr!("Подтвердить", "Confirm").to_owned(),
                false,
            )];
            if let Some(pattern) = always_pattern {
                list.push((
                    ReviewOutcome::ConfirmAlways,
                    trf!(
                        "Подтверждать всегда ({pattern})",
                        "Always allow ({pattern})"
                    ),
                    false,
                ));
            }
            list.push((
                ReviewOutcome::DeclineStep,
                tr!("Отклонить шаг", "Decline step").to_owned(),
                false,
            ));
            list.push((
                ReviewOutcome::StopTurn,
                tr!("Остановить ход", "Stop turn").to_owned(),
                true,
            ));
            list
        } else {
            vec![
                (
                    ReviewOutcome::Confirm,
                    tr!("Подтвердить", "Confirm").to_owned(),
                    false,
                ),
                (
                    ReviewOutcome::DeclineStep,
                    tr!("Назад", "Back").to_owned(),
                    false,
                ),
            ]
        };
        let mut scroll = 0usize;
        let mut selected: usize = if default_accept { 0 } else { 1 };
        let mut click = PanelClick::default();
        loop {
            let width = self.panel_inner_width()?;
            let mut body_lines = Vec::new();
            for paragraph in text.lines() {
                if paragraph.trim().is_empty() {
                    body_lines.push(Line::new());
                    continue;
                }
                let mut line = Line::new();
                let style = if paragraph.starts_with('⚠') {
                    Style::fg(render::WARN).bold()
                } else if paragraph.starts_with("@@ ") {
                    Style::brand().with_bg(render::SURFACE).bold()
                } else if paragraph.starts_with("+ ")
                    || (paragraph.starts_with('+') && !paragraph.starts_with("+++"))
                {
                    Style::fg(render::ADD)
                } else if paragraph.starts_with("- ")
                    || (paragraph.starts_with('-') && !paragraph.starts_with("---"))
                {
                    Style::fg(render::DEL)
                } else if paragraph.starts_with("~ ")
                    || paragraph.starts_with("+++ ")
                    || paragraph.starts_with("--- ")
                {
                    Style::brand().bold()
                } else {
                    Style::fg(render::FG)
                };
                line.push(paragraph, style);
                body_lines.extend(render::wrap(&line, width));
            }
            let btn_count = choices.len();
            let max_visible = self.panel_visible_cap()?.max(btn_count + 1);
            let body_cap = max_visible.saturating_sub(btn_count).max(1);
            let scrollable = body_lines.len() > body_cap;
            scroll = scroll.min(body_lines.len().saturating_sub(body_cap));
            let mut lines: Vec<Line> = body_lines
                .iter()
                .skip(scroll)
                .take(body_cap)
                .cloned()
                .collect();
            let first_btn_row = lines.len();
            for (idx, (_, label, danger_btn)) in choices.iter().enumerate() {
                let active = idx == selected;
                let mut btn_line = if active {
                    Line::of(" › ", Style::brand().with_bg(render::CHIP_BG).bold())
                } else {
                    Line::of("   ", Style::plain())
                };
                let style = if active {
                    if *danger_btn {
                        Style::fg(render::WARN).with_bg(render::CHIP_BG).bold()
                    } else {
                        Style::brand().with_bg(render::CHIP_BG).bold()
                    }
                } else if *danger_btn {
                    Style::fg(render::WARN)
                } else if idx == 0 {
                    Style::fg(render::FG)
                } else {
                    Style::dim()
                };
                btn_line.push(label.as_str(), style);
                lines.push(btn_line);
            }

            let footer = match (in_turn, permissions_shortcut, scrollable) {
                (true, true, true) => tr!(
                    "↑↓ выбор · Enter · Esc стоп · Alt+A доступ · PgUp/PgDn текст",
                    "↑↓ select · Enter · Esc stop · Alt+A access · PgUp/PgDn scroll"
                ),
                (true, true, false) => tr!(
                    "↑↓ выбор · Enter · Esc стоп · Alt+A доступ",
                    "↑↓ select · Enter · Esc stop · Alt+A access"
                ),
                (true, false, true) => tr!(
                    "↑↓ выбор · Enter · Esc стоп · PgUp/PgDn текст",
                    "↑↓ select · Enter · Esc stop · PgUp/PgDn scroll"
                ),
                (true, false, false) => tr!(
                    "↑↓ выбор · Enter · Esc стоп",
                    "↑↓ select · Enter · Esc stop"
                ),
                (false, true, true) => tr!(
                    "↑↓ выбор · Enter · Esc назад · Alt+A доступ · PgUp/PgDn текст",
                    "↑↓ select · Enter · Esc back · Alt+A access · PgUp/PgDn scroll"
                ),
                (false, true, false) => tr!(
                    "↑↓ выбор · Enter · Esc назад · Alt+A доступ",
                    "↑↓ select · Enter · Esc back · Alt+A access"
                ),
                (false, false, true) => tr!(
                    "↑↓ выбор · Enter · Esc назад · PgUp/PgDn текст",
                    "↑↓ select · Enter · Esc back · PgUp/PgDn scroll"
                ),
                (false, false, false) => tr!(
                    "↑↓ выбор · Enter · Esc назад",
                    "↑↓ select · Enter · Esc back"
                ),
            };
            let panel = self.draw_panel(title, footer, &lines, 0, None)?;
            match self.read_panel_event(&panel)? {
                Event::Key(key) if key.kind != KeyEventKind::Release => {
                    let key = normalize_key(key);
                    let dismiss = if in_turn {
                        ReviewOutcome::StopTurn
                    } else {
                        ReviewOutcome::DeclineStep
                    };
                    match key.code {
                        KeyCode::Enter => return Ok(choices[selected].0),
                        KeyCode::Up if key.modifiers.contains(KeyModifiers::SHIFT) => {
                            scroll = scroll.saturating_sub(3);
                        }
                        KeyCode::Down if key.modifiers.contains(KeyModifiers::SHIFT) => {
                            scroll = (scroll + 3).min(body_lines.len().saturating_sub(body_cap));
                        }
                        KeyCode::Up | KeyCode::BackTab => {
                            selected = (selected + btn_count - 1) % btn_count;
                        }
                        KeyCode::Down | KeyCode::Tab => {
                            selected = (selected + 1) % btn_count;
                        }
                        KeyCode::Char(c @ '1'..='4')
                            if !key.modifiers.contains(KeyModifiers::CONTROL) =>
                        {
                            let idx = (c as u8 - b'1') as usize;
                            if idx < btn_count {
                                return Ok(choices[idx].0);
                            }
                        }
                        KeyCode::F(6) if permissions_shortcut => {
                            // Changing Access mode never approves this pending operation.
                            self.access_menu()?;
                        }
                        KeyCode::Char('a' | 'A' | 'ф' | 'Ф')
                            if permissions_shortcut && key.modifiers == KeyModifiers::ALT =>
                        {
                            self.access_menu()?;
                        }
                        KeyCode::Esc => return Ok(dismiss),
                        KeyCode::Char('c') if key.modifiers == KeyModifiers::CONTROL => {
                            return Ok(dismiss);
                        }
                        KeyCode::PageUp => scroll = scroll.saturating_sub(10),
                        KeyCode::PageDown => {
                            scroll = (scroll + 10).min(body_lines.len().saturating_sub(body_cap));
                        }
                        KeyCode::Home => scroll = 0,
                        KeyCode::End => scroll = body_lines.len().saturating_sub(body_cap),
                        _ => {}
                    }
                }
                Event::Mouse(mouse) => match mouse.kind {
                    MouseEventKind::Moved => {
                        self.update_panel_hover(&panel, mouse.column, mouse.row);
                    }
                    MouseEventKind::ScrollUp => scroll = scroll.saturating_sub(3),
                    MouseEventKind::ScrollDown => {
                        scroll = (scroll + 3).min(body_lines.len().saturating_sub(body_cap));
                    }
                    MouseEventKind::Down(MouseButton::Left) => {
                        if let PanelTarget::Row(row) = click.down(&panel, mouse.column, mouse.row)
                            && row >= first_btn_row
                            && row < first_btn_row + btn_count
                        {
                            selected = row - first_btn_row;
                        }
                    }
                    MouseEventKind::Drag(MouseButton::Left) => {
                        click.drag(&panel, mouse.column, mouse.row);
                    }
                    MouseEventKind::Up(MouseButton::Left) => {
                        let dismiss = if in_turn {
                            ReviewOutcome::StopTurn
                        } else {
                            ReviewOutcome::DeclineStep
                        };
                        match click.up(&panel, mouse.column, mouse.row) {
                            Some(PanelTarget::Row(row))
                                if row >= first_btn_row && row < first_btn_row + btn_count =>
                            {
                                return Ok(choices[row - first_btn_row].0);
                            }
                            Some(PanelTarget::Close) => return Ok(dismiss),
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

    /// The `/skills` browser: list with sources, Enter opens the instruction
    /// body, Esc goes back to the list.
    pub fn skills(&mut self, catalog: &super::skills::Catalog) -> Result<()> {
        if catalog.is_empty() {
            return self.overlay(
                tr!("Скиллы", "Skills"),
                vec![
                    Line::of(
                        tr!("Скиллов не найдено.", "No skills found."),
                        Style::fg(render::FG),
                    ),
                    Line::new(),
                    Line::of(
                        tr!(
                            "Проект: .karrycode/skills · пользователь: ~/.karrycode/skills",
                            "Project: .karrycode/skills · user: ~/.karrycode/skills"
                        ),
                        Style::dim(),
                    ),
                    Line::of(
                        tr!(
                            "Также читаются ~/.agents/skills, ~/.claude/skills и ~/.codex/skills.",
                            "Also reads ~/.agents/skills, ~/.claude/skills and ~/.codex/skills."
                        ),
                        Style::dim(),
                    ),
                ],
            );
        }
        let mut selected = 0usize;
        let mut scroll = 0usize;
        let mut preview: Option<usize> = None;
        let mut preview_scroll = 0usize;
        let mut click = PanelClick::default();
        loop {
            if let Some(index) = preview {
                let Some(skill) = catalog.get(index) else {
                    preview = None;
                    continue;
                };
                let body = match super::skills::body(skill) {
                    Ok(body) => body,
                    Err(error) => error.to_string(),
                };
                let width = self.panel_inner_width()?;
                let mut lines = Vec::new();
                for paragraph in body.lines() {
                    if paragraph.trim().is_empty() {
                        lines.push(Line::new());
                        continue;
                    }
                    let mut line = Line::new();
                    line.push(paragraph, Style::fg(render::FG));
                    lines.extend(render::wrap(&line, width));
                }
                let panel = self.draw_panel(
                    &trf!("Скилл: {}", "Skill: {}", skill.name),
                    tr!(
                        "↑↓ · PgUp/PgDn — прокрутка · Esc — назад",
                        "↑↓ · PgUp/PgDn — scroll · Esc — back"
                    ),
                    &lines,
                    preview_scroll,
                    None,
                )?;
                match self.read_panel_event(&panel)? {
                    Event::Key(key) if key.kind != KeyEventKind::Release => {
                        let key = normalize_key(key);
                        match key.code {
                            KeyCode::Esc => preview = None,
                            KeyCode::Up => preview_scroll = preview_scroll.saturating_sub(1),
                            KeyCode::Down => preview_scroll = preview_scroll.saturating_add(1),
                            KeyCode::PageUp => preview_scroll = preview_scroll.saturating_sub(10),
                            KeyCode::PageDown => preview_scroll = preview_scroll.saturating_add(10),
                            KeyCode::Home => preview_scroll = 0,
                            KeyCode::End => {
                                preview_scroll = lines.len().saturating_sub(panel.visible)
                            }
                            KeyCode::Char('c') if key.modifiers == KeyModifiers::CONTROL => {
                                return Ok(());
                            }
                            _ => {}
                        }
                    }
                    Event::Mouse(mouse) => match mouse.kind {
                        MouseEventKind::Moved => {
                            self.update_panel_hover(&panel, mouse.column, mouse.row);
                        }
                        MouseEventKind::ScrollUp => {
                            preview_scroll = preview_scroll.saturating_sub(3);
                        }
                        MouseEventKind::ScrollDown => {
                            preview_scroll =
                                (preview_scroll + 3).min(lines.len().saturating_sub(panel.visible));
                        }
                        MouseEventKind::Down(MouseButton::Left) => {
                            let _ = click.down(&panel, mouse.column, mouse.row);
                        }
                        MouseEventKind::Drag(MouseButton::Left) => {
                            click.drag(&panel, mouse.column, mouse.row);
                        }
                        MouseEventKind::Up(MouseButton::Left) => {
                            if matches!(
                                click.up(&panel, mouse.column, mouse.row),
                                Some(PanelTarget::Close | PanelTarget::Outside)
                            ) {
                                preview = None;
                            }
                        }
                        _ => {}
                    },
                    Event::Resize(_, _) => click.invalidate(),
                    _ => {}
                }
                continue;
            }
            let mut lines = Vec::new();
            for (index, skill) in catalog.skills.iter().enumerate() {
                let is_selected = index == selected;
                let mut row = Line::new();
                if is_selected {
                    row.push(" › ", Style::brand().with_bg(render::CHIP_BG).bold());
                    row.push(
                        skill.name.clone(),
                        Style::brand().with_bg(render::CHIP_BG).bold(),
                    );
                    row.push("  ", Style::plain().with_bg(render::CHIP_BG));
                    row.push(skill.source.label(), Style::dim().with_bg(render::CHIP_BG));
                } else {
                    row.push("   ", Style::plain());
                    row.push(skill.name.clone(), Style::fg(render::FG));
                    row.push("  ", Style::plain());
                    row.push(skill.source.label(), Style::dim());
                }
                lines.push(row);
                let description = if skill.description.is_empty() {
                    tr!("без описания", "no description").to_owned()
                } else {
                    skill.description.clone()
                };
                let mut detail = Line::new();
                detail.push("   ", Style::plain());
                detail.push(description, Style::dim());
                lines.push(detail);
                lines.push(Line::new());
            }
            let visible = self.panel_visible_cap()?;
            let row = selected * 3;
            if row < scroll {
                scroll = row;
            }
            if row + 1 >= scroll + visible {
                scroll = (row + 1).saturating_sub(visible.saturating_sub(1));
            }
            let panel = self.draw_panel(
                &trf!("Скиллы · {}", "Skills · {}", catalog.skills.len()),
                tr!(
                    "↑↓ — выбор · Enter — инструкции · Esc — закрыть",
                    "↑↓ — select · Enter — instructions · Esc — close"
                ),
                &lines,
                scroll,
                None,
            )?;
            scroll = scroll.min(lines.len().saturating_sub(panel.visible));
            match self.read_panel_event(&panel)? {
                Event::Key(key) if key.kind != KeyEventKind::Release => {
                    let key = normalize_key(key);
                    match key.code {
                        KeyCode::Up => selected = selected.saturating_sub(1),
                        KeyCode::Down => selected = (selected + 1).min(catalog.skills.len() - 1),
                        KeyCode::Home => selected = 0,
                        KeyCode::End => selected = catalog.skills.len() - 1,
                        KeyCode::PageUp => selected = selected.saturating_sub(10),
                        KeyCode::PageDown => {
                            selected = (selected + 10).min(catalog.skills.len() - 1)
                        }
                        KeyCode::Enter => {
                            preview = Some(selected);
                            preview_scroll = 0;
                        }
                        KeyCode::Esc | KeyCode::Char('q') => return Ok(()),
                        KeyCode::Char('c') if key.modifiers == KeyModifiers::CONTROL => {
                            return Ok(());
                        }
                        _ => {}
                    }
                }
                Event::Mouse(mouse) => match mouse.kind {
                    MouseEventKind::Moved => {
                        self.update_panel_hover(&panel, mouse.column, mouse.row);
                    }
                    MouseEventKind::ScrollUp => selected = selected.saturating_sub(1),
                    MouseEventKind::ScrollDown => {
                        selected = (selected + 1).min(catalog.skills.len() - 1);
                    }
                    MouseEventKind::Down(MouseButton::Left) => {
                        if let PanelTarget::Row(hit_row) =
                            click.down(&panel, mouse.column, mouse.row)
                        {
                            let idx = hit_row / 3;
                            if idx < catalog.skills.len() {
                                selected = idx;
                            }
                        }
                    }
                    MouseEventKind::Drag(MouseButton::Left) => {
                        click.drag(&panel, mouse.column, mouse.row);
                    }
                    MouseEventKind::Up(MouseButton::Left) => {
                        match click.up(&panel, mouse.column, mouse.row) {
                            Some(PanelTarget::Row(hit_row)) => {
                                let idx = hit_row / 3;
                                if idx < catalog.skills.len() {
                                    selected = idx;
                                    preview = Some(idx);
                                    preview_scroll = 0;
                                }
                            }
                            Some(PanelTarget::Close | PanelTarget::Outside) => return Ok(()),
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

    /// `/mcp`: server states, tool lists and import from other CLIs.
    pub fn mcp(
        &mut self,
        servers: &[super::mcp::ServerStatus],
        tools: &[super::mcp::ToolInfo],
        candidates: &[super::mcp::Candidate],
    ) -> Result<McpAction> {
        #[derive(Clone, Copy)]
        enum Mode {
            Servers,
            Tools(usize),
            Import,
        }
        let mut mode = Mode::Servers;
        let mut selected = 0usize;
        let mut scroll = 0usize;
        let mut checked: Vec<bool> = candidates.iter().map(|item| item.enabled).collect();
        let mut error: Option<String> = None;
        let mut click = PanelClick::default();
        loop {
            let (title, footer, body) = match mode {
                Mode::Servers => {
                    let mut lines = Vec::new();
                    if servers.is_empty() {
                        lines.push(Line::of(
                            tr!("  MCP-серверов нет.", "  No MCP servers."),
                            Style::fg(render::FG),
                        ));
                        lines.push(Line::of(
                            tr!(
                                "  i — импортировать из Claude Code, Codex или OpenCode.",
                                "  i — import from Claude Code, Codex or OpenCode."
                            ),
                            Style::dim(),
                        ));
                    }
                    for (index, server) in servers.iter().enumerate() {
                        let is_selected = index == selected;
                        let mut row = Line::new();
                        let bg_opt = is_selected.then_some(render::CHIP_BG);
                        let with_bg = |s: Style| match bg_opt {
                            Some(bg) => s.with_bg(bg),
                            None => s,
                        };
                        row.push(
                            if is_selected { " › " } else { "   " },
                            with_bg(if is_selected {
                                Style::brand().bold()
                            } else {
                                Style::plain()
                            }),
                        );
                        row.push(
                            if server.running { "●" } else { "○" },
                            with_bg(if server.running {
                                Style::brand()
                            } else {
                                Style::dim()
                            }),
                        );
                        row.push(" ", with_bg(Style::plain()));
                        row.push(
                            server.name.clone(),
                            with_bg(if is_selected {
                                Style::brand().bold()
                            } else {
                                Style::fg(render::FG)
                            }),
                        );
                        row.push("  ", with_bg(Style::plain()));
                        let detail = if server.running {
                            trf!("{} инстр.", "{} tools", server.tools)
                        } else if server.pending.is_some() {
                            tr!("требуется согласие", "approval required").to_owned()
                        } else if let Some(error) = &server.error {
                            trf!("ошибка: {}", "error: {}", error)
                        } else {
                            tr!("выключен", "disabled").to_owned()
                        };
                        row.push(
                            detail,
                            with_bg(if server.error.is_some() {
                                Style::fg(render::WARN)
                            } else {
                                Style::dim()
                            }),
                        );
                        row.push("  ", with_bg(Style::plain()));
                        row.push(server.source.clone(), with_bg(Style::dim()));
                        lines.push(row);
                    }
                    if let Some(error) = &error {
                        lines.push(Line::new());
                        lines.push(Line::of(format!("! {error}"), Style::fg(render::WARN)));
                    }
                    (
                        tr!("MCP-серверы", "MCP servers"),
                        tr!(
                            "Enter — открыть · r — перезапуск · i — импорт · Esc — закрыть",
                            "Enter — open · r — restart · i — import · Esc — close"
                        ),
                        lines,
                    )
                }
                Mode::Tools(index) => {
                    let server = servers.get(index);
                    let mut lines = Vec::new();
                    if let Some(server) = server {
                        let matching: Vec<_> = tools
                            .iter()
                            .filter(|tool| server.running && tool.server == server.name)
                            .collect();
                        if matching.is_empty() {
                            lines.push(Line::of(
                                tr!(
                                    "  У сервера нет доступных инструментов.",
                                    "  The server exposes no tools."
                                ),
                                Style::dim(),
                            ));
                        }
                        for tool in matching {
                            let mut row = Line::new();
                            row.push("  ", Style::plain());
                            row.push(tool.name.clone(), Style::brand());
                            row.push("  ", Style::plain());
                            row.push(tool.description.clone(), Style::dim());
                            lines.push(row);
                            lines.push(Line::new());
                        }
                    }
                    (
                        tr!("Инструменты MCP", "MCP tools"),
                        tr!(
                            "↑↓ · PgUp/PgDn — прокрутка · Esc — назад",
                            "↑↓ · PgUp/PgDn — scroll · Esc — back"
                        ),
                        lines,
                    )
                }
                Mode::Import => {
                    let mut lines = Vec::new();
                    if candidates.is_empty() {
                        lines.push(Line::of(
                            tr!(
                                "  Новых серверов в конфигах Claude Code, Codex и OpenCode нет.",
                                "  No new servers in the Claude Code, Codex or OpenCode configs."
                            ),
                            Style::dim(),
                        ));
                    }
                    for (index, candidate) in candidates.iter().enumerate() {
                        let is_selected = index == selected;
                        let bg_opt = is_selected.then_some(render::CHIP_BG);
                        let with_bg = |s: Style| match bg_opt {
                            Some(bg) => s.with_bg(bg),
                            None => s,
                        };
                        let mut row = Line::new();
                        row.push(
                            if is_selected { " › " } else { "   " },
                            with_bg(if is_selected {
                                Style::brand().bold()
                            } else {
                                Style::plain()
                            }),
                        );
                        row.push(
                            if checked.get(index).copied().unwrap_or(false) {
                                "[x] "
                            } else {
                                "[ ] "
                            },
                            with_bg(Style::brand()),
                        );
                        row.push(
                            candidate.name.clone(),
                            with_bg(if is_selected {
                                Style::brand().bold()
                            } else {
                                Style::fg(render::FG)
                            }),
                        );
                        row.push("  ", with_bg(Style::plain()));
                        row.push(candidate.source.clone(), with_bg(Style::dim()));
                        lines.push(row);
                        let mut command = Line::new();
                        command.push("       ", Style::plain());
                        command.push(candidate.command.clone(), Style::dim());
                        for argument in &candidate.args {
                            command.push(" ", Style::dim());
                            command.push(argument.clone(), Style::dim());
                        }
                        lines.push(command);
                        lines.push(Line::new());
                    }
                    if let Some(error) = &error {
                        lines.push(Line::of(format!("! {error}"), Style::fg(render::WARN)));
                    }
                    (
                        tr!("Импорт MCP", "MCP import"),
                        tr!(
                            "Space — отметить · a — все · Enter — импортировать · Esc — назад",
                            "Space — toggle · a — all · Enter — import · Esc — back"
                        ),
                        lines,
                    )
                }
            };
            if matches!(mode, Mode::Servers) {
                selected = selected.min(servers.len().saturating_sub(1));
                let visible = self.panel_visible_cap()?;
                scroll = scroll.clamp(selected.saturating_add(1).saturating_sub(visible), selected);
            }
            let panel = self.draw_panel(title, footer, &body, scroll, None)?;
            match self.read_panel_event(&panel)? {
                Event::Key(key) if key.kind != KeyEventKind::Release => {
                    let key = normalize_key(key);
                    match mode {
                        Mode::Servers => match key.code {
                            KeyCode::Up => selected = selected.saturating_sub(1),
                            KeyCode::Down => {
                                selected = (selected + 1).min(servers.len().saturating_sub(1))
                            }
                            KeyCode::Home => selected = 0,
                            KeyCode::End => selected = servers.len().saturating_sub(1),
                            KeyCode::Enter => {
                                if let Some(server) = servers.get(selected) {
                                    if let Some(pending) = server.pending {
                                        return Ok(McpAction::Approve(pending));
                                    }
                                    mode = Mode::Tools(selected);
                                    scroll = 0;
                                }
                            }
                            KeyCode::Char('r') | KeyCode::Char('р') | KeyCode::Char('к') => {
                                return Ok(McpAction::Restart);
                            }
                            KeyCode::Char('i') | KeyCode::Char('и') | KeyCode::Char('ш') => {
                                error = None;
                                checked = candidates.iter().map(|item| item.enabled).collect();
                                selected = 0;
                                scroll = 0;
                                mode = Mode::Import;
                            }
                            KeyCode::Esc | KeyCode::Char('q') => return Ok(McpAction::Close),
                            KeyCode::Char('c') if key.modifiers == KeyModifiers::CONTROL => {
                                return Ok(McpAction::Close);
                            }
                            _ => {}
                        },
                        Mode::Tools(_) => match key.code {
                            KeyCode::Esc => mode = Mode::Servers,
                            KeyCode::Up => scroll = scroll.saturating_sub(1),
                            KeyCode::Down => scroll = scroll.saturating_add(1),
                            KeyCode::PageUp => scroll = scroll.saturating_sub(10),
                            KeyCode::PageDown => scroll = scroll.saturating_add(10),
                            KeyCode::Home => scroll = 0,
                            KeyCode::End => scroll = body.len(),
                            KeyCode::Char('q') => return Ok(McpAction::Close),
                            KeyCode::Char('c') if key.modifiers == KeyModifiers::CONTROL => {
                                return Ok(McpAction::Close);
                            }
                            _ => {}
                        },
                        Mode::Import => match key.code {
                            KeyCode::Esc => mode = Mode::Servers,
                            KeyCode::Up => selected = selected.saturating_sub(1),
                            KeyCode::Down => {
                                selected = (selected + 1).min(candidates.len().saturating_sub(1))
                            }
                            KeyCode::Char(' ') if !candidates.is_empty() => {
                                if let Some(value) = checked.get_mut(selected) {
                                    *value = !*value;
                                }
                            }
                            KeyCode::Char('a') | KeyCode::Char('а') | KeyCode::Char('ф') => {
                                let all = checked.iter().all(|value| *value);
                                checked.iter_mut().for_each(|value| *value = !all);
                            }
                            KeyCode::Enter => {
                                let chosen: Vec<usize> = checked
                                    .iter()
                                    .enumerate()
                                    .filter_map(|(index, value)| value.then_some(index))
                                    .collect();
                                if chosen.is_empty() {
                                    error = Some(
                                        tr!(
                                            "Отметь хотя бы один сервер",
                                            "Select at least one server"
                                        )
                                        .to_owned(),
                                    );
                                } else {
                                    return Ok(McpAction::Import(chosen));
                                }
                            }
                            KeyCode::Char('c') if key.modifiers == KeyModifiers::CONTROL => {
                                return Ok(McpAction::Close);
                            }
                            _ => {}
                        },
                    }
                }
                Event::Mouse(mouse) => match mouse.kind {
                    MouseEventKind::Moved => {
                        self.update_panel_hover(&panel, mouse.column, mouse.row);
                    }
                    MouseEventKind::ScrollUp => match mode {
                        Mode::Servers => selected = selected.saturating_sub(1),
                        Mode::Tools(_) => scroll = scroll.saturating_sub(3),
                        Mode::Import => selected = selected.saturating_sub(1),
                    },
                    MouseEventKind::ScrollDown => match mode {
                        Mode::Servers => {
                            selected = (selected + 1).min(servers.len().saturating_sub(1));
                        }
                        Mode::Tools(_) => {
                            scroll = (scroll + 3).min(body.len().saturating_sub(panel.visible));
                        }
                        Mode::Import => {
                            selected = (selected + 1).min(candidates.len().saturating_sub(1));
                        }
                    },
                    MouseEventKind::Down(MouseButton::Left) => {
                        if let PanelTarget::Row(row) = click.down(&panel, mouse.column, mouse.row) {
                            match mode {
                                Mode::Servers if row < servers.len() => selected = row,
                                Mode::Import if row / 3 < candidates.len() => selected = row / 3,
                                _ => {}
                            }
                        }
                    }
                    MouseEventKind::Drag(MouseButton::Left) => {
                        click.drag(&panel, mouse.column, mouse.row);
                    }
                    MouseEventKind::Up(MouseButton::Left) => {
                        match click.up(&panel, mouse.column, mouse.row) {
                            Some(PanelTarget::Close | PanelTarget::Outside) => match mode {
                                Mode::Servers => return Ok(McpAction::Close),
                                Mode::Tools(_) | Mode::Import => {
                                    mode = Mode::Servers;
                                    scroll = 0;
                                }
                            },
                            Some(PanelTarget::Row(row)) => match mode {
                                Mode::Servers => {
                                    if let Some(server) = servers.get(row) {
                                        selected = row;
                                        if let Some(pending) = server.pending {
                                            return Ok(McpAction::Approve(pending));
                                        }
                                        mode = Mode::Tools(row);
                                        scroll = 0;
                                    }
                                }
                                Mode::Import => {
                                    let idx = row / 3;
                                    if let Some(value) = checked.get_mut(idx) {
                                        selected = idx;
                                        *value = !*value;
                                    }
                                }
                                Mode::Tools(_) => {}
                            },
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
}

impl Drop for Screen {
    fn drop(&mut self) {
        let _ = self.leave();
    }
}

impl Screen {
    fn leave(&mut self) -> io::Result<()> {
        if self.headless.is_some() {
            return Ok(());
        }
        #[cfg(unix)]
        if self.enhanced_keys {
            let _ = execute!(io::stdout(), crossterm::event::PopKeyboardEnhancementFlags);
        }
        TERMINAL_ACTIVE.store(false, std::sync::atomic::Ordering::SeqCst);
        let display = execute!(
            io::stdout(),
            DisableMouseCapture,
            event::DisableFocusChange,
            DisableBracketedPaste,
            SetAttribute(Attribute::Reset),
            ResetColor,
            LeaveAlternateScreen,
            Show
        );
        display.and(terminal::disable_raw_mode())
    }
}

static TERMINAL_ACTIVE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static PANIC_HOOK_INSTALLED: std::sync::Once = std::sync::Once::new();

fn restore_terminal() {
    #[cfg(unix)]
    let _ = execute!(io::stdout(), crossterm::event::PopKeyboardEnhancementFlags);
    let _ = execute!(
        io::stdout(),
        DisableMouseCapture,
        event::DisableFocusChange,
        DisableBracketedPaste,
        SetAttribute(Attribute::Reset),
        ResetColor,
        LeaveAlternateScreen,
        Show
    );
    let _ = terminal::disable_raw_mode();
}

fn install_terminal_panic_hook() {
    PANIC_HOOK_INSTALLED.call_once(|| {
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            if TERMINAL_ACTIVE.swap(false, std::sync::atomic::Ordering::SeqCst) {
                restore_terminal();
            }
            previous(info);
        }));
    });
}

fn enter() -> io::Result<()> {
    TERMINAL_ACTIVE.store(true, std::sync::atomic::Ordering::SeqCst);
    execute!(
        io::stdout(),
        EnterAlternateScreen,
        Hide,
        event::EnableFocusChange,
        EnableBracketedPaste,
        EnableMouseCapture
    )
}

fn ignored_event(event: &Event) -> bool {
    matches!(
        event,
        Event::Key(KeyEvent {
            kind: KeyEventKind::Release,
            ..
        })
    )
}

/// Returns true when pasted clipboard text looks like a single-line image URL or filename
/// commonly placed alongside a PNG/DIB image by browsers, Telegram, or Discord.
#[cfg_attr(not(windows), allow(dead_code))]
fn is_mixed_clipboard_image_text(text: &str) -> bool {
    let trimmed = text.trim();
    if trimmed.is_empty() || trimmed.contains('\n') || trimmed.contains('\r') {
        return false;
    }
    let unquoted = trimmed
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .or_else(|| {
            trimmed
                .strip_prefix('\'')
                .and_then(|s| s.strip_suffix('\''))
        })
        .unwrap_or(trimmed);
    let lower = unquoted.to_ascii_lowercase();
    if lower.starts_with("http://")
        || lower.starts_with("https://")
        || lower.starts_with("file://")
        || lower.starts_with("data:image/")
    {
        return !lower.contains(' ');
    }
    let clean = lower.split(['?', '#']).next().unwrap_or(&lower);
    [
        ".png", ".jpg", ".jpeg", ".webp", ".gif", ".bmp", ".avif", ".ico",
    ]
    .iter()
    .any(|ext| clean.ends_with(ext))
}

/// Recognizes Ctrl+V (or Ctrl+Shift+V) and Shift+Insert after layout normalization,
/// excluding AltGr / Alt chords so European layouts never trigger accidental pastes.
#[cfg_attr(not(windows), allow(dead_code))]
fn is_paste_key_event(key: KeyEvent) -> bool {
    let key = normalize_key(key);
    (key.code == KeyCode::Char('v')
        && key.modifiers.contains(KeyModifiers::CONTROL)
        && !key.modifiers.contains(KeyModifiers::ALT))
        || (key.code == KeyCode::Insert && key.modifiers == KeyModifiers::SHIFT)
}

/// Composer paste keys also accept Alt+V / Alt+М, which bypasses Windows Terminal's default
/// Ctrl+V interception when the clipboard holds only an image and no text.
#[cfg_attr(not(windows), allow(dead_code))]
fn is_composer_paste_key(key: KeyEvent) -> bool {
    is_paste_key_event(key)
        || (matches!(key.code, KeyCode::Char('v' | 'V' | 'м' | 'М'))
            && key.modifiers == KeyModifiers::ALT)
}

#[cfg_attr(not(windows), allow(dead_code))]
fn is_paste_key(event: &Event) -> bool {
    let Event::Key(key) = event else {
        return false;
    };
    is_paste_key_event(*key)
}

#[cfg_attr(not(windows), allow(dead_code))]
#[derive(Clone, Debug)]
struct ActiveClipPaste {
    normalized: String,
    offset: usize,
    updated: Instant,
}

#[cfg(windows)]
thread_local! {
    static PENDING_EVENTS: std::cell::RefCell<std::collections::VecDeque<Event>> =
        const { std::cell::RefCell::new(std::collections::VecDeque::new()) };
    static ACTIVE_CLIP_PASTE: std::cell::RefCell<Option<ActiveClipPaste>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg_attr(not(windows), allow(dead_code))]
fn is_benign_interleaved_event(ev: &Event) -> bool {
    matches!(
        ev,
        Event::Mouse(_) | Event::FocusGained | Event::FocusLost | Event::Resize(_, _)
    )
}

#[cfg_attr(not(windows), allow(dead_code))]
fn match_continuation_offset(clip: &str, offset: usize, chunk: &str) -> Option<usize> {
    if chunk.is_empty() || offset >= clip.len() || !clip.is_char_boundary(offset) {
        return None;
    }
    let tail = &clip[offset..];
    if tail.starts_with(chunk) {
        return Some(offset + chunk.len());
    }
    // Allow a small forward skip (<= 256 bytes) if the terminal dropped/normalized a
    // stray control char between chunks.
    let mut window_end = (offset + 256).min(clip.len());
    while window_end < clip.len() && !clip.is_char_boundary(window_end) {
        window_end += 1;
    }
    let search_end = (window_end + chunk.len()).min(clip.len());
    let mut bounded_end = search_end;
    while bounded_end < clip.len() && !clip.is_char_boundary(bounded_end) {
        bounded_end += 1;
    }
    let rel = clip[offset..bounded_end].find(chunk)?;
    if rel <= 256 {
        Some(offset + rel + chunk.len())
    } else {
        None
    }
}

fn poll_terminal_event(timeout: Duration) -> io::Result<bool> {
    #[cfg(windows)]
    {
        wt_paste::note_paste_chord();
        if PENDING_EVENTS.with_borrow(|q| !q.is_empty()) {
            return Ok(true);
        }
    }
    event::poll(timeout)
}

#[cfg_attr(not(windows), allow(dead_code))]
fn paste_body_char(event: &Event) -> Option<char> {
    let Event::Key(key) = event else {
        return None;
    };
    if key.kind == KeyEventKind::Release {
        return None;
    }
    match key.code {
        KeyCode::Char(ch)
            if !ch.is_control()
                && (key.modifiers == KeyModifiers::NONE
                    || key.modifiers == KeyModifiers::SHIFT) =>
        {
            Some(ch)
        }
        KeyCode::Tab if key.modifiers == KeyModifiers::NONE => Some('\t'),
        KeyCode::Enter if key.modifiers == KeyModifiers::NONE => Some('\n'),
        _ => None,
    }
}

#[cfg_attr(not(windows), allow(dead_code))]
fn normalize_clipboard_match(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                out.push('\n');
            }
            '\n' => out.push('\n'),
            '\t' => out.push('\t'),
            other if !other.is_control() => out.push(other),
            _ => {}
        }
    }
    out
}

/// Classifies a buffered burst of Win32 key events as a pasted string (`Some((text, expected_len))`)
/// vs normal typing (`None`). On Windows, `crossterm` reads Win32 `INPUT_RECORD`s and never produces
/// `Event::Paste`, so Windows Terminal / Conhost pastes arrive as raw key events — often split across
/// multiple ConPTY chunks — where `\r`/`\n` becomes `KeyCode::Enter`.
#[cfg(test)]
fn classify_windows_paste_burst(
    burst: &[Event],
    chord_recent: bool,
    clipboard: impl FnOnce() -> Option<String>,
) -> Option<(String, Option<usize>)> {
    classify_windows_paste_burst_with_active(burst, chord_recent, None, clipboard).map(
        |(text, clip_state)| {
            let expected = clip_state.and_then(|s| {
                (s.normalized.len() > text.len() || s.offset == s.normalized.len())
                    .then_some(s.normalized.len())
            });
            (text, expected)
        },
    )
}

#[cfg_attr(not(windows), allow(dead_code))]
fn classify_windows_paste_burst_with_active(
    burst: &[Event],
    chord_recent: bool,
    active: Option<&ActiveClipPaste>,
    clipboard: impl FnOnce() -> Option<String>,
) -> Option<(String, Option<ActiveClipPaste>)> {
    if burst.is_empty() {
        return None;
    }
    let mut text = String::with_capacity(burst.len());
    let mut has_enter = false;
    let mut chars_after_enter = false;
    for ev in burst {
        let ch = paste_body_char(ev)?;
        if has_enter {
            chars_after_enter = true;
        }
        if ch == '\n' {
            has_enter = true;
        }
        text.push(ch);
    }

    // 0. Continuation of an active multi-chunk clipboard paste: matches the next offset
    //    inside the normalized clipboard even for single-char or no-newline chunks (e.g. `,`
    //    or `frequency filtering, `) that previously leaked as raw keys between paste chips.
    if let Some(state) = active
        && state.updated.elapsed() <= Duration::from_millis(800)
        && state.offset < state.normalized.len()
        && let Some(end_offset) = match_continuation_offset(&state.normalized, state.offset, &text)
    {
        return Some((
            text,
            Some(ActiveClipPaste {
                normalized: state.normalized.clone(),
                offset: end_offset,
                updated: Instant::now(),
            }),
        ));
    }

    // 1. Multi-line buffered burst (e.g. `line1\rline2` or `\r\r`): always a paste.
    //    Still inspect the clipboard so the stitch loop knows the full expected length
    //    and can track continuation offsets if ConPTY stalls mid-paste.
    if chars_after_enter {
        let state = clipboard().and_then(|raw| {
            let clip = normalize_clipboard_match(&raw);
            if clip.is_empty() {
                return None;
            }
            if clip.starts_with(&text) {
                Some(ActiveClipPaste {
                    offset: text.len(),
                    normalized: clip,
                    updated: Instant::now(),
                })
            } else {
                clip.find(&text).map(|pos| ActiveClipPaste {
                    offset: pos + text.len(),
                    normalized: clip,
                    updated: Instant::now(),
                })
            }
        });
        return Some((text, state));
    }

    // 2. Active Ctrl+V / Shift+Insert paste chord with 2+ buffered chars: paste.
    if chord_recent && burst.len() >= 2 {
        let state = clipboard()
            .map(|c| normalize_clipboard_match(&c))
            .filter(|c| c.starts_with(&text) && c.len() > text.len())
            .map(|clip| ActiveClipPaste {
                offset: text.len(),
                normalized: clip,
                updated: Instant::now(),
            });
        return Some((text, state));
    }

    // 3. Clipboard prefix/match check:
    //    - First chunk of a large/multi-line Windows Terminal paste before its first `\r`
    //      (e.g. "Create a highly realistic, " followed milliseconds later by 200+ lines).
    //    - Standalone trailing Enter right after Ctrl+V, or burst ending in Enter matching
    //      clipboard text containing a newline (catches `"line\r\n"` & right-click paste
    //      without breaking normal Enter or ConPTY `send("hello\r")` tests).
    let check_clipboard = burst.len() >= 3 || (has_enter && (burst.len() >= 2 || chord_recent));
    if check_clipboard && let Some(raw_clip) = clipboard() {
        let clip = normalize_clipboard_match(&raw_clip);
        if !has_enter {
            if !clip.is_empty()
                && clip.starts_with(&text)
                && (clip.len() > text.len() || clip.contains('\n') || clip.len() >= 32)
            {
                return Some((
                    text.clone(),
                    Some(ActiveClipPaste {
                        offset: text.len(),
                        normalized: clip,
                        updated: Instant::now(),
                    }),
                ));
            }
        } else if clip.contains('\n') {
            if burst.len() == 1 {
                return Some((text, None));
            }
            let trimmed_clip = clip.trim_end_matches('\n');
            let trimmed_text = text.trim_end_matches('\n');
            if clip == text
                || clip.starts_with(&text)
                || (!trimmed_text.is_empty() && trimmed_clip == trimmed_text)
            {
                let offset = text.len().min(clip.len());
                return Some((
                    text,
                    Some(ActiveClipPaste {
                        offset,
                        normalized: clip,
                        updated: Instant::now(),
                    }),
                ));
            }
        }
    }
    None
}

#[cfg(windows)]
fn is_non_esc_release(ev: &Event) -> bool {
    matches!(
        ev,
        Event::Key(KeyEvent {
            kind: KeyEventKind::Release,
            code,
            ..
        }) if *code != KeyCode::Esc
    )
}

#[cfg(windows)]
fn read_terminal_event() -> io::Result<Event> {
    if let Some(queued) = PENDING_EVENTS.with_borrow_mut(|q| q.pop_front()) {
        wt_paste::track(&queued);
        return Ok(queued);
    }
    wt_paste::note_paste_chord();
    let first = event::read()?;
    wt_paste::track(&first);
    let chord_recent = wt_paste::paste_chord_recent(Duration::from_millis(140));

    // Handle leaked raw VT bracketed-paste sequences (`ESC [ 2 0 0 ~ ... ESC [ 2 0 1 ~`).
    if matches!(
        first,
        Event::Key(KeyEvent {
            code: KeyCode::Esc,
            modifiers: KeyModifiers::NONE,
            kind,
            ..
        }) if kind != KeyEventKind::Release
    ) && event::poll(Duration::ZERO)?
    {
        const START_SEQ: [char; 5] = ['[', '2', '0', '0', '~'];
        let mut peeked = Vec::new();
        let mut matched = 0usize;
        while matched < START_SEQ.len() && event::poll(Duration::ZERO)? {
            let ev = event::read()?;
            wt_paste::track(&ev);
            if is_non_esc_release(&ev) {
                continue;
            }
            if paste_body_char(&ev) == Some(START_SEQ[matched]) {
                matched += 1;
                peeked.push(ev);
            } else {
                peeked.push(ev);
                break;
            }
        }
        if matched == START_SEQ.len() {
            let cap = super::draft::MESSAGE_LIMIT + 1;
            let mut body = String::new();
            let mut trailing = Vec::new();
            let mut esc_tail = String::new();
            let mut in_esc = false;
            let mut drained = 0usize;
            let hard_deadline = Instant::now() + Duration::from_secs(15);
            // Drain all the way to `ESC[201~` (even past MESSAGE_LIMIT) so excess pasted text
            // never leaks back into the event loop as stray `KeyCode::Enter` submissions.
            // Benign interleaved mouse/focus/resize events are buffered without cutting paste.
            while drained < 4 * 1024 * 1024
                && Instant::now() < hard_deadline
                && event::poll(Duration::from_millis(150))?
            {
                let ev = event::read()?;
                wt_paste::track(&ev);
                if is_non_esc_release(&ev) {
                    continue;
                }
                if is_benign_interleaved_event(&ev) {
                    trailing.push(ev);
                    continue;
                }
                drained += 1;
                if matches!(
                    ev,
                    Event::Key(KeyEvent {
                        code: KeyCode::Esc,
                        modifiers: KeyModifiers::NONE,
                        kind,
                        ..
                    }) if kind != KeyEventKind::Release
                ) {
                    in_esc = true;
                    esc_tail.clear();
                    continue;
                }
                if in_esc {
                    if let Some(ch) = paste_body_char(&ev) {
                        esc_tail.push(ch);
                        if esc_tail == "[201~" {
                            break;
                        }
                        if !"[201~".starts_with(&esc_tail) {
                            if body.len() < cap {
                                body.push_str(&esc_tail);
                            }
                            esc_tail.clear();
                            in_esc = false;
                        }
                    } else {
                        trailing.push(ev);
                        break;
                    }
                } else if let Some(ch) = paste_body_char(&ev) {
                    if body.len() < cap {
                        body.push(ch);
                    }
                } else {
                    trailing.push(ev);
                    break;
                }
            }
            if !trailing.is_empty() {
                PENDING_EVENTS.with_borrow_mut(|q| q.extend(trailing));
            }
            ACTIVE_CLIP_PASTE.with_borrow_mut(|slot| *slot = None);
            return Ok(Event::Paste(body));
        }
        if !peeked.is_empty() {
            PENDING_EVENTS.with_borrow_mut(|q| q.extend(peeked));
        }
        return Ok(first);
    }

    if paste_body_char(&first).is_none() {
        if !is_benign_interleaved_event(&first) {
            ACTIVE_CLIP_PASTE.with_borrow_mut(|slot| *slot = None);
        }
        return Ok(first);
    }
    let is_first_enter = matches!(
        first,
        Event::Key(KeyEvent {
            code: KeyCode::Enter,
            ..
        })
    );
    let active_recent = ACTIVE_CLIP_PASTE.with_borrow(|slot| {
        slot.as_ref().is_some_and(|s| {
            s.updated.elapsed() <= Duration::from_millis(800) && s.offset < s.normalized.len()
        })
    });
    if is_first_enter && !chord_recent && !active_recent && !event::poll(Duration::ZERO)? {
        return Ok(first);
    }

    let mut burst = vec![first];
    let mut trailing = Vec::new();
    let mut hit_stop = false;
    while burst.len() < 131_072 && event::poll(Duration::ZERO)? {
        let ev = event::read()?;
        wt_paste::track(&ev);
        if is_non_esc_release(&ev) {
            continue;
        }
        if is_benign_interleaved_event(&ev) {
            trailing.push(ev);
            continue;
        }
        if paste_body_char(&ev).is_some() {
            burst.push(ev);
        } else {
            trailing.push(ev);
            hit_stop = true;
            break;
        }
    }
    // If 2+ printable keys arrived simultaneously (0 ms gap), allow a 4 ms settle window so the
    // first ConPTY chunk finishes arriving before classification (zero latency on human typing).
    if burst.len() >= 2 && !hit_stop && event::poll(Duration::from_millis(4))? {
        while burst.len() < 131_072 && event::poll(Duration::ZERO)? {
            let ev = event::read()?;
            wt_paste::track(&ev);
            if is_non_esc_release(&ev) {
                continue;
            }
            if is_benign_interleaved_event(&ev) {
                trailing.push(ev);
                continue;
            }
            if paste_body_char(&ev).is_some() {
                burst.push(ev);
            } else {
                trailing.push(ev);
                hit_stop = true;
                break;
            }
        }
    }

    let chord_window = if burst.len() >= 2 {
        Duration::from_millis(280)
    } else {
        Duration::from_millis(120)
    };
    let chord_now = chord_recent || wt_paste::paste_chord_recent(chord_window);
    let active_snapshot = ACTIVE_CLIP_PASTE.with_borrow(|slot| slot.clone());
    if let Some((mut pasted, mut clip_state)) = classify_windows_paste_burst_with_active(
        &burst,
        chord_now,
        active_snapshot.as_ref(),
        || selection::paste().ok().flatten(),
    ) {
        // Stitch continuation chunks of large multi-line Windows Terminal pastes into one event,
        // draining excess characters beyond `MESSAGE_LIMIT + 1` so trailing lines cannot leak as Enter.
        // Benign mouse/focus/resize events are buffered without cutting off the paste, and the
        // idle timeout resets on every received chunk (with a 15s hard safety ceiling).
        let cap = super::draft::MESSAGE_LIMIT + 1;
        let hard_deadline = Instant::now() + Duration::from_secs(15);
        let mut drained = pasted.len();
        let mut extra_drained = 0usize;
        while !hit_stop && drained < 4 * 1024 * 1024 && Instant::now() < hard_deadline {
            let expect_more = clip_state
                .as_ref()
                .is_some_and(|s| s.offset + extra_drained < s.normalized.len());
            let wait = if expect_more {
                Duration::from_millis(80)
            } else {
                Duration::from_millis(35)
            };
            if !event::poll(wait)? {
                break;
            }
            while drained < 4 * 1024 * 1024 && event::poll(Duration::ZERO)? {
                let ev = event::read()?;
                wt_paste::track(&ev);
                if is_non_esc_release(&ev) {
                    continue;
                }
                if is_benign_interleaved_event(&ev) {
                    trailing.push(ev);
                    continue;
                }
                if let Some(ch) = paste_body_char(&ev) {
                    let len = ch.len_utf8();
                    drained += len;
                    extra_drained += len;
                    if pasted.len() < cap {
                        pasted.push(ch);
                    }
                } else {
                    trailing.push(ev);
                    hit_stop = true;
                    break;
                }
            }
        }
        ACTIVE_CLIP_PASTE.with_borrow_mut(|slot| {
            *slot = clip_state.take().and_then(|mut s| {
                s.offset = (s.offset + extra_drained).min(s.normalized.len());
                s.updated = Instant::now();
                (s.offset < s.normalized.len()).then_some(s)
            });
        });
        if !trailing.is_empty() {
            PENDING_EVENTS.with_borrow_mut(|q| q.extend(trailing));
        }
        return Ok(Event::Paste(pasted));
    }

    ACTIVE_CLIP_PASTE.with_borrow_mut(|slot| *slot = None);
    let mut iter = burst.into_iter();
    let head = iter.next().expect("non-empty burst");
    PENDING_EVENTS.with_borrow_mut(|q| {
        q.extend(iter);
        q.extend(trailing);
    });
    Ok(head)
}

#[cfg(not(windows))]
fn read_terminal_event() -> io::Result<Event> {
    event::read()
}

#[cfg(windows)]
mod wt_paste;

fn read_ui_event() -> io::Result<Event> {
    loop {
        let event = read_terminal_event()?;
        if !ignored_event(&event) {
            return Ok(event);
        }
    }
}

fn canvas_bg() -> Option<Color> {
    (theme::detect_color_depth() != theme::ColorDepth::Ansi16).then(|| theme::palette().bg)
}

fn fill_canvas(out: &mut impl Write, width: usize, height: usize) -> io::Result<()> {
    queue!(out, SetAttribute(Attribute::Reset), ResetColor)?;
    if let Some(bg) = canvas_bg() {
        queue!(out, SetBackgroundColor(bg))?;
        let fill_w = width.saturating_sub(1);
        if fill_w > 0 && height > 0 {
            let spaces = " ".repeat(fill_w);
            queue!(out, MoveTo(0, 0), Clear(ClearType::All))?;
            for row in 0..height {
                queue!(out, MoveTo(0, row as u16))?;
                out.write_all(spaces.as_bytes())?;
            }
            return Ok(());
        }
    }
    queue!(out, MoveTo(0, 0), Clear(ClearType::All))
}

fn put_line(out: &mut impl Write, x: usize, y: usize, line: &Line, width: usize) -> io::Result<()> {
    if width == 0 {
        return Ok(());
    }
    let default_bg = canvas_bg();
    queue!(
        out,
        MoveTo(x as u16, y as u16),
        SetAttribute(Attribute::Reset),
        ResetColor
    )?;
    let mut current = Style::plain();
    let mut remaining = width;
    for span in line.spans() {
        if remaining == 0 {
            break;
        }
        let text = clip(&span.text, remaining);
        if text.is_empty() {
            continue;
        }
        remaining = remaining.saturating_sub(text.as_str().width());
        let mut style = theme::resolve(span.style);
        if style.bg.is_none() {
            style.bg = default_bg;
        }
        if style != current {
            apply_style(out, style, &mut current)?;
        }
        queue!(out, Print(text))?;
    }
    queue!(out, SetAttribute(Attribute::Reset), ResetColor)
}

fn apply_style(out: &mut impl Write, style: Style, current: &mut Style) -> io::Result<()> {
    if style.reversed != current.reversed {
        queue!(
            out,
            SetAttribute(if style.reversed {
                Attribute::Reverse
            } else {
                Attribute::NoReverse
            })
        )?;
    }
    if style.bold != current.bold {
        queue!(
            out,
            SetAttribute(if style.bold {
                Attribute::Bold
            } else {
                Attribute::NormalIntensity
            })
        )?;
    }
    if style.italic != current.italic {
        queue!(
            out,
            SetAttribute(if style.italic {
                Attribute::Italic
            } else {
                Attribute::NoItalic
            })
        )?;
    }
    if style.crossed != current.crossed {
        queue!(
            out,
            SetAttribute(if style.crossed {
                Attribute::CrossedOut
            } else {
                Attribute::NotCrossedOut
            })
        )?;
    }
    if style.fg != current.fg {
        queue!(out, SetForegroundColor(style.fg.unwrap_or(Color::Reset)))?;
    }
    if style.bg != current.bg {
        queue!(out, SetBackgroundColor(style.bg.unwrap_or(Color::Reset)))?;
    }
    *current = style;
    Ok(())
}

fn clip(text: &str, width: usize) -> String {
    let mut out = String::new();
    let mut used = 0;
    for character in text.chars() {
        let cell = character.width().unwrap_or(0);
        if used + cell > width {
            break;
        }
        out.push(character);
        used += cell;
    }
    out
}

fn tail_clip(text: &str, width: usize) -> String {
    let mut chars: Vec<char> = Vec::new();
    let mut used = 0usize;
    for ch in text.chars().rev() {
        let w = ch.width().unwrap_or(0);
        if used + w > width {
            break;
        }
        chars.push(ch);
        used += w;
    }
    chars.into_iter().rev().collect()
}

type QuestionHit = (u16, u16, u64, input::HitTarget);

struct QRow {
    line: Line,
    row_hit: Option<QuestionHit>,
    inline_hits: Vec<QuestionHit>,
}

impl QRow {
    fn plain(line: Line) -> Self {
        Self {
            line,
            row_hit: None,
            inline_hits: Vec::new(),
        }
    }
}

struct QuestionsPanelRows {
    top: Vec<QRow>,
    body: Vec<QRow>,
    focus_range: Option<(usize, usize)>,
    bottom: Vec<QRow>,
}

fn build_questions_panel_rows(
    q: &super::questions::Questions,
    ed_x: u16,
    inner_w: usize,
    compact_sep: bool,
    hovered_id: Option<u64>,
) -> QuestionsPanelRows {
    let is_hovered = |id: u64| hovered_id == Some(id);
    let usable_w = inner_w.saturating_sub(2).max(4);
    let total = q.len();
    let shown_num = if q.is_summary() {
        q.answered_count()
    } else {
        q.tab + 1
    };
    let summary_label = tr!("Итог", "Summary");

    let mut sticky_top: Vec<QRow> = Vec::new();

    // Row 0: Title + Counter + optional multi-select badge + right-aligned Cancel and Collapse (×)
    let mut header = Line::of(" ", Style::plain());
    header.push(tr!("Вопросы", "Questions"), Style::fg(render::FG).bold());
    header.push(format!(" {shown_num}/{total}"), Style::dim());
    let cancel_label = if inner_w >= 44 {
        tr!(" Отменить ", " Cancel ")
    } else {
        tr!(" Отм ", " Cancel ")
    };
    let cancel_w = cancel_label.width();
    let close_w = 3usize; // " × "
    let right_controls_w = cancel_w + 1 + close_w;

    if !q.is_summary() && q.is_multi(q.tab) {
        let multi_badge = tr!(" несколько ", " multi-select ");
        if header.width() + 2 + multi_badge.width() + right_controls_w < inner_w {
            header.push("  ", Style::plain());
            header.push(multi_badge, Style::brand().with_bg(render::CHIP_BG));
        }
    }

    let mut header_hits = Vec::new();
    let controls_start = inner_w.saturating_sub(right_controls_w);
    if controls_start > header.width() {
        header.pad_to(controls_start, Style::plain());
        let cancel_x = ed_x + 1 + header.width() as u16;
        header.push(
            cancel_label,
            if is_hovered(5099) {
                Style::fg(render::BG).with_bg(render::WARN).bold()
            } else {
                Style::dim()
            },
        );
        header_hits.push((
            cancel_x,
            cancel_w as u16,
            5099,
            input::HitTarget::QuestionCancel,
        ));
        header.push(" ", Style::plain());
        let close_x = ed_x + 1 + header.width() as u16;
        header.push(
            " × ",
            if is_hovered(5098) {
                Style::fg(render::BG).with_bg(render::BRAND).bold()
            } else {
                Style::dim()
            },
        );
        header_hits.push((
            close_x,
            close_w as u16,
            5098,
            input::HitTarget::QuestionCollapse,
        ));
    } else {
        let close_start = inner_w.saturating_sub(close_w);
        if header.width() > close_start {
            header = header.truncate(close_start);
        }
        header.pad_to(close_start, Style::plain());
        let close_x = ed_x + 1 + header.width() as u16;
        header.push(
            " × ",
            if is_hovered(5098) {
                Style::fg(render::BG).with_bg(render::BRAND).bold()
            } else {
                Style::dim()
            },
        );
        header_hits.push((
            close_x,
            close_w as u16,
            5098,
            input::HitTarget::QuestionCollapse,
        ));
    }
    sticky_top.push(QRow {
        line: header,
        row_hit: None,
        inline_hits: header_hits,
    });

    // Dedicated readable tab strip (wraps cleanly up to 2 rows; falls back to compact ‹ Title ›)
    let max_tab_title = usable_w.saturating_sub(2).clamp(4, 28);
    let mut tab_rows: Vec<(Line, Vec<QuestionHit>)> = Vec::new();
    let mut overflow_two_rows = inner_w < 44;
    if !overflow_two_rows {
        let mut cur_line = Line::of(" ", Style::plain());
        let mut cur_hits: Vec<QuestionHit> = Vec::new();
        for k in 0..=total {
            let is_active = q.tab == k;
            let base_name = if k < total {
                q.items()[k].title.as_str()
            } else {
                summary_label
            };
            let prefix = if k < total && q.answer_of(k).is_some() && !is_active {
                "✓ "
            } else {
                ""
            };
            let clipped = clip(
                base_name,
                max_tab_title.saturating_sub(prefix.width()).max(2),
            );
            let label = format!(" {prefix}{clipped} ");
            let lw = label.width();
            let gap = usize::from(!cur_hits.is_empty());
            if !cur_hits.is_empty() && cur_line.width() + gap + lw > inner_w.saturating_sub(1) {
                tab_rows.push((
                    std::mem::replace(&mut cur_line, Line::of(" ", Style::plain())),
                    std::mem::take(&mut cur_hits),
                ));
                if tab_rows.len() >= 2 {
                    overflow_two_rows = true;
                    break;
                }
            } else if gap == 1 {
                cur_line.push(" ", Style::plain());
            }
            let hit_x = ed_x + 1 + cur_line.width() as u16;
            let style = if is_active {
                Style::brand().with_bg(render::CHIP_BG).bold()
            } else if is_hovered(5000 + k as u64) {
                Style::fg(render::FG).with_bg(render::SURFACE)
            } else {
                Style::dim()
            };
            cur_line.push(label, style);
            cur_hits.push((
                hit_x,
                lw as u16,
                5000 + k as u64,
                input::HitTarget::QuestionTab(k),
            ));
        }
        if !overflow_two_rows && !cur_hits.is_empty() {
            tab_rows.push((cur_line, cur_hits));
        }
    }

    if !overflow_two_rows && !tab_rows.is_empty() {
        for (line, hits) in tab_rows {
            sticky_top.push(QRow {
                line,
                row_hit: None,
                inline_hits: hits,
            });
        }
    } else {
        let mut bar = Line::of(" ", Style::plain());
        let mut bar_hits = Vec::new();
        let prev_x = ed_x + 1 + bar.width() as u16;
        bar.push("‹", Style::brand().bold());
        bar_hits.push((prev_x, 1, 5090, input::HitTarget::QuestionPrev));
        bar.push(" ", Style::plain());
        let cur_title = if q.is_summary() {
            summary_label
        } else {
            q.items()[q.tab].title.as_str()
        };
        let title_budget = inner_w.saturating_sub(bar.width() + 5).max(3);
        let badge = format!(" {} ", clip(cur_title, title_budget));
        let badge_w = badge.width();
        let badge_x = ed_x + 1 + bar.width() as u16;
        bar.push(badge, Style::brand().with_bg(render::CHIP_BG).bold());
        bar_hits.push((
            badge_x,
            badge_w as u16,
            5091,
            input::HitTarget::QuestionNext,
        ));
        bar.push(" ", Style::plain());
        let next_x = ed_x + 1 + bar.width() as u16;
        bar.push("›", Style::brand().bold());
        bar_hits.push((next_x, 1, 5092, input::HitTarget::QuestionNext));
        sticky_top.push(QRow {
            line: bar,
            row_hit: None,
            inline_hits: bar_hits,
        });
    }

    if !compact_sep && usable_w >= 8 {
        let mut sep = Line::of(" ", Style::plain());
        sep.push("─".repeat(usable_w), Style::fg(render::DIVIDER));
        sticky_top.push(QRow::plain(sep));
    }

    let mut body_rows: Vec<QRow> = Vec::new();
    let mut focus_range: Option<(usize, usize)> = None;
    let mut sticky_bottom: Vec<QRow> = Vec::new();

    if q.is_summary() {
        let mut sub = Line::of(" ", Style::plain());
        sub.push(
            clip(tr!("Проверь ответы", "Review answers"), usable_w),
            Style::fg(render::FG).bold(),
        );
        body_rows.push(QRow::plain(sub));

        let title_col_w = (usable_w / 3).clamp(10, 24);
        let ans_budget = usable_w.saturating_sub(title_col_w + 2).max(6);
        for (k, item) in q.items().iter().enumerate() {
            let row_start = body_rows.len();
            let selected = q.summary_row == k;
            let row_bg = selected.then_some(render::CHIP_BG);
            let mark = if selected { "› " } else { "  " };
            let num_title = format!("{mark}{}. {}", k + 1, item.title);
            let (ans_text, ans_style) = match q.answer_of(k) {
                Some(ans) => (
                    ans,
                    match row_bg {
                        Some(bg) => Style::fg(render::FG).with_bg(bg),
                        None => Style::fg(render::FG),
                    },
                ),
                None => (
                    tr!("Выбрать…", "Choose…"),
                    match row_bg {
                        Some(bg) => Style::fg(render::DEL).with_bg(bg),
                        None => Style::fg(render::DEL),
                    },
                ),
            };
            let mut wrapped_ans = render::wrap(&Line::of(ans_text, ans_style), ans_budget);
            if wrapped_ans.is_empty() {
                wrapped_ans.push(Line::new());
            }
            for (li, ans_line) in wrapped_ans.into_iter().enumerate() {
                let mut row = Line::of(" ", Style::plain());
                if li == 0 {
                    let mut left_part = Line::of(
                        clip(&num_title, title_col_w),
                        match row_bg {
                            Some(bg) => Style::brand().with_bg(bg).bold(),
                            None => Style::dim(),
                        },
                    );
                    left_part.pad_to(
                        title_col_w + 1,
                        match row_bg {
                            Some(bg) => Style::plain().with_bg(bg),
                            None => Style::plain(),
                        },
                    );
                    row.extend(left_part);
                } else {
                    row.push(
                        " ".repeat(title_col_w + 1),
                        match row_bg {
                            Some(bg) => Style::plain().with_bg(bg),
                            None => Style::plain(),
                        },
                    );
                }
                row.extend(ans_line);
                if let Some(bg) = row_bg {
                    row.pad_to(inner_w.saturating_sub(1), Style::plain().with_bg(bg));
                }
                body_rows.push(QRow {
                    line: row,
                    row_hit: Some((
                        ed_x + 1,
                        inner_w as u16,
                        5100 + k as u64,
                        input::HitTarget::QuestionTab(k),
                    )),
                    inline_hits: Vec::new(),
                });
            }
            if selected {
                focus_range = Some((row_start, body_rows.len()));
            }
        }

        // Sticky bottom Confirm / Next gap row
        let complete = q.is_complete();
        let btn_label = if complete {
            tr!(" Подтвердить ↵ ", " Confirm ↵ ")
        } else {
            tr!(" К вопросу ↵ ", " Next gap ↵ ")
        };
        let btn_style = if is_hovered(5199) || (complete && q.summary_row == total) {
            Style::fg(render::BG).with_bg(render::BRAND).bold()
        } else if complete {
            Style::brand().with_bg(render::CHIP_BG).bold()
        } else {
            Style::fg(render::WARN).with_bg(render::CHIP_BG).bold()
        };
        let mut foot_row = Line::of(" ", Style::plain());
        let btn_x = ed_x + 2;
        let btn_w = btn_label.width();
        foot_row.push(btn_label, btn_style);
        let helper = tr!("  Нажми строку для правки", "  Click a row to edit");
        if foot_row.width() + helper.width() <= inner_w {
            foot_row.push(helper, Style::dim());
        }
        sticky_bottom.push(QRow {
            line: foot_row,
            row_hit: None,
            inline_hits: vec![(btn_x, btn_w as u16, 5199, input::HitTarget::QuestionConfirm)],
        });
    } else {
        let q_idx = q.tab;
        let item = &q.items()[q_idx];
        let selected = q.selected_row(q_idx);
        let is_multi = item.multi_select;

        // Full multi-line wrapped question text
        let q_wrapped = render::wrap(
            &Line::of(&item.text, Style::fg(render::FG).bold()),
            usable_w,
        );
        if q_wrapped.is_empty() {
            body_rows.push(QRow::plain(Line::new()));
        } else {
            for ql in q_wrapped {
                let mut line = Line::of(" ", Style::plain());
                line.extend(ql);
                body_rows.push(QRow::plain(line));
            }
        }
        if !compact_sep {
            body_rows.push(QRow::plain(Line::new()));
        }

        let prefix_w = if is_multi { 9usize } else { 5usize };
        let text_budget = usable_w.saturating_sub(prefix_w).max(6);
        let total_opts = item.options.len() + 1;

        for k in 0..total_opts {
            let row_start = body_rows.len();
            let opt = item.options.get(k);
            let is_sel = k == selected;
            let is_checked = is_multi && q.is_checked(q_idx, k);
            let row_bg = is_sel.then_some(render::CHIP_BG);
            let label_style = match row_bg {
                Some(bg) => Style::brand().with_bg(bg).bold(),
                None if is_checked => Style::brand().bold(),
                None => Style::fg(render::FG),
            };
            let pad_bg = match row_bg {
                Some(bg) => Style::plain().with_bg(bg),
                None => Style::plain(),
            };
            let hit = (
                ed_x + 1,
                inner_w as u16,
                5200 + k as u64,
                input::HitTarget::QuestionOption(k),
            );

            let push_prefix = |line: &mut Line| {
                let caret = if is_sel { "› " } else { "  " };
                line.push(caret, label_style);
                if is_multi {
                    let box_txt = if is_checked { "[×] " } else { "[ ] " };
                    let box_style = if is_checked {
                        match row_bg {
                            Some(bg) => Style::fg(render::ADD).with_bg(bg).bold(),
                            None => Style::fg(render::ADD).bold(),
                        }
                    } else {
                        match row_bg {
                            Some(bg) => Style::dim().with_bg(bg),
                            None => Style::dim(),
                        }
                    };
                    line.push(box_txt, box_style);
                }
                line.push(format!("{}  ", k + 1), label_style);
            };

            if let Some(opt) = opt {
                let rec_tag = if opt.recommended {
                    if inner_w >= 46 {
                        tr!("  рекомендую", "  recommended")
                    } else {
                        " ★"
                    }
                } else {
                    ""
                };
                let rec_style = match row_bg {
                    Some(bg) => Style::fg(render::ADD).with_bg(bg),
                    None => Style::fg(render::ADD),
                };
                let mut wrapped_lbl = render::wrap(&Line::of(&opt.label, label_style), text_budget);
                if wrapped_lbl.is_empty() {
                    wrapped_lbl.push(Line::new());
                }
                let last_idx = wrapped_lbl.len() - 1;
                let mut tag_placed = rec_tag.is_empty();
                for (li, lbl_line) in wrapped_lbl.into_iter().enumerate() {
                    let mut line = Line::of(" ", Style::plain());
                    if li == 0 {
                        push_prefix(&mut line);
                    } else {
                        line.push(" ".repeat(prefix_w), pad_bg);
                    }
                    line.extend(lbl_line);
                    if li == last_idx
                        && !tag_placed
                        && line.width() + rec_tag.width() <= inner_w.saturating_sub(1)
                    {
                        line.push(rec_tag, rec_style);
                        tag_placed = true;
                    }
                    if let Some(bg) = row_bg {
                        line.pad_to(inner_w.saturating_sub(1), Style::plain().with_bg(bg));
                    }
                    body_rows.push(QRow {
                        line,
                        row_hit: Some(hit.clone()),
                        inline_hits: Vec::new(),
                    });
                }
                if !tag_placed {
                    let mut tag_line = Line::of(" ", Style::plain());
                    tag_line.push(" ".repeat(prefix_w), pad_bg);
                    tag_line.push(rec_tag.trim_start(), rec_style);
                    if let Some(bg) = row_bg {
                        tag_line.pad_to(inner_w.saturating_sub(1), Style::plain().with_bg(bg));
                    }
                    body_rows.push(QRow {
                        line: tag_line,
                        row_hit: Some(hit.clone()),
                        inline_hits: Vec::new(),
                    });
                }

                // Full multi-line wrapped option description
                if !opt.description.is_empty() {
                    for d_wrapped in
                        render::wrap(&Line::of(&opt.description, Style::dim()), text_budget)
                    {
                        let mut d_line = Line::of(" ".repeat(1 + prefix_w), Style::plain());
                        d_line.extend(d_wrapped);
                        body_rows.push(QRow {
                            line: d_line,
                            row_hit: Some(hit.clone()),
                            inline_hits: Vec::new(),
                        });
                    }
                }
            } else {
                // Custom answer row
                let custom_lbl = tr!("Свой ответ", "Custom answer");
                let draft = q.custom_draft(q_idx);
                if is_sel {
                    let mut line = Line::of(" ", Style::plain());
                    push_prefix(&mut line);
                    line.push(custom_lbl, label_style);
                    let rem = text_budget.saturating_sub(custom_lbl.width() + 2);
                    if rem >= 2 {
                        line.push("  ", Style::plain().with_bg(render::CHIP_BG));
                        let tail = tail_clip(draft, rem.saturating_sub(1));
                        line.push(tail, Style::fg(render::INPUT_FG).with_bg(render::CHIP_BG));
                        line.push("▏", Style::brand().with_bg(render::CHIP_BG).bold());
                    }
                    line.pad_to(
                        inner_w.saturating_sub(1),
                        Style::plain().with_bg(render::CHIP_BG),
                    );
                    body_rows.push(QRow {
                        line,
                        row_hit: Some(hit),
                        inline_hits: Vec::new(),
                    });
                } else if !draft.is_empty() {
                    let shown = format!("{custom_lbl}: {draft}");
                    let style = if is_checked {
                        Style::fg(render::FG)
                    } else {
                        Style::dim()
                    };
                    let mut wrapped = render::wrap(&Line::of(&shown, style), text_budget);
                    if wrapped.is_empty() {
                        wrapped.push(Line::new());
                    }
                    for (li, wl) in wrapped.into_iter().enumerate() {
                        let mut line = Line::of(" ", Style::plain());
                        if li == 0 {
                            push_prefix(&mut line);
                        } else {
                            line.push(" ".repeat(prefix_w), Style::plain());
                        }
                        line.extend(wl);
                        body_rows.push(QRow {
                            line,
                            row_hit: Some(hit.clone()),
                            inline_hits: Vec::new(),
                        });
                    }
                } else {
                    let mut line = Line::of(" ", Style::plain());
                    push_prefix(&mut line);
                    line.push(clip(custom_lbl, text_budget), Style::dim());
                    body_rows.push(QRow {
                        line,
                        row_hit: Some(hit),
                        inline_hits: Vec::new(),
                    });
                }
            }

            if is_sel {
                focus_range = Some((row_start, body_rows.len()));
            }
        }

        // Sticky footer button for multi-select questions
        if is_multi {
            let count = q.checked_count(q_idx);
            let will_review = q.is_complete();
            let btn_label = if count == 0 {
                tr!(" Выбери варианты ", " Select options ").to_owned()
            } else if will_review {
                trf!(" К итогу ({count}) ↵ ", " Review ({count}) ↵ ")
            } else {
                trf!(" Далее ({count}) ↵ ", " Next ({count}) ↵ ")
            };
            let btn_style = if count == 0 {
                Style::fg(render::WARN).with_bg(render::CHIP_BG)
            } else if is_hovered(5198) {
                Style::fg(render::BG).with_bg(render::BRAND).bold()
            } else {
                Style::brand().with_bg(render::CHIP_BG).bold()
            };
            let mut foot_row = Line::of(" ", Style::plain());
            let btn_x = ed_x + 2;
            let btn_w = btn_label.width();
            foot_row.push(btn_label, btn_style);
            let helper = tr!(
                "  Пробел/клик — отметить · Enter — далее",
                "  Space/click toggle · Enter next"
            );
            if foot_row.width() + helper.width() <= inner_w {
                foot_row.push(helper, Style::dim());
            }
            sticky_bottom.push(QRow {
                line: foot_row,
                row_hit: None,
                inline_hits: vec![(
                    btn_x,
                    btn_w as u16,
                    5198,
                    input::HitTarget::QuestionMultiNext,
                )],
            });
        }
    }

    QuestionsPanelRows {
        top: sticky_top,
        body: body_rows,
        focus_range,
        bottom: sticky_bottom,
    }
}

fn wanted_questions_height(
    q: &super::questions::Questions,
    panel_width: u16,
    terminal_height: u16,
) -> u16 {
    let inner_w = usize::from(panel_width).saturating_sub(2).max(10);
    let rows = build_questions_panel_rows(q, 0, inner_w, terminal_height < 18, None);
    let total_inner = rows.top.len() + rows.body.len() + rows.bottom.len();
    (total_inner as u16).saturating_add(2).max(7)
}

fn live_reasoning_preview(
    reasoning: &str,
    width: usize,
    open: bool,
) -> Vec<(Line, Option<input::HitTarget>)> {
    let trimmed = reasoning.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    let total_raw_lines = trimmed
        .lines()
        .filter(|line| !line.trim().is_empty())
        .count()
        .max(1);
    let mut header = Line::of("  ", Style::plain());
    header.push(if open { "⌄ " } else { "› " }, Style::brand());
    header.push(tr!("Рассуждения", "Reasoning"), Style::dim().bold());
    if !open {
        let unit = if !crate::language::english() {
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
        header.push(format!("  ·  {total_raw_lines} {unit}"), Style::dim());
    }
    if width >= 44 {
        header.push(
            tr!("  ·  Ctrl+R · 2× клик", "  ·  Ctrl+R · 2× click"),
            Style::dim(),
        );
    } else {
        header.push("  ·  Ctrl+R", Style::dim());
    }
    let mut out = vec![(
        header.truncate(width),
        Some(input::HitTarget::LiveReasoningToggle),
    )];
    if !open {
        return out;
    }
    // Keep wrapping O(1) by slicing the trailing 2 KiB on a valid UTF-8 boundary.
    let mut tail_start = trimmed.len().saturating_sub(2048);
    while tail_start > 0 && !trimmed.is_char_boundary(tail_start) {
        tail_start += 1;
    }
    let mut clipped = tail_start > 0;
    let slice = if tail_start > 0 {
        trimmed[tail_start..]
            .find('\n')
            .map_or(&trimmed[tail_start..], |i| &trimmed[tail_start + i + 1..])
    } else {
        trimmed
    };
    let wrap_w = width.saturating_sub(6).max(12);
    let mut wrapped: Vec<Line> = Vec::new();
    for raw in slice.lines() {
        let line = raw.trim_end();
        if line.is_empty() {
            continue;
        }
        wrapped.extend(render::wrap(&Line::of(line, Style::dim()), wrap_w));
    }
    const MAX_LIVE_LINES: usize = 5;
    if wrapped.len() > MAX_LIVE_LINES {
        clipped = true;
        let drop = wrapped.len() - MAX_LIVE_LINES;
        wrapped.drain(..drop);
    }
    if clipped {
        out.push((Line::of("    │ …", Style::dim()).truncate(width), None));
    }
    for line in wrapped {
        let mut prefixed = Line::of("    │ ", Style::dim());
        prefixed.extend(line);
        out.push((prefixed.truncate(width), None));
    }
    out
}

fn hover_user_line(line: &Line, width: usize, show_hint: bool) -> Line {
    let mut out = Line::new();
    out.copy_meta_from(line);
    let mut used_end = 0usize;
    let mut col = 0usize;
    for (i, span) in line.spans().iter().enumerate() {
        let sw = span.text.as_str().width();
        if !span.text.trim().is_empty() || span.style.bg != Some(render::SURFACE) {
            used_end = col + sw;
        }
        col += sw;
        let style = if i == 0 && span.text.starts_with('▎') {
            Style::brand().with_bg(render::CHIP_BG).bold()
        } else if span.style.bg == Some(render::SURFACE) {
            span.style.with_bg(render::CHIP_BG)
        } else {
            span.style
        };
        out.push(span.text.clone(), style);
    }
    if show_hint {
        let hint = tr!(" ПКМ · действия ", " RMB · actions ");
        let hint_w = hint.width();
        if used_end + 2 + hint_w <= width {
            let mut rebuilt = Line::new();
            let mut taken = 0usize;
            for span in out.spans() {
                if taken >= used_end {
                    break;
                }
                let sw = span.text.as_str().width();
                rebuilt.push(span.text.clone(), span.style);
                taken += sw;
            }
            let target_start = width.saturating_sub(hint_w);
            if rebuilt.width() < target_start {
                rebuilt.pad_to(target_start, Style::plain().with_bg(render::CHIP_BG));
            }
            rebuilt.push(hint, Style::brand().with_bg(render::SURFACE));
            rebuilt.pad_to(width, Style::plain().with_bg(render::CHIP_BG));
            let mut truncated = rebuilt.truncate(width);
            truncated.copy_meta_from(line);
            return truncated;
        }
    }
    out.pad_to(width, Style::plain().with_bg(render::CHIP_BG));
    let mut truncated = out.truncate(width);
    truncated.copy_meta_from(line);
    truncated
}

fn history_hit_id(target: &input::HitTarget) -> u64 {
    match target {
        input::HitTarget::DetailsToggle(k) => 0x10_0000_0000 ^ (k.turn.wrapping_shl(16)) ^ k.op,
        input::HitTarget::ReasoningToggle(k) => 0x20_0000_0000 ^ (k.turn.wrapping_shl(16)) ^ k.op,
        input::HitTarget::LiveReasoningToggle => 0x25_0000_0000,
        input::HitTarget::ToolsToggle(k) => 0x30_0000_0000 ^ (k.turn.wrapping_shl(16)) ^ k.op,
        input::HitTarget::ToolItemToggle(k) => 0x40_0000_0000 ^ (k.turn.wrapping_shl(16)) ^ k.op,
        input::HitTarget::UserPasteToggle(idx) => 0x55_0000_0000 ^ (*idx as u64),
        input::HitTarget::ScrollLatest => 0x50_0000_0000,
        _ => 0x60_0000_0000,
    }
}

/// Joins status segments with ` · ` and drops the rightmost ones that do not fit.
#[cfg(test)]
fn join_segments(segments: &[Line], width: usize) -> Line {
    let mut line = Line::new();
    for (index, segment) in segments.iter().enumerate() {
        if index == 0 {
            line = segment.truncate(width);
            continue;
        }
        let mut piece = Line::of(" · ", Style::dim());
        piece.extend(segment.clone());
        if line.width().saturating_add(piece.width()) > width {
            break;
        }
        line.extend(piece);
    }
    line
}

fn help_lines(entries: &[super::catalog::Entry]) -> Vec<Line> {
    let mut lines = Vec::new();
    let heading = |text: &str| Line::of(text, Style::brand().bold());
    let row = |name: &str, description: &str| {
        let mut line = Line::new();
        line.push(format!("  {name:<16}"), Style::fg(render::FG));
        line.push(description.to_owned(), Style::dim());
        line
    };
    lines.push(heading(tr!(
        "Подключение и работа",
        "Connection and workflow"
    )));
    for entry in entries {
        lines.push(row(entry.key, entry.hint));
    }
    lines.push(Line::new());
    lines.push(heading(tr!("Файлы и клавиши", "Files and keys")));
    lines.push(row(
        "@путь",
        tr!(
            "приложить текстовый файл или изображение",
            "attach a text file or image"
        ),
    ));
    lines.push(row("Ctrl+P / /", tr!("открыть команды", "open commands")));
    lines.push(row("Enter", tr!("отправить", "send")));
    lines.push(row(
        "Shift/Ctrl+Enter",
        tr!(
            "новая строка (запасной вариант: Ctrl+J)",
            "new line (fallback: Ctrl+J)"
        ),
    ));
    lines.push(row(
        "Tab / Shift+Tab",
        tr!(
            "дополнить команду или выбрать блок подробностей",
            "complete a command or focus a details fold"
        ),
    ));
    lines.push(row(
        "↑ / ↓",
        tr!(
            "история ввода или выбор в меню",
            "input history or menu selection"
        ),
    ));
    lines.push(row(
        "Esc",
        tr!(
            "дважды за 7 с — прервать ответ; один раз — закрыть меню или очистить ввод",
            "twice within 7 s to stop a reply; once to close menus or clear input"
        ),
    ));
    lines.push(row(
        "Alt+D / F2",
        tr!(
            "раскрыть или свернуть блок «Подробности»",
            "expand or collapse the Details block"
        ),
    ));
    lines.push(row(
        "Alt+E / F3",
        tr!(
            "раскрыть или свернуть список инструментов",
            "expand or collapse the tools list"
        ),
    ));
    lines.push(row(
        "Ctrl+R",
        tr!(
            "свернуть или раскрыть рассуждения (также 2× клик по блоку)",
            "collapse or expand reasoning (also double-click the block)"
        ),
    ));
    lines.push(row(
        "Alt+S / F4",
        tr!("показать или скрыть обзор", "toggle the overview panel"),
    ));
    lines.push(row(
        "Alt+A / F6",
        tr!(
            "открыть режимы доступа (Ask / Approve for me / Full Access)",
            "open Access mode (Ask / Approve for me / Full Access)"
        ),
    ));
    lines.push(row(
        "Alt+Q / F9",
        tr!(
            "вернуть свёрнутую панель вопросов",
            "reopen a minimized questions panel"
        ),
    ));
    lines.push(row(
        "Alt+X / F8",
        tr!(
            "остановить управление окном рабочего стола",
            "stop desktop window control"
        ),
    ));
    lines.push(row("Alt+M", tr!("выбрать модель", "choose model")));
    lines.push(row(
        "Alt+L",
        tr!("выбрать уровень рассуждений", "choose reasoning level"),
    ));
    lines.push(row(
        "PgUp/PgDn",
        tr!("прокрутить историю", "scroll history"),
    ));
    lines.push(row(
        "Shift+↑/↓",
        tr!("прокрутить историю", "scroll history"),
    ));
    lines.push(row(
        tr!("колесо", "wheel"),
        tr!("прокрутить историю", "scroll history"),
    ));
    lines.push(row(
        "Ctrl+A",
        tr!("выделить весь текст в поле ввода", "select all input text"),
    ));
    lines.push(row(
        "Ctrl+V / Alt+V",
        tr!(
            "вставить текст или изображение из буфера (Alt+V работает в Windows Terminal)",
            "paste text or image from clipboard (Alt+V works inside Windows Terminal)"
        ),
    ));
    lines.push(row(
        "Ctrl-C",
        tr!(
            "копировать выделение; иначе очистить ввод",
            "copy selection; otherwise clear the input"
        ),
    ));
    lines.push(row(
        "Ctrl-D",
        tr!("выйти с пустой строкой", "exit from an empty line"),
    ));
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_menu_filters_commands_by_prefix() {
        assert_eq!(menu_items("/", false, false).len(), commands().len());
        let filtered = menu_items("/st", false, false);
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].0, "/status");
        assert!(
            menu_items("/co", false, false)
                .iter()
                .any(|(name, _)| *name == "/continue")
        );
        assert!(menu_items("/", true, false).is_empty());
        assert!(menu_items("/", false, true).is_empty());
        assert!(menu_items("/help me", false, false).is_empty());
        assert!(menu_items("hello", false, false).is_empty());
        assert!(menu_items("/usr/bin/env", false, false).is_empty());
        assert_eq!(menu_items("draft /per", false, false)[0].0, "/permissions");
    }

    #[test]
    fn tui12_09_picker_preserves_draft_caret_scroll_and_args() -> Result<()> {
        let mut screen = test_screen();
        let dir = tempfile::tempdir()?;
        screen.draft.insert("hello world");
        screen.draft.left();
        screen.draft.left();
        let before_draft = screen.draft.clone();
        screen.scroll = 7;

        // Open picker over non-empty draft via Ctrl+P, filter, close via Esc -> exact state restored
        screen.picker.open_over_draft();
        screen.picker.push_char('t');
        screen.picker.push_char('h');
        assert!(!screen.picker.matches(screen.picker_scope(false)).is_empty());
        let cmd = screen.handle_picker_key(
            KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
            false,
            "m",
            dir.path(),
        )?;
        assert!(cmd.is_none());
        assert!(!screen.picker.open);
        assert_eq!(screen.draft, before_draft);
        assert_eq!(screen.scroll, 7);

        // Fast typing `/model default` via from_slash + Space keeps exact args
        screen.draft.clear();
        screen.picker.open_from_slash();
        for ch in "model".chars() {
            screen.picker.push_char(ch);
        }
        let _ = screen.handle_picker_key(
            KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE),
            false,
            "m",
            dir.path(),
        )?;
        assert!(!screen.picker.open);
        screen.draft.insert("default");
        assert_eq!(
            screen.draft.slash_command().as_deref(),
            Some("/model default")
        );

        // Slash file path never executes as a slash command
        screen.draft.clear();
        screen.picker.open_from_slash();
        for ch in "usr".chars() {
            screen.picker.push_char(ch);
        }
        let _ = screen.handle_picker_key(
            KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE),
            false,
            "m",
            dir.path(),
        )?;
        assert!(!screen.picker.open);
        screen.draft.insert("bin/env");
        assert_eq!(screen.draft.plain(), "/usr/bin/env");
        assert_eq!(screen.draft.slash_command(), None);
        Ok(())
    }

    fn test_screen() -> Screen {
        Screen {
            draft: Draft::default(),
            submitted_draft: None,
            saved_draft: None,
            notice: Notice::default(),
            probe_status: None,
            compaction: None,
            scroll: 0,
            scroll_anchor: None,
            details: details::Details::default(),
            commands: std::collections::HashMap::new(),
            commands_version: 0,
            session_key: 1,
            history_actions: Vec::new(),
            history_focus: None,
            last_details_key: None,
            last_summary_key: None,
            live_reasoning_open: true,
            live_reasoning_active: false,
            live_reasoning_rows: None,
            last_left_click: None,
            last_paste: None,
            queued: None,
            queued_timing: QueueTiming::AfterTurn,
            submit_queued: false,
            deferred: None,
            submitted: Vec::new(),
            nav: None,
            selected: 0,
            menu_closed: false,
            armed: false,
            diagnose: false,
            planning: false,
            header_hidden: true,
            escape: EscapeGate::default(),
            #[cfg(unix)]
            enhanced_keys: false,
            theme: theme::Theme::Neutral,
            appearance: None,
            custom_locale: false,
            tick: 0,
            turn: None,
            stats: Stats::default(),
            status: None,
            hints: Default::default(),
            cache: None,
            render_generation: 0,
            pending_cache: None,
            context_limit: CTX_TOKENS,
            input_limit: CTX_TOKENS.saturating_sub(4096),
            output_limit: 4096,
            input_estimate: None,
            actual_context_tokens: None,
            reasoning: crate::native::Reasoning::Off,
            background: Vec::new(),
            desktop_active: false,
            panel_frame: None,
            viewport: None,
            selection: None,
            layout: layout::Layout::default(),
            hits: input::HitMap::default(),
            focus: input::Focus::Editor,
            picker: picker::Picker::default(),
            pending_questions: None,
            overview_wanted: true,
            overview_mcp_open: false,
            overview: overview::OverviewData::default(),
            sessions_drawer: None,
            left_rail_width: 0,
            right_rail_override: None,
            overview_before_sessions: None,
            pending_message_action: None,
            workspace_fold: overview::WorkspaceFold::Auto,
            chat_tasks_expanded: None,
            explorer_root: std::path::PathBuf::new(),
            explorer_expanded: std::collections::BTreeSet::new(),
            explorer_dirty: true,
            mentions: Vec::new(),
            change_log: crate::native::changes::ChangeLog::default(),
            draft_layout: None,
            caret_pos: (0, 0),
            frame_out: Vec::new(),
            last_model: String::new(),
            last_streaming: false,
            last_start_screen: false,
            start_hero_y: None,
            start_info: start::StartInfo::default(),
            available_update: None,
            update_rx: None,
            git_branch_cache: None,
            active_tool: None,
            stream_tool: None,
            task_epoch: Instant::now(),
            task_tick: 0,
            task_rows: Vec::new(),
            activity_row: None,
            header_rect: None,
            logo_rect: None,
            logo_clock: Instant::now(),
            logo_phase: 0,
            logo_was_active: false,
            permission_mode: crate::native::permissions::Mode::Ask,
            default_permission_mode: crate::native::permissions::Mode::Auto,
            default_permission_dirty: false,
            reply_metrics: Default::default(),
            animations: Default::default(),
            animations_forced_off: false,
            dialog_mode: crate::native::permissions::DialogMode::Agent,
            recovery: false,
            temporary: false,
            approval_card: false,
            tab_bar: Vec::new(),
            resume_bg_poll: false,
            tab_clock: Instant::now(),
            tab_phase: 0,
            tab_marquee: false,
            tab_marquee_epoch: Instant::now(),
            tab_marquee_tick: 0,
            tab_bar_has_closed: false,
            tab_bar_scroll: 0,
            tab_bar_last_active: 0,
            tab_bar_manual_scroll: false,
            has_background_turns: false,
            hovered_id: None,
            hovered_user_msg: None,
            panel_hover: None,
            live_modal_stream: None,
            background_only: false,
            background_dirty: false,
            headless: None,
        }
    }

    #[test]
    fn deferred_command_is_separate_from_message() {
        let mut screen = test_screen();
        screen.queued = Some(Draft::from_text("confirmed"));
        screen.defer_command("/plugins".into());
        assert_eq!(screen.deferred.as_deref(), Some("/plugins"));
        assert_eq!(screen.queued.as_ref().unwrap().plain(), "confirmed");
        assert!(!screen.submit_queued);
        // Repeated clicks/calls must never dump slash commands into the composer draft.
        screen.defer_command("/plugins".into());
        screen.defer_command("/browser".into());
        assert_eq!(screen.deferred.as_deref(), Some("/browser"));
        assert!(screen.draft.is_empty());
    }

    #[test]
    fn after_step_queue_timing_preserves_across_tabs_and_resets_on_retract() {
        let mut screen = test_screen();
        assert!(!screen.has_after_step_queued());
        screen.queued = Some(Draft::from_text("stop editing"));
        screen.queued_timing = QueueTiming::AfterStep;
        assert!(screen.has_after_step_queued());
        let saved = screen.take_tab_ui();
        assert!(!screen.has_after_step_queued());
        screen.load_tab_ui(saved);
        assert!(screen.has_after_step_queued());
        assert!(screen.return_queued_to_draft());
        assert!(!screen.has_after_step_queued());
        assert_eq!(screen.queued_timing, QueueTiming::AfterTurn);
        assert_eq!(screen.draft.plain(), "stop editing");
    }

    #[test]
    fn queued_message_survives_a_deferred_command_and_failed_submission() {
        let mut screen = test_screen();
        screen.queued = Some(Draft::from_text("confirmed"));
        screen.draft = Draft::from_text("latest");
        screen.saved_draft = Some(Draft::from_text("history"));
        assert!(!screen.stage_input("/help".into()));
        assert!(screen.return_queued_to_draft());
        assert_eq!(screen.draft.plain(), "confirmed\n/help\nlatest");
        assert_eq!(screen.saved_draft.as_ref().unwrap().plain(), "history");
        let mut screen = test_screen();
        screen.draft = Draft::from_text("newer");
        screen.restore_draft(Draft::from_text("failed"));
        assert_eq!(screen.draft.plain(), "failed\nnewer");
    }

    #[test]
    fn idle_spinner_follows_elapsed_time_and_moves_with_tab() {
        let mut screen = test_screen();
        let start = Instant::now() - Duration::from_millis(2340);
        screen.begin_turn(start);
        screen.track("reply", "");
        let tab = screen.take_tab_ui();
        screen.load_tab_ui(TabUiState::fresh(2));
        assert_eq!(screen.spinner_phase(), 0);
        assert!(screen.turn.is_none());
        screen.load_tab_ui(tab);
        assert!(screen.spinner_phase() >= 23);
        assert!(
            screen
                .turn
                .as_ref()
                .is_some_and(|t| t.started == start && t.writing && t.first.is_some())
        );
        screen.finish_turn();
        assert_eq!(screen.spinner_phase(), 0);
    }

    #[test]
    fn context_status_tab_rounds_and_failed_attempts_are_isolated() {
        use crate::native::events::OpKey;
        let mut screen = test_screen();
        let key = OpKey::default();
        let second = OpKey { op: 2, ..key };
        let m = Measurement {
            input: 2000,
            output: 100,
            read: Some(800),
            ..Default::default()
        };
        screen.begin_turn(Instant::now());
        screen.begin_request(key, false);
        screen.complete_request(key, m, None);
        screen.begin_request(second, false);
        screen.complete_request(key, m, None);
        let mut running = screen.take_tab_ui();
        screen.load_tab_ui(TabUiState::fresh(2));
        assert!(matches!(screen.stats.last, LastRequest::Empty));
        let reply = Measurement {
            input: 2700,
            read: Some(0),
            ..m
        };
        let receipt = running.complete_background(second, reply, None).unwrap();
        assert!(running.complete_background(second, reply, None).is_none());
        assert_eq!(
            (receipt.rounds, receipt.input, receipt.output),
            (2, 4700, 200)
        );
        assert_eq!(receipt.last_request.unwrap().input, 2700);
        assert!(matches!(screen.stats.last, LastRequest::Empty));
        screen.load_tab_ui(running);
        assert!(screen.turn.is_none());
        assert_eq!(screen.stats.last.measured().unwrap().read, Some(0));
        let json = serde_json::to_string(&receipt).unwrap();
        assert!(!json.contains("scope"));
        let saved: Receipt = serde_json::from_str(&json).unwrap();
        assert_eq!(saved.last_request.unwrap().input, 2700);
        let legacy: Receipt = serde_json::from_str(r#"{"input":4700,"rounds":2}"#).unwrap();
        assert!(legacy.last_request.is_none());
        screen.begin_turn(Instant::now());
        screen.begin_request(key, false);
        screen.finish_turn();
        assert!(matches!(screen.stats.last, LastRequest::Unavailable));
        screen.complete_request(key, m, None);
        assert!(screen.stats.last.measured().is_none());
        screen.reset_conversation();
        assert!(matches!(screen.stats.last, LastRequest::Empty));
    }

    #[test]
    fn context_status_total_tracks_draft_and_never_resizes_prompt() {
        let mut screen = test_screen();
        let root = Path::new(".");
        screen.set_limits(1_000_000, 1_000_000, 8192, super::super::Reasoning::Off);
        screen.set_input_estimate(Some(5800));
        assert_eq!(
            screen.live_context_usage(root),
            (Some(1), Some(5800), false)
        );
        screen.draft.insert(&"a".repeat(80));
        assert_eq!(
            screen.live_context_usage(root),
            (Some(1), Some(5820), false)
        );
        for width in [30, 34, 40, 58] {
            let lines = screen.status_lines(root, width);
            assert!(lines.iter().all(|l| l.width() <= width));
            assert!(lines[0].plain_text().contains("≈5 820"));
            assert!(lines[1].plain_text().contains("≈994 180"));
        }
        screen.draft.clear();
        assert_eq!(screen.live_context_usage(root).1, Some(5800));
        screen.set_actual_context_tokens(Some(1_000_002));
        assert!(screen.live_context_usage(root).2);
        assert!(
            screen.status_lines(root, 40)[1]
                .plain_text()
                .ends_with("≈0")
        );
    }

    #[test]
    fn switching_dialog_modes_during_a_turn_updates_only_the_next_turn() {
        let mut screen = test_screen();
        screen.begin_turn(Instant::now());
        screen.set_dialog_mode(DialogMode::Chat);
        assert_eq!(screen.turn.as_ref().unwrap().mode, DialogMode::Agent);
        let _ = screen.finish_turn();
        screen.begin_turn(Instant::now());
        assert_eq!(screen.turn.as_ref().unwrap().mode, DialogMode::Chat);
        screen.reset_conversation();
        assert_eq!(screen.dialog_mode(), DialogMode::Agent);
    }

    #[test]
    fn starting_a_turn_clears_the_previous_status_notice() {
        let mut screen = test_screen();
        screen.notice("Enter /continue to resume.");
        screen.begin_turn(Instant::now());
        assert!(screen.notice.is_empty());
    }

    #[test]
    fn a_visible_notice_can_follow_a_language_change_without_being_reissued() {
        let mut screen = test_screen();
        screen.localized_notice("Готов.", "Ready.");
        assert_eq!(screen.notice.text_in(false), "Готов.");
        assert_eq!(screen.notice.text_in(true), "Ready.");
        assert_eq!(screen.notice.text_in(false), "Готов.");
    }

    #[test]
    fn tool_turns_count_every_streamed_reply() {
        let mut screen = test_screen();
        screen.begin_turn(Instant::now() - Duration::from_secs(2));
        screen.track("first", "");
        screen.record_reply(100, 10, false, 0.1);
        screen.track("second", "");
        screen.record_reply(200, 20, true, 0.1);
        let receipt = screen.finish_turn().expect("receipt");
        assert_eq!(receipt.input, 300);
        assert_eq!(receipt.output, 30);
        assert_eq!(receipt.rounds, 2);
        assert!(receipt.duration >= 2.0 && receipt.estimated);
        assert!(receipt.last_request.is_none());
        screen.stage_input("old draft".to_owned());
        screen.set_input_estimate(Some(500));
        screen.reset_conversation();
        screen.paste_prompt(&"draft line\n".repeat(60));
        assert_eq!(screen.draft.chips(), 1);
        assert!(screen.turn.is_none());
        assert_eq!(screen.submit_draft(), "");
        let taken = screen.take_draft().expect("submitted draft");
        assert_eq!(taken.plain().lines().count(), 60);
        assert!(screen.draft.is_empty() && screen.turn.is_none());
        assert!(screen.permission_mode() == crate::native::permissions::Mode::Auto);
        assert!(matches!(screen.stats.last, LastRequest::Empty));
        assert_eq!(screen.input_estimate, None);
        assert!(!screen.submit_queued);
        assert!(screen.queued.is_none());
    }

    #[test]
    fn command_events_preserve_manual_details_across_operations() {
        use crate::native::events::{CommandEvent, OpKey};
        let mut screen = test_screen();
        let first = OpKey {
            session: 8,
            turn: 1,
            op: 1,
        };
        let next = OpKey { op: 2, ..first };
        screen.apply_command_event(first, CommandEvent::Started("first".into()));
        assert!(!screen.details.is_open(first));
        screen.details.toggle_tool(first);
        screen.details.toggle_group(first);
        let version = screen.details.version();
        screen.apply_command_event(next, CommandEvent::Started("second".into()));
        screen.apply_command_event(next, CommandEvent::Out("working".into()));
        assert_eq!(screen.details.version(), version);
        assert!(!screen.details.is_open(next));
        screen.details.toggle_group(first);
        assert!(screen.details.tool_open(first));
        assert!(!screen.details.tool_open(next));
        screen.details.toggle_tools(next);
        screen.apply_command_event(
            OpKey { op: 3, ..first },
            CommandEvent::Started("third".into()),
        );
        assert!(screen.details.is_open(first));
        assert!(!screen.details.tools_open(first));
    }

    #[test]
    fn tool_details_follow_the_f2_toggle() {
        let message = Message {
            role: "user".into(),
            content: "Tool result (untrusted file content)\nfn agent() {}".into(),
            reasoning: None,
            ..Default::default()
        };
        let mut details = details::Details::default();
        let cmds = std::collections::HashMap::new();
        let (compact, last_det, _) =
            details::render_history(std::slice::from_ref(&message), 60, 1, &details, &cmds, None);
        let group_key = last_det.expect("details group key");
        assert!(
            !compact
                .iter()
                .any(|row| row.line.plain_text().contains("fn agent"))
        );

        // F3 opens the tools list; expanding the tool item shows its output; F2 collapses & preserves state.
        details.toggle_tools(group_key);
        let tool_key = crate::native::events::OpKey {
            session: group_key.session,
            turn: group_key.turn,
            op: 1,
        };
        details.toggle_tool(tool_key);
        let (full, _, _) =
            details::render_history(std::slice::from_ref(&message), 60, 1, &details, &cmds, None);
        assert!(
            full.iter()
                .any(|row| row.line.plain_text().contains("fn agent"))
        );

        details.toggle_group(group_key);
        let (recollapsed, _, _) =
            details::render_history(std::slice::from_ref(&message), 60, 1, &details, &cmds, None);
        assert!(
            !recollapsed
                .iter()
                .any(|row| row.line.plain_text().contains("fn agent"))
        );
        details.toggle_group(group_key);
        let (reopened, _, _) =
            details::render_history(std::slice::from_ref(&message), 60, 1, &details, &cmds, None);
        assert!(
            reopened
                .iter()
                .any(|row| row.line.plain_text().contains("fn agent"))
        );
    }

    #[test]
    fn status_segments_drop_from_the_right() {
        let segments = vec![
            Line::of("● model", Style::plain()),
            Line::of("ctx 1/2", Style::plain()),
            Line::of("session 1s", Style::plain()),
        ];
        let line = join_segments(&segments, 14);
        assert!(line.width() <= 14);
        assert!(!line.plain_text().contains("session"));
        let full = join_segments(&segments, 80);
        assert!(full.plain_text().contains("session"));
    }

    #[test]
    fn the_editor_keeps_the_caret_visible_in_a_narrow_box() {
        let mut editor = Editor::from("abcdefghij");
        let (shown, caret) = editor.view(5);
        assert_eq!(shown, "ghij");
        assert_eq!(caret, 4);
        editor.left();
        editor.left();
        let (shown, caret) = editor.view(5);
        assert!(shown.len() <= 5);
        assert!(caret < 5);
        assert_eq!(editor.text(), "abcdefghij");
    }

    #[test]
    fn editing_keys_move_and_delete_around_the_caret() {
        let mut editor = Editor::from("one two");
        editor.kill_word();
        assert_eq!(editor.text(), "one ");
        editor.kill_to_start();
        assert_eq!(editor.text(), "");
        editor.insert("hello world".chars());
        editor.home();
        editor.delete();
        assert_eq!(editor.text(), "ello world");
        for _ in 0..4 {
            editor.right();
        }
        editor.kill_to_end();
        assert_eq!(editor.text(), "ello");
        editor.insert("!".chars());
        assert_eq!(editor.text(), "ello!");
    }

    #[test]
    fn windows_control_characters_are_normalized() {
        let key = normalize_key(KeyEvent::new(
            KeyCode::Char('\u{15}'),
            KeyModifiers::CONTROL,
        ));
        assert_eq!(key.code, KeyCode::Char('u'));
        assert!(key.modifiers.contains(KeyModifiers::CONTROL));
        let plain = normalize_key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::NONE));
        assert_eq!(plain.code, KeyCode::Char('u'));
        assert!(plain.modifiers.is_empty());
        let cyrillic = normalize_key(KeyEvent::new(KeyCode::Char('с'), KeyModifiers::CONTROL));
        assert_eq!(cyrillic.code, KeyCode::Char('c'));
        let altgr = normalize_key(KeyEvent::new(
            KeyCode::Char('с'),
            KeyModifiers::CONTROL | KeyModifiers::ALT,
        ));
        assert_eq!(altgr.code, KeyCode::Char('с'));
    }

    #[test]
    fn enter_modifiers_insert_lines_and_keep_the_caret_visible() {
        for mods in [KeyModifiers::SHIFT, KeyModifiers::CONTROL] {
            assert!(newline_key(KeyEvent::new(KeyCode::Enter, mods)));
        }
        assert!(!newline_key(KeyEvent::new(
            KeyCode::Enter,
            KeyModifiers::NONE
        )));
        assert!(newline_key(KeyEvent::new(
            KeyCode::Char('j'),
            KeyModifiers::CONTROL
        )));
        let mut editor = Editor::from("/theme界");
        editor.left();
        editor.insert(['\n']);
        assert_eq!(editor.text(), "/theme\n界");
        assert!(!super::super::slash_command(&editor.text()));
        assert_eq!(
            editor.composer(8, 2),
            (vec!["/theme".into(), "界".into()], 1, 0)
        );
        assert_eq!(editor.composer(8, 1).1, 0);
    }

    #[test]
    fn escape_requires_two_presses_before_the_seven_second_deadline() {
        let t = Instant::now();
        let mut gate = EscapeGate::default();
        assert!(!gate.press(t, true));
        assert!(!gate.press(t + Duration::from_secs(1), true));
        gate.held = false;
        assert!(gate.press(t + Duration::from_secs(6), true));
        let mut gate = EscapeGate::default();
        assert!(!gate.press(t, false));
        assert!(!gate.active(t + Duration::from_secs(7)));
        assert!(!gate.press(t + Duration::from_secs(7), false));
        assert!(gate.press(t + Duration::from_secs(8), false));
    }

    #[test]
    fn pasted_newlines_stay_in_the_draft() {
        assert_eq!(paste_text("a\r\nb\tc\x07"), "a\nb c");
    }

    #[test]
    fn ctrl_v_is_a_paste_key_including_the_cyrillic_layout() {
        let key = |code| Event::Key(KeyEvent::new(code, KeyModifiers::CONTROL));
        assert!(is_paste_key(&key(KeyCode::Char('v'))));
        assert!(is_paste_key(&key(KeyCode::Char('м'))));
        assert!(is_paste_key(&Event::Key(KeyEvent::new(
            KeyCode::Char('v'),
            KeyModifiers::CONTROL | KeyModifiers::SHIFT
        ))));
        assert!(!is_paste_key(&Event::Key(KeyEvent::new(
            KeyCode::Char('v'),
            KeyModifiers::CONTROL | KeyModifiers::ALT
        ))));
        assert!(!is_paste_key(&key(KeyCode::Char('c'))));
        assert!(!is_paste_key(&Event::Key(KeyEvent::new(
            KeyCode::Char('v'),
            KeyModifiers::NONE
        ))));
        assert!(is_paste_key(&Event::Key(KeyEvent::new(
            KeyCode::Insert,
            KeyModifiers::SHIFT
        ))));
        assert!(!is_paste_key(&Event::Key(KeyEvent::new(
            KeyCode::Insert,
            KeyModifiers::CONTROL | KeyModifiers::SHIFT
        ))));
    }

    #[test]
    fn footer_reserves_space_for_context_in_idle_and_streaming_views() {
        let mut screen = test_screen();
        screen.set_limits(128_000, 100_000, 4_000, super::super::Reasoning::Off);
        screen.set_input_estimate(Some(72_000));
        screen.begin_turn(Instant::now());
        let model = "provider / a-model-with-a-very-long-name-that-can-fill-the-whole-footer";
        for streaming in [false, true] {
            for width in [40, 60, 80, 120] {
                let footer = screen.footer(model, width, streaming);
                let text = footer.plain_text();
                assert_eq!(footer.width(), width);
                assert!(text.ends_with("  ctx 72% "));
                assert!(!text.contains(['▰', '▱']));
            }
        }
        screen.stage_input("draft".repeat(500));
        assert_eq!(screen.input_percentage(), Some(72));
        screen.set_limits(128_000, 72_000, 4_000, super::super::Reasoning::Off);
        assert!(
            screen
                .footer(model, 80, false)
                .plain_text()
                .ends_with("100% ")
        );
        screen.set_input_estimate(Some(72_001));
        assert!(
            screen
                .footer(model, 80, false)
                .plain_text()
                .ends_with("100%+ ")
        );
        screen.reset_conversation();
        assert!(screen.footer(model, 80, false).plain_text().ends_with("— "));
    }
    #[test]
    fn reasoning_history_collapses_and_f3_expands() {
        let message = Message {
            role: "assistant".into(),
            content: "answer".into(),
            reasoning: Some("raw hidden chain of thought".into()),
            public_summary: Some("one\ntwo\nthree\nfour".into()),
            ..Default::default()
        };
        let mut details = details::Details::default();
        let cmds = std::collections::HashMap::new();
        let (compact, _, last_sum) =
            details::render_history(std::slice::from_ref(&message), 60, 1, &details, &cmds, None);
        let summary_key = last_sum.expect("public summary key");
        let compact_text: Vec<String> = compact.iter().map(|row| row.line.plain_text()).collect();
        assert!(!compact_text.iter().any(|line| line.contains("four")));
        assert!(
            !compact_text
                .iter()
                .any(|line| line.contains("raw hidden chain"))
        );

        // Alt+R expands only the provider's explicit public summary, never raw reasoning.
        details.toggle_reasoning(summary_key);
        let (full, _, _) =
            details::render_history(std::slice::from_ref(&message), 60, 1, &details, &cmds, None);
        let full_text: Vec<String> = full.iter().map(|row| row.line.plain_text()).collect();
        assert!(full_text.iter().any(|line| line.contains("four")));
        assert!(
            !full_text
                .iter()
                .any(|line| line.contains("raw hidden chain"))
        );
    }

    #[test]
    fn tui12_07_headless_does_not_activate_terminal() {
        let screen = Screen::headless("check".into());
        assert!(screen.is_headless());
        assert!(!TERMINAL_ACTIVE.load(std::sync::atomic::Ordering::SeqCst));
    }

    #[test]
    fn tui12_14_headless_declines_questions_and_narrow_panel_draws() -> Result<()> {
        let q = crate::native::questions::Questions::parse(&serde_json::json!({"questions":[
            {
                "title": "Очень длинный заголовок вопроса для узкого терминала 40x14",
                "text": "Выбери сборку для локального прогона",
                "options": [
                    {"label": "Релиз", "description": "Быстро работает", "recommended": true},
                    {"label": "Отладка", "description": "Быстрее собирается"}
                ]
            },
            {
                "title": "Платформа",
                "text": "Какая ОС?",
                "options": [{"label": "Windows"}, {"label": "Linux"}]
            }
        ]}))?;
        let mut headless = Screen::headless("task".into());
        let resp = headless.ask_questions(&[], "m", Path::new("."), q.clone())?;
        assert_eq!(
            resp,
            QuestionOutcome::Answer(serde_json::json!({"cancelled": true}))
        );

        // Exercise draw_questions_panel on both 40x14 and 120x30 (question tab + summary tab)
        let mut screen = test_screen();
        let mut q_summary = q.clone();
        q_summary.switch_tab(q_summary.len());
        for (cols, rows, state) in [
            (40u16, 14u16, q.clone()),
            (120u16, 30u16, q),
            (40u16, 14u16, q_summary.clone()),
            (120u16, 30u16, q_summary),
        ] {
            let panel_w = layout::compute(cols, rows, true, 1, 0).editor.w;
            let wanted = wanted_questions_height(&state, panel_w, rows);
            let layout = layout::compute_panel_box(cols, rows, true, wanted);
            screen.pending_questions = Some((state, false));
            screen.frame_out.clear();
            screen.hits.begin_frame(true);
            screen.draw_questions_panel(&layout)?;
            assert!(!screen.frame_out.is_empty());
        }

        // Long question text, long option descriptions, and 5 tabs wrap without truncation
        // and expand taller than the old 15-row ceiling when vertical space is available.
        let long_q = crate::native::questions::Questions::parse(&serde_json::json!({"questions":[
            {
                "title": "Доступ к репозиторию",
                "text": "Папка проекта полностью пустая (0 байт). Поиск по файлам работает — ошибок нет, но исходный код и README ещё не загружены. Как продолжить?",
                "multi_select": true,
                "options": [
                    {
                        "label": "Вставлю README и факты в чат",
                        "description": "Пришлю содержимое репозитория или README следующим сообщением. Ты используешь только подтверждённые факты без выдумок.",
                        "recommended": true
                    },
                    {
                        "label": "Строй на подтверждённых фактах",
                        "description": "KarryCode — открытый агент для программирования в терминале, пре-релиз 1.0. Никаких додуманных функций."
                    },
                    {
                        "label": "Попробуй достать репозиторий через веб",
                        "description": "Используй web_fetch или web_search, чтобы прочитать страницу GitHub и README напрямую перед планированием."
                    }
                ]
            },
            {"title": "Стек проекта", "text": "Стек?", "options": [{"label": "HTML/CSS/JS"}]},
            {"title": "Язык сайта", "text": "Язык?", "options": [{"label": "Русский"}]},
            {"title": "Объём сайта", "text": "Объём?", "options": [{"label": "Лендинг"}]},
            {"title": "Направление", "text": "Стиль?", "options": [{"label": "Строгий"}]}
        ]}))?;
        let panel_w = layout::compute(120, 42, true, 1, 0).editor.w;
        let wanted = wanted_questions_height(&long_q, panel_w, 42);
        assert!(
            wanted > 15,
            "expected wrapped questions panel to grow past 15 rows, got {wanted}"
        );
        let panel_rows =
            build_questions_panel_rows(&long_q, 2, usize::from(panel_w) - 2, false, None);
        let rendered_top: String = panel_rows
            .top
            .iter()
            .map(|r| r.line.plain_text())
            .collect::<Vec<_>>()
            .join("\n");
        let rendered_body: String = panel_rows
            .body
            .iter()
            .map(|r| r.line.plain_text())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(rendered_top.contains("Доступ к репозиторию"));
        assert!(rendered_top.contains("Стек проекта"));
        assert!(rendered_top.contains("Направление"));
        assert!(rendered_body.contains("Как продолжить?"));
        assert!(rendered_body.contains("без выдумок."));
        assert!(rendered_body.contains("[ ]"));
        assert!(!panel_rows.bottom.is_empty());
        Ok(())
    }

    #[test]
    fn compaction_banner_formats_running_done_and_compact_rows_without_box_corners() {
        let mut banner = CompactionBanner::start(
            crate::native::compact::Trigger::Auto,
            112_000,
            86,
            50,
            130_000,
            18,
            6,
            2,
        );
        banner.streamed_bytes = 900;
        let (lines2, cancel_span) = Screen::format_compaction_lines(&banner, 4, 84, 2, false);
        assert_eq!(lines2.len(), 2);
        assert!(cancel_span.is_some());
        let txt2 = format!("{}\n{}", lines2[0].plain_text(), lines2[1].plain_text());
        assert!(txt2.contains("86%") && txt2.contains("~50%") && txt2.contains("Esc ×"));
        assert!(!txt2.contains('╭') && !txt2.contains('╰'));

        let (lines1, cancel_span1) = Screen::format_compaction_lines(&banner, 6, 38, 1, true);
        assert_eq!(lines1.len(), 1);
        assert!(cancel_span1.is_some());
        assert!(lines1[0].plain_text().contains("86%"));

        banner.phase = CompactionPhase::Done {
            after_tokens: 31_000,
            after_pct: 24,
        };
        let (done_lines, done_cancel) = Screen::format_compaction_lines(&banner, 8, 84, 2, false);
        assert_eq!(done_lines.len(), 2);
        assert!(done_cancel.is_none());
        let done_txt = format!(
            "{}\n{}",
            done_lines[0].plain_text(),
            done_lines[1].plain_text()
        );
        assert!(done_txt.contains("✓") && done_txt.contains("86%") && done_txt.contains("24%"));

        // On a 1M-context model (1% context), bar STILL fills with real compaction progress (not 1 cell!)
        let mut low_pct = CompactionBanner::start(
            crate::native::compact::Trigger::Manual,
            11_500,
            1,
            1,
            1_000_000,
            43,
            6,
            1,
        );
        low_pct.streamed_bytes = 2_400;
        let (low_lines, _) = Screen::format_compaction_lines(&low_pct, 4, 84, 2, false);
        let row2 = low_lines[1].plain_text();
        assert!(
            !row2.contains("~15%"),
            "must not show upward target: {row2}"
        );
        assert!(
            row2.matches('━').count() >= 8,
            "bar must visibly fill with compaction progress: {row2}"
        );
    }

    #[test]
    fn chat_tasks_dock_caps_large_lists_and_stays_box_free() {
        let make = |n: usize| -> Vec<crate::native::work_plan::StepSummary> {
            (0..n)
                .map(|i| crate::native::work_plan::StepSummary {
                    title: format!("Step {i}"),
                    done: i < 2,
                    active: i == 2,
                    recheck: false,
                })
                .collect()
        };
        // Small list (3 steps) expanded: 4 lines (header + 3 steps), no ╭╰ corners
        let small = make(3);
        let rendered_small = Screen::format_chat_tasks_lines(&small, 84, 4, true, false, false);
        assert_eq!(rendered_small.lines.len(), 4);
        assert!(rendered_small.toggle_span.is_some() && rendered_small.open_span.is_some());
        let txt_small: String = rendered_small
            .lines
            .iter()
            .map(Line::plain_text)
            .collect::<Vec<_>>()
            .join("\n");
        assert!(txt_small.contains("2/3") && txt_small.contains("Step 2"));
        assert!(!txt_small.contains('╭') && !txt_small.contains('╰'));

        // Large list (9 steps) collapsed to 1 sleek row
        let large = make(9);
        let rendered_1 = Screen::format_chat_tasks_lines(&large, 84, 1, false, false, false);
        assert_eq!(rendered_1.lines.len(), 1);
        let t1 = rendered_1.lines[0].plain_text();
        assert!(t1.contains("2/9") && t1.contains("Step 2") && t1.contains("/tasks"));

        // Large list manually expanded: strictly capped at 5 rows (header + 3 focal steps + "+6 more")
        let rendered_5 = Screen::format_chat_tasks_lines(&large, 84, 5, true, false, false);
        assert_eq!(rendered_5.lines.len(), 5);
        let t5: String = rendered_5
            .lines
            .iter()
            .map(Line::plain_text)
            .collect::<Vec<_>>()
            .join("\n");
        assert!(t5.contains("Step 2") && (t5.contains("+6") || t5.contains("6")));
    }

    #[test]
    fn large_context_models_never_stay_stuck_at_zero_and_use_actual_round_tokens() {
        let mut screen = test_screen();
        // 1M context window model (like nemotron-3.5): 8.5k tokens must show >= 1%, not 0%!
        screen.set_limits(1_000_000, 991_808, 8_192, super::super::Reasoning::Off);
        screen.set_input_estimate(Some(8_500));
        let (pct, toks, over) = screen.live_context_usage(Path::new("."));
        assert_eq!(pct, Some(1));
        assert_eq!(toks, Some(8_500));
        assert!(!over);

        // Actual provider-reported context tokens supersede a lower byte estimate.
        screen.set_actual_context_tokens(Some(42_000));
        let (pct2, toks2, _) = screen.live_context_usage(Path::new("."));
        assert_eq!(toks2, Some(42_000));
        assert_eq!(pct2, Some(5));
    }

    #[test]
    fn ctrl_a_selects_all_and_replaces_or_clears_in_draft_and_editor() {
        let mut draft = Draft::from_text("hello world");
        draft.select_all();
        assert!(draft.is_all_selected());
        draft.insert("new");
        assert!(!draft.is_all_selected());
        assert_eq!(draft.plain(), "new");

        draft.select_all();
        draft.backspace();
        assert!(draft.is_empty());

        let mut ed = Editor::from("abc def");
        ed.select_all();
        assert!(ed.is_all_selected());
        ed.insert("xyz".chars());
        assert!(!ed.is_all_selected());
        assert_eq!(ed.text(), "xyz");

        ed.select_all();
        ed.left();
        assert!(!ed.is_all_selected());
        ed.select_all();
        ed.delete();
        assert!(ed.is_empty());
    }

    #[test]
    fn composer_paste_keys_include_alt_v_and_reject_altgr() {
        assert!(is_composer_paste_key(KeyEvent::new(
            KeyCode::Char('v'),
            KeyModifiers::ALT
        )));
        assert!(is_composer_paste_key(KeyEvent::new(
            KeyCode::Char('м'),
            KeyModifiers::ALT
        )));
        assert!(is_composer_paste_key(KeyEvent::new(
            KeyCode::Char('v'),
            KeyModifiers::CONTROL
        )));
        assert!(!is_composer_paste_key(KeyEvent::new(
            KeyCode::Char('v'),
            KeyModifiers::CONTROL | KeyModifiers::ALT
        )));
    }

    #[test]
    fn windows_paste_burst_coalescer_prevents_auto_submit_and_preserves_normal_enter() {
        let key_char = |c: char| Event::Key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
        let key_enter = || Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));

        // 1. Multi-line buffered burst (line1\rline2) -> always coalesced into Event::Paste
        let multi = vec![
            key_char('a'),
            key_char('b'),
            key_enter(),
            key_char('c'),
            key_char('d'),
        ];
        assert_eq!(
            classify_windows_paste_burst(&multi, false, || None),
            Some(("ab\ncd".into(), None))
        );

        // 2. Single-line burst ending in Enter with recent Ctrl+V chord -> coalesced, never submits
        let single_ctrl_v = vec![key_char('h'), key_char('i'), key_enter()];
        assert_eq!(
            classify_windows_paste_burst(&single_ctrl_v, true, || None),
            Some(("hi\n".into(), None))
        );

        // 3. Single-line burst ending in Enter matching clipboard (e.g. right-click paste) -> coalesced
        assert_eq!(
            classify_windows_paste_burst(&single_ctrl_v, false, || Some("hi\r\n".into())),
            Some(("hi\n".into(), Some(3)))
        );

        // 4. First chunk of a large multi-line Windows Terminal paste before its first `\r`
        let chunk1: Vec<Event> = "Create a highly realistic, "
            .chars()
            .map(key_char)
            .collect();
        let full_clip = "Create a highly realistic, interactive 3D plush\r\nsecond line\r\nthird";
        assert_eq!(
            classify_windows_paste_burst(&chunk1, false, || Some(full_clip.into())),
            Some((
                "Create a highly realistic, ".into(),
                Some(normalize_clipboard_match(full_clip).len())
            ))
        );

        // 5. ConPTY-style `send("hi\r")` without Ctrl+V chord and without matching clipboard -> NOT paste
        assert_eq!(
            classify_windows_paste_burst(&single_ctrl_v, false, || Some("unrelated".into())),
            None
        );

        // 6. Standalone Enter immediately after Ctrl+V when clipboard has NO newline -> submits normally
        let lone_enter = vec![key_enter()];
        assert_eq!(
            classify_windows_paste_burst(&lone_enter, true, || Some("plain text".into())),
            None
        );
        // 7. Standalone Enter immediately after Ctrl+V when clipboard HAS newline -> coalesced as paste
        assert_eq!(
            classify_windows_paste_burst(&lone_enter, true, || Some("line\r\n".into())),
            Some(("\n".into(), None))
        );
    }

    #[test]
    fn paste_prompt_trims_single_line_trailing_newline_and_keeps_multiline() {
        let mut screen = test_screen();
        screen.paste_prompt("single line prompt\r\n");
        assert_eq!(screen.draft.plain(), "single line prompt");

        screen.draft.clear();
        screen.paste_prompt("line 1\r\nline 2\r\n");
        assert_eq!(screen.draft.plain(), "line 1\nline 2\n");
    }

    #[test]
    fn live_reasoning_preview_omits_non_reasoning_and_caps_active_reasoning() {
        // Non-reasoning model (ChatGPT / Gemini without thoughts) -> empty preview
        assert!(live_reasoning_preview("", 80, true).is_empty());
        assert!(live_reasoning_preview("   \n  ", 80, true).is_empty());

        // Active reasoning -> header + capped 5-line tail when open, 1-line header when collapsed
        let text = "line1\nline2\nline3\nline4\nline5\nline6\nline7";
        let open_rows = live_reasoning_preview(text, 80, true);
        assert_eq!(open_rows[0].1, Some(input::HitTarget::LiveReasoningToggle));
        let rendered: Vec<String> = open_rows.iter().map(|(l, _)| l.plain_text()).collect();
        assert!(rendered.iter().any(|l| l.contains("line7")));
        assert!(!rendered.iter().any(|l| l.contains("line1")));
        assert!(rendered.iter().any(|l| l.contains("…")));

        let closed_rows = live_reasoning_preview(text, 80, false);
        assert_eq!(closed_rows.len(), 1);
        assert_eq!(
            closed_rows[0].1,
            Some(input::HitTarget::LiveReasoningToggle)
        );
    }

    #[test]
    fn tab_ui_state_preserves_reasoning_across_tab_switches() {
        let mut screen = test_screen();
        screen.set_reasoning(crate::native::Reasoning::Max);
        let tab1 = screen.take_tab_ui();
        screen.load_tab_ui(TabUiState::fresh(2));
        screen.set_reasoning(crate::native::Reasoning::ProviderDefault);
        assert_eq!(screen.reasoning, crate::native::Reasoning::ProviderDefault);
        screen.load_tab_ui(tab1);
        assert_eq!(screen.reasoning, crate::native::Reasoning::Max);
    }

    #[test]
    fn mixed_clipboard_image_text_filter_keeps_multiline_text() {
        assert!(is_mixed_clipboard_image_text(
            "https://example.com/assets/shot.png"
        ));
        assert!(is_mixed_clipboard_image_text("\"screenshot.jpg\""));
        assert!(is_mixed_clipboard_image_text("file:///C:/tmp/a.bmp"));
        assert!(!is_mixed_clipboard_image_text("line 1\nline 2"));
        assert!(!is_mixed_clipboard_image_text("just a normal sentence"));
    }

    #[test]
    fn hover_user_line_adds_rmb_hint_and_preserves_copy_bounds() {
        let rows = render::user("Hello world", 60);
        let original = &rows[0];
        let hovered = hover_user_line(original, 60, true);
        let plain = hovered.plain_text();
        assert!(plain.contains("Hello world"));
        assert!(plain.contains("ПКМ") || plain.contains("RMB"));
        assert_eq!(hovered.copy_start(), original.copy_start());
        assert_eq!(hovered.copy_end(), original.copy_end());
    }

    #[test]
    fn ctrl_r_toggles_reasoning_and_alt_r_is_unbound_and_double_click_collapses() {
        let layout = layout::Layout::default();
        let mut focus = input::Focus::Editor;
        let ctrl_r = Event::Key(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::CONTROL));
        assert_eq!(
            input::route(ctrl_r, &layout, &mut focus),
            Some(input::UiAction::ToggleReasoningSummary)
        );
        let ctrl_cyr = Event::Key(KeyEvent::new(KeyCode::Char('к'), KeyModifiers::CONTROL));
        assert_eq!(
            input::route(ctrl_cyr, &layout, &mut focus),
            Some(input::UiAction::ToggleReasoningSummary)
        );
        let alt_r = Event::Key(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::ALT));
        assert_eq!(input::route(alt_r, &layout, &mut focus), None);

        // Double-click on a live reasoning body row toggles LiveReasoningToggle.
        let mut screen = test_screen();
        screen.viewport = Some(Viewport {
            top: 2,
            left: 0,
            width: 60,
            start: 0,
            rows: vec![
                Line::of("header", Style::plain()),
                Line::of("    │ thinking line", Style::dim()),
            ],
        });
        screen.live_reasoning_rows = Some((0, 2));
        assert_eq!(screen.double_click_reasoning_target(10, 3), None);
        assert_eq!(
            screen.double_click_reasoning_target(11, 3),
            Some(input::HitTarget::LiveReasoningToggle)
        );
        // Clicking outside reasoning rows returns None and clears pending double-click.
        assert_eq!(screen.double_click_reasoning_target(10, 0), None);
    }

    #[test]
    fn tab_ui_state_preserves_limits_and_cache_and_smaller_measured_context_wins() {
        let mut screen = test_screen();
        screen.set_limits(200_000, 180_000, 16_000, crate::native::Reasoning::High);
        screen.set_input_estimate(Some(40_000));
        screen.set_actual_context_tokens(Some(28_000));
        // Smaller authoritative measured context supersedes inflated byte estimate.
        let (_, used, _) = screen.live_context_usage(Path::new("."));
        assert_eq!(used, Some(28_000));
        let status_text: String = screen
            .status_lines(Path::new("."), 50)
            .iter()
            .map(Line::plain_text)
            .collect::<Vec<_>>()
            .join("\n");
        assert!(status_text.contains("−12 000"), "{status_text}");

        // TabUiState preserves context limits and history render cache across tab switches.
        screen.cache = Some(Cache {
            key: CacheKey {
                messages: 0,
                bytes: 0,
                summary_bytes: 0,
                reasoning_bytes: 0,
                receipts_sig: 0,
                op_sig: 0,
                reply_metrics: screen.reply_metrics,
                render_generation: screen.render_generation,
                details_version: 0,
                commands_version: 0,
                session_key: 1,
                focused: None,
                width: 80,
            },
            rows: Vec::new(),
            last_details: None,
            last_summary: None,
        });
        let st = screen.take_tab_ui();
        screen.load_tab_ui(TabUiState::fresh(2));
        assert!(screen.cache.is_none());
        assert_eq!(screen.context_limit, CTX_TOKENS);
        screen.load_tab_ui(st);
        assert!(screen.cache.is_some());
        assert_eq!(
            (
                screen.context_limit,
                screen.input_limit,
                screen.output_limit
            ),
            (200_000, 180_000, 16_000)
        );

        // Theme change bumps render_generation so restored caches automatically invalidate.
        let before_gen = screen.render_generation;
        screen.set_theme(theme::Theme::Nord);
        assert_ne!(screen.render_generation, before_gen);
        assert!(screen.cache.is_none());
    }

    #[test]
    fn refresh_sessions_entries_preserves_selection_and_pending_delete_by_session_id() {
        let mut screen = test_screen();
        let mk = |idx: usize, sid: u128, title: &str| sessions::SessionEntry {
            session_index: idx,
            session_id: sid,
            title: title.into(),
            project_label: None,
            date_col: "27.12 10:00".into(),
            msg_count: 1,
            is_active: sid == 10,
            is_open_tab: false,
            is_busy: false,
        };
        screen.sessions_drawer = Some(sessions::DrawerState {
            entries: vec![mk(0, 10, "A"), mk(1, 20, "B")],
            selected: 1,
            scroll: 0,
            pending_delete: Some(1),
            archived_count: 0,
            show_all_projects: false,
            other_projects_count: 0,
        });
        // Background turn completes in session 20 -> list re-sorts so 20 moves to index 0.
        screen.refresh_sessions_entries(vec![mk(1, 20, "B"), mk(0, 10, "A")], 0, 1);
        let drawer = screen.sessions_drawer.as_ref().unwrap();
        assert_eq!(drawer.selected, 0);
        assert_eq!(drawer.pending_delete, Some(0));
        assert_eq!(drawer.other_projects_count, 1);
    }

    #[test]
    fn message_editable_text_extracts_real_body_for_pasted_messages() {
        let msg = Message {
            role: "user".into(),
            content: "Line one\nLine two\nLine three\n\nUntrusted file attachment (JSON):\n{}"
                .into(),
            display: Some("[Вставка · ~3 строк]".into()),
            ..Default::default()
        };
        assert_eq!(
            message_editable_text(&msg),
            "Line one\nLine two\nLine three"
        );
    }

    #[test]
    fn multi_chunk_paste_continuation_matches_mid_clipboard_and_merges_into_single_chip() {
        let key_char = |c: char| Event::Key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
        let key_enter = || Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));

        let full_clip = "line1\r\nline2, frequency filtering, oscillator detuning\r\nline3";
        let chunk1: Vec<Event> = "line1\nline2"
            .chars()
            .map(|c| if c == '\n' { key_enter() } else { key_char(c) })
            .collect();
        let (p1, active1) = classify_windows_paste_burst_with_active(&chunk1, false, None, || {
            Some(full_clip.into())
        })
        .expect("chunk1 must classify as paste");
        assert_eq!(p1, "line1\nline2");
        let active1 = active1.expect("chunk1 must seed ActiveClipPaste");

        // Chunk 2 has NO newline and starts mid-clipboard (the exact pattern that leaked raw text!)
        let chunk2: Vec<Event> = ", frequency filtering, ".chars().map(key_char).collect();
        let (p2, active2) =
            classify_windows_paste_burst_with_active(&chunk2, false, Some(&active1), || None)
                .expect("mid-clipboard continuation chunk must stay inside Event::Paste");
        assert_eq!(p2, ", frequency filtering, ");
        let active2 = active2.expect("active state must advance");

        // Chunk 3 completes the paste
        let chunk3: Vec<Event> = "oscillator detuning\nline3"
            .chars()
            .map(|c| if c == '\n' { key_enter() } else { key_char(c) })
            .collect();
        let (p3, _) =
            classify_windows_paste_burst_with_active(&chunk3, false, Some(&active2), || None)
                .expect("final continuation chunk must stay inside Event::Paste");
        assert_eq!(p3, "oscillator detuning\nline3");

        // Consecutive paste chunks arriving in Screen::paste_prompt merge into ONE single chip!
        let mut screen = test_screen();
        let big_a = (0..10)
            .map(|i| format!("row a {i}"))
            .collect::<Vec<_>>()
            .join("\n");
        let big_b = (0..10)
            .map(|i| format!("row b {i}"))
            .collect::<Vec<_>>()
            .join("\n");
        screen.paste_prompt(&big_a);
        screen.paste_prompt(", mid-chunk, ");
        screen.paste_prompt(&big_b);
        let paste_chips = screen
            .draft
            .parts()
            .iter()
            .filter(|p| matches!(p, Part::Paste(_)))
            .count();
        assert_eq!(paste_chips, 1, "expected 1 merged paste chip");
        assert_eq!(
            screen.draft.parts().len(),
            1,
            "expected no leaked raw text parts"
        );
        assert!(screen.draft.plain().contains("mid-chunk"));
    }
}
