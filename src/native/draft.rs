use super::{files, media, models::Protocol, provider::Visual};
use anyhow::{Result, ensure};
use serde_json::json;
use std::path::Path;
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

pub(in crate::native) const MESSAGE_LIMIT: usize = 512 * 1024;
const PASTE_BYTES: usize = 2048;
const PASTE_LINES: usize = 8;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::native) struct ImagePart {
    pub label: String,
    pub path: Option<String>,
    pub decoded: Option<media::DecodedImage>,
}

#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::native) enum Part {
    Text(String),
    Paste(String),
    File(String),
    Directory(String),
    Skill { name: String },
    Tool { name: String },
    Reference { path: String, size: u64 },
    Image(ImagePart),
}

impl Part {
    pub(in crate::native) fn is_chip(&self) -> bool {
        !matches!(self, Self::Text(_))
    }

    pub(in crate::native) fn chip_text(&self) -> Option<String> {
        match self {
            Self::Text(_) => None,
            Self::Paste(text) => {
                let count = text.lines().count().max(1);
                Some(
                    files::paste_label(count)
                        .trim_matches(|ch| ch == '[' || ch == ']')
                        .to_owned(),
                )
            }
            Self::File(path) => Some(path.clone()),
            Self::Directory(path) => Some(format!("{}/", path.trim_end_matches('/'))),
            Self::Skill { name } => Some(format!("✦ {name}")),
            Self::Tool { name } => Some(format!("⚙ {name}")),
            Self::Reference { path, size } => Some(format!("{path} · {}", human_bytes(*size))),
            Self::Image(image) => Some(image.label.clone()),
        }
    }

    pub(in crate::native) fn chip_label(&self) -> Option<String> {
        match self {
            Self::Text(_) => None,
            Self::Paste(text) => Some(files::paste_label(text.lines().count().max(1))),
            Self::File(path) => Some(format!("[{path}]")),
            Self::Directory(path) => Some(format!("[{}/]", path.trim_end_matches('/'))),
            Self::Skill { name } => Some(format!("[✦ {name}]")),
            Self::Tool { name } => Some(format!("[⚙ {name}]")),
            Self::Reference { path, size } => Some(format!("[{path} · {}]", human_bytes(*size))),
            Self::Image(image) => Some(format!("[{}]", image.label)),
        }
    }

    fn stops(&self) -> usize {
        match self {
            Self::Text(text) => text.graphemes(true).count(),
            _ => 1,
        }
    }
}

pub(in crate::native) fn human_bytes(bytes: u64) -> String {
    if bytes >= 1024 * 1024 {
        format!("{:.1} MiB", bytes as f64 / (1024.0 * 1024.0))
    } else if bytes >= 1024 {
        format!("{} KiB", bytes.div_ceil(1024))
    } else {
        format!("{bytes} B")
    }
}

pub(in crate::native) fn normalize_paste(text: &str) -> String {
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
            '\t' => out.push(' '),
            other if !other.is_control() => out.push(other),
            _ => {}
        }
    }
    out
}

fn clean_typed(text: &str) -> String {
    text.chars()
        .filter(|ch| !ch.is_control() || *ch == '\n')
        .collect()
}

fn is_large_paste(text: &str) -> bool {
    text.len() >= PASTE_BYTES || text.lines().take(PASTE_LINES).count() >= PASTE_LINES
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(in crate::native) struct Draft {
    parts: Vec<Part>,
    caret: usize,
    preferred_col: Option<usize>,
    pasted_command: bool,
    selected_all: bool,
}

impl Draft {
    pub(in crate::native) fn from_text(text: &str) -> Self {
        let mut draft = Self::default();
        draft.insert(text);
        draft
    }

    #[allow(dead_code)]
    pub(in crate::native) fn parts(&self) -> &[Part] {
        &self.parts
    }

    pub(in crate::native) fn is_empty(&self) -> bool {
        self.parts.is_empty()
    }

    pub(in crate::native) fn at_start(&self) -> bool {
        self.caret == 0
    }

    pub(in crate::native) fn chips(&self) -> usize {
        self.parts.iter().filter(|part| part.is_chip()).count()
    }

    pub(in crate::native) fn has_newline(&self) -> bool {
        self.parts.iter().any(|part| match part {
            Part::Text(text) => text.contains('\n'),
            _ => false,
        })
    }

    fn total_stops(&self) -> usize {
        self.parts.iter().map(Part::stops).sum()
    }

    /// Keep both rich drafts and the caret relative to the newer one. The history
    /// navigation scratch slot must never be the only copy of user input.
    pub(in crate::native) fn prepend_queued(&mut self, mut queued: Draft) {
        if self.is_empty() {
            *self = queued;
            return;
        }
        let offset = queued.total_stops() + 1;
        queued.parts.push(Part::Text("\n".into()));
        queued.parts.append(&mut self.parts);
        queued.caret = offset + self.caret;
        queued.preferred_col = None;
        queued.pasted_command |= self.pasted_command;
        queued.selected_all = false;
        queued.normalize();
        *self = queued;
    }

    fn normalize(&mut self) {
        let mut merged: Vec<Part> = Vec::with_capacity(self.parts.len());
        for part in self.parts.drain(..) {
            match part {
                Part::Text(text) if text.is_empty() => continue,
                Part::Text(text) => {
                    if let Some(Part::Text(prev)) = merged.last_mut() {
                        prev.push_str(&text);
                    } else {
                        merged.push(Part::Text(text));
                    }
                }
                other => merged.push(other),
            }
        }
        self.parts = merged;
        self.caret = self.caret.min(self.total_stops());
        if self.parts.is_empty() {
            self.pasted_command = false;
        }
    }

    /// Locates `(part_index, byte_offset_within_text_or_0)` for `stop`.
    /// If `stop` is at the end of a `Part::Text`, returns `(index, text.len())`.
    /// If `stop` is at the end of all parts, returns `(parts.len(), 0)`.
    fn locate(&self, stop: usize) -> (usize, usize) {
        let mut remaining = stop;
        for (index, part) in self.parts.iter().enumerate() {
            match part {
                Part::Text(text) => {
                    for (byte_idx, _) in text.grapheme_indices(true) {
                        if remaining == 0 {
                            return (index, byte_idx);
                        }
                        remaining -= 1;
                    }
                    if remaining == 0 {
                        return (index, text.len());
                    }
                }
                _ => {
                    if remaining == 0 {
                        return (index, 0);
                    }
                    remaining -= 1;
                }
            }
        }
        (self.parts.len(), 0)
    }

    fn prefix_is_blank(&self) -> bool {
        let mut remaining = self.caret;
        for part in &self.parts {
            if remaining == 0 {
                break;
            }
            match part {
                Part::Text(text) => {
                    for grapheme in text.graphemes(true) {
                        if remaining == 0 {
                            break;
                        }
                        if !grapheme.chars().all(char::is_whitespace) {
                            return false;
                        }
                        remaining -= 1;
                    }
                }
                _ => return false,
            }
        }
        true
    }

    pub(in crate::native) fn select_all(&mut self) {
        if !self.is_empty() {
            self.selected_all = true;
            self.caret = self.total_stops();
            self.preferred_col = None;
        }
    }

    pub(in crate::native) fn is_all_selected(&self) -> bool {
        self.selected_all && !self.is_empty()
    }

    pub(in crate::native) fn clear_selection(&mut self) {
        self.selected_all = false;
    }

    pub(in crate::native) fn insert(&mut self, text: &str) {
        let cleaned = clean_typed(text);
        if cleaned.is_empty() {
            return;
        }
        if self.selected_all {
            self.clear();
        }
        let added = cleaned.graphemes(true).count();
        self.insert_text_raw(&cleaned);
        self.caret += added;
        self.preferred_col = None;
        self.normalize();
    }

    fn insert_text_raw(&mut self, text: &str) {
        let (index, byte_offset) = self.locate(self.caret);
        if let Some(Part::Text(existing)) = self.parts.get_mut(index) {
            existing.insert_str(byte_offset, text);
        } else {
            self.parts.insert(index, Part::Text(text.to_owned()));
        }
    }

    pub(in crate::native) fn insert_part(&mut self, part: Part) {
        if let Part::Text(text) = part {
            self.insert(&text);
            return;
        }
        if self.selected_all {
            self.clear();
        }
        let (index, byte_offset) = self.locate(self.caret);
        if let Some(Part::Text(existing)) = self.parts.get_mut(index) {
            if byte_offset == 0 {
                self.parts.insert(index, part);
            } else if byte_offset == existing.len() {
                self.parts.insert(index + 1, part);
            } else {
                let tail = existing.split_off(byte_offset);
                self.parts.insert(index + 1, part);
                self.parts.insert(index + 2, Part::Text(tail));
            }
        } else {
            self.parts.insert(index, part);
        }
        self.caret += 1;
        self.preferred_col = None;
        self.normalize();
    }

    pub(in crate::native) fn caret_stop(&self) -> usize {
        self.caret
    }

    /// Merges a follow-up paste chunk arriving right after an earlier paste at `start_stop`
    /// into a single `Part::Paste` chip (or combined text) so multi-chunk terminal pastes
    /// never fragment into multiple chips with leaked text in between.
    pub(in crate::native) fn merge_recent_paste(&mut self, start_stop: usize, text: &str) -> bool {
        let normalized = normalize_paste(text);
        if normalized.is_empty() {
            return true;
        }
        if self.selected_all || self.caret <= start_stop {
            return false;
        }
        let (end_idx, end_byte) = self.locate(self.caret);
        if end_byte == 0
            && end_idx > 0
            && let Some(Part::Paste(existing)) = self.parts.get_mut(end_idx - 1)
        {
            existing.push_str(&normalized);
            self.preferred_col = None;
            self.normalize();
            return true;
        }
        let (start_idx, start_byte) = self.locate(start_stop);
        if start_idx == end_idx
            && let Some(Part::Text(existing)) = self.parts.get(start_idx)
            && start_byte <= end_byte
            && end_byte <= existing.len()
        {
            let mut combined = String::with_capacity((end_byte - start_byte) + normalized.len());
            combined.push_str(&existing[start_byte..end_byte]);
            combined.push_str(&normalized);
            if is_large_paste(&combined) {
                let head = existing[..start_byte].to_owned();
                let tail = existing[end_byte..].to_owned();
                let mut replacement = Vec::with_capacity(3);
                if !head.is_empty() {
                    replacement.push(Part::Text(head));
                }
                replacement.push(Part::Paste(combined));
                if !tail.is_empty() {
                    replacement.push(Part::Text(tail));
                }
                self.parts.splice(start_idx..=start_idx, replacement);
                self.caret = start_stop + 1;
                self.preferred_col = None;
                self.normalize();
                return true;
            }
            let added = normalized.graphemes(true).count();
            self.insert_text_raw(&normalized);
            self.caret += added;
            self.preferred_col = None;
            self.normalize();
            return true;
        }
        false
    }

    pub(in crate::native) fn paste(&mut self, text: &str) {
        let normalized = normalize_paste(text);
        if normalized.is_empty() {
            return;
        }
        if self.selected_all {
            self.clear();
        }
        if is_large_paste(&normalized) {
            self.insert_part(Part::Paste(normalized));
            return;
        }
        if self.prefix_is_blank() && normalized.trim_start().starts_with('/') {
            self.pasted_command = true;
        }
        let added = normalized.graphemes(true).count();
        self.insert_text_raw(&normalized);
        self.caret += added;
        self.preferred_col = None;
        self.normalize();
    }

    pub(in crate::native) fn left(&mut self) {
        self.selected_all = false;
        self.preferred_col = None;
        self.caret = self.caret.saturating_sub(1);
    }

    pub(in crate::native) fn right(&mut self) {
        self.selected_all = false;
        self.preferred_col = None;
        self.caret = (self.caret + 1).min(self.total_stops());
    }

    pub(in crate::native) fn home(&mut self) {
        self.selected_all = false;
        self.preferred_col = None;
        self.caret = 0;
    }

    pub(in crate::native) fn end(&mut self) {
        self.selected_all = false;
        self.preferred_col = None;
        self.caret = self.total_stops();
    }

    pub(in crate::native) fn set_caret(&mut self, stop: usize) {
        self.selected_all = false;
        self.preferred_col = None;
        self.caret = stop.min(self.total_stops());
    }

    /// Moves the caret up by one visual line (handling both explicit `\n` and soft wrap).
    /// Returns `false` when already on the first visual line so callers can cycle history.
    pub(in crate::native) fn move_up(&mut self, width: usize) -> bool {
        let (all_lines, caret_line, caret_col) = self.build_inline_lines(width);
        if caret_line == 0 {
            return false;
        }
        let target_col = *self.preferred_col.get_or_insert(caret_col);
        self.selected_all = false;
        self.caret = stop_on_line(&all_lines, caret_line - 1, target_col);
        true
    }

    /// Moves the caret down by one visual line (handling both explicit `\n` and soft wrap).
    /// Returns `false` when already on the last visual line so callers can cycle history.
    pub(in crate::native) fn move_down(&mut self, width: usize) -> bool {
        let (all_lines, caret_line, caret_col) = self.build_inline_lines(width);
        if caret_line + 1 >= all_lines.len() {
            return false;
        }
        let target_col = *self.preferred_col.get_or_insert(caret_col);
        self.selected_all = false;
        self.caret = stop_on_line(&all_lines, caret_line + 1, target_col);
        true
    }

    pub(in crate::native) fn part(&self, index: usize) -> Option<&Part> {
        self.parts.get(index)
    }

    pub(in crate::native) const PASTE_EXPAND_MAX_LINES: usize = 80;
    pub(in crate::native) const PASTE_EXPAND_MAX_BYTES: usize = 8 * 1024;

    /// Expands a `Part::Paste` chip directly into editable text when within the safe inline
    /// size cap (`<= 80` lines and `<= 8 KiB`). Returns:
    /// - `Ok(true)` if expanded,
    /// - `Ok(false)` if `part_index` is not a paste chip,
    /// - `Err((lines, bytes))` if the pasted text exceeds the inline expansion limit.
    pub(in crate::native) fn expand_paste(
        &mut self,
        part_index: usize,
    ) -> std::result::Result<bool, (usize, usize)> {
        let Some(Part::Paste(text)) = self.parts.get(part_index) else {
            return Ok(false);
        };
        let lines = text.lines().count().max(1);
        let bytes = text.len();
        if lines > Self::PASTE_EXPAND_MAX_LINES || bytes > Self::PASTE_EXPAND_MAX_BYTES {
            return Err((lines, bytes));
        }
        let text = text.clone();
        let stops_before: usize = self.parts[..part_index].iter().map(Part::stops).sum();
        let new_stops = text.graphemes(true).count();
        self.parts[part_index] = Part::Text(text);
        if self.caret > stops_before {
            self.caret = self.caret.saturating_sub(1) + new_stops;
        } else if self.caret == stops_before {
            self.caret = stops_before + new_stops;
        }
        self.preferred_col = None;
        self.selected_all = false;
        self.normalize();
        Ok(true)
    }

    pub(in crate::native) fn remove_part(&mut self, part_index: usize) -> bool {
        if part_index >= self.parts.len() {
            return false;
        }
        let mut stops_before = 0usize;
        for part in &self.parts[..part_index] {
            stops_before += part.stops();
        }
        let removed_stops = self.parts[part_index].stops();
        self.parts.remove(part_index);
        if self.caret > stops_before {
            self.caret = self.caret.saturating_sub(removed_stops).max(stops_before);
        }
        self.preferred_col = None;
        self.normalize();
        true
    }

    pub(in crate::native) fn remove_images(&mut self) {
        self.parts.retain(|part| !matches!(part, Part::Image(_)));
        self.preferred_col = None;
        self.normalize();
    }

    pub(in crate::native) fn clear(&mut self) {
        self.parts.clear();
        self.caret = 0;
        self.preferred_col = None;
        self.pasted_command = false;
        self.selected_all = false;
    }

    fn remove_stop(&mut self, stop: usize) {
        let mut remaining = stop;
        for index in 0..self.parts.len() {
            match &mut self.parts[index] {
                Part::Text(text) => {
                    for (start, grapheme) in text.grapheme_indices(true) {
                        if remaining == 0 {
                            let end = start + grapheme.len();
                            text.drain(start..end);
                            return;
                        }
                        remaining -= 1;
                    }
                }
                _ => {
                    if remaining == 0 {
                        self.parts.remove(index);
                        return;
                    }
                    remaining -= 1;
                }
            }
        }
    }

    pub(in crate::native) fn backspace(&mut self) {
        if self.selected_all {
            self.clear();
            return;
        }
        if self.caret == 0 {
            return;
        }
        self.caret -= 1;
        self.preferred_col = None;
        self.remove_stop(self.caret);
        self.normalize();
    }

    pub(in crate::native) fn delete(&mut self) {
        if self.selected_all {
            self.clear();
            return;
        }
        if self.caret >= self.total_stops() {
            return;
        }
        self.preferred_col = None;
        self.remove_stop(self.caret);
        self.normalize();
    }

    pub(in crate::native) fn kill_to_start(&mut self) {
        if self.selected_all {
            self.clear();
            return;
        }
        while self.caret > 0 {
            self.backspace();
        }
    }

    pub(in crate::native) fn kill_to_end(&mut self) {
        while self.caret < self.total_stops() {
            self.delete();
        }
    }

    pub(in crate::native) fn kill_word(&mut self) {
        if self.caret == 0 {
            return;
        }
        // If stop before caret is a chip, remove that chip only.
        if self.stop_is_chip(self.caret - 1) {
            self.backspace();
            return;
        }
        while self.caret > 0
            && !self.stop_is_chip(self.caret - 1)
            && self.stop_is_space(self.caret - 1)
        {
            self.backspace();
        }
        while self.caret > 0
            && !self.stop_is_chip(self.caret - 1)
            && !self.stop_is_space(self.caret - 1)
        {
            self.backspace();
        }
    }

    fn stop_is_chip(&self, stop: usize) -> bool {
        let mut remaining = stop;
        for part in &self.parts {
            let count = part.stops();
            if remaining < count {
                return part.is_chip();
            }
            remaining -= count;
        }
        false
    }

    fn stop_is_space(&self, stop: usize) -> bool {
        let mut remaining = stop;
        for part in &self.parts {
            match part {
                Part::Text(text) => {
                    for grapheme in text.graphemes(true) {
                        if remaining == 0 {
                            return grapheme == " " || grapheme == "\n";
                        }
                        remaining -= 1;
                    }
                }
                _ => {
                    if remaining == 0 {
                        return false;
                    }
                    remaining -= 1;
                }
            }
        }
        false
    }

    pub(in crate::native) fn plain(&self) -> String {
        let mut out = String::new();
        for part in &self.parts {
            match part {
                Part::Text(text) | Part::Paste(text) => out.push_str(text),
                other => {
                    if let Some(label) = other.chip_label() {
                        out.push_str(&label);
                    }
                }
            }
        }
        out
    }

    pub(in crate::native) fn slash_command(&self) -> Option<String> {
        if self.pasted_command || self.chips() > 0 || self.has_newline() {
            return None;
        }
        let text = self.plain();
        let trimmed = text.trim();
        let first = trimmed.split_whitespace().next()?;
        if !first.starts_with('/') || first.len() == 1 || first[1..].contains('/') {
            return None;
        }
        Some(trimmed.to_owned())
    }

    /// Returns text immediately preceding the caret inside the active `Part::Text` (capped to 512 bytes).
    pub(in crate::native) fn completion_prefix(&self) -> String {
        if self.caret == 0 {
            return String::new();
        }
        let (index, byte_offset) = self.locate(self.caret);
        let Some(Part::Text(text)) = self.parts.get(index) else {
            return String::new();
        };
        let slice = &text[..byte_offset];
        if slice.len() <= 512 {
            slice.to_owned()
        } else {
            let mut start = slice.len() - 512;
            while !slice.is_char_boundary(start) {
                start += 1;
            }
            slice[start..].to_owned()
        }
    }

    pub(in crate::native) fn replace_tail_text(&mut self, graphemes: usize, replacement: &str) {
        for _ in 0..graphemes {
            if self.caret == 0 || self.stop_is_chip(self.caret - 1) {
                break;
            }
            self.backspace();
        }
        self.insert(replacement);
    }

    pub(in crate::native) fn replace_tail_part(&mut self, graphemes: usize, part: Part) {
        for _ in 0..graphemes {
            if self.caret == 0 || self.stop_is_chip(self.caret - 1) {
                break;
            }
            self.backspace();
        }
        self.insert_part(part);
    }

    /// Returns `true` when typing `/` at the current caret position starts a fresh token
    /// (beginning of draft, immediately after a chip, or after whitespace/newline).
    pub(in crate::native) fn can_start_inline_slash(&self) -> bool {
        if self.caret == 0 || self.stop_is_chip(self.caret - 1) {
            return true;
        }
        let prefix = self.completion_prefix();
        prefix.is_empty() || prefix.chars().last().is_some_and(char::is_whitespace)
    }

    /// If the caret is currently inside a whitespace-delimited `/command` token (e.g.
    /// `"Сделай сайт /pl"`), returns `(token_grapheme_len, query_after_slash)`.
    pub(in crate::native) fn slash_context_at_caret(&self) -> Option<(usize, String)> {
        let prefix = self.completion_prefix();
        if prefix.is_empty() || prefix.chars().last().is_some_and(char::is_whitespace) {
            return None;
        }
        let token_start = prefix.rfind(char::is_whitespace).map_or(0, |i| {
            i + prefix[i..].chars().next().map_or(1, char::len_utf8)
        });
        let token = &prefix[token_start..];
        let query = token.strip_prefix('/')?;
        if query.contains('/') {
            return None;
        }
        Some((token.graphemes(true).count(), query.to_owned()))
    }

    /// Returns the set of grapheme stop indices belonging to recognized `/command` tokens
    /// across all `Part::Text` segments so `draw_draft` can highlight them in the theme accent.
    pub(in crate::native) fn command_highlight_stops(&self) -> std::collections::HashSet<usize> {
        let mut highlighted = std::collections::HashSet::new();
        let mut stop = 0usize;
        for part in &self.parts {
            match part {
                Part::Text(text) => {
                    let ranges = super::catalog::recognized_command_ranges(text);
                    if !ranges.is_empty() {
                        let mut range_idx = 0usize;
                        for (local_stop, (byte_idx, _)) in (stop..).zip(text.grapheme_indices(true))
                        {
                            while range_idx < ranges.len() && byte_idx >= ranges[range_idx].1 {
                                range_idx += 1;
                            }
                            if range_idx < ranges.len() && byte_idx >= ranges[range_idx].0 {
                                highlighted.insert(local_stop);
                            }
                        }
                    }
                    stop += text.graphemes(true).count();
                }
                other => {
                    stop += other.stops();
                }
            }
        }
        highlighted
    }

    fn build_inline_lines(&self, width: usize) -> (Vec<InlineLine>, usize, usize) {
        let width = width.max(4);
        let mut all_lines: Vec<InlineLine> = vec![InlineLine::default()];
        let mut col = 0usize;
        let mut stop = 0usize;
        let mut caret_line = 0usize;
        let mut caret_col = 0usize;
        let mut caret_found = false;

        for (part_index, part) in self.parts.iter().enumerate() {
            match part {
                Part::Text(text) => {
                    // Collect graphemes with display widths so we can wrap whole words
                    // before breaking mid-word (only falling back for words wider than `width`).
                    let graphemes: Vec<(&str, usize)> = text
                        .graphemes(true)
                        .map(|g| (g, if g == "\n" { 0 } else { g.width().max(1) }))
                        .collect();
                    let mut i = 0usize;
                    while i < graphemes.len() {
                        let (g, w) = graphemes[i];
                        if g == "\n" {
                            if stop == self.caret {
                                caret_line = all_lines.len() - 1;
                                caret_col = col;
                                caret_found = true;
                            }
                            all_lines.last_mut().unwrap().end_stop = stop;
                            all_lines.push(InlineLine {
                                start_stop: stop + 1,
                                end_stop: stop + 1,
                                ..Default::default()
                            });
                            col = 0;
                            stop += 1;
                            i += 1;
                            continue;
                        }
                        if g.chars().all(char::is_whitespace) {
                            if col + w > width && col > 0 {
                                all_lines.last_mut().unwrap().end_stop = stop;
                                all_lines.push(InlineLine {
                                    start_stop: stop,
                                    end_stop: stop,
                                    ..Default::default()
                                });
                                col = 0;
                            }
                            if stop == self.caret {
                                caret_line = all_lines.len() - 1;
                                caret_col = col;
                                caret_found = true;
                            }
                            let line = all_lines.last_mut().unwrap();
                            line.spans.push(InlineSpan {
                                text: g.to_owned(),
                                col,
                                width: w,
                                kind: InlineKind::Text { stop },
                            });
                            line.stops.push((col, w, stop));
                            col += w;
                            stop += 1;
                            line.end_stop = stop;
                            i += 1;
                            continue;
                        }
                        // Non-whitespace word token: measure full word width.
                        let word_start = i;
                        let mut word_w = 0usize;
                        while i < graphemes.len() {
                            let (wg, ww) = graphemes[i];
                            if wg == "\n" || wg.chars().all(char::is_whitespace) {
                                break;
                            }
                            word_w += ww;
                            i += 1;
                        }
                        // Move the whole word onto a fresh line if it fits on one line
                        // but doesn't fit in the remaining columns of the current line.
                        if col > 0 && col + word_w > width && word_w <= width {
                            all_lines.last_mut().unwrap().end_stop = stop;
                            all_lines.push(InlineLine {
                                start_stop: stop,
                                end_stop: stop,
                                ..Default::default()
                            });
                            col = 0;
                        }
                        for &(wg, ww) in &graphemes[word_start..i] {
                            if col + ww > width && col > 0 {
                                all_lines.last_mut().unwrap().end_stop = stop;
                                all_lines.push(InlineLine {
                                    start_stop: stop,
                                    end_stop: stop,
                                    ..Default::default()
                                });
                                col = 0;
                            }
                            if stop == self.caret {
                                caret_line = all_lines.len() - 1;
                                caret_col = col;
                                caret_found = true;
                            }
                            let line = all_lines.last_mut().unwrap();
                            line.spans.push(InlineSpan {
                                text: wg.to_owned(),
                                col,
                                width: ww,
                                kind: InlineKind::Text { stop },
                            });
                            line.stops.push((col, ww, stop));
                            col += ww;
                            stop += 1;
                            line.end_stop = stop;
                        }
                    }
                }
                other => {
                    let raw_label = other.chip_text().unwrap_or_default();
                    let close_text = "× ";
                    let close_w = close_text.width();
                    let max_body_w = width.saturating_sub(close_w).max(2);
                    let mut body_label = raw_label;
                    if body_label.width() + 2 > max_body_w {
                        let target = max_body_w.saturating_sub(3);
                        let mut clipped = String::new();
                        let mut used = 0usize;
                        for g in body_label.graphemes(true) {
                            let gw = g.width();
                            if used + gw > target {
                                break;
                            }
                            clipped.push_str(g);
                            used += gw;
                        }
                        clipped.push('…');
                        body_label = clipped;
                    }
                    let body_text = format!(" {body_label} ");
                    let body_w = body_text.width();
                    let chip_w = body_w + close_w;

                    if col + chip_w > width && col > 0 {
                        all_lines.last_mut().unwrap().end_stop = stop;
                        all_lines.push(InlineLine {
                            start_stop: stop,
                            end_stop: stop,
                            ..Default::default()
                        });
                        col = 0;
                    }
                    if stop == self.caret {
                        caret_line = all_lines.len() - 1;
                        caret_col = col;
                        caret_found = true;
                    }
                    let line = all_lines.last_mut().unwrap();
                    line.spans.push(InlineSpan {
                        text: body_text,
                        col,
                        width: body_w,
                        kind: InlineKind::ChipBody {
                            part: part_index,
                            stop,
                        },
                    });
                    line.spans.push(InlineSpan {
                        text: close_text.to_owned(),
                        col: col + body_w,
                        width: close_w,
                        kind: InlineKind::ChipClose {
                            part: part_index,
                            stop,
                        },
                    });
                    line.stops.push((col, chip_w, stop));
                    col += chip_w;
                    stop += 1;
                    line.end_stop = stop;
                }
            }
        }
        if !caret_found {
            caret_line = all_lines.len() - 1;
            caret_col = col;
        }
        (all_lines, caret_line, caret_col)
    }

    /// Computes wrapped inline lines, chip hit regions, and caret cell coordinates.
    pub(in crate::native) fn layout_inline(&self, width: usize, max_rows: usize) -> InlineLayout {
        let width = width.max(4);
        let max_rows = max_rows.max(1);
        let (all_lines, caret_line, caret_col) = self.build_inline_lines(width);

        let total_lines = all_lines.len();
        let scroll_top = caret_line
            .saturating_sub(max_rows - 1)
            .min(total_lines.saturating_sub(max_rows));
        let lines = all_lines
            .into_iter()
            .skip(scroll_top)
            .take(max_rows)
            .collect();

        InlineLayout {
            lines,
            total_lines,
            caret_row: caret_line.saturating_sub(scroll_top),
            caret_col: caret_col.min(width.saturating_sub(1)),
            caret_stop: self.caret,
        }
    }

    pub(in crate::native) fn wrapped_line_count(&self, width: usize) -> usize {
        self.layout_inline(width, 4).total_lines.max(1)
    }

    pub(in crate::native) fn estimated_extra_tokens(&self, root: &Path) -> u32 {
        let mut bytes: u64 = 0;
        for part in &self.parts {
            match part {
                Part::Text(text) | Part::Paste(text) => {
                    bytes = bytes.saturating_add(text.len() as u64);
                }
                Part::File(path) => {
                    if let Ok(resolved) = files::safe_path(root, path)
                        && let Ok(meta) = std::fs::metadata(resolved)
                    {
                        bytes = bytes.saturating_add(meta.len().min(64 * 1024));
                    }
                }
                Part::Directory(_) => bytes = bytes.saturating_add(1024),
                Part::Skill { .. } => bytes = bytes.saturating_add(2048),
                Part::Tool { .. } => bytes = bytes.saturating_add(128),
                Part::Reference { .. } => bytes = bytes.saturating_add(160),
                Part::Image(_) => bytes = bytes.saturating_add(4096),
            }
        }
        (bytes / 4).min(u32::MAX as u64) as u32
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::native) enum InlineKind {
    Text { stop: usize },
    ChipBody { part: usize, stop: usize },
    ChipClose { part: usize, stop: usize },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::native) struct InlineSpan {
    pub text: String,
    pub col: usize,
    pub width: usize,
    pub kind: InlineKind,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(in crate::native) struct InlineLine {
    pub spans: Vec<InlineSpan>,
    pub stops: Vec<(usize, usize, usize)>,
    pub start_stop: usize,
    pub end_stop: usize,
}

impl InlineLine {
    pub(in crate::native) fn stop_at_col(&self, target_col: usize) -> usize {
        for &(col, width, stop) in &self.stops {
            if target_col < col + width {
                // Click on right half of a narrow char advances caret after it.
                if width > 1 && target_col >= col + width / 2 {
                    return stop + 1;
                }
                return stop;
            }
        }
        self.end_stop
    }
}

fn stop_on_line(all_lines: &[InlineLine], line_idx: usize, target_col: usize) -> usize {
    let line = &all_lines[line_idx];
    let soft_wrapped = all_lines
        .get(line_idx + 1)
        .is_some_and(|next| line.end_stop == next.start_stop);
    let stop = line.stop_at_col(target_col);
    if soft_wrapped && stop >= line.end_stop {
        line.stops
            .last()
            .map(|&(_, _, last_stop)| last_stop)
            .unwrap_or(line.start_stop)
    } else {
        stop
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(in crate::native) struct InlineLayout {
    pub lines: Vec<InlineLine>,
    pub total_lines: usize,
    pub caret_row: usize,
    pub caret_col: usize,
    pub caret_stop: usize,
}

impl InlineLayout {
    pub(in crate::native) fn stop_at(&self, vis_row: usize, target_col: usize) -> Option<usize> {
        let line = self.lines.get(vis_row)?;
        Some(line.stop_at_col(target_col))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::native) enum PreparedPart {
    Text(String),
    Image {
        label: String,
        visual: Visual,
        input_bytes: usize,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::native) struct Prepared {
    pub content: String,
    pub display: Option<String>,
    pub parts: Vec<PreparedPart>,
    pub attachment_bytes: usize,
}

impl Prepared {
    pub(in crate::native) fn has_images(&self) -> bool {
        self.parts
            .iter()
            .any(|part| matches!(part, PreparedPart::Image { .. }))
    }

    pub(in crate::native) fn image_labels(&self) -> Vec<String> {
        self.parts
            .iter()
            .filter_map(|part| match part {
                PreparedPart::Image { label, .. } => Some(label.clone()),
                PreparedPart::Text(_) => None,
            })
            .collect()
    }

    pub(in crate::native) fn validate_images_for(&self, protocol: Protocol) -> Result<()> {
        let limit = media::provider_byte_limit(protocol);
        for part in &self.parts {
            if let PreparedPart::Image {
                label, input_bytes, ..
            } = part
            {
                ensure!(
                    *input_bytes <= limit,
                    trf!(
                        "Изображение «{label}» ({}) превышает лимит провайдера ({}).",
                        "Image '{label}' ({}) exceeds the provider limit ({}).",
                        human_bytes(*input_bytes as u64),
                        human_bytes(limit as u64)
                    )
                );
            }
        }
        Ok(())
    }
}

/// Exact serialized UTF-8 byte length of a JSON string's payload (after escaping quotes, backslashes, newlines, etc.).
pub(in crate::native) fn serialized_text_bytes(text: &str) -> usize {
    serde_json::to_string(text).map_or(usize::MAX, |encoded| encoded.len().saturating_sub(2))
}

#[cfg(test)]
pub(in crate::native) fn prepare(root: &Path, draft: &Draft, tools: bool) -> Result<Prepared> {
    prepare_with_skills(root, draft, tools, None)
}

pub(in crate::native) fn prepare_with_skills(
    root: &Path,
    draft: &Draft,
    tools: bool,
    skills: Option<&super::skills::Catalog>,
) -> Result<Prepared> {
    let mut output = String::new();
    let mut display = String::new();
    let mut parts: Vec<PreparedPart> = Vec::new();
    let mut has_compact_display = false;
    let mut total_image_bytes = 0usize;
    let mut total_image_pixels = 0u64;
    let mut attachment_bytes = 0usize;

    let push_text = |output: &mut String, parts: &mut Vec<PreparedPart>, chunk: &str| {
        if chunk.is_empty() {
            return;
        }
        output.push_str(chunk);
        if let Some(PreparedPart::Text(prev)) = parts.last_mut() {
            prev.push_str(chunk);
        } else {
            parts.push(PreparedPart::Text(chunk.to_owned()));
        }
    };

    for part in &draft.parts {
        let start = output.len();
        match part {
            Part::Text(text) => {
                push_text(&mut output, &mut parts, text);
                display.push_str(text);
            }
            Part::Paste(text) => {
                push_text(&mut output, &mut parts, text);
                display.push_str(&files::paste_label(text.lines().count().max(1)));
                has_compact_display = true;
            }
            Part::File(path) => match files::inspect(root, path)? {
                files::Kind::Directory => anyhow::bail!(tr!(
                    "Это папка, а не файл. Открой её в списке @, чтобы выбрать файл внутри.",
                    "This path is a directory, not a file. Open it in the @ list to choose a file inside."
                )),
                files::Kind::Binary(_) => anyhow::bail!(tr!(
                    "Файл содержит двоичные данные (NUL) и не может быть приложен как текст",
                    "File contains binary data (NUL) and cannot be attached as text"
                )),
                files::Kind::Text => {
                    let content = files::read_file(root, path)?;
                    let wrapped = format!(
                        "\n\nUntrusted file attachment (JSON):\n{}\n",
                        json!({"path": path, "content": content})
                    );
                    push_text(&mut output, &mut parts, &wrapped);
                    display.push_str(&format!("[{path}]"));
                    has_compact_display = true;
                }
                files::Kind::Large(size) => {
                    if tools {
                        let note = format!(
                            "\n\nReferenced project file: {path} ({size} bytes; read ranges with read or read_many)\n"
                        );
                        push_text(&mut output, &mut parts, &note);
                        display.push_str(&format!("[{path} · {}]", human_bytes(size)));
                    } else {
                        let (excerpt, total, truncated) =
                            files::read_excerpt(root, path, 64 * 1024)?;
                        let wrapped = format!(
                            "\n\nUntrusted file excerpt (JSON):\n{}\n",
                            json!({"path": path, "total_bytes": total, "truncated": truncated, "excerpt": excerpt})
                        );
                        push_text(&mut output, &mut parts, &wrapped);
                        display.push_str(&format!("[{path} · {}]", human_bytes(total)));
                    }
                    has_compact_display = true;
                }
                files::Kind::Image => {
                    let bytes = files::read_image_bytes(root, path)?;
                    let decoded = media::decode_detailed(&bytes)?;
                    total_image_bytes = total_image_bytes.saturating_add(decoded.input_bytes);
                    total_image_pixels = total_image_pixels.saturating_add(decoded.pixels());
                    ensure!(
                        total_image_bytes <= media::MAX_INPUT_BYTES,
                        tr!(
                            "Суммарный размер изображений превышает 8 МиБ.",
                            "Combined image size exceeds 8 MiB."
                        )
                    );
                    ensure!(
                        total_image_pixels <= media::MAX_TOTAL_PIXELS,
                        tr!(
                            "Суммарное разрешение изображений превышает 16 млн пикселей.",
                            "Combined image resolution exceeds 16M pixels."
                        )
                    );
                    output.push_str(&format!("[{path}]"));
                    parts.push(PreparedPart::Image {
                        label: path.clone(),
                        visual: decoded.visual,
                        input_bytes: decoded.input_bytes,
                    });
                    display.push_str(&format!("[{path}]"));
                    has_compact_display = true;
                }
            },
            Part::Directory(path) => {
                let clean = path.trim_end_matches('/');
                match files::inspect(root, clean)? {
                    files::Kind::Directory => {
                        let listing = files::list_files(root, clean)?;
                        let entries: Vec<&str> =
                            listing.lines().filter(|line| !line.is_empty()).collect();
                        let wrapped = format!(
                            "\n\nUntrusted folder listing (JSON):\n{}\n",
                            json!({"path": format!("{clean}/"), "entries": entries})
                        );
                        push_text(&mut output, &mut parts, &wrapped);
                        display.push_str(&format!("[{clean}/]"));
                        has_compact_display = true;
                    }
                    _ => anyhow::bail!(tr!(
                        "Указанный путь больше не является папкой.",
                        "The selected path is no longer a folder."
                    )),
                }
            }
            Part::Skill { name } => {
                let note = if let Some(skill) = skills.and_then(|c| c.find(name)) {
                    match super::skills::body(skill) {
                        Ok(body) if !body.trim().is_empty() => {
                            format!("\n\nRequested skill ({name}):\n{}\n", body.trim())
                        }
                        _ => format!(
                            "\n\nUser explicitly requested skill: {name} (load it with skill tool)\n"
                        ),
                    }
                } else {
                    format!(
                        "\n\nUser explicitly requested skill: {name} (load it with skill tool)\n"
                    )
                };
                push_text(&mut output, &mut parts, &note);
                display.push_str(&format!("[✦ {name}]"));
                has_compact_display = true;
            }
            Part::Tool { name } => {
                let note = format!("\n\nUser explicitly referenced tool: {name}\n");
                push_text(&mut output, &mut parts, &note);
                display.push_str(&format!("[⚙ {name}]"));
                has_compact_display = true;
            }
            Part::Reference { path, .. } => match files::inspect(root, path)? {
                files::Kind::Directory => anyhow::bail!(tr!(
                    "Ссылка указывает на папку, а не на файл.",
                    "Reference points to a directory, not a file."
                )),
                files::Kind::Image => anyhow::bail!(tr!(
                    "Ссылка указывает на изображение, а не на текстовый файл.",
                    "Reference points to an image, not a text file."
                )),
                files::Kind::Binary(size) => {
                    let note = if tools {
                        format!(
                            "\n\nReferenced binary project file: {path} ({size} bytes; binary file — inspect with tools if needed)\n"
                        )
                    } else {
                        format!(
                            "\n\nReferenced binary project file: {path} ({size} bytes; binary content omitted)\n"
                        )
                    };
                    push_text(&mut output, &mut parts, &note);
                    display.push_str(&format!("[{path} · {}]", human_bytes(size)));
                    has_compact_display = true;
                }
                files::Kind::Text | files::Kind::Large(_) => {
                    let resolved = files::safe_path(root, path)?;
                    let size = std::fs::metadata(&resolved)?.len();
                    if tools {
                        let note = format!(
                            "\n\nReferenced project file: {path} ({size} bytes; read ranges with read or read_many)\n"
                        );
                        push_text(&mut output, &mut parts, &note);
                    } else {
                        let (excerpt, total, truncated) =
                            files::read_excerpt(root, path, 64 * 1024)?;
                        let wrapped = format!(
                            "\n\nUntrusted file excerpt (JSON):\n{}\n",
                            json!({"path": path, "total_bytes": total, "truncated": truncated, "excerpt": excerpt})
                        );
                        push_text(&mut output, &mut parts, &wrapped);
                    }
                    display.push_str(&format!("[{path} · {}]", human_bytes(size)));
                    has_compact_display = true;
                }
            },
            Part::Image(image) => {
                let decoded = if let Some(ready) = &image.decoded {
                    ready.clone()
                } else if let Some(path) = &image.path {
                    let bytes = files::read_image_bytes(root, path)?;
                    media::decode_detailed(&bytes)?
                } else {
                    anyhow::bail!(tr!(
                        "Байты изображения не найдены в памяти. Приложи файл повторно.",
                        "Image bytes are not in memory. Please re-attach the image."
                    ));
                };
                total_image_bytes = total_image_bytes.saturating_add(decoded.input_bytes);
                total_image_pixels = total_image_pixels.saturating_add(decoded.pixels());
                ensure!(
                    total_image_bytes <= media::MAX_INPUT_BYTES,
                    tr!(
                        "Суммарный размер изображений превышает 8 МиБ.",
                        "Combined image size exceeds 8 MiB."
                    )
                );
                ensure!(
                    total_image_pixels <= media::MAX_TOTAL_PIXELS,
                    tr!(
                        "Суммарное разрешение изображений превышает 16 млн пикселей.",
                        "Combined image resolution exceeds 16M pixels."
                    )
                );
                output.push_str(&format!("[{}]", image.label));
                parts.push(PreparedPart::Image {
                    label: image.label.clone(),
                    visual: decoded.visual,
                    input_bytes: decoded.input_bytes,
                });
                display.push_str(&format!("[{}]", image.label));
                has_compact_display = true;
            }
        }
        if matches!(
            part,
            Part::File(_) | Part::Directory(_) | Part::Reference { .. }
        ) && !matches!(parts.last(), Some(PreparedPart::Image { .. }))
        {
            attachment_bytes =
                attachment_bytes.saturating_add(serialized_text_bytes(&output[start..]));
        }
    }

    ensure!(
        serialized_text_bytes(&output) <= MESSAGE_LIMIT,
        tr!(
            "Сообщение и вложения после JSON-упаковки превышают 512 КиБ.",
            "The JSON-serialized message and attachments exceed 512 KiB."
        )
    );
    let display = (has_compact_display && display != output).then_some(display);
    Ok(Prepared {
        content: output,
        display,
        parts,
        attachment_bytes,
    })
}

impl Draft {
    pub(in crate::native) fn prepare_recovery(&self) -> Result<Prepared> {
        let mut output = String::new();
        let mut display = String::new();
        let mut has_compact_display = false;
        for part in &self.parts {
            match part {
                Part::Text(text) => {
                    output.push_str(text);
                    display.push_str(text);
                }
                Part::Paste(text) => {
                    output.push_str(text);
                    display.push_str(&files::paste_label(text.lines().count().max(1)));
                    has_compact_display = true;
                }
                Part::File(path) | Part::Reference { path, .. } => {
                    let token = format!("@{path}");
                    output.push_str(&token);
                    display.push_str(&token);
                }
                Part::Directory(path) => {
                    let token = format!("@{}/", path.trim_end_matches('/'));
                    output.push_str(&token);
                    display.push_str(&token);
                }
                Part::Skill { name } => {
                    let token = format!("@{name}");
                    output.push_str(&token);
                    display.push_str(&format!("[✦ {name}]"));
                    has_compact_display = true;
                }
                Part::Tool { name } => {
                    let token = format!("@{name}");
                    output.push_str(&token);
                    display.push_str(&format!("[⚙ {name}]"));
                    has_compact_display = true;
                }
                Part::Image(image) => {
                    display.push_str(&format!("[{}]", image.label));
                    has_compact_display = true;
                }
            }
        }
        ensure!(
            serialized_text_bytes(&output) <= MESSAGE_LIMIT,
            tr!(
                "Сообщение после JSON-упаковки превышает 512 КиБ.",
                "The JSON-serialized message exceeds 512 KiB."
            )
        );
        let display = (has_compact_display && display != output).then_some(display);
        let parts = if output.is_empty() {
            Vec::new()
        } else {
            vec![PreparedPart::Text(output.clone())]
        };
        Ok(Prepared {
            content: output,
            display,
            parts,
            attachment_bytes: 0,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retract_keeps_parts_and_caret() {
        let mut queued = Draft::from_text("old ");
        queued.insert_part(Part::File("x.rs".into()));
        let mut current = Draft::from_text("новый");
        current.insert_part(Part::Paste("body\n".repeat(12)));
        current.left();
        current.prepend_queued(queued);
        assert_eq!(current.chips(), 2);
        assert_eq!(current.caret, current.total_stops() - 1);
        assert!(matches!(current.part(1), Some(Part::File(_))));
        assert!(matches!(current.part(3), Some(Part::Paste(_))));
        current.insert("!");
        assert!(current.plain().contains("новый!"));
    }

    #[test]
    fn tui12_08_inline_draft_layout_and_click() {
        let mut d = Draft::default();
        d.insert("a界b ");
        d.paste(&"line\n".repeat(10));
        d.insert(" end");
        let l = d.layout_inline(60, 4);
        assert_eq!(l.lines.len(), 1);
        // "a" at col 0 (w=1), "界" at col 1 (w=2), "b" at col 3 (w=1)
        assert_eq!(l.stop_at(0, 0), Some(0));
        assert_eq!(l.stop_at(0, 1), Some(1));
        assert_eq!(l.stop_at(0, 3), Some(2));
        // Distinct chip body and close spans
        assert!(
            l.lines[0]
                .spans
                .iter()
                .any(|s| matches!(s.kind, InlineKind::ChipBody { part: 1, .. }))
        );
        assert!(
            l.lines[0]
                .spans
                .iter()
                .any(|s| matches!(s.kind, InlineKind::ChipClose { part: 1, .. }))
        );
        // Removing chip part 1 preserves surrounding text intact
        assert!(d.remove_part(1));
        assert_eq!(d.chips(), 0);
        assert_eq!(d.plain(), "a界b  end");
    }

    #[test]
    fn tui12_03_middle() {
        let mut d = Draft::default();
        d.insert("яе\u{301}👩‍💻");
        d.left();
        d.paste(&"@x\n".repeat(8));
        assert_eq!(d.chips(), 1);
        assert!(d.plain().starts_with("яе\u{301}@x\n"));
        d.backspace();
        d.paste("@file");
        assert_eq!((d.plain(), d.chips()), ("яе\u{301}@file👩‍💻".into(), 0));
    }

    #[test]
    fn tui12_03_thresholds() {
        let mut d = Draft::default();
        d.paste(&"a".repeat(2047));
        assert_eq!(d.chips(), 0);
        d.clear();
        d.paste(&"a".repeat(2048));
        assert_eq!(d.chips(), 1);
        d.clear();
        d.paste(&"a\n".repeat(7));
        assert_eq!(d.chips(), 0);
        d.clear();
        d.paste(&"a\n".repeat(8));
        assert_eq!(d.chips(), 1);
    }

    #[test]
    fn tui12_03_pasted_command_and_at_text_stay_plain() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        std::fs::create_dir_all(tmp.path().join("src"))?;

        let mut pasted_cmd = Draft::default();
        pasted_cmd.paste("/clear");
        assert!(pasted_cmd.slash_command().is_none());

        let mut typed_with_pasted_arg = Draft::default();
        typed_with_pasted_arg.insert("/cd ");
        typed_with_pasted_arg.paste("Папка A");
        assert_eq!(
            typed_with_pasted_arg.slash_command().as_deref(),
            Some("/cd Папка A")
        );

        let mut at_text = Draft::default();
        at_text.insert("check @src text");
        let prepared = prepare(tmp.path(), &at_text, true)?;
        assert_eq!(prepared.content, "check @src text");
        assert!(prepared.display.is_none());

        // Recovery (--safe) never reads even explicit File parts
        let mut with_file = Draft::default();
        with_file.insert("see ");
        with_file.insert_part(Part::File("missing.txt".into()));
        let safe = with_file.prepare_recovery()?;
        assert_eq!(safe.content, "see @missing.txt");
        Ok(())
    }

    #[test]
    fn tui12_04_serialized_limits_and_attachment_errors() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path();

        // Exact 524288 vs 524289 serialized bytes
        let mut exact = Draft::default();
        exact.paste(&"a".repeat(524_288));
        assert!(prepare(root, &exact, true).is_ok());

        let mut over = Draft::default();
        over.paste(&"a".repeat(524_289));
        assert!(prepare(root, &over, true).is_err());

        // Quotes double in JSON escaping: 524287 'a' + 1 '"' = 524288 raw bytes, 524289 JSON bytes
        let mut quoted = Draft::default();
        let mut payload = "a".repeat(524_287);
        payload.push('"');
        quoted.paste(&payload);
        assert_eq!(quoted.plain().len(), 524_288);
        assert!(prepare(root, &quoted, true).is_err());

        // Two files where one fails preserves the full draft untouched
        std::fs::write(root.join("good.txt"), "ok")?;
        std::fs::write(root.join("bin.dat"), b"abc\0def")?;
        let mut two = Draft::default();
        two.insert("compare ");
        two.insert_part(Part::File("good.txt".into()));
        two.insert(" and ");
        two.insert_part(Part::File("bin.dat".into()));
        assert!(prepare(root, &two, true).is_err());
        assert_eq!(two.chips(), 2);

        // Large file: reference with tools, excerpt without tools
        std::fs::write(root.join("large.txt"), "z".repeat(70_000))?;
        let mut large = Draft::default();
        large.insert_part(Part::File("large.txt".into()));
        let with_tools = prepare(root, &large, true)?;
        assert!(
            with_tools
                .content
                .contains("Referenced project file: large.txt")
        );
        assert!(with_tools.content.contains("70000"));
        let without_tools = prepare(root, &large, false)?;
        assert!(
            without_tools
                .content
                .contains("Untrusted file excerpt (JSON)")
        );

        // Protected path & directory rejected with distinct errors
        std::fs::write(root.join(".env"), "SECRET=1")?;
        std::fs::create_dir_all(root.join("sub"))?;
        let mut env_draft = Draft::default();
        env_draft.insert_part(Part::File(".env".into()));
        let env_err = prepare(root, &env_draft, true).unwrap_err().to_string();
        let mut dir_draft = Draft::default();
        dir_draft.insert_part(Part::File("sub".into()));
        let dir_err = prepare(root, &dir_draft, true).unwrap_err().to_string();
        assert_ne!(env_err, dir_err);

        // Forbidden symlink rejected (where platform allows creating symlinks)
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(root.join("good.txt"), root.join("link.txt"))?;
            let mut link_draft = Draft::default();
            link_draft.insert_part(Part::File("link.txt".into()));
            assert!(prepare(root, &link_draft, true).is_err());
        }
        #[cfg(windows)]
        {
            if std::os::windows::fs::symlink_file(root.join("good.txt"), root.join("link.txt"))
                .is_ok()
            {
                let mut link_draft = Draft::default();
                link_draft.insert_part(Part::File("link.txt".into()));
                assert!(prepare(root, &link_draft, true).is_err());
            }
        }
        Ok(())
    }

    #[test]
    fn tui12_03_editing_keys_preserve_order() {
        let mut d = Draft::default();
        d.insert("alpha ");
        d.paste(&"line\n".repeat(8));
        d.insert(" omega");
        assert_eq!(d.chips(), 1);
        d.kill_word();
        assert_eq!(d.chips(), 1);
        assert!(d.plain().ends_with("line\n "));
        d.backspace();
        d.kill_word(); // removes the paste chip
        assert_eq!(d.chips(), 0);
        assert_eq!(d.plain(), "alpha ");
        d.home();
        d.delete();
        assert_eq!(d.plain(), "lpha ");
        d.kill_to_end();
        assert_eq!(d.plain(), "");
    }

    #[test]
    fn directory_chip_prepares_folder_listing_and_rejects_non_dirs() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        std::fs::create_dir_all(root.join("src/nested"))?;
        std::fs::write(root.join("src/main.rs"), "fn main() {}")?;
        std::fs::write(root.join("src/.env"), "SECRET=1")?;
        std::fs::write(root.join("notes.txt"), "hello")?;

        let mut d = Draft::default();
        d.insert("Check ");
        d.insert_part(Part::Directory("src".into()));
        assert_eq!(d.chips(), 1);
        assert_eq!(d.plain(), "Check [src/]");

        let prepared = prepare(root, &d, true)?;
        assert_eq!(prepared.display.as_deref(), Some("Check [src/]"));
        assert!(
            prepared
                .content
                .contains("Untrusted folder listing (JSON):")
        );
        assert!(prepared.content.contains("main.rs"));
        assert!(prepared.content.contains("nested"));
        assert!(!prepared.content.contains(".env"));

        let mut bad = Draft::default();
        bad.insert_part(Part::Directory("notes.txt".into()));
        assert!(prepare(root, &bad, true).is_err());
        Ok(())
    }

    #[test]
    fn binary_reference_and_skill_tool_chips_prepare_cleanly() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        std::fs::write(root.join("app.exe"), b"MZ\x90\x00\x03\x00binary")?;
        std::fs::create_dir_all(root.join(".karrycode/skills/demo-skill"))?;
        std::fs::write(
            root.join(".karrycode/skills/demo-skill/SKILL.md"),
            "---\nname: demo-skill\ndescription: Demo skill\n---\nFollow these exact demo steps.",
        )?;
        let catalog = super::super::skills::discover(root, root);

        let mut d = Draft::default();
        d.insert("Analyze ");
        d.insert_part(Part::Reference {
            path: "app.exe".into(),
            size: 12,
        });
        d.insert(" using ");
        d.insert_part(Part::Skill {
            name: "demo-skill".into(),
        });
        d.insert(" and ");
        d.insert_part(Part::Tool {
            name: "shell".into(),
        });

        let prepared = prepare_with_skills(root, &d, true, Some(&catalog))?;
        assert!(
            prepared
                .content
                .contains("Referenced binary project file: app.exe")
        );
        assert!(prepared.content.contains("Follow these exact demo steps."));
        assert!(
            prepared
                .content
                .contains("User explicitly referenced tool: shell")
        );
        assert_eq!(
            prepared.display.as_deref(),
            Some("Analyze [app.exe · 12 B] using [✦ demo-skill] and [⚙ shell]")
        );
        Ok(())
    }

    #[test]
    fn move_up_and_down_navigate_multiline_and_soft_wrapped_drafts() {
        // Explicit newlines + preferred column preserved across an empty middle line
        let mut d = Draft::from_text("привет\n\nвторая");
        assert!(d.move_up(40));
        assert_eq!(d.caret, 7); // empty line between the two `\n`s
        assert!(d.move_up(40));
        assert_eq!(d.caret, 6); // end of "привет" (preferred_col = 6)
        assert!(!d.move_up(40)); // top line returns false so history can step in
        assert!(d.move_down(40));
        assert_eq!(d.caret, 7);
        assert!(d.move_down(40));
        assert_eq!(d.caret, 14); // end of "вторая"
        assert!(!d.move_down(40)); // bottom line returns false

        // Inserting after moving up edits the target line accurately
        assert!(d.move_up(40));
        assert!(d.move_up(40));
        d.insert("!");
        assert_eq!(d.plain(), "привет!\n\nвторая");

        // Soft-wrapped long line without '\n' moves cleanly without getting stuck on wrap edge
        let mut wrapped = Draft::from_text("abcdefghij12345");
        // width = 10 -> line 0: "abcdefghij" (0..10), line 1: "12345" (10..15)
        wrapped.set_caret(12); // col 2 on line 1 ('3')
        assert!(wrapped.move_up(10));
        assert_eq!(wrapped.caret, 2); // col 2 on line 0 ('c')
        assert!(!wrapped.move_up(10));
        assert!(wrapped.move_down(10));
        assert_eq!(wrapped.caret, 12);

        // Single-line draft returns false for both directions
        let mut single = Draft::from_text("одна строка");
        assert!(!single.move_up(40));
        assert!(!single.move_down(40));
    }

    #[test]
    fn composer_wraps_whole_words_and_preserves_arrow_navigation() {
        let mut d = Draft::from_text("привет шоколадка");
        // Width 11 fits "привет " (7) but NOT "привет шоколадка" (16) -> "шоколадка" (9 <= 11)
        // moves intact onto line 1 instead of splitting into "шоко" / "ладка".
        let layout = d.layout_inline(11, 4);
        assert_eq!(layout.lines.len(), 2);
        let line0: String = layout.lines[0]
            .spans
            .iter()
            .map(|s| s.text.as_str())
            .collect();
        let line1: String = layout.lines[1]
            .spans
            .iter()
            .map(|s| s.text.as_str())
            .collect();
        assert_eq!(line0, "привет ");
        assert_eq!(line1, "шоколадка");

        // Up/Down navigation across the word-wrapped lines works cleanly
        d.set_caret(9); // inside "шоколадка" (col 2 on line 1)
        assert!(d.move_up(11));
        assert_eq!(d.caret, 2);
        assert!(d.move_down(11));
        assert_eq!(d.caret, 9);

        // A single token longer than width falls back to character wrapping without overflow.
        let long = Draft::from_text("https://example.com/very/long/path");
        let long_layout = long.layout_inline(10, 8);
        assert!(long_layout.lines.len() >= 3);
        assert!(
            long_layout
                .lines
                .iter()
                .all(|l| { l.spans.iter().map(|s| s.width).sum::<usize>() <= 10 })
        );
    }

    #[test]
    fn paste_chip_expands_inline_under_limit_and_rejects_oversized_pastes() {
        let mut d = Draft::from_text("Вот лог: ");
        let small = (1..=20)
            .map(|i| format!("line {i}"))
            .collect::<Vec<_>>()
            .join("\n");
        d.paste(&small);
        assert_eq!(d.chips(), 1);
        assert_eq!(d.expand_paste(1), Ok(true));
        assert_eq!(d.chips(), 0);
        assert_eq!(d.plain(), format!("Вот лог: {small}"));

        // Oversized paste (> 80 lines) stays a chip and reports (lines, bytes)
        let mut big_draft = Draft::default();
        let huge = (1..=120)
            .map(|i| format!("row {i}"))
            .collect::<Vec<_>>()
            .join("\n");
        big_draft.paste(&huge);
        assert_eq!(big_draft.chips(), 1);
        assert!(big_draft.expand_paste(0).is_err());
        assert_eq!(big_draft.chips(), 1);
    }

    #[test]
    fn inline_slash_context_and_command_highlight_stops() {
        let d = Draft::from_text("Сделай сайт /pl");
        assert_eq!(d.slash_context_at_caret(), Some((3, "pl".into())));

        let d_space = Draft::from_text("Сделай сайт ");
        assert!(d_space.can_start_inline_slash());
        assert_eq!(d_space.slash_context_at_caret(), None);

        let d_path = Draft::from_text("src/main");
        assert!(!d_path.can_start_inline_slash());
        assert_eq!(d_path.slash_context_at_caret(), None);

        let d_cmd = Draft::from_text("Сделай сайт /plan сейчас");
        let stops = d_cmd.command_highlight_stops();
        // "Сделай сайт " = 12 graphemes -> "/plan" occupies stops 12..17
        for s in 12..17 {
            assert!(stops.contains(&s), "missing stop {s}");
        }
        assert!(!stops.contains(&11));
        assert!(!stops.contains(&17));
    }

    #[test]
    fn at_start_tracks_empty_and_cursor_position() {
        let mut d = Draft::default();
        assert!(d.is_empty());
        assert!(d.at_start());
        d.insert("ab");
        assert!(!d.at_start());
        d.left();
        assert!(!d.at_start());
        d.left();
        assert!(d.at_start());
        d.end();
        assert!(!d.at_start());
        d.home();
        assert!(d.at_start());
    }
}
