//! Left slide-in Sessions drawer (triggered by `Ctrl+←`, `←` at composer start, or `/session`).
//! Styled consistently with the right-hand Overview rail (`SURFACE` background, crisp edge divider,
//! disjoint `7000+` hit IDs) and supports opening, creating, and deleting conversations inline.

use super::{
    clip,
    input::{HitMap, HitTarget},
    layout::Rect,
    put_line,
    render::{self, Line, Style},
};
use std::io;
use unicode_width::UnicodeWidthStr;

pub(super) const SESSIONS_CLOSE_ID: u64 = 7001;
pub(super) const SESSIONS_NEW_ID: u64 = 7002;
pub(super) const SESSIONS_ARCHIVE_ID: u64 = 7003;
pub(super) const SESSIONS_CONFIRM_YES_ID: u64 = 7004;
pub(super) const SESSIONS_CONFIRM_NO_ID: u64 = 7005;
pub(super) const SESSIONS_SCOPE_ID: u64 = 7006;
pub(super) const SESSIONS_ROW_BASE_ID: u64 = 0x7100_0000;
pub(super) const SESSIONS_DEL_BASE_ID: u64 = 0x7500_0000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::native) struct SessionEntry {
    pub session_index: usize,
    pub session_id: u128,
    pub title: String,
    pub project_label: Option<String>,
    pub date_col: String,
    pub msg_count: usize,
    pub is_active: bool,
    pub is_open_tab: bool,
    pub is_busy: bool,
}

#[derive(Clone, Debug, Default)]
pub(in crate::native) struct DrawerState {
    pub entries: Vec<SessionEntry>,
    pub selected: usize,
    pub scroll: usize,
    pub pending_delete: Option<usize>,
    pub archived_count: usize,
    pub show_all_projects: bool,
    pub other_projects_count: usize,
}

impl DrawerState {
    pub(in crate::native) fn total_rows(&self) -> usize {
        self.entries.len() + usize::from(self.archived_count > 0)
    }

    pub(in crate::native) fn clamp(&mut self) {
        let total = self.total_rows();
        if total == 0 {
            self.selected = 0;
            self.scroll = 0;
        } else {
            self.selected = self.selected.min(total - 1);
        }
        if let Some(idx) = self.pending_delete
            && idx >= self.entries.len()
        {
            self.pending_delete = None;
        }
    }

    pub(in crate::native) fn ensure_visible(&mut self, visible_rows: usize) {
        let cap = visible_rows.max(1);
        let total = self.total_rows();
        if total <= cap {
            self.scroll = 0;
            return;
        }
        if self.selected < self.scroll {
            self.scroll = self.selected;
        } else if self.selected >= self.scroll + cap {
            self.scroll = self.selected + 1 - cap;
        }
        self.scroll = self.scroll.min(total.saturating_sub(cap));
    }

    pub(in crate::native) fn scroll_by(&mut self, delta: i16, visible_rows: usize) {
        let cap = visible_rows.max(1);
        let max_scroll = self.total_rows().saturating_sub(cap);
        if delta < 0 {
            self.scroll = self
                .scroll
                .saturating_sub(usize::from(delta.unsigned_abs()));
        } else {
            self.scroll = self
                .scroll
                .saturating_add(usize::from(delta.unsigned_abs()))
                .min(max_scroll);
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::native) enum DrawerAction {
    Open(usize),
    Delete(usize),
    OpenArchive,
    NewSession,
    ToggleScope,
    Close,
    Tick,
}

pub(super) fn list_height(rect: Rect) -> usize {
    // Row 0 header + Row 1 divider + bottom 3 footer rows = 5 reserved rows.
    usize::from(rect.h).saturating_sub(5).max(1)
}

/// Draws the left-hand Sessions drawer inside `rect`.
/// During narrow intermediate animation frames (`rect.w < 12`), paints a clean surface strip
/// with the right border so the slide animation never flickers with garbled text.
pub(super) fn draw(
    out: &mut Vec<u8>,
    rect: Rect,
    state: &DrawerState,
    hovered_id: Option<u64>,
    hits: &mut HitMap,
    phase: u64,
    animate: bool,
) -> io::Result<()> {
    if rect.w == 0 || rect.h == 0 {
        return Ok(());
    }
    let w = usize::from(rect.w);
    let h = usize::from(rect.h);
    let surface = Style::plain().with_bg(render::SURFACE);
    let border = Style::fg(render::LINE).with_bg(render::SURFACE);

    // Fast clean strip for early slide animation frames
    if w < 12 || h < 6 {
        let fill_w = w.saturating_sub(1);
        for row in 0..h {
            let mut line = Line::of(" ".repeat(fill_w), surface);
            if w > 0 {
                line.push("│", border);
            }
            put_line(
                out,
                usize::from(rect.x),
                usize::from(rect.y) + row,
                &line,
                w,
            )?;
        }
        return Ok(());
    }

    let is_hovered = |id: u64| hovered_id == Some(id);
    let content_w = w.saturating_sub(1); // Reserve rightmost column for `│`
    let inner_w = content_w.saturating_sub(3).max(4); // 1 left gutter + 1 focus marker + content + 1 right pad

    let emit_row = |out: &mut Vec<u8>, row_y: usize, mut content: Line| -> io::Result<()> {
        if content.width() > content_w {
            content = content.truncate(content_w);
        }
        content.pad_to(content_w, surface);
        content.push("│", border);
        put_line(out, usize::from(rect.x), row_y, &content, w)
    };

    // Row 0: Header ("Диалоги" / "Conversations") + [ + ] new + × close
    {
        let y = usize::from(rect.y);
        let mut head = Line::of("  ", surface);
        let title = tr!("Диалоги", "Conversations");
        let controls_w = 7usize; // " + " (3) + " " (1) + " × " (3)
        let title_budget = content_w.saturating_sub(2 + controls_w + 1).max(4);
        head.push(
            clip(title, title_budget),
            Style::fg(render::FG).with_bg(render::SURFACE).bold(),
        );
        let count_str = format!(" {}", state.entries.len());
        if head.width() + count_str.width() + controls_w < content_w {
            head.push(count_str, Style::dim().with_bg(render::SURFACE));
        }
        let controls_start = content_w.saturating_sub(controls_w);
        if head.width() < controls_start {
            head.pad_to(controls_start, surface);
        }
        let right_edge = rect.x + content_w as u16;
        let new_x = rect.x + head.width() as u16;
        head.push(
            " + ",
            if is_hovered(SESSIONS_NEW_ID) {
                Style::fg(render::BG).with_bg(render::BRAND).bold()
            } else {
                Style::brand().with_bg(render::SURFACE).bold()
            },
        );
        if new_x < right_edge {
            let w_clamped = 3u16.min(right_edge - new_x);
            hits.push(
                Rect::new(new_x, rect.y, w_clamped, 1),
                SESSIONS_NEW_ID,
                HitTarget::SessionsNew,
            );
        }
        head.push(" ", surface);
        let close_x = rect.x + head.width() as u16;
        head.push(
            " × ",
            if is_hovered(SESSIONS_CLOSE_ID) {
                Style::fg(render::BG).with_bg(render::BRAND).bold()
            } else {
                Style::dim().with_bg(render::SURFACE)
            },
        );
        if close_x < right_edge {
            let w_clamped = 3u16.min(right_edge - close_x);
            hits.push(
                Rect::new(close_x, rect.y, w_clamped, 1),
                SESSIONS_CLOSE_ID,
                HitTarget::SessionsClose,
            );
        }
        emit_row(out, y, head)?;
    }

    // Row 1: Scope filter toggle ("Эта папка" / "Все проекты") when sessions exist in other folders,
    // otherwise a subtle horizontal divider.
    {
        let row1_y = usize::from(rect.y) + 1;
        if state.show_all_projects || state.other_projects_count > 0 {
            let mut scope_row = Line::of("  ", surface);
            let label = if state.show_all_projects {
                tr!(" Все проекты · Tab ", " All projects · Tab ").to_owned()
            } else {
                trf!(
                    " + Все проекты ({}) · Tab ",
                    " + All projects ({}) · Tab ",
                    state.other_projects_count
                )
            };
            let max_chip_w = content_w.saturating_sub(3).max(4);
            let clipped = clip(&label, max_chip_w);
            let chip_w = clipped.width();
            let chip_x = rect.x + 2;
            let chip_style = if is_hovered(SESSIONS_SCOPE_ID) {
                Style::fg(render::BG).with_bg(render::BRAND).bold()
            } else if state.show_all_projects {
                Style::brand().with_bg(render::CHIP_BG).bold()
            } else {
                Style::dim().with_bg(render::CHIP_BG)
            };
            scope_row.push(clipped, chip_style);
            hits.push(
                Rect::new(
                    chip_x,
                    row1_y as u16,
                    (chip_w as u16).min(content_w.saturating_sub(2) as u16),
                    1,
                ),
                SESSIONS_SCOPE_ID,
                HitTarget::SessionsScopeToggle,
            );
            emit_row(out, row1_y, scope_row)?;
        } else {
            let mut sep = Line::of("  ", surface);
            sep.push(
                "─".repeat(content_w.saturating_sub(3)),
                Style::fg(render::DIVIDER).with_bg(render::SURFACE),
            );
            emit_row(out, row1_y, sep)?;
        }
    }

    // Body rows: session list + optional archive row
    let body_rows = list_height(rect);
    let body_start_y = usize::from(rect.y) + 2;
    let total_rows = state.total_rows();

    if total_rows == 0 {
        for offset in 0..body_rows {
            let y = body_start_y + offset;
            let mut row = Line::of("  ", surface);
            if offset == 1 {
                row.push(
                    clip(tr!("Нет сохранённых сессий", "No saved sessions"), inner_w),
                    Style::dim().with_bg(render::SURFACE),
                );
            }
            emit_row(out, y, row)?;
        }
    } else {
        for offset in 0..body_rows {
            let y = body_start_y + offset;
            let idx = state.scroll + offset;
            if idx >= total_rows {
                emit_row(out, y, Line::new())?;
                continue;
            }

            if idx == state.entries.len() {
                // Archive row at bottom of list
                let selected = state.selected == idx || is_hovered(SESSIONS_ARCHIVE_ID);
                let bg = if selected {
                    render::CHIP_BG
                } else {
                    render::SURFACE
                };
                let bg_style = Style::plain().with_bg(bg);
                let mut row = Line::of(" ", bg_style);
                row.push(
                    if state.selected == idx { "›" } else { " " },
                    Style::brand().with_bg(bg).bold(),
                );
                let label = trf!(" Архив ({})", " Archive ({})", state.archived_count);
                let right = "/archive";
                let left_budget = content_w.saturating_sub(2 + right.width() + 2).max(6);
                row.push(
                    clip(&label, left_budget),
                    if selected {
                        Style::brand().with_bg(bg).bold()
                    } else {
                        Style::dim().with_bg(bg)
                    },
                );
                let right_start = content_w.saturating_sub(right.width() + 1);
                if row.width() < right_start {
                    row.pad_to(right_start, bg_style);
                    row.push(right, Style::dim().with_bg(bg));
                }
                row.pad_to(content_w, bg_style);
                hits.push(
                    Rect::new(rect.x, y as u16, content_w as u16, 1),
                    SESSIONS_ARCHIVE_ID,
                    HitTarget::SessionsArchive,
                );
                emit_row(out, y, row)?;
                continue;
            }

            let entry = &state.entries[idx];
            let row_id = SESSIONS_ROW_BASE_ID + idx as u64;
            let del_id = SESSIONS_DEL_BASE_ID + idx as u64;
            let is_sel = state.selected == idx;
            let is_pending_del = state.pending_delete == Some(idx);
            let row_hovered = is_hovered(row_id);
            let del_hovered = is_hovered(del_id);
            let bg = if is_pending_del || is_sel || row_hovered {
                render::CHIP_BG
            } else {
                render::SURFACE
            };
            let bg_style = Style::plain().with_bg(bg);

            let mut row = Line::of(
                if is_sel { " ›" } else { "  " },
                if is_sel {
                    Style::brand().with_bg(bg).bold()
                } else {
                    bg_style
                },
            );

            // Status glyph (active / busy / open tab / idle)
            let (glyph, glyph_style): (String, Style) = if entry.is_busy {
                let mark = super::tab_mark_for(false, false, true, false, phase, animate);
                let style = if animate {
                    let p = super::theme::palette();
                    super::motion::breathing_style(
                        phase,
                        20,
                        p.focus,
                        super::motion::shimmer_peak(&p),
                        Some(bg),
                        true,
                    )
                } else {
                    Style::brand().with_bg(bg).bold()
                };
                (format!("{mark} "), style)
            } else if entry.is_active {
                ("● ".to_owned(), Style::fg(render::ADD).with_bg(bg).bold())
            } else if entry.is_open_tab {
                ("· ".to_owned(), Style::brand().with_bg(bg))
            } else {
                ("  ".to_owned(), bg_style)
            };
            row.push(glyph, glyph_style);

            // Right-side elements: optional " · " + date_col + " ×"
            let del_w = 2usize; // " ×"
            let show_date = !entry.date_col.is_empty() && content_w >= 26;
            let date_part = if show_date {
                format!(" · {}", entry.date_col)
            } else if entry.msg_count > 0 && content_w >= 20 {
                format!(" · {}", entry.msg_count)
            } else {
                String::new()
            };
            let right_total = date_part.width() + del_w + 1;
            let title_budget = content_w.saturating_sub(row.width() + right_total).max(4);
            let title_style = if is_pending_del {
                Style::fg(render::WARN).with_bg(bg).bold()
            } else if is_sel || entry.is_active {
                Style::fg(render::FG).with_bg(bg).bold()
            } else {
                Style::fg(render::FG).with_bg(bg)
            };
            if let Some(folder) = &entry.project_label {
                let min_title = entry.title.width().min(10);
                let rem = title_budget.saturating_sub(min_title);
                if rem >= 5 {
                    let max_folder = rem.saturating_sub(3);
                    let folder_clipped = clip(folder, max_folder);
                    let tag = format!(" [{folder_clipped}]");
                    let tag_w = tag.width();
                    row.push(
                        clip(&entry.title, title_budget.saturating_sub(tag_w)),
                        title_style,
                    );
                    row.push(tag, Style::brand().with_bg(bg));
                } else {
                    row.push(clip(&entry.title, title_budget), title_style);
                }
            } else {
                row.push(clip(&entry.title, title_budget), title_style);
            }

            let del_x_rel = content_w.saturating_sub(del_w + 1);
            if !date_part.is_empty() {
                let date_start = del_x_rel.saturating_sub(date_part.width());
                if row.width() < date_start {
                    row.pad_to(date_start, bg_style);
                }
                if row.width() + date_part.width() <= del_x_rel {
                    row.push(date_part, Style::dim().with_bg(bg));
                }
            }
            if row.width() < del_x_rel {
                row.pad_to(del_x_rel, bg_style);
            }
            row.push(" ", bg_style);
            let del_col = rect.x + row.width() as u16;
            let del_style = if del_hovered || is_pending_del {
                Style::fg(render::BG).with_bg(render::WARN).bold()
            } else if is_sel || row_hovered {
                Style::fg(render::WARN).with_bg(bg)
            } else {
                Style::dim().with_bg(bg)
            };
            row.push("×", del_style);
            row.pad_to(content_w, bg_style);

            // Push full row hit FIRST, then delete icon hit AFTER so `.rev()` gives × click priority.
            hits.push(
                Rect::new(rect.x, y as u16, content_w as u16, 1),
                row_id,
                HitTarget::SessionSelect(idx),
            );
            hits.push(
                Rect::new(del_col.saturating_sub(1), y as u16, 3, 1),
                del_id,
                HitTarget::SessionDelete(idx),
            );
            emit_row(out, y, row)?;
        }
    }

    // Footer (3 rows at bottom of drawer): divider + either inline delete confirm or compact hints
    let foot_y = body_start_y + body_rows;
    if foot_y < usize::from(rect.bottom()) {
        let mut sep = Line::of("  ", surface);
        sep.push(
            "─".repeat(content_w.saturating_sub(3)),
            Style::fg(render::DIVIDER).with_bg(render::SURFACE),
        );
        emit_row(out, foot_y, sep)?;
    }

    if let Some(del_idx) = state.pending_delete
        && let Some(entry) = state.entries.get(del_idx)
    {
        if foot_y + 1 < usize::from(rect.bottom()) {
            let mut prompt = Line::of("  ", surface);
            let q = trf!("Удалить «{}»?", "Delete “{}”?", entry.title);
            prompt.push(
                clip(&q, content_w.saturating_sub(3)),
                Style::fg(render::WARN).with_bg(render::SURFACE).bold(),
            );
            emit_row(out, foot_y + 1, prompt)?;
        }
        if foot_y + 2 < usize::from(rect.bottom()) {
            let y = foot_y + 2;
            let mut btns = Line::of("  ", surface);
            let yes_lbl = tr!(" Enter Да ", " Enter Yes ");
            let no_lbl = tr!(" Esc Нет ", " Esc No ");
            let yes_x = rect.x + btns.width() as u16;
            let yes_w = yes_lbl.width();
            btns.push(
                yes_lbl,
                if is_hovered(SESSIONS_CONFIRM_YES_ID) {
                    Style::fg(render::BG).with_bg(render::WARN).bold()
                } else {
                    Style::fg(render::WARN).with_bg(render::CHIP_BG).bold()
                },
            );
            hits.push(
                Rect::new(yes_x, y as u16, yes_w as u16, 1),
                SESSIONS_CONFIRM_YES_ID,
                HitTarget::SessionDeleteConfirm(true),
            );
            btns.push("  ", surface);
            let no_x = rect.x + btns.width() as u16;
            let no_w = no_lbl.width();
            btns.push(
                no_lbl,
                if is_hovered(SESSIONS_CONFIRM_NO_ID) {
                    Style::fg(render::BG).with_bg(render::BRAND).bold()
                } else {
                    Style::fg(render::FG).with_bg(render::CHIP_BG)
                },
            );
            hits.push(
                Rect::new(no_x, y as u16, no_w as u16, 1),
                SESSIONS_CONFIRM_NO_ID,
                HitTarget::SessionDeleteConfirm(false),
            );
            emit_row(out, y, btns)?;
        }
    } else {
        if foot_y + 1 < usize::from(rect.bottom()) {
            let mut h1 = Line::of("  ", surface);
            h1.push(
                clip(
                    tr!("Enter открыть · Del удалить", "Enter open · Del delete"),
                    content_w.saturating_sub(3),
                ),
                Style::dim().with_bg(render::SURFACE),
            );
            emit_row(out, foot_y + 1, h1)?;
        }
        if foot_y + 2 < usize::from(rect.bottom()) {
            let mut h2 = Line::of("  ", surface);
            h2.push(
                clip(
                    tr!("Esc / → закрыть · + новый", "Esc / → close · + new"),
                    content_w.saturating_sub(3),
                ),
                Style::dim().with_bg(render::SURFACE),
            );
            emit_row(out, foot_y + 2, h2)?;
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drawer_renders_entries_timestamps_and_delete_confirmation() -> io::Result<()> {
        let mut state = DrawerState {
            entries: vec![
                SessionEntry {
                    session_index: 0,
                    session_id: 1,
                    title: "ArchiveMePrompt".into(),
                    project_label: None,
                    date_col: "26.12 14:40".into(),
                    msg_count: 2,
                    is_active: true,
                    is_open_tab: true,
                    is_busy: false,
                },
                SessionEntry {
                    session_index: 1,
                    session_id: 2,
                    title: "SecondChat".into(),
                    project_label: Some("OtherApp".into()),
                    date_col: "25.12 20:10".into(),
                    msg_count: 4,
                    is_active: false,
                    is_open_tab: false,
                    is_busy: false,
                },
            ],
            selected: 0,
            scroll: 0,
            pending_delete: None,
            archived_count: 1,
            show_all_projects: true,
            other_projects_count: 1,
        };
        let rect = Rect::new(0, 0, 38, 24);
        let mut out = Vec::new();
        let mut hits = HitMap::default();
        hits.begin_frame(true);
        draw(&mut out, rect, &state, None, &mut hits, 0, true)?;
        let rendered = String::from_utf8_lossy(&out);
        assert!(rendered.contains("ArchiveMePrompt"));
        assert!(rendered.contains("26.12 14:40"));
        assert!(rendered.contains("SecondChat"));

        // Confirm delete mode renders confirmation controls
        state.pending_delete = Some(1);
        out.clear();
        hits.begin_frame(true);
        draw(&mut out, rect, &state, None, &mut hits, 0, true)?;
        let rendered_confirm = String::from_utf8_lossy(&out);
        assert!(rendered_confirm.contains("SecondChat"));
        assert!(rendered_confirm.contains("Enter"));
        assert!(rendered_confirm.contains("Esc"));
        Ok(())
    }

    #[test]
    fn drawer_animates_busy_spinner_across_phases() -> io::Result<()> {
        let state = DrawerState {
            entries: vec![SessionEntry {
                session_index: 0,
                session_id: 1,
                title: "BusyChat".into(),
                project_label: None,
                date_col: "26.12 16:30".into(),
                msg_count: 2,
                is_active: false,
                is_open_tab: true,
                is_busy: true,
            }],
            selected: 0,
            scroll: 0,
            pending_delete: None,
            archived_count: 0,
            show_all_projects: false,
            other_projects_count: 0,
        };
        let rect = Rect::new(0, 0, 38, 12);
        let mut out0 = Vec::new();
        let mut out1 = Vec::new();
        let mut out_static = Vec::new();
        let mut hits = HitMap::default();
        hits.begin_frame(true);
        draw(&mut out0, rect, &state, None, &mut hits, 0, true)?;
        draw(&mut out1, rect, &state, None, &mut hits, 1, true)?;
        draw(&mut out_static, rect, &state, None, &mut hits, 1, false)?;
        let s0 = String::from_utf8_lossy(&out0);
        let s1 = String::from_utf8_lossy(&out1);
        let ss = String::from_utf8_lossy(&out_static);
        assert!(
            s0.contains('⠋'),
            "phase 0 should render first braille frame"
        );
        assert!(
            s1.contains('⠙'),
            "phase 1 should render second braille frame"
        );
        assert!(
            ss.contains('•'),
            "animations off should render static bullet"
        );
        Ok(())
    }
}
