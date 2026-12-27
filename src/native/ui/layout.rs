pub(in crate::native) const OVERVIEW_MIN_COLS: u16 = 100;
pub(in crate::native) const OVERVIEW_WIDTH: u16 = 28;
pub(in crate::native) const MAX_COMPOSER_LINES: usize = 4;

pub(in crate::native) fn overview_width(cols: u16) -> u16 {
    if cols >= 200 {
        36
    } else if cols >= 160 {
        32
    } else {
        OVERVIEW_WIDTH
    }
}

pub(in crate::native) fn overview_target_width(cols: u16, overview: bool) -> u16 {
    if overview && cols >= OVERVIEW_MIN_COLS {
        overview_width(cols)
    } else {
        0
    }
}

pub(in crate::native) fn sessions_sidebar_width(cols: u16) -> u16 {
    if cols >= 160 {
        42
    } else if cols >= 110 {
        38
    } else if cols >= 80 {
        32
    } else {
        cols.saturating_sub(15).clamp(20, 30)
    }
}

/// Half-open rectangle in terminal cells: `[x .. x + w)` × `[y .. y + h)`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::native) struct Rect {
    pub x: u16,
    pub y: u16,
    pub w: u16,
    pub h: u16,
}

impl Rect {
    pub(in crate::native) const fn new(x: u16, y: u16, w: u16, h: u16) -> Self {
        Self { x, y, w, h }
    }

    #[allow(dead_code)]
    pub(in crate::native) const fn xywh(self) -> (u16, u16, u16, u16) {
        (self.x, self.y, self.w, self.h)
    }

    pub(in crate::native) const fn right(self) -> u16 {
        self.x.saturating_add(self.w)
    }

    pub(in crate::native) const fn bottom(self) -> u16 {
        self.y.saturating_add(self.h)
    }

    pub(in crate::native) const fn contains(self, col: u16, row: u16) -> bool {
        col >= self.x && col < self.right() && row >= self.y && row < self.bottom()
    }

    #[allow(dead_code)]
    pub(in crate::native) const fn is_empty(self) -> bool {
        self.w == 0 || self.h == 0
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::native) struct Layout {
    pub cols: u16,
    pub rows: u16,
    pub tabs: Rect,
    pub history: Rect,
    pub editor: Rect,
    pub text: Rect,
    pub divider_row: u16,
    pub settings: Rect,
    pub caret_row: u16,
    pub picker: Option<Rect>,
    pub hints: Rect,
    pub left_rail: Option<Rect>,
    pub rail: Option<Rect>,
}

/// Computes all screen regions from one shared cell geometry.
/// Leaves the last column free (`cols - 1`) to avoid auto-wrap artifacts across terminals.
pub(in crate::native) fn compute(
    cols: u16,
    rows: u16,
    overview: bool,
    lines: usize,
    choices: u16,
) -> Layout {
    compute_with_rails(
        cols,
        rows,
        0,
        overview_target_width(cols, overview),
        lines,
        choices,
    )
}

/// Computes layout with explicit left-sidebar (`left_w`) and right-Overview (`right_w`) widths
/// so animated cross-slide transitions never overlap and always keep `cols - 1` free.
pub(in crate::native) fn compute_with_rails(
    cols: u16,
    rows: u16,
    left_w: u16,
    right_w: u16,
    lines: usize,
    choices: u16,
) -> Layout {
    let usable_w = cols.saturating_sub(1).max(1);
    let hints_h = u16::from(rows >= 6);
    let body_h = rows.saturating_sub(hints_h);

    let min_center = if left_w > 0 && right_w == 0 && usable_w < 56 {
        10u16.min(usable_w)
    } else {
        20u16.min(usable_w)
    };
    let lw = if left_w > 0 && usable_w > min_center {
        left_w.min(usable_w.saturating_sub(min_center))
    } else {
        0
    };
    let rw = if right_w > 0 && usable_w > lw.saturating_add(min_center) {
        right_w.min(usable_w.saturating_sub(lw).saturating_sub(min_center))
    } else {
        0
    };

    let left_rail = (lw > 0).then(|| Rect::new(0, 0, lw, rows));
    // Overview rail runs full height (rows) seamlessly under y=0 tab bar, matching overview.png.
    let rail = (rw > 0).then(|| Rect::new(usable_w - rw, 0, rw, rows));

    let center_x = lw;
    let center_w = usable_w.saturating_sub(lw.saturating_add(rw)).max(1);
    let hints = if hints_h > 0 {
        Rect::new(center_x, rows - 1, center_w, 1)
    } else {
        Rect::default()
    };
    let tabs_h = u16::from(body_h >= 6);
    let tabs = if tabs_h > 0 {
        Rect::new(center_x, 0, center_w, 1)
    } else {
        Rect::default()
    };

    let hist_top = if tabs_h > 0 && rows >= 20 {
        tabs_h + 1
    } else {
        tabs_h
    };
    let avail_h = body_h.saturating_sub(hist_top);
    let picker_h = if choices == 0 {
        0
    } else {
        choices.min(avail_h.saturating_sub(6))
    };

    let wanted_lines = lines.clamp(1, MAX_COMPOSER_LINES) as u16;
    // Normal height uses 3 rows for 1..=3 text lines (centering single-line text on row 24 in 120x30)
    // and grows up to 4 text rows. On short screens (e.g. 40x14), reduce reserve before hiding history.
    let space_without_picker = avail_h.saturating_sub(picker_h);
    let min_history = if space_without_picker >= 10 { 3 } else { 1 };
    let max_editor_h = space_without_picker.saturating_sub(min_history).max(5);
    let desired_text_rows = if space_without_picker >= 12 {
        wanted_lines.max(3)
    } else {
        wanted_lines.min(2)
    };
    let text_rows = desired_text_rows
        .min(max_editor_h.saturating_sub(4).max(1))
        .max(1);
    // Editor frame: 1 top border + text_rows + 1 divider + 1 settings row + 1 bottom border
    let editor_h = (text_rows + 4).min(space_without_picker.max(1));
    let editor_y = body_h.saturating_sub(picker_h.saturating_add(editor_h));

    let editor_margin: u16 = if center_w >= 44 {
        2
    } else {
        u16::from(center_w >= 4)
    };
    let editor_x = center_x.saturating_add(editor_margin);
    let editor_w = center_w.saturating_sub(editor_margin + u16::from(center_w >= 44));
    let editor = Rect::new(editor_x, editor_y, editor_w, editor_h);

    let inner_x = editor.x.saturating_add(1);
    let inner_w = editor.w.saturating_sub(2);
    let text = Rect::new(inner_x, editor.y.saturating_add(1), inner_w, text_rows);
    let divider_row = text.bottom();
    let settings = Rect::new(inner_x, divider_row.saturating_add(1), inner_w, 1);

    // Single-line input centers vertically inside the 3-row text box (row 24 on 120x30).
    let caret_row = if lines <= 1 && text_rows >= 3 {
        text.y.saturating_add(1)
    } else {
        text.y
    };

    let picker = (picker_h > 0).then(|| Rect::new(inner_x, editor.bottom(), inner_w, picker_h));

    let hist_margin: u16 = if center_w >= 6 { 2 } else { 0 };
    let hist_x = center_x.saturating_add(hist_margin);
    let hist_w = center_w.saturating_sub(hist_margin + u16::from(center_w >= 6));
    let hist_h = editor.y.saturating_sub(hist_top);
    let history = Rect::new(hist_x, hist_top, hist_w, hist_h);

    Layout {
        cols,
        rows,
        tabs,
        history,
        editor,
        text,
        divider_row,
        settings,
        caret_row,
        picker,
        hints,
        left_rail,
        rail,
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::native) enum HeroSize {
    Compact,
    #[default]
    Standard,
    Large,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::native) struct StartLayout {
    pub frame: Layout,
    pub hero: Rect,
    pub hero_size: HeroSize,
    pub chips_y: Option<u16>,
}

/// Computes the centered Focus Studio start-screen layout for an empty chat.
/// Scales proportionally across compact, standard (`120×30`), and large/fullscreen windows.
/// Returns `None` on very short/narrow terminals so the caller falls back to `compute`.
pub(in crate::native) fn compute_start(
    cols: u16,
    rows: u16,
    overview: bool,
    lines: usize,
    choices: u16,
) -> Option<StartLayout> {
    compute_start_with_rails(
        cols,
        rows,
        0,
        overview_target_width(cols, overview),
        lines,
        choices,
    )
}

pub(in crate::native) fn compute_start_with_rails(
    cols: u16,
    rows: u16,
    left_w: u16,
    right_w: u16,
    lines: usize,
    choices: u16,
) -> Option<StartLayout> {
    if rows < 16 || cols < 40 {
        return None;
    }
    let base = compute_with_rails(cols, rows, left_w, right_w, lines, choices);
    let usable_w = cols.saturating_sub(1).max(1);
    let center_x = base.left_rail.map_or(0, |r| r.right());
    let center_w = base.rail.map_or(usable_w, |r| r.x).saturating_sub(center_x);
    let body_h = rows.saturating_sub(base.hints.h);
    let top_y = base.history.y;
    let avail_h = body_h.saturating_sub(top_y);

    // Preserve exact 88-col width on standard 120×30 (with rail), and scale proportionally on
    // wide/fullscreen windows so the Focus Studio fills large viewports comfortably.
    let editor_w = if base.editor.w <= 88 {
        base.editor.w.max(base.editor.w.min(20))
    } else {
        let scaled = ((u32::from(base.editor.w) * 80) / 100).clamp(88, 142) as u16;
        let max_centered = if base.editor.w > 92 {
            base.editor.w.saturating_sub(4)
        } else {
            base.editor.w
        };
        scaled.min(max_centered)
    };
    let editor_x = if editor_w < base.editor.w {
        center_x.saturating_add(center_w.saturating_sub(editor_w) / 2)
    } else {
        base.editor.x
    };

    // Scale composer text area slightly taller on large/fullscreen windows while staying stable
    // as lines grow from 1..=4.
    let start_text_rows = if editor_w >= 96 && avail_h >= 44 {
        base.text.h.max(5)
    } else if editor_w >= 96 && avail_h >= 34 {
        base.text.h.max(4)
    } else {
        base.text.h
    };
    let editor_h = (start_text_rows + 4).min(avail_h.max(1));

    // Reserve picker height below the composer so opening/closing `/` or Ctrl+P
    // keeps the hero logo and composer vertically stable.
    let picker_cap = super::picker::height(rows, 20);
    let bottom_reserve = picker_cap.max(choices).max(2);

    let (hero_h, gap_above, hero_size) =
        if editor_w >= 96 && avail_h >= 12 + 2 + editor_h + bottom_reserve {
            (12u16, 2u16, HeroSize::Large)
        } else if editor_w >= 52 && avail_h >= 8 + 1 + editor_h + bottom_reserve {
            (8u16, 1u16, HeroSize::Standard)
        } else if avail_h >= 3 + 1 + editor_h + bottom_reserve {
            (3u16, 1u16, HeroSize::Compact)
        } else {
            return None;
        };
    let block_h = hero_h + gap_above + editor_h + bottom_reserve;
    let top_pad = avail_h.saturating_sub(block_h) / 2;
    let hero_y = top_y + top_pad;
    let editor_y = hero_y + hero_h + gap_above;
    if editor_y + editor_h + choices > body_h {
        return None;
    }

    let editor = Rect::new(editor_x, editor_y, editor_w, editor_h);
    let inner_x = editor.x.saturating_add(1);
    let inner_w = editor.w.saturating_sub(2);
    let text_rows = start_text_rows;
    let text = Rect::new(inner_x, editor.y.saturating_add(1), inner_w, text_rows);
    let divider_row = text.bottom();
    let settings = Rect::new(inner_x, divider_row.saturating_add(1), inner_w, 1);
    let caret_row = if lines <= 1 && text_rows >= 3 {
        text.y.saturating_add((text_rows - 1) / 2)
    } else {
        text.y
    };
    let picker = (choices > 0).then(|| Rect::new(inner_x, editor.bottom(), inner_w, choices));
    let history = Rect::new(
        base.history.x,
        top_y,
        base.history.w,
        editor.y.saturating_sub(top_y),
    );
    let hero = Rect::new(editor.x, hero_y, editor.w, hero_h);
    let chips_y = if choices == 0 {
        if editor.bottom().saturating_add(2) <= body_h {
            Some(editor.bottom().saturating_add(1))
        } else if editor.bottom() < body_h {
            Some(editor.bottom())
        } else {
            None
        }
    } else {
        None
    };
    Some(StartLayout {
        frame: Layout {
            history,
            editor,
            text,
            divider_row,
            settings,
            caret_row,
            picker,
            ..base
        },
        hero,
        hero_size,
        chips_y,
    })
}

/// Computes layout when an inline bottom panel (e.g., grouped Questions / Summary)
/// replaces the composer box while keeping top tabs, history, hints, and wide rail aligned.
pub(in crate::native) fn compute_panel_box(
    cols: u16,
    rows: u16,
    overview: bool,
    wanted_h: u16,
) -> Layout {
    let base = compute(cols, rows, overview, 1, 0);
    let body_h = rows.saturating_sub(base.hints.h);
    let hist_top = base.history.y;
    let avail_h = body_h.saturating_sub(hist_top);
    let min_history = if avail_h >= 14 { 3 } else { 1 };
    let max_panel_h = avail_h.saturating_sub(min_history).max(5);
    let panel_h = wanted_h.clamp(5, max_panel_h).min(avail_h.max(1));
    let panel_y = body_h.saturating_sub(panel_h);
    let editor = Rect::new(base.editor.x, panel_y, base.editor.w, panel_h);
    let inner = Rect::new(
        editor.x.saturating_add(1),
        editor.y.saturating_add(1),
        editor.w.saturating_sub(2),
        editor.h.saturating_sub(2),
    );
    let hist_h = editor.y.saturating_sub(hist_top);
    let history = Rect::new(base.history.x, hist_top, base.history.w, hist_h);
    Layout {
        history,
        editor,
        text: inner,
        divider_row: editor.bottom().saturating_sub(1),
        settings: Rect::default(),
        caret_row: inner.y,
        picker: None,
        ..base
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tui12_07_geometry_invariants() {
        for (cols, rows, overview, lines, choices) in [
            (120, 30, true, 1, 0),
            (120, 30, false, 1, 0),
            (120, 30, true, 4, 4),
            (99, 24, true, 1, 0),
            (100, 24, true, 1, 0),
            (80, 24, true, 2, 3),
            (40, 14, true, 1, 2),
        ] {
            let l = compute(cols, rows, overview, lines, choices);
            // Last column always free
            assert!(l.editor.right() < cols, "{cols}x{rows}");
            assert!(l.history.right() < cols, "{cols}x{rows}");
            if let Some(rail) = l.rail {
                assert!(rail.right() < cols, "{cols}x{rows}");
                assert!(l.editor.right() <= rail.x, "editor overlaps rail");
            }
            // Non-overlapping vertical bands
            assert!(l.tabs.bottom() <= l.history.y);
            assert!(l.history.bottom() <= l.editor.y);
            if let Some(picker) = l.picker {
                assert_eq!(picker.y, l.editor.bottom());
                assert!(picker.bottom() <= l.hints.y);
            } else {
                assert!(l.editor.bottom() <= l.hints.y);
            }
            assert!(l.text.contains(l.text.x, l.caret_row));
        }
    }

    #[test]
    fn tui12_08_frame() {
        let l = compute(120, 30, true, 1, 0);
        assert_eq!(l.editor.xywh(), (2, 22, 88, 7));
        assert_eq!(l.rail.unwrap().xywh(), (91, 0, 28, 30));
        assert_eq!(l.history.y, 2);
        assert_eq!(l.caret_row, 24);
        assert_eq!(compute(120, 30, false, 1, 0).editor.xywh(), (2, 22, 116, 7));
        assert!(compute(99, 24, true, 1, 0).rail.is_none());
        assert!(compute(100, 24, true, 1, 0).rail.is_some());
    }

    #[test]
    fn tui12_14_questions_panel_fits_40x14_and_120x30() {
        for (cols, rows, overview) in [(40, 14, true), (80, 24, false), (120, 30, true)] {
            let l = compute_panel_box(cols, rows, overview, 12);
            assert!(l.editor.right() < cols);
            assert!(l.editor.bottom() <= l.hints.y);
            assert!(l.tabs.bottom() <= l.history.y);
            assert!(l.history.bottom() <= l.editor.y);
            assert!(l.editor.h >= 5);
            if let Some(rail) = l.rail {
                assert!(l.editor.right() <= rail.x);
            }
        }
    }

    #[test]
    fn start_screen_layout_invariants_and_picker_stability() {
        assert!(compute_start(40, 14, true, 1, 0).is_none());
        for (cols, rows, overview, picker_rows) in [
            (120, 30, true, 4),
            (120, 30, false, 4),
            (100, 24, true, 4),
            (80, 24, true, 4),
            (140, 36, true, 7),
            (140, 36, false, 7),
            (60, 18, false, 3),
        ] {
            let idle = compute_start(cols, rows, overview, 1, 0)
                .unwrap_or_else(|| panic!("expected start layout for {cols}x{rows}"));
            let with_picker = compute_start(cols, rows, overview, 1, picker_rows)
                .unwrap_or_else(|| panic!("expected picker start layout for {cols}x{rows}"));

            // Last column always free and never overlaps Overview rail.
            assert!(idle.frame.editor.right() < cols, "{cols}x{rows}");
            assert!(idle.hero.right() < cols, "{cols}x{rows}");
            if let Some(rail) = idle.frame.rail {
                assert!(idle.frame.editor.right() <= rail.x, "{cols}x{rows}");
                assert!(idle.hero.right() <= rail.x, "{cols}x{rows}");
            }
            // Opening the command picker keeps hero and composer at the exact same Y.
            assert_eq!(idle.hero.y, with_picker.hero.y, "{cols}x{rows}");
            assert_eq!(
                idle.frame.editor.y, with_picker.frame.editor.y,
                "{cols}x{rows}"
            );
            assert!(idle.chips_y.is_some(), "{cols}x{rows}");
            assert!(with_picker.chips_y.is_none(), "{cols}x{rows}");
            let picker = with_picker.frame.picker.unwrap();
            assert_eq!(picker.y, with_picker.frame.editor.bottom());
            assert!(picker.bottom() <= with_picker.frame.hints.y);
            assert!(idle.hero.bottom() < idle.frame.editor.y);
            assert!(
                idle.frame
                    .text
                    .contains(idle.frame.text.x, idle.frame.caret_row)
            );
        }
        // Full 8-row half-block K- mark on 120x30 and 80x24; scaled Large tier on 180x48+
        assert_eq!(
            compute_start(120, 30, true, 1, 0).unwrap().hero_size,
            HeroSize::Standard
        );
        assert_eq!(
            compute_start(80, 24, true, 1, 0).unwrap().hero_size,
            HeroSize::Standard
        );
        let wide = compute_start(195, 52, true, 1, 0).unwrap();
        assert_eq!(wide.hero_size, HeroSize::Large);
        assert!(wide.frame.editor.w > 110);
        assert_eq!(wide.hero.h, 12);
        assert!(wide.frame.text.h >= 4);
        assert_eq!(wide.frame.rail.unwrap().w, 32);
        let ultra = compute_start(220, 58, true, 1, 0).unwrap();
        assert_eq!(ultra.hero_size, HeroSize::Large);
        assert_eq!(ultra.frame.rail.unwrap().w, 36);
        assert!(ultra.frame.editor.w <= 142);
    }

    #[test]
    fn dual_rail_cross_slide_never_overlaps_and_keeps_last_col_free() {
        for (cols, rows) in [(80u16, 24u16), (100, 24), (120, 30), (180, 48)] {
            let max_l = sessions_sidebar_width(cols);
            let max_r = overview_target_width(cols, true);
            for pct in [0u32, 28, 58, 84, 100] {
                let lw = ((u32::from(max_l) * pct + 50) / 100) as u16;
                let rw = ((u32::from(max_r) * (100 - pct) + 50) / 100) as u16;
                let l = compute_with_rails(cols, rows, lw, rw, 1, 0);
                assert!(l.editor.right() < cols, "{cols}x{rows} pct={pct}");
                assert!(l.history.right() < cols, "{cols}x{rows} pct={pct}");
                if let Some(lr) = l.left_rail {
                    assert_eq!(lr.x, 0);
                    assert!(lr.right() <= l.tabs.x);
                    assert!(lr.right() <= l.editor.x);
                }
                if let Some(rr) = l.rail {
                    assert!(rr.right() < cols);
                    assert!(l.editor.right() <= rr.x);
                    if let Some(lr) = l.left_rail {
                        assert!(lr.right() <= rr.x);
                    }
                }
                if let Some(sl) = compute_start_with_rails(cols, rows, lw, rw, 1, 0) {
                    assert!(sl.frame.editor.right() < cols);
                    if let Some(lr) = sl.frame.left_rail {
                        assert!(lr.right() <= sl.frame.editor.x);
                        assert!(lr.right() <= sl.hero.x);
                    }
                    if let Some(rr) = sl.frame.rail {
                        assert!(sl.frame.editor.right() <= rr.x);
                    }
                }
            }
        }
    }
}
