//! Presentation for the built-in agent: palette, styled lines, word wrap,
//! markdown-ish blocks and the KarryCode mark.
//!
//! The layout follows the agent console design: a green mark in the header,
//! a boxed prompt, a status line and shaded code blocks. Everything here is
//! pure so it can be tested without a terminal.

use crossterm::style::Color;
use std::sync::{Arc, LazyLock};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

pub const BRAND: Color = Color::Rgb {
    r: 181,
    g: 214,
    b: 178,
};
pub const FG: Color = Color::Rgb {
    r: 236,
    g: 240,
    b: 234,
};
pub const DIM: Color = Color::Rgb {
    r: 124,
    g: 138,
    b: 130,
};
pub const LINE: Color = Color::Rgb {
    r: 74,
    g: 94,
    b: 80,
};
pub const CODE: Color = Color::Rgb {
    r: 30,
    g: 37,
    b: 36,
};
pub const CODEFG: Color = Color::Rgb {
    r: 200,
    g: 214,
    b: 204,
};
/// Muted amber for warnings and declined actions; stays inside the sage palette.
pub const WARN: Color = Color::Rgb {
    r: 214,
    g: 168,
    b: 120,
};
/// Semantic surface & diff markers mapped through `theme::resolve`.
pub const BG: Color = Color::Rgb {
    r: 20,
    g: 22,
    b: 25,
};
pub const SURFACE: Color = Color::Rgb {
    r: 29,
    g: 32,
    b: 37,
};
pub const INPUT_BG: Color = Color::Rgb {
    r: 24,
    g: 28,
    b: 33,
};
pub const INPUT_FG: Color = Color::Rgb {
    r: 242,
    g: 245,
    b: 250,
};
pub const SETTINGS_BG: Color = Color::Rgb {
    r: 32,
    g: 38,
    b: 46,
};
pub const DIVIDER: Color = Color::Rgb {
    r: 52,
    g: 63,
    b: 78,
};
pub const CHIP_BG: Color = Color::Rgb {
    r: 44,
    g: 54,
    b: 67,
};
pub const ADD: Color = Color::Rgb {
    r: 142,
    g: 211,
    b: 180,
};
pub const DEL: Color = Color::Rgb {
    r: 212,
    g: 161,
    b: 190,
};
pub const SPIN: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

const MARK: usize = 16;
// Coverage of the letter (1–4) and dash (a–d), sampled from assets/logo-transparent.svg.
const MARK_PIXELS: [&[u8; MARK]; MARK] = [
    b"................",
    b"1443.....144431.",
    b"1444....144441..",
    b"1444...144441...",
    b"1444..144441....",
    b"1444.144441.....",
    b"1444144441......",
    b"144444441.bdddc.",
    b"14444441..bdddc.",
    b"144434113.......",
    b"1444.1.443......",
    b"1444...4443.....",
    b"1444...34443....",
    b"1444....34443...",
    b"1443.....24443..",
    b"................",
];
const MARK_DASH: [f32; 3] = [70., 236., 161.];

#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub struct Style {
    pub fg: Option<Color>,
    pub bg: Option<Color>,
    pub bold: bool,
    pub italic: bool,
    pub crossed: bool,
    pub reversed: bool,
    pub literal_colors: bool,
}

impl Style {
    pub const fn plain() -> Self {
        Self {
            fg: None,
            bg: None,
            bold: false,
            italic: false,
            crossed: false,
            reversed: false,
            literal_colors: false,
        }
    }

    pub const fn fg(color: Color) -> Self {
        Self {
            fg: Some(color),
            ..Self::plain()
        }
    }

    pub const fn dim() -> Self {
        Self::fg(DIM)
    }

    pub const fn brand() -> Self {
        Self::fg(BRAND)
    }

    pub fn with_bg(self, color: Color) -> Self {
        Self {
            bg: Some(color),
            ..self
        }
    }

    pub fn with_fg(self, color: Color) -> Self {
        Self {
            fg: Some(color),
            ..self
        }
    }

    pub fn bold(self) -> Self {
        Self { bold: true, ..self }
    }

    pub fn italic(self) -> Self {
        Self {
            italic: true,
            ..self
        }
    }

    pub fn crossed(self) -> Self {
        Self {
            crossed: true,
            ..self
        }
    }

    pub fn reversed(self) -> Self {
        Self {
            reversed: true,
            ..self
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct Span {
    pub text: String,
    pub style: Style,
    url: Option<Arc<url::Url>>,
}

#[derive(Clone, Default, PartialEq, Eq)]
pub struct Line {
    spans: Vec<Span>,
    copy_start: usize,
    copy_end: Option<usize>,
    continuation: Option<&'static str>,
    original: Option<String>,
}

impl Line {
    pub fn original(&self) -> Option<&str> {
        self.original.as_deref()
    }

    pub fn copy_start(&self) -> usize {
        self.copy_start
    }

    pub fn copy_end(&self) -> usize {
        self.copy_end.unwrap_or_else(|| self.width())
    }

    pub fn copy_separator(&self) -> &'static str {
        self.continuation.unwrap_or("\n")
    }

    pub(super) fn set_copy_bounds(&mut self, start: usize, end: Option<usize>) {
        self.copy_start = start;
        self.copy_end = end;
    }

    pub(super) fn copy_meta_from(&mut self, other: &Self) {
        self.original = other.original.clone();
        self.continuation = other.continuation;
        self.copy_start = other.copy_start;
        self.copy_end = other.copy_end;
    }

    pub fn new() -> Self {
        Self::default()
    }

    pub fn of(text: impl Into<String>, style: Style) -> Self {
        let mut line = Self::new();
        line.push(text, style);
        line
    }

    pub fn push(&mut self, text: impl Into<String>, style: Style) {
        self.push_part(text, style, None);
    }

    fn push_part(&mut self, text: impl Into<String>, style: Style, url: Option<&Arc<url::Url>>) {
        let text: String = text
            .into()
            .chars()
            .filter(|character| !character.is_control())
            .collect();
        if text.is_empty() {
            return;
        }
        if let Some(last) = self.spans.last_mut()
            && last.style == style
            && last.url.as_ref() == url
        {
            last.text.push_str(&text);
            return;
        }
        self.spans.push(Span {
            text,
            style,
            url: url.cloned(),
        });
    }

    pub(super) fn url_at(&self, column: usize) -> Option<&Arc<url::Url>> {
        let mut offset = 0;
        for span in &self.spans {
            offset += span.text.width();
            if column < offset {
                return span.url.as_ref();
            }
        }
        None
    }

    pub fn extend(&mut self, other: Self) {
        for span in other.spans {
            self.spans.push(span);
        }
        self.compact();
    }

    pub fn width(&self) -> usize {
        self.spans
            .iter()
            .map(|span| span.text.as_str().width())
            .sum()
    }

    pub fn is_blank(&self) -> bool {
        self.width() == 0
    }

    pub fn spans(&self) -> &[Span] {
        &self.spans
    }

    #[cfg(test)]
    pub fn plain_text(&self) -> String {
        self.spans.iter().map(|span| span.text.as_str()).collect()
    }

    pub fn map_style(mut self, map: impl Fn(Style) -> Style) -> Self {
        for span in &mut self.spans {
            span.style = map(span.style);
        }
        self
    }

    pub fn truncate(&self, width: usize) -> Self {
        let mut line = Self::new();
        let mut used = 0;
        for span in &self.spans {
            if used >= width {
                break;
            }
            let mut text = String::new();
            for character in span.text.chars() {
                let cell = character.width().unwrap_or(0);
                if used + cell > width {
                    break;
                }
                text.push(character);
                used += cell;
            }
            if !text.is_empty() {
                line.spans.push(Span {
                    text,
                    style: span.style,
                    url: span.url.clone(),
                });
            }
        }
        line.compact();
        line
    }

    pub fn pad_to(&mut self, width: usize, style: Style) {
        let used = self.width();
        if used < width {
            self.push(" ".repeat(width - used), style);
        }
    }

    fn compact(&mut self) {
        let mut spans: Vec<Span> = Vec::with_capacity(self.spans.len());
        for span in self.spans.drain(..) {
            if span.text.is_empty() {
                continue;
            }
            if let Some(last) = spans.last_mut()
                && last.style == span.style
                && last.url == span.url
            {
                last.text.push_str(&span.text);
                continue;
            }
            spans.push(span);
        }
        self.spans = spans;
    }
}

/// Greedy word wrap that keeps span styles and never exceeds `width` cells.
pub fn wrap(line: &Line, width: usize) -> Vec<Line> {
    if width == 0 {
        return Vec::new();
    }
    let mut flow = Flow {
        width,
        rows: Vec::new(),
        current: Line::new(),
        used: 0,
        space: false,
    };
    let mut word = Vec::new();
    for span in &line.spans {
        for character in span.text.chars() {
            if character.is_control() {
                continue;
            }
            if character == ' ' || character == '\t' {
                if !word.is_empty() {
                    flow.word(&word);
                    word.clear();
                }
                flow.space = true;
            } else {
                word.push((character, span.style, span.url.as_ref()));
            }
        }
    }
    if !word.is_empty() {
        flow.word(&word);
    }
    flow.finish()
}

struct Flow {
    width: usize,
    rows: Vec<Line>,
    current: Line,
    used: usize,
    space: bool,
}

type StyledChar<'a> = (char, Style, Option<&'a Arc<url::Url>>);

impl Flow {
    fn break_row(&mut self, separator: &'static str) {
        if !self.current.is_blank() {
            let mut line = std::mem::take(&mut self.current);
            line.continuation = Some(separator);
            self.rows.push(line);
        }
        self.used = 0;
        self.space = false;
    }

    fn push_run(&mut self, run: &[StyledChar<'_>]) {
        if run.is_empty() {
            return;
        }
        let mut buf = String::with_capacity(run.len());
        let mut cur_style = run[0].1;
        let mut cur_url = run[0].2;
        for &(ch, style, url) in run {
            let same_url = match (cur_url, url) {
                (None, None) => true,
                (Some(a), Some(b)) => Arc::ptr_eq(a, b) || a == b,
                _ => false,
            };
            if style != cur_style || !same_url {
                if !buf.is_empty() {
                    self.current
                        .push_part(std::mem::take(&mut buf), cur_style, cur_url);
                }
                cur_style = style;
                cur_url = url;
            }
            buf.push(ch);
        }
        if !buf.is_empty() {
            self.current.push_part(buf, cur_style, cur_url);
        }
    }

    fn word(&mut self, word: &[StyledChar<'_>]) {
        let cells: usize = word.iter().map(|(c, _, _)| c.width().unwrap_or(0)).sum();
        let gap = usize::from(self.space && !self.current.is_blank());
        if self.used + gap + cells > self.width && !self.current.is_blank() {
            self.break_row(" ");
        } else if gap == 1 {
            self.current.push(" ", Style::plain());
            self.used += 1;
        }
        self.space = false;
        if cells <= self.width {
            self.push_run(word);
            self.used += cells;
            return;
        }
        let mut run_start = 0usize;
        for (i, &(character, _, _)) in word.iter().enumerate() {
            let cell = character.width().unwrap_or(0);
            if self.used + cell > self.width && (!self.current.is_blank() || i > run_start) {
                self.push_run(&word[run_start..i]);
                run_start = i;
                self.break_row("");
            }
            if cell <= self.width {
                self.used += cell;
            } else {
                self.push_run(&word[run_start..i]);
                run_start = i + 1;
            }
        }
        self.push_run(&word[run_start..]);
    }

    fn finish(mut self) -> Vec<Line> {
        if !self.current.is_blank() {
            self.rows.push(self.current);
        }
        self.rows
    }
}

/// Echo of a submitted prompt: left accent bar on a subtle surface fill.
pub fn user(text: &str, width: usize) -> Vec<Line> {
    let mut rows = Vec::new();
    let bar_style = Style::brand().with_bg(SURFACE).bold();
    let text_style = Style::fg(FG).with_bg(SURFACE);
    let cmd_style = Style::brand().with_bg(CHIP_BG).bold();
    let fill_style = Style::plain().with_bg(SURFACE);
    for raw in text.split('\n') {
        let start = rows.len();
        let ranges = crate::native::catalog::recognized_command_ranges(raw);
        let body = if ranges.is_empty() {
            Line::of(raw, text_style)
        } else {
            let mut styled = Line::new();
            let mut pos = 0usize;
            for (r_start, r_end) in ranges {
                if r_start > pos {
                    styled.push(&raw[pos..r_start], text_style);
                }
                styled.push(&raw[r_start..r_end], cmd_style);
                pos = r_end;
            }
            if pos < raw.len() {
                styled.push(&raw[pos..], text_style);
            }
            styled
        };
        let indent = 2usize;
        if body.is_blank() || indent >= width {
            let mut line = Line::of("▎ ", bar_style);
            line.pad_to(width, fill_style);
            let mut line = line.truncate(width);
            let bound = indent.min(width);
            line.copy_start = bound;
            line.copy_end = Some(bound);
            rows.push(line);
        } else {
            let mut wrapped = wrap(&body, width - indent);
            if wrapped.is_empty() {
                wrapped.push(Line::new());
            }
            for row in wrapped {
                let mut line = Line::of("▎ ", bar_style);
                line.continuation = row.continuation;
                for span in row.spans {
                    let st = if span.style.bg.is_none() {
                        span.style.with_bg(SURFACE)
                    } else {
                        span.style
                    };
                    line.push(span.text, st);
                }
                let copy_end = line.width().min(width);
                line.pad_to(width, fill_style);
                let mut line = line.truncate(width);
                line.copy_start = indent;
                line.copy_end = Some(copy_end);
                rows.push(line);
            }
        }
        if let Some(first) = rows.get_mut(start) {
            first.original = Some(
                raw.chars()
                    .filter(|ch| !ch.is_control() || *ch == '\t')
                    .collect(),
            );
        }
    }
    rows
}

/// Assistant reply: starts flush with the feed margin (no avatar indent or speaker prefix).
/// Supports Markdown tables, GitHub callouts, blockquotes, horizontal rules, checklists,
/// nested/numbered lists, heading hierarchy, diff-highlighted code fences, italic & strikethrough.
pub fn assistant(text: &str, width: usize) -> Vec<Line> {
    let mut rows = Vec::new();
    let raw_lines: Vec<&str> = text.split('\n').collect();
    let mut code = false;
    let mut code_lang = String::new();
    let mut i = 0usize;

    while i < raw_lines.len() {
        let first_row = rows.len();
        let source = raw_lines[i];
        let raw = source.replace('\t', "    ");
        let trimmed = raw.trim_end().trim_start();

        if trimmed.starts_with("```") {
            if code {
                rows.push(code_row("", width, Style::dim()));
                code = false;
                code_lang.clear();
            } else {
                let language: String = trimmed
                    .trim_start_matches('`')
                    .trim()
                    .chars()
                    .take(32)
                    .collect();
                let header_style = if language.is_empty() {
                    Style::dim()
                } else {
                    Style::brand().bold()
                };
                rows.push(code_row(&language, width, header_style));
                code_lang = language.to_ascii_lowercase();
                code = true;
            }
            set_original(&mut rows, first_row, source);
            i += 1;
            continue;
        }
        if code {
            let line_style = code_line_style(&raw, &code_lang);
            rows.extend(code_rows_styled(&raw, width, line_style));
            set_original(&mut rows, first_row, source);
            i += 1;
            continue;
        }
        if trimmed.is_empty() {
            rows.push(Line::new());
            set_original(&mut rows, first_row, source);
            i += 1;
            continue;
        }

        // Markdown pipe table: header row + alignment separator row + 0..N body rows.
        if i + 1 < raw_lines.len()
            && let Some(header_cells) = split_table_cells(trimmed)
            && let Some(aligns) = parse_table_separator(raw_lines[i + 1].trim())
        {
            let mut body_rows = Vec::new();
            let mut body_sources = Vec::new();
            let mut j = i + 2;
            while j < raw_lines.len() {
                let candidate = raw_lines[j].trim();
                if candidate.is_empty() || candidate.starts_with("```") {
                    break;
                }
                let Some(cells) = split_table_cells(candidate) else {
                    break;
                };
                body_rows.push(cells);
                body_sources.push(raw_lines[j]);
                j += 1;
            }
            render_table(
                &mut rows,
                &header_cells,
                &aligns,
                &body_rows,
                source,
                &body_sources,
                width,
            );
            i = j;
            continue;
        }

        // Blockquotes & GitHub Callouts (`> ...`, `> [!NOTE]`, etc.).
        if trimmed.starts_with('>') {
            let mut quote_lines = Vec::new();
            let mut quote_sources = Vec::new();
            let mut j = i;
            while j < raw_lines.len() {
                let t = raw_lines[j].trim_start();
                let Some(rest) = t.strip_prefix('>') else {
                    break;
                };
                let rest = rest.strip_prefix(' ').unwrap_or(rest).trim_end();
                quote_lines.push(rest);
                quote_sources.push(raw_lines[j]);
                j += 1;
            }
            render_blockquote(&mut rows, &quote_lines, &quote_sources, width);
            i = j;
            continue;
        }

        if is_horizontal_rule(trimmed) {
            let rule_w = width.clamp(1, 72);
            rows.push(Line::of("─".repeat(rule_w), Style::fg(DIVIDER)));
            set_original(&mut rows, first_row, source);
            i += 1;
            continue;
        }

        let leading_spaces = raw.bytes().take_while(|&b| b == b' ').count();
        let nest_level = (leading_spaces / 2).min(3);
        let indent_str = "  ".repeat(nest_level);

        if let Some((checked, item)) = checklist_item(trimmed) {
            let mut prefix = Line::of(&indent_str, Style::plain());
            if checked {
                prefix.push("☑ ", Style::fg(ADD).bold());
            } else {
                prefix.push("☐ ", Style::dim());
            }
            block(&mut rows, prefix, inline(item), width);
        } else if let Some(item) = list_item(trimmed) {
            let bullet = ["• ", "◦ ", "▪ ", "· "][nest_level];
            let mut prefix = Line::of(&indent_str, Style::plain());
            prefix.push(bullet, Style::dim());
            block(&mut rows, prefix, inline(item), width);
        } else if let Some((marker, item)) = ordered_list_item(trimmed) {
            let mut prefix = Line::of(&indent_str, Style::plain());
            prefix.push(format!("{marker} "), Style::brand());
            block(&mut rows, prefix, inline(item), width);
        } else if let Some((level, title)) = heading(trimmed) {
            let fg_color = if level <= 2 { BRAND } else { FG };
            block(
                &mut rows,
                Line::new(),
                inline(title).map_style(|style| style.bold().with_fg(fg_color)),
                width,
            );
        } else {
            block(&mut rows, Line::new(), inline(trimmed), width);
        }
        set_original(&mut rows, first_row, source);
        i += 1;
    }
    if code {
        rows.push(code_row("", width, Style::dim()));
    }
    while rows.last().is_some_and(Line::is_blank) {
        rows.pop();
    }
    rows
}

fn set_original(rows: &mut [Line], row_index: usize, source: &str) {
    if let Some(first) = rows.get_mut(row_index) {
        first.original = Some(
            source
                .chars()
                .filter(|ch| !ch.is_control() || *ch == '\t')
                .collect(),
        );
    }
}

fn code_line_style(raw: &str, lang: &str) -> Style {
    if matches!(lang, "diff" | "patch") {
        if raw.starts_with("+++") || raw.starts_with("---") {
            return Style::dim().bold();
        }
        if raw.starts_with("@@") {
            return Style::brand();
        }
        if raw.starts_with('+') {
            return Style::fg(ADD);
        }
        if raw.starts_with('-') {
            return Style::fg(DEL);
        }
    }
    Style::fg(CODEFG)
}

fn code_rows_styled(text: &str, width: usize, style: Style) -> Vec<Line> {
    let mut rows = Vec::new();
    let max = width.saturating_sub(1).max(2);
    let mut start = 0;
    let mut used = 0;
    for (index, ch) in text.char_indices() {
        let cells = ch.width().unwrap_or(0);
        if used + cells > max && index > start {
            let mut row = code_row(&text[start..index], width, style);
            row.continuation = Some("");
            rows.push(row);
            start = index;
            used = 0;
        }
        used += cells;
    }
    rows.push(code_row(&text[start..], width, style));
    rows
}

fn code_row(text: &str, width: usize, text_style: Style) -> Line {
    let base = Style::plain().with_bg(CODE);
    let mut line = Line::new();
    line.push(" ", base);
    line.push(text, text_style.with_bg(CODE));
    let copy_end = line.width().min(width);
    line.pad_to(width, base);
    let mut line = line.truncate(width);
    line.copy_start = 1;
    line.copy_end = Some(copy_end);
    line
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ColAlign {
    Left,
    Center,
    Right,
}

fn split_table_cells(raw: &str) -> Option<Vec<String>> {
    let trimmed = raw.trim();
    if !trimmed.contains('|') {
        return None;
    }
    let has_outer_left = trimmed.starts_with('|');
    let has_outer_right = trimmed.ends_with('|') && !trimmed.ends_with("\\|");
    let mut cells = Vec::new();
    let mut cur = String::new();
    let mut in_code = false;
    let mut escaped = false;
    let chars: Vec<char> = trimmed.chars().collect();
    let start = usize::from(has_outer_left);
    let end = if has_outer_right && chars.len() > start {
        chars.len() - 1
    } else {
        chars.len()
    };
    let mut saw_pipe = has_outer_left || has_outer_right;
    for &ch in &chars[start..end] {
        if escaped {
            if ch != '|' {
                cur.push('\\');
            }
            cur.push(ch);
            escaped = false;
            continue;
        }
        if ch == '\\' {
            escaped = true;
            continue;
        }
        if ch == '`' {
            in_code = !in_code;
            cur.push(ch);
            continue;
        }
        if ch == '|' && !in_code {
            saw_pipe = true;
            cells.push(cur.trim().to_owned());
            cur.clear();
            continue;
        }
        cur.push(ch);
    }
    if escaped {
        cur.push('\\');
    }
    cells.push(cur.trim().to_owned());
    if !saw_pipe || (cells.len() < 2 && !(has_outer_left && has_outer_right)) {
        return None;
    }
    Some(cells)
}

fn parse_table_separator(raw: &str) -> Option<Vec<ColAlign>> {
    let cells = split_table_cells(raw)?;
    let mut aligns = Vec::with_capacity(cells.len());
    for cell in cells {
        let s = cell.trim();
        if s.is_empty() {
            return None;
        }
        let left = s.starts_with(':');
        let right = s.ends_with(':');
        let inner = s
            .strip_prefix(':')
            .unwrap_or(s)
            .strip_suffix(':')
            .unwrap_or(s);
        if inner.is_empty() || !inner.chars().all(|c| c == '-') {
            return None;
        }
        aligns.push(match (left, right) {
            (true, true) => ColAlign::Center,
            (false, true) => ColAlign::Right,
            _ => ColAlign::Left,
        });
    }
    Some(aligns)
}

fn fit_table_columns(natural: &[usize], width: usize) -> Option<Vec<usize>> {
    let n = natural.len();
    if n == 0 {
        return None;
    }
    let overhead = 3 * n + 1;
    if width <= overhead {
        return None;
    }
    let budget = width - overhead;
    let mins: Vec<usize> = natural.iter().map(|&w| w.clamp(1, 4)).collect();
    let min_sum: usize = mins.iter().sum();
    if min_sum > budget {
        return None;
    }
    let nat: Vec<usize> = natural.iter().map(|&w| w.max(1)).collect();
    if nat.iter().sum::<usize>() <= budget {
        return Some(nat);
    }
    // Water-filling: keep compact columns unwrapped first, share remaining space evenly.
    let mut widths = mins;
    let mut extra = budget - min_sum;
    while extra > 0 {
        let mut growable: Vec<usize> = (0..n).filter(|&c| widths[c] < nat[c]).collect();
        if growable.is_empty() {
            break;
        }
        growable.sort_by_key(|&c| widths[c]);
        let share = (extra / growable.len()).max(1);
        let mut progressed = false;
        for c in growable {
            if extra == 0 {
                break;
            }
            let add = share.min(nat[c] - widths[c]).min(extra);
            if add > 0 {
                widths[c] += add;
                extra -= add;
                progressed = true;
            }
        }
        if !progressed {
            break;
        }
    }
    Some(widths)
}

fn render_table(
    rows: &mut Vec<Line>,
    header: &[String],
    aligns: &[ColAlign],
    body: &[Vec<String>],
    header_source: &str,
    body_sources: &[&str],
    width: usize,
) {
    let cols = header.len().max(aligns.len());
    if cols == 0 || width < 8 {
        return;
    }
    let norm = |cells: &[String]| -> Vec<Line> {
        (0..cols)
            .map(|c| inline(cells.get(c).map_or("", String::as_str)))
            .collect()
    };
    let header_lines = norm(header);
    let body_lines: Vec<Vec<Line>> = body.iter().map(|r| norm(r)).collect();

    let mut natural = vec![1usize; cols];
    for c in 0..cols {
        natural[c] = natural[c].max(header_lines[c].width());
        for row in &body_lines {
            natural[c] = natural[c].max(row[c].width());
        }
    }

    let Some(col_widths) = fit_table_columns(&natural, width) else {
        // Too many columns for narrow viewport: render readable stacked cards instead.
        let rule_w = width.clamp(1, 48);
        for (idx, row) in body.iter().enumerate() {
            let start = rows.len();
            if idx > 0 {
                rows.push(Line::of("─".repeat(rule_w), Style::fg(DIVIDER)));
            }
            for c in 0..cols {
                let h = header.get(c).map_or("", String::as_str);
                let v = row.get(c).map_or("", String::as_str);
                let mut line = Line::new();
                if !h.is_empty() {
                    line.push(format!("{h}: "), Style::brand().bold());
                }
                line.extend(inline(v));
                block(rows, Line::new(), line, width);
            }
            if let Some(src) = body_sources.get(idx) {
                set_original(rows, start, src);
            }
        }
        return;
    };

    let border_style = Style::fg(DIVIDER);
    let make_border = |left: &str, mid: &str, right: &str| -> Line {
        let mut s = String::from(left);
        for (idx, &cw) in col_widths.iter().enumerate() {
            if idx > 0 {
                s.push_str(mid);
            }
            for _ in 0..(cw + 2) {
                s.push('─');
            }
        }
        s.push_str(right);
        Line::of(s, border_style)
    };

    let push_table_row =
        |out: &mut Vec<Line>, cells: &[Line], is_header: bool, source: Option<&str>| {
            let start = out.len();
            let fill = if is_header {
                Style::plain().with_bg(SURFACE)
            } else {
                Style::plain()
            };
            let wrapped_cols: Vec<Vec<Line>> = cells
                .iter()
                .enumerate()
                .map(|(c, cell)| {
                    let styled = if is_header {
                        cell.clone()
                            .map_style(|st| st.bold().with_bg(SURFACE).with_fg(st.fg.unwrap_or(FG)))
                    } else {
                        cell.clone()
                    };
                    let mut w = wrap(&styled, col_widths[c]);
                    if w.is_empty() {
                        w.push(Line::new());
                    }
                    w
                })
                .collect();
            let row_h = wrapped_cols.iter().map(Vec::len).max().unwrap_or(1);
            for line_idx in 0..row_h {
                let mut out_line = Line::of("│", border_style);
                for (c, col_lines) in wrapped_cols.iter().enumerate() {
                    let cw = col_widths[c];
                    let align = aligns.get(c).copied().unwrap_or(ColAlign::Left);
                    let slice = col_lines.get(line_idx).cloned().unwrap_or_default();
                    let sw = slice.width().min(cw);
                    let pad_total = cw.saturating_sub(sw);
                    let (pad_l, pad_r) = match align {
                        ColAlign::Left => (0, pad_total),
                        ColAlign::Right => (pad_total, 0),
                        ColAlign::Center => (pad_total / 2, pad_total - pad_total / 2),
                    };
                    out_line.push(" ", fill);
                    if pad_l > 0 {
                        out_line.push(" ".repeat(pad_l), fill);
                    }
                    out_line.extend(slice.truncate(cw));
                    if pad_r > 0 {
                        out_line.push(" ".repeat(pad_r), fill);
                    }
                    out_line.push(" ", fill);
                    out_line.push("│", border_style);
                }
                out.push(out_line);
            }
            if let Some(src) = source {
                set_original(out, start, src);
            }
        };

    rows.push(make_border("┌", "┬", "┐"));
    push_table_row(rows, &header_lines, true, Some(header_source));
    rows.push(make_border("├", "┼", "┤"));
    for (idx, row) in body_lines.iter().enumerate() {
        if idx > 0 {
            rows.push(make_border("├", "┼", "┤"));
        }
        push_table_row(rows, row, false, body_sources.get(idx).copied());
    }
    rows.push(make_border("└", "┴", "┘"));
}

fn callout_meta(first: &str) -> Option<(&'static str, &'static str, Color, &str)> {
    let trimmed = first.trim();
    for (tag, icon, ru, en, color) in [
        ("[!NOTE]", "ℹ ", "Заметка", "Note", BRAND),
        ("[!TIP]", "✦ ", "Совет", "Tip", ADD),
        ("[!IMPORTANT]", "◈ ", "Важно", "Important", BRAND),
        ("[!WARNING]", "▲ ", "Внимание", "Warning", WARN),
        ("[!CAUTION]", "✕ ", "Осторожно", "Caution", DEL),
    ] {
        if let Some(rest) = trimmed.strip_prefix(tag) {
            let label = if crate::language::english() { en } else { ru };
            return Some((icon, label, color, rest.trim()));
        }
    }
    None
}

fn render_blockquote(rows: &mut Vec<Line>, lines: &[&str], sources: &[&str], width: usize) {
    let (accent, header, start_idx) = if let Some(&first) = lines.first()
        && let Some((icon, label, color, inline_tail)) = callout_meta(first)
    {
        (color, Some((icon, label, inline_tail)), 1usize)
    } else {
        (LINE, None, 0usize)
    };
    let bar_style = Style::fg(accent).with_bg(SURFACE).bold();
    let fill = Style::plain().with_bg(SURFACE);
    let indent = 2usize;
    let body_w = width.saturating_sub(indent).max(1);

    let push_quote_body = |out: &mut Vec<Line>, content: Line, src: Option<&str>| {
        let first_row = out.len();
        let bg_content = content.map_style(|st| st.with_bg(SURFACE));
        if bg_content.is_blank() || indent >= width {
            let mut line = Line::of("▎ ", bar_style);
            line.pad_to(width, fill);
            out.push(line.truncate(width));
        } else {
            let mut wrapped = wrap(&bg_content, body_w);
            if wrapped.is_empty() {
                wrapped.push(Line::new());
            }
            for row in wrapped {
                let mut line = Line::of("▎ ", bar_style);
                line.continuation = row.continuation;
                line.extend(row);
                let copy_end = line.width().min(width);
                line.pad_to(width, fill);
                let mut line = line.truncate(width);
                line.copy_start = indent;
                line.copy_end = Some(copy_end);
                out.push(line);
            }
        }
        if let Some(src) = src {
            set_original(out, first_row, src);
        }
    };

    if let Some((icon, label, tail)) = header {
        let mut head = Line::of(
            format!("{icon}{label}"),
            Style::fg(accent).with_bg(SURFACE).bold(),
        );
        if !tail.is_empty() {
            head.push(" · ", Style::dim().with_bg(SURFACE));
            head.extend(inline(tail).map_style(|st| st.with_bg(SURFACE)));
        }
        push_quote_body(rows, head, sources.first().copied());
    }
    for (idx, &text) in lines.iter().enumerate().skip(start_idx) {
        let body = if text.is_empty() {
            Line::new()
        } else {
            inline(text)
        };
        push_quote_body(rows, body, sources.get(idx).copied());
    }
}

fn is_horizontal_rule(text: &str) -> bool {
    let mut kind: Option<char> = None;
    let mut count = 0usize;
    for ch in text.chars() {
        if ch == ' ' {
            continue;
        }
        if !matches!(ch, '-' | '*' | '_') {
            return false;
        }
        match kind {
            None => kind = Some(ch),
            Some(k) if k != ch => return false,
            _ => {}
        }
        count += 1;
    }
    count >= 3
}

fn checklist_item(text: &str) -> Option<(bool, &str)> {
    let rest = list_item(text)?;
    if let Some(body) = rest
        .strip_prefix("[x] ")
        .or_else(|| rest.strip_prefix("[X] "))
    {
        Some((true, body.trim_start()))
    } else if let Some(body) = rest.strip_prefix("[ ] ") {
        Some((false, body.trim_start()))
    } else {
        None
    }
}

fn ordered_list_item(text: &str) -> Option<(&str, &str)> {
    let digits = text.bytes().take_while(u8::is_ascii_digit).count();
    if !(1..=4).contains(&digits) {
        return None;
    }
    let after = &text[digits..];
    let body = after
        .strip_prefix(". ")
        .or_else(|| after.strip_prefix(") "))?;
    Some((&text[..digits + 1], body.trim_start()))
}

fn block(rows: &mut Vec<Line>, prefix: Line, body: Line, width: usize) {
    let indent = prefix.width();
    if body.is_blank() || indent >= width {
        rows.push(prefix);
        return;
    }
    let mut wrapped = wrap(&body, width - indent);
    if wrapped.is_empty() {
        wrapped.push(Line::new());
    }
    for (index, row) in wrapped.into_iter().enumerate() {
        let mut line = if index == 0 {
            prefix.clone()
        } else {
            Line::of(" ".repeat(indent), Style::plain())
        };
        line.continuation = row.continuation;
        line.extend(row);
        line.copy_start = indent;
        rows.push(line);
    }
}

fn heading(text: &str) -> Option<(usize, &str)> {
    let hashes = text
        .chars()
        .take_while(|character| *character == '#')
        .count();
    if !(1..=6).contains(&hashes) {
        return None;
    }
    let rest = &text[hashes..];
    if rest.is_empty() {
        Some((hashes, ""))
    } else {
        rest.strip_prefix(' ').map(|t| (hashes, t.trim()))
    }
}

fn list_item(text: &str) -> Option<&str> {
    ["- ", "* ", "+ "]
        .into_iter()
        .find_map(|marker| text.strip_prefix(marker))
        .map(str::trim_start)
}

/// Inline markdown: `code`, **bold**, *italic*, _italic_, ~~strike~~, [links](url) and plain text.
pub fn inline(text: &str) -> Line {
    let characters: Vec<char> = text
        .chars()
        .filter(|character| !character.is_control())
        .collect();
    let mut line = Line::new();
    let mut buffer = String::new();
    let mut index = 0;
    while index < characters.len() {
        match characters[index] {
            '`' => {
                if let Some(end) = find(&characters, index + 1, '`') {
                    flush(&mut line, &mut buffer);
                    autolinks(
                        &mut line,
                        &characters[index + 1..end].iter().collect::<String>(),
                        Style::fg(CODEFG).with_bg(CODE),
                    );
                    index = end + 1;
                } else {
                    buffer.push('`');
                    index += 1;
                }
            }
            '*' if characters.get(index + 1) == Some(&'*') => {
                if let Some(end) = find_pair(&characters, index + 2, '*') {
                    flush(&mut line, &mut buffer);
                    autolinks(
                        &mut line,
                        &characters[index + 2..end].iter().collect::<String>(),
                        Style::fg(FG).bold(),
                    );
                    index = end + 2;
                } else {
                    buffer.push('*');
                    index += 1;
                }
            }
            '~' if characters.get(index + 1) == Some(&'~') => {
                if let Some(end) = find_pair(&characters, index + 2, '~')
                    && end > index + 2
                {
                    flush(&mut line, &mut buffer);
                    autolinks(
                        &mut line,
                        &characters[index + 2..end].iter().collect::<String>(),
                        Style::dim().crossed(),
                    );
                    index = end + 2;
                } else {
                    buffer.push('~');
                    index += 1;
                }
            }
            '*' if characters
                .get(index + 1)
                .is_some_and(|ch| !ch.is_whitespace() && *ch != '*') =>
            {
                if let Some(end) = find_emphasis(&characters, index + 1, '*') {
                    flush(&mut line, &mut buffer);
                    autolinks(
                        &mut line,
                        &characters[index + 1..end].iter().collect::<String>(),
                        Style::fg(FG).italic(),
                    );
                    index = end + 1;
                } else {
                    buffer.push('*');
                    index += 1;
                }
            }
            '_' if (index == 0
                || !(characters[index - 1].is_alphanumeric() || characters[index - 1] == '_'))
                && characters
                    .get(index + 1)
                    .is_some_and(|ch| !ch.is_whitespace() && *ch != '_') =>
            {
                if let Some(end) = find_emphasis(&characters, index + 1, '_') {
                    flush(&mut line, &mut buffer);
                    autolinks(
                        &mut line,
                        &characters[index + 1..end].iter().collect::<String>(),
                        Style::fg(FG).italic(),
                    );
                    index = end + 1;
                } else {
                    buffer.push('_');
                    index += 1;
                }
            }
            '[' => {
                if let Some((label, url, end)) = link(&characters, index) {
                    flush(&mut line, &mut buffer);
                    let address = web_url(&url);
                    line.push_part(label, Style::fg(FG).bold(), address.as_ref());
                    if !url.is_empty() {
                        line.push(" (", Style::dim());
                        line.push_part(url, Style::brand(), address.as_ref());
                        line.push(")", Style::dim());
                    }
                    index = end;
                } else {
                    buffer.push('[');
                    index += 1;
                }
            }
            character => {
                buffer.push(character);
                index += 1;
            }
        }
    }
    flush(&mut line, &mut buffer);
    line
}

fn flush(line: &mut Line, buffer: &mut String) {
    if !buffer.is_empty() {
        autolinks(line, buffer, Style::fg(FG));
        buffer.clear();
    }
}

fn web_url(text: &str) -> Option<Arc<url::Url>> {
    if text
        .chars()
        .any(|ch| ch.is_whitespace() || ch.is_control() || ch == '\\')
    {
        return None;
    }
    let url = url::Url::parse(text).ok()?;
    (matches!(url.scheme(), "http" | "https")
        && url.has_host()
        && url.username().is_empty()
        && url.password().is_none())
    .then(|| Arc::new(url))
}

fn autolinks(line: &mut Line, text: &str, style: Style) {
    static WEB: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r#"https?://[^\s<>"'`]+"#).expect("literal URL pattern")
    });
    let mut end = 0;
    for found in WEB.find_iter(text) {
        let mut candidate = found
            .as_str()
            .trim_end_matches(['.', ',', ':', ';', '!', '?']);
        for (opening, closing) in [('(', ')'), ('[', ']'), ('{', '}')] {
            while candidate.ends_with(closing)
                && candidate.matches(opening).count() < candidate.matches(closing).count()
            {
                candidate = candidate.strip_suffix(closing).unwrap();
            }
        }
        let Some(url) = web_url(candidate) else {
            continue;
        };
        line.push(&text[end..found.start()], style);
        line.push_part(candidate, style.with_fg(BRAND), Some(&url));
        end = found.start() + candidate.len();
    }
    line.push(&text[end..], style);
}

#[cfg(test)]
#[test]
fn long_preview_links_keep_the_destination_when_wrapped() {
    let address = "http://127.0.0.1:59114/deeply/nested/path";
    let lines = assistant(&format!("Превью: ({address})."), 24);
    let linked_rows = lines
        .iter()
        .filter(|line| {
            (0..line.width()).any(|column| {
                line.url_at(column)
                    .is_some_and(|url| url.as_str() == address)
            })
        })
        .count();
    assert!(linked_rows >= 2);
    let hostile = inline("[Bad](file:///test) [Private](https://user:secret@example.com)");
    assert!((0..hostile.width()).all(|column| hostile.url_at(column).is_none()));
    let ipv6 = inline("Preview: http://[::1]:8000.");
    assert_eq!(ipv6.url_at(11).unwrap().as_str(), "http://[::1]:8000/");
}

fn find(characters: &[char], from: usize, target: char) -> Option<usize> {
    characters
        .iter()
        .enumerate()
        .skip(from)
        .find(|(_, character)| **character == target)
        .map(|(index, _)| index)
}

fn find_pair(characters: &[char], from: usize, marker: char) -> Option<usize> {
    let mut index = from;
    while index + 1 < characters.len() {
        if characters[index] == marker && characters[index + 1] == marker {
            return Some(index);
        }
        index += 1;
    }
    None
}

fn find_emphasis(characters: &[char], from: usize, marker: char) -> Option<usize> {
    let mut index = from;
    while index < characters.len() {
        if characters[index] == marker
            && index > from
            && !characters[index - 1].is_whitespace()
            && characters.get(index + 1) != Some(&marker)
            && (marker != '_'
                || characters
                    .get(index + 1)
                    .is_none_or(|ch| !(ch.is_alphanumeric() || *ch == '_')))
        {
            return Some(index);
        }
        index += 1;
    }
    None
}

fn link(characters: &[char], start: usize) -> Option<(String, String, usize)> {
    let close = find(characters, start + 1, ']')?;
    if characters.get(close + 1) != Some(&'(') {
        return None;
    }
    let end = find(characters, close + 2, ')')?;
    let label: String = characters[start + 1..close].iter().collect();
    let url: String = characters[close + 2..end].iter().collect();
    if label.is_empty() {
        return None;
    }
    Some((label, url, end + 1))
}

/// KarryCode's mark, drawn with half-block antialiasing.
#[cfg(test)]
pub fn logo() -> Vec<Line> {
    logo_at(None)
}

/// KarryCode's mark with an optional diagonal gleam phase (for idle header animation).
pub fn logo_at(phase: Option<u64>) -> Vec<Line> {
    let phase =
        phase.filter(|_| super::theme::detect_color_depth() != super::theme::ColorDepth::Ansi16);
    let (shade, accent) = super::theme::logo_colors();
    let mut rows = Vec::with_capacity(MARK / 2);
    for row in 0..MARK / 2 {
        let mut line = Line::new();
        let mut run = String::new();
        let mut current: Option<(Option<Color>, Option<Color>)> = None;
        for column in 0..MARK {
            let (foreground, background, glyph) = mark_cell(column, row, shade, accent, phase);
            if current != Some((foreground, background)) {
                if let Some((fg, bg)) = current {
                    line.push(run.clone(), palette(fg, bg));
                    run.clear();
                }
                current = Some((foreground, background));
            }
            run.push(glyph);
        }
        if let Some((fg, bg)) = current {
            line.push(run, palette(fg, bg));
        }
        rows.push(line);
    }
    rows
}

/// Scaled 24×12 half-block KarryCode mark (24×24 antialiased pixels) for large/fullscreen
/// Focus Studio start screens, with matching diagonal gleam animation.
pub fn logo_large_at(phase: Option<u64>) -> Vec<Line> {
    const LARGE: usize = 24;
    let phase =
        phase.filter(|_| super::theme::detect_color_depth() != super::theme::ColorDepth::Ansi16);
    let (shade, accent) = super::theme::logo_colors();
    let mut rows = Vec::with_capacity(LARGE / 2);
    for row in 0..LARGE / 2 {
        let mut line = Line::new();
        let mut run = String::new();
        let mut current: Option<(Option<Color>, Option<Color>)> = None;
        for column in 0..LARGE {
            let (foreground, background, glyph) =
                mark_cell_large(column, row, shade, accent, phase);
            if current != Some((foreground, background)) {
                if let Some((fg, bg)) = current {
                    line.push(run.clone(), palette(fg, bg));
                    run.clear();
                }
                current = Some((foreground, background));
            }
            run.push(glyph);
        }
        if let Some((fg, bg)) = current {
            line.push(run, palette(fg, bg));
        }
        rows.push(line);
    }
    rows
}

fn mark_cell_large(
    column: usize,
    row: usize,
    shade: [f32; 3],
    accent: [f32; 3],
    phase: Option<u64>,
) -> (Option<Color>, Option<Color>, char) {
    match (
        mark_pixel_large(column, 2 * row, shade, accent, phase),
        mark_pixel_large(column, 2 * row + 1, shade, accent, phase),
    ) {
        (None, None) => (None, None, ' '),
        (Some(top), None) => (Some(top), None, '▀'),
        (None, Some(bottom)) => (Some(bottom), None, '▄'),
        (Some(top), Some(bottom)) if top == bottom => (Some(top), None, '█'),
        (Some(top), Some(bottom)) => (Some(top), Some(bottom), '▀'),
    }
}

/// Area-averages the 16×16 `MARK_PIXELS` coverage onto a 24×24 grid (exact 2:3 ratio).
fn mark_pixel_large(
    column: usize,
    row: usize,
    shade: [f32; 3],
    accent: [f32; 3],
    phase: Option<u64>,
) -> Option<Color> {
    let mut letter_sum = 0.0f32;
    let mut dash_sum = 0.0f32;
    for dy in 0..2 {
        let sy = (row * 2 + dy) / 3;
        for dx in 0..2 {
            let sx = (column * 2 + dx) / 3;
            match MARK_PIXELS[sy.min(MARK - 1)][sx.min(MARK - 1)] {
                pixel @ b'1'..=b'4' => letter_sum += f32::from(pixel - b'0') / 4.0,
                pixel @ b'a'..=b'd' => dash_sum += f32::from(pixel - b'a' + 1) / 4.0,
                _ => {}
            }
        }
    }
    let letter_cov = letter_sum / 4.0;
    let dash_cov = dash_sum / 4.0;
    let base = if dash_cov > letter_cov && dash_cov >= 0.12 {
        mix_rgb(shade, MARK_DASH, dash_cov.clamp(0.0, 1.0))
    } else if letter_cov >= 0.12 {
        mix_rgb(shade, accent, letter_cov.clamp(0.0, 1.0))
    } else {
        return None;
    };
    let rgb = if let Some(phase) = phase {
        let boost = super::motion::logo_shimmer_factor_for(column, row, 24, phase) * 0.42;
        if boost > 0.001 {
            mix_rgb(base, [250., 252., 255.], boost)
        } else {
            base
        }
    } else {
        base
    };
    Some(Color::Rgb {
        r: rgb[0].round().clamp(0.0, 255.0) as u8,
        g: rgb[1].round().clamp(0.0, 255.0) as u8,
        b: rgb[2].round().clamp(0.0, 255.0) as u8,
    })
}

fn mark_cell(
    column: usize,
    row: usize,
    shade: [f32; 3],
    accent: [f32; 3],
    phase: Option<u64>,
) -> (Option<Color>, Option<Color>, char) {
    match (
        mark_pixel(column, 2 * row, shade, accent, phase),
        mark_pixel(column, 2 * row + 1, shade, accent, phase),
    ) {
        (None, None) => (None, None, ' '),
        (Some(top), None) => (Some(top), None, '▀'),
        (None, Some(bottom)) => (Some(bottom), None, '▄'),
        (Some(top), Some(bottom)) if top == bottom => (Some(top), None, '█'),
        (Some(top), Some(bottom)) => (Some(top), Some(bottom), '▀'),
    }
}

fn mark_pixel(
    column: usize,
    row: usize,
    shade: [f32; 3],
    accent: [f32; 3],
    phase: Option<u64>,
) -> Option<Color> {
    let base = match MARK_PIXELS[row][column] {
        pixel @ b'1'..=b'4' => mix_rgb(shade, accent, f32::from(pixel - b'0') / 4.),
        pixel @ b'a'..=b'd' => mix_rgb(shade, MARK_DASH, f32::from(pixel - b'a' + 1) / 4.),
        _ => return None,
    };
    let rgb = if let Some(phase) = phase {
        let boost = super::motion::logo_shimmer_factor(column, row, phase) * 0.42;
        if boost > 0.001 {
            mix_rgb(base, [250., 252., 255.], boost)
        } else {
            base
        }
    } else {
        base
    };
    Some(Color::Rgb {
        r: rgb[0].round().clamp(0.0, 255.0) as u8,
        g: rgb[1].round().clamp(0.0, 255.0) as u8,
        b: rgb[2].round().clamp(0.0, 255.0) as u8,
    })
}

fn palette(foreground: Option<Color>, background: Option<Color>) -> Style {
    Style {
        fg: foreground,
        bg: background,
        literal_colors: true,
        ..Style::plain()
    }
}

fn mix_rgb(from: [f32; 3], to: [f32; 3], t: f32) -> [f32; 3] {
    [
        from[0] + (to[0] - from[0]) * t,
        from[1] + (to[1] - from[1]) * t,
        from[2] + (to[2] - from[2]) * t,
    ]
}

pub fn context_indicator(percent: Option<u64>, over_limit: bool) -> Line {
    let label = match percent {
        Some(_) if over_limit => "100%+".to_owned(),
        Some(percent) => format!("{percent}%"),
        None => "—".to_owned(),
    };
    let text_style = match percent {
        Some(85..) => Style::fg(WARN),
        Some(_) => Style::brand(),
        None => Style::dim(),
    };
    let padding = 5usize.saturating_sub(label.as_str().width());
    let mut line = Line::of(format!("{}ctx ", " ".repeat(padding)), Style::dim());
    line.push(format!("{label} "), text_style);
    line
}

pub fn human(tokens: u32) -> String {
    if tokens >= 1_000_000 {
        let value = format!("{:.2}", f64::from(tokens) / 1_000_000.0);
        format!("{}M", value.trim_end_matches('0').trim_end_matches('.'))
    } else if tokens >= 1000 {
        format!("{:.1}k", tokens as f32 / 1000.)
    } else {
        tokens.to_string()
    }
}

pub fn dur(seconds: u64) -> String {
    if seconds >= 3600 {
        format!("{}h {:02}m", seconds / 3600, seconds % 3600 / 60)
    } else if seconds >= 60 {
        format!("{}m {:02}s", seconds / 60, seconds % 60)
    } else {
        format!("{seconds}s")
    }
}

pub fn tail(text: &str, width: usize) -> String {
    if text.width() <= width {
        return text.to_owned();
    }
    if width <= 1 {
        return "…".to_owned();
    }
    // The budget is in terminal cells, so a wide character takes two of them.
    let mut budget = width - 1;
    let mut start = text.len();
    for (index, character) in text.char_indices().rev() {
        let cell = character.width().unwrap_or(0);
        if cell > budget {
            break;
        }
        budget -= cell;
        start = index;
    }
    format!("…{}", &text[start..])
}

/// Drops terminal control characters from text that came from a model or a file.
pub fn sanitize(text: &str) -> String {
    text.chars()
        .filter(|character| !character.is_control() || *character == ' ')
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn logo_antialias_uses_the_selected_theme_across_the_edge() {
        super::super::theme::set(super::super::theme::Theme::Sage);
        let sage = logo();
        super::super::theme::set(super::super::theme::Theme::ClaudeInspired);
        let claude = logo();
        let sage_colors: Vec<_> = sage
            .iter()
            .flat_map(|line| line.spans().iter())
            .map(|span| span.style.fg)
            .collect();
        let claude_colors: Vec<_> = claude
            .iter()
            .flat_map(|line| line.spans().iter())
            .map(|span| span.style.fg)
            .collect();
        assert_eq!(sage_colors.len(), claude_colors.len());
        assert!(sage_colors.iter().zip(&claude_colors).any(|(a, b)| a != b));
        super::super::theme::set(super::super::theme::Theme::Sage);
    }

    #[test]
    fn large_logo_renders_24x12_with_shimmer() {
        super::super::theme::set(super::super::theme::Theme::Sage);
        let calm = logo_large_at(None);
        let gleamed = logo_large_at(Some(4));
        assert_eq!(calm.len(), 12);
        assert_eq!(gleamed.len(), 12);
        assert!(calm.iter().all(|line| line.width() == 24));
        assert!(gleamed.iter().all(|line| line.width() == 24));
        assert!(calm.iter().all(|row| {
            row.plain_text()
                .chars()
                .all(|c| matches!(c, ' ' | '▀' | '▄' | '█'))
        }));
        // Verify pixel-level shimmer math directly independent of headless ANSI16 detection.
        let (shade, accent) = super::super::theme::logo_colors();
        let any_brightened = (0..24).any(|r| {
            (0..24).any(|c| {
                mark_pixel_large(c, r, shade, accent, None)
                    != mark_pixel_large(c, r, shade, accent, Some(4))
            })
        });
        assert!(any_brightened);
    }

    #[test]
    fn control_sequences_never_reach_the_screen() {
        let line = inline("hello\x1b[2Jworld");
        assert!(!line.plain_text().contains('\x1b'));
        assert!(
            assistant("a\x1b]0;title\x07b", 40)
                .iter()
                .all(|row| !row.plain_text().contains('\x1b'))
        );
    }

    #[test]
    fn wide_characters_wrap_within_the_width() {
        let rows = wrap(&Line::of("你好世界", Style::fg(FG)), 4);
        assert_eq!(rows.len(), 2);
        assert!(rows.iter().all(|row| row.width() <= 4));
        assert_eq!(rows[0].plain_text(), "你好");
    }

    #[test]
    fn long_words_are_split_at_the_edge() {
        let rows = wrap(&Line::of("supercalifragilistic", Style::fg(FG)), 6);
        assert!(rows.iter().all(|row| row.width() <= 6));
        assert_eq!(
            rows.iter().map(|row| row.plain_text()).collect::<String>(),
            "supercalifragilistic"
        );
    }

    #[test]
    fn code_fences_become_shaded_rows() {
        let rows = assistant("answer\n```rust\nfn main() {}\n```\n", 40);
        assert!(
            rows.iter()
                .any(|row| row.spans.iter().any(|span| span.style.bg == Some(CODE)))
        );
        assert!(rows.iter().all(|row| row.width() <= 40));
        let shaded: String = rows
            .iter()
            .filter(|row| row.spans.iter().any(|span| span.style.bg == Some(CODE)))
            .map(Line::plain_text)
            .collect();
        assert!(shaded.contains("fn main"));
    }

    #[test]
    fn unclosed_fence_is_closed_at_the_end() {
        let rows = assistant("```\nlet x = 1;", 24);
        let last = rows.last().expect("rows");
        assert_eq!(last.width(), 24);
        assert!(last.spans.iter().all(|span| span.style.bg == Some(CODE)));
    }

    #[test]
    fn inline_markup_keeps_its_text() {
        let line = inline("use `cargo test` and **read** [docs](https://example.org)");
        let text = line.plain_text();
        assert!(text.contains("cargo test"));
        assert!(text.contains("read"));
        assert!(text.contains("https://example.org"));
        assert!(
            line.spans
                .iter()
                .any(|span| span.style.bg == Some(CODE) && span.text == "cargo test")
        );
    }

    #[test]
    fn assistant_starts_flush_without_avatar_indent() {
        let rows = assistant("first\n\nsecond", 30);
        assert_eq!(rows[0].plain_text(), "first");
        assert_eq!(rows[2].plain_text(), "second");
        assert!(rows.iter().all(|row| !row.plain_text().starts_with("● ")));
        assert!(rows.iter().all(|row| !row.plain_text().starts_with("K.")));
        let user_rows = user("hello", 20);
        assert!(user_rows[0].plain_text().starts_with("▎ hello"));
        assert_eq!(user_rows[0].width(), 20);
    }

    #[test]
    fn the_mark_is_sixteen_cells_wide() {
        let rows = logo();
        assert_eq!(rows.len(), 8);
        assert!(rows.iter().all(|row| row.width() == 16));
        assert!(rows.iter().all(|row| {
            row.plain_text()
                .chars()
                .all(|c| matches!(c, ' ' | '▀' | '▄' | '█'))
        }));
        assert_eq!(
            mark_pixel(12, 7, [0.; 3], [255.; 3], None),
            Some(Color::Rgb {
                r: 70,
                g: 236,
                b: 161,
            })
        );
        let gleamed = logo_at(Some(4));
        assert_eq!(gleamed.len(), 8);
        assert!(gleamed.iter().all(|row| row.width() == 16));
    }

    #[test]
    fn context_indicator_keeps_its_width_and_warns_at_eighty_five_percent() {
        let width = context_indicator(Some(0), false).width();
        for (percent, over_limit, label, color) in [
            (0, false, "0%", BRAND),
            (72, false, "72%", BRAND),
            (84, false, "84%", BRAND),
            (85, false, "85%", WARN),
            (100, false, "100%", WARN),
            (100, true, "100%+", WARN),
        ] {
            let indicator = context_indicator(Some(percent), over_limit);
            assert_eq!(indicator.width(), width);
            assert_eq!(indicator.plain_text().trim(), format!("ctx {label}"));
            assert_eq!(indicator.spans.last().unwrap().style.fg, Some(color));
            assert!(indicator.spans.iter().all(|span| span.style.bg.is_none()));
        }
        let unknown = context_indicator(None, false);
        assert_eq!(unknown.width(), width);
        assert_eq!(unknown.plain_text().trim(), "ctx —");
    }

    #[test]
    fn status_numbers_stay_short() {
        assert_eq!(human(102), "102");
        assert_eq!(human(128_000), "128.0k");
        assert_eq!(human(1_000_000), "1M");
        assert_eq!(human(1_250_000), "1.25M");
        assert_eq!(human(10_000_000), "10M");
        assert_eq!(dur(59), "59s");
        assert_eq!(dur(3_725), "1h 02m");
        assert_eq!(tail("C:/very/long/path", 8), "…ng/path");
        let wide = "プロジェクトのフォルダ";
        assert_eq!(tail(wide, 10), "…フォルダ");
        assert!(tail(wide, 10).width() <= 10);
        assert!(tail(wide, 2).width() <= 2);
    }

    #[test]
    fn markdown_tables_render_unicode_boxes_wrap_and_respect_alignment() {
        let md = "\
| Шаг | Статус | Описание |
|---:|:---:|---|
| 1 | OK | Создан `foo\\|bar` и **длинный текст** для переноса |
| 2 | WARN | Вторая строка |";
        let rows = assistant(md, 44);
        assert!(rows.iter().all(|r| r.width() <= 44));
        let rendered: Vec<String> = rows.iter().map(Line::plain_text).collect();
        assert!(rendered.first().unwrap().starts_with('┌'));
        assert!(rendered.last().unwrap().starts_with('└'));
        // Horizontal row separators appear after the header AND between body rows.
        let mid_dividers = rendered
            .iter()
            .filter(|l| l.starts_with('├') && l.contains('┼'))
            .count();
        assert_eq!(mid_dividers, 2, "{}", rendered.join("\n"));
        let joined = rendered.join("\n");
        assert!(joined.contains("foo|bar"));
        assert!(joined.contains("длинный"));
        assert!(joined.contains("Вторая строка"));
        // Header cells are bold on SURFACE background
        assert!(
            rows[1]
                .spans
                .iter()
                .any(|s| s.style.bold && s.style.bg == Some(SURFACE))
        );
        // Recognized slash commands in user messages get theme accent highlighting.
        let user_rows = user("Сделай сайт /plan и /unknown", 60);
        assert!(user_rows.iter().any(|r| {
            r.spans
                .iter()
                .any(|s| s.text == "/plan" && s.style.fg == Some(BRAND) && s.style.bold)
        }));
        assert!(!user_rows.iter().any(|r| {
            r.spans
                .iter()
                .any(|s| s.text == "/unknown" && s.style.fg == Some(BRAND))
        }));
        // Narrow terminal falls back cleanly without panicking or exceeding width
        let narrow = assistant(md, 14);
        assert!(narrow.iter().all(|r| r.width() <= 14));
        assert!(
            narrow
                .iter()
                .map(Line::plain_text)
                .collect::<String>()
                .contains("foo|bar")
        );
    }

    #[test]
    fn callouts_quotes_checklists_rules_lists_diff_and_inline_styles() {
        let md = "\
# Заголовок
---
> [!WARNING] Осторожно
> Проверь *курсив* и ~~старое~~, а `my_snake_case` не ломай.

- [x] Готово
  - Вложенный пункт
- [ ] В работе
1. Первый шаг
2. Второй шаг

```diff
-old line
+new line
@@ -1,1 +1,1 @@
```";
        let rows = assistant(md, 60);
        assert!(rows.iter().all(|r| r.width() <= 60));
        let plain: Vec<String> = rows.iter().map(Line::plain_text).collect();
        let all = plain.join("\n");
        assert!(all.contains("────"));
        assert!(all.contains("▲ "));
        assert!(all.contains("☑ Готово"));
        assert!(all.contains("  ◦ Вложенный пункт"));
        assert!(all.contains("☐ В работе"));
        assert!(all.contains("1. Первый шаг"));
        assert!(all.contains("my_snake_case"));
        // Verify italic, crossed-out and diff colors are applied
        assert!(
            rows.iter()
                .any(|r| r.spans.iter().any(|s| s.style.italic && s.text == "курсив"))
        );
        assert!(rows.iter().any(|r| {
            r.spans
                .iter()
                .any(|s| s.style.crossed && s.text == "старое")
        }));
        assert!(rows.iter().any(|r| {
            r.spans
                .iter()
                .any(|s| s.style.fg == Some(ADD) && s.text == "+new line")
        }));
        assert!(rows.iter().any(|r| {
            r.spans
                .iter()
                .any(|s| s.style.fg == Some(DEL) && s.text == "-old line")
        }));
        // Snake case outside backticks also stays non-italic
        let snake = inline("check my_snake_case_name and _real_italic_");
        assert!(
            snake
                .spans
                .iter()
                .any(|s| s.text.contains("my_snake_case_name") && !s.style.italic)
        );
        assert!(
            snake
                .spans
                .iter()
                .any(|s| s.text == "real_italic" && s.style.italic)
        );
    }

    #[test]
    fn wrap_coalesces_runs_and_blank_user_row_clamps_copy_bounds() {
        let mut styled = Line::new();
        styled.push("Привет ", Style::fg(FG));
        styled.push("длинное_слово_для_переноса", Style::brand().bold());
        let wrapped = wrap(&styled, 12);
        assert!(wrapped.len() >= 3);
        let rejoined: String = wrapped.iter().map(Line::plain_text).collect();
        assert!(rejoined.contains("Привет"));
        assert!(rejoined.contains("переноса"));
        // Verify narrow blank user message clamps copy bounds to width (Audit #17).
        let narrow = user("", 1);
        assert_eq!(narrow.len(), 1);
        assert_eq!(narrow[0].copy_start, 1);
        assert_eq!(narrow[0].copy_end, Some(1));
    }
}
