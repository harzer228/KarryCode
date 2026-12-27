use super::{
    clip,
    input::{HitMap, HitTarget},
    layout::{OVERVIEW_MIN_COLS, Rect},
    put_line,
    render::{self, Line, Style},
};
use crate::native::{files, permissions, work_plan::StepSummary};
use std::{
    collections::BTreeSet,
    fs, io,
    path::{Path, PathBuf},
};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

// Scroll by grapheme boundaries, and stop as soon as the last cell fits.
pub(super) fn task_label(title: &str, width: usize, tick: u128) -> String {
    let mut remaining = title.width();
    if remaining <= width {
        return title.to_owned();
    }
    let mut offsets = vec![0];
    for (pos, g) in title.grapheme_indices(true) {
        remaining = remaining.saturating_sub(g.width());
        offsets.push(pos + g.len());
        if remaining <= width {
            break;
        }
    }
    let end = offsets.len() - 1;
    let step = ((tick % (end + 20) as u128) as usize)
        .saturating_sub(9)
        .min(end);
    let mut available = width;
    title[offsets[step]..]
        .graphemes(true)
        .take_while(|g| {
            if g.width() > available {
                return false;
            }
            available -= g.width();
            true
        })
        .collect()
}

#[test]
fn task_marquee_holds_both_ends_and_preserves_clusters() {
    let title = "Яе\u{301}界xy";
    assert_eq!(task_label(title, 4, 0), "Яе\u{301}界");
    assert_eq!(task_label(title, 4, 10), "е\u{301}界x");
    assert_eq!(task_label(title, 4, 15), "界xy");
    assert_eq!(task_label(title, 4, 22), "Яе\u{301}界");
    assert_eq!(task_label(title, 6, 16), title);
}

/// Returns whether the side overview rail is shown for the current user preference and width.
pub(in crate::native) fn visible(wanted: bool, cols: u16) -> bool {
    wanted && cols >= OVERVIEW_MIN_COLS
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::native) struct ExplorerEntry {
    pub rel_path: String,
    pub name: String,
    pub depth: u8,
    pub is_dir: bool,
    pub expanded: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::native) enum WorkspaceFold {
    #[default]
    Auto,
    ManualExpanded,
    ManualCollapsed,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::native) struct RailPlan {
    pub workspace_collapsed: bool,
    pub tasks_dense: bool,
    pub tasks_shown: usize,
    pub tasks_overflow: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::native) struct McpOverviewItem {
    pub name: String,
    pub running: bool,
    pub tools: usize,
    pub pending: bool,
    pub error: bool,
}

#[derive(Clone, Debug, Default)]
pub(in crate::native) struct OverviewData {
    pub project: String,
    pub goal: String,
    pub steps: Vec<StepSummary>,
    pub changes: Vec<(PathBuf, Option<(usize, usize)>)>,
    pub mcp: Vec<McpOverviewItem>,
    pub mcp_open: bool,
    pub files: Vec<ExplorerEntry>,
    pub files_scroll: usize,
}

/// Computes whether Workspace should auto-collapse for Tasks and whether Tasks
/// still overflow into the chat dock on the same frame.
pub(in crate::native) fn plan_rail(
    rail_h: u16,
    data: &OverviewData,
    fold: WorkspaceFold,
) -> RailPlan {
    let footer_top = rail_h.saturating_sub(3);
    let avail = usize::from(footer_top.saturating_sub(2));
    let changes_rows = if data.changes.is_empty() {
        0
    } else {
        1 + data.changes.len().min(4) + 1
    };
    let mcp_rows = if data.mcp_open {
        2 + data.mcp.len().clamp(1, 8)
    } else {
        0
    };
    let ws_expanded_rows = 4 + data.files.len().clamp(1, 6);
    let ws_collapsed_rows = 2usize;

    let total_steps = data.steps.len();
    if total_steps == 0 {
        let workspace_collapsed = match fold {
            WorkspaceFold::ManualCollapsed => true,
            WorkspaceFold::ManualExpanded => false,
            WorkspaceFold::Auto => {
                data.mcp_open && (3 + changes_rows + mcp_rows + ws_expanded_rows > avail)
            }
        };
        return RailPlan {
            workspace_collapsed,
            tasks_dense: false,
            tasks_shown: 0,
            tasks_overflow: false,
        };
    }

    let spaced_rows = 4 + total_steps.saturating_mul(2).saturating_sub(1);
    let dense_rows = 4 + total_steps;
    let tasks_dense =
        total_steps >= 5 || spaced_rows + changes_rows + mcp_rows + ws_expanded_rows > avail;
    let tasks_full_rows = if tasks_dense { dense_rows } else { spaced_rows };

    let workspace_collapsed = match fold {
        WorkspaceFold::ManualCollapsed => true,
        WorkspaceFold::ManualExpanded => false,
        WorkspaceFold::Auto => tasks_full_rows + changes_rows + mcp_rows + ws_expanded_rows > avail,
    };

    let ws_reserved = if workspace_collapsed {
        ws_collapsed_rows
    } else {
        // Guarantee room for Workspace + files when user keeps it expanded.
        ws_expanded_rows.min(avail.saturating_mul(3) / 5).max(5)
    };
    let tasks_budget = avail.saturating_sub(ws_reserved + changes_rows + mcp_rows);
    let step_budget = tasks_budget.saturating_sub(4);
    let max_steps = if tasks_dense {
        step_budget
    } else {
        step_budget.div_ceil(2)
    };
    let tasks_shown = total_steps.min(max_steps);
    let tasks_overflow = tasks_shown < total_steps;

    RailPlan {
        workspace_collapsed,
        tasks_dense,
        tasks_shown,
        tasks_overflow,
    }
}

const EXPLORER_MAX_DEPTH: u8 = 4;
const EXPLORER_PER_DIR_CAP: usize = 120;
const EXPLORER_TOTAL_CAP: usize = 300;

/// Scans the workspace folder into a flat, display-ready file & subfolder tree.
/// Respects protected paths, symlinks, and credential filters.
pub(in crate::native) fn scan_explorer(
    root: &Path,
    expanded: &BTreeSet<String>,
) -> Vec<ExplorerEntry> {
    let mut out = Vec::new();
    scan_dir(root, "", 0, expanded, &mut out);
    out
}

fn scan_dir(
    root: &Path,
    rel_parent: &str,
    depth: u8,
    expanded: &BTreeSet<String>,
    out: &mut Vec<ExplorerEntry>,
) {
    if out.len() >= EXPLORER_TOTAL_CAP || depth > EXPLORER_MAX_DEPTH {
        return;
    }
    let dir_path = if rel_parent.is_empty() {
        root.to_path_buf()
    } else {
        root.join(rel_parent)
    };
    let Ok(read_dir) = fs::read_dir(&dir_path) else {
        return;
    };
    let mut children: Vec<(bool, String, String)> = Vec::new();
    for entry in read_dir.flatten() {
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        let rel = if rel_parent.is_empty() {
            name.clone()
        } else {
            format!("{rel_parent}/{name}")
        };
        let rel_path = Path::new(&rel);
        if permissions::protected(rel_path) || files::check_not_credentials(rel_path).is_err() {
            continue;
        }
        let Ok(meta) = fs::symlink_metadata(entry.path()) else {
            continue;
        };
        if crate::safe_files::is_link(&meta) {
            continue;
        }
        let is_dir = meta.is_dir();
        if !is_dir && !meta.is_file() {
            continue;
        }
        children.push((is_dir, name, rel));
    }
    children.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then_with(|| a.1.to_lowercase().cmp(&b.1.to_lowercase()))
            .then_with(|| a.1.cmp(&b.1))
    });
    for (is_dir, name, rel) in children.into_iter().take(EXPLORER_PER_DIR_CAP) {
        if out.len() >= EXPLORER_TOTAL_CAP {
            break;
        }
        let is_expanded = is_dir && expanded.contains(&rel);
        out.push(ExplorerEntry {
            rel_path: rel.clone(),
            name,
            depth,
            is_dir,
            expanded: is_expanded,
        });
        if is_expanded {
            scan_dir(root, &rel, depth + 1, expanded, out);
        }
    }
}

/// Computes `(full_cells, half_cell)` for the Context progress bar (`bar_w * 2` sub-steps).
pub(in crate::native) fn context_bar_steps(percent: Option<u64>, bar_w: usize) -> (usize, bool) {
    let Some(p) = percent else {
        return (0, false);
    };
    if p == 0 || bar_w == 0 {
        return (0, false);
    }
    let total_half = bar_w * 2;
    let steps = ((p.min(100) as usize) * total_half)
        .div_ceil(100)
        .clamp(1, total_half);
    (steps / 2, steps % 2 == 1)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct TaskAnimRow {
    pub idx: usize,
    pub y: u16,
    pub style: Style,
    pub marquee: bool,
    pub active_pulse: bool,
}

/// Renders the right-hand overview rail (`28` columns on wide screens) into `out`
/// and registers hit targets for toggling, workspace files/folders, tasks, changes, and context.
#[allow(clippy::too_many_arguments)]
pub(in crate::native) fn draw_rail(
    out: &mut Vec<u8>,
    rail: Rect,
    data: &OverviewData,
    plan: RailPlan,
    context_percent: Option<u64>,
    context_tokens: Option<u32>,
    over_limit: bool,
    hovered_id: Option<u64>,
    hits: &mut HitMap,
    tick: u128,
    animate_active: bool,
    scroll_rows: &mut Vec<TaskAnimRow>,
) -> io::Result<()> {
    if rail.w < 12 || rail.h < 6 {
        return Ok(());
    }
    let w = usize::from(rail.w);
    let inner_x = rail.x + 3;
    let inner_w = w.saturating_sub(4);
    let surf = Style::plain().with_bg(render::SURFACE);
    let hover_bg = Style::plain().with_bg(render::CHIP_BG);
    let hover_brand = Style::brand().with_bg(render::CHIP_BG).bold();
    let hover_inv = Style::fg(render::BG).with_bg(render::BRAND).bold();
    let fg = Style::fg(render::FG).with_bg(render::SURFACE);
    let dim = Style::dim().with_bg(render::SURFACE);
    let focus = Style::brand().with_bg(render::SURFACE);
    let warn = Style::fg(render::WARN).with_bg(render::SURFACE);
    let add = Style::fg(render::ADD).with_bg(render::SURFACE);
    let del = Style::fg(render::DEL).with_bg(render::SURFACE);
    let track = Style::fg(render::LINE).with_bg(render::SURFACE);

    // Paint the entire rail background cleanly with SURFACE (#1D2025).
    let blank = Line::of(" ".repeat(w), surf);
    for row in 0..rail.h {
        put_line(
            out,
            usize::from(rail.x),
            usize::from(rail.y + row),
            &blank,
            w,
        )?;
    }

    // Header row y = 0: "Обзор  ‹"
    let header_text = tr!("Обзор  ‹", "Overview  ‹");
    let header_hov = hovered_id == Some(4001);
    let header_line = if header_hov {
        let mut l = Line::of(format!(" {header_text} "), hover_brand);
        l.pad_to(inner_w, hover_bg);
        l
    } else {
        Line::of(header_text, fg.bold())
    };
    put_line(
        out,
        usize::from(if header_hov {
            inner_x.saturating_sub(1)
        } else {
            inner_x
        }),
        usize::from(rail.y),
        &header_line,
        if header_hov { inner_w + 1 } else { inner_w },
    )?;
    hits.push(
        Rect::new(rail.x, rail.y, rail.w, 1),
        4001,
        HitTarget::OverviewToggle,
    );

    let footer_top = rail.bottom().saturating_sub(3);
    let mut cursor_y = rail.y + 2;

    // Tasks section is ALWAYS shown in Overview (even when empty).
    if cursor_y + 2 <= footer_top {
        let done = data.steps.iter().filter(|s| s.done).count();
        let total = data.steps.len();
        let tasks_hov = hovered_id.is_some_and(|id| (4010..=4049).contains(&id));
        let mut head = Line::of(
            tr!("Задачи", "Tasks"),
            if tasks_hov { hover_brand } else { fg.bold() },
        );
        let count_text = if total == 0 {
            "0".to_owned()
        } else {
            format!("{done} / {total}")
        };
        let pad_to = inner_w.saturating_sub(count_text.width());
        head.pad_to(pad_to, if tasks_hov { hover_bg } else { surf });
        head.push(
            count_text,
            if tasks_hov {
                Style::brand().with_bg(render::CHIP_BG)
            } else {
                dim
            },
        );
        put_line(
            out,
            usize::from(inner_x),
            usize::from(cursor_y),
            &head,
            inner_w,
        )?;
        hits.push(
            Rect::new(rail.x, cursor_y, rail.w, 1),
            4010,
            HitTarget::OverviewTasks,
        );
        cursor_y += 1;

        if total == 0 {
            if cursor_y < footer_top {
                let empty_line = Line::of(
                    clip(tr!("Нет активных задач", "No active tasks"), inner_w),
                    dim,
                );
                put_line(
                    out,
                    usize::from(inner_x),
                    usize::from(cursor_y),
                    &empty_line,
                    inner_w,
                )?;
                hits.push(
                    Rect::new(rail.x, cursor_y, rail.w, 1),
                    4011,
                    HitTarget::OverviewTasks,
                );
                cursor_y += 2;
            }
        } else {
            // Segmented progress bar under Tasks
            if cursor_y < footer_top {
                let mut bar = Line::new();
                let segs = total.clamp(1, 6);
                let seg_w = (inner_w.saturating_sub(segs - 1) / segs).max(2);
                for i in 0..segs {
                    let filled = i * total < done * segs;
                    bar.push("━".repeat(seg_w), if filled { add } else { track });
                    if i + 1 < segs {
                        bar.push(" ", surf);
                    }
                }
                put_line(
                    out,
                    usize::from(inner_x),
                    usize::from(cursor_y),
                    &bar,
                    inner_w,
                )?;
                hits.push(
                    Rect::new(rail.x, cursor_y, rail.w, 1),
                    4011,
                    HitTarget::OverviewTasks,
                );
                cursor_y += if plan.tasks_shown == 0 && plan.tasks_overflow {
                    1
                } else {
                    2
                };
            }

            // Individual steps (respecting RailPlan so Workspace stays visible when expanded)
            let shown_steps = plan.tasks_shown.min(total);
            for (idx, step) in data.steps.iter().take(shown_steps).enumerate() {
                if cursor_y >= footer_top {
                    break;
                }
                let (glyph, glyph_style, title_style) = if step.done {
                    ("✓", add, dim)
                } else if step.active {
                    if animate_active {
                        let p = super::theme::raw_palette();
                        let (g, color) = super::motion::task_spinner(tick as u64, &p);
                        let st = if super::theme::detect_color_depth()
                            == super::theme::ColorDepth::Ansi16
                        {
                            focus.bold()
                        } else {
                            Style {
                                fg: Some(color),
                                bg: Some(p.surface),
                                bold: true,
                                literal_colors: true,
                                ..Style::plain()
                            }
                        };
                        (g, st, fg.bold())
                    } else {
                        ("◉", focus, fg.bold())
                    }
                } else {
                    ("○", dim, dim)
                };
                let mut row = Line::of(glyph, glyph_style);
                row.push("  ", surf);
                let width = inner_w.saturating_sub(3);
                let marquee = step.title.width() > width;
                let active_pulse = animate_active && !step.done && step.active;
                if marquee || active_pulse {
                    scroll_rows.push(TaskAnimRow {
                        idx,
                        y: cursor_y,
                        style: title_style,
                        marquee,
                        active_pulse,
                    });
                }
                row.push(task_label(&step.title, width, tick), title_style);
                put_line(
                    out,
                    usize::from(inner_x),
                    usize::from(cursor_y),
                    &row,
                    inner_w,
                )?;
                hits.push(
                    Rect::new(rail.x, cursor_y, rail.w, 1),
                    4020 + idx as u64,
                    HitTarget::OverviewTasks,
                );
                cursor_y += 1;
                if !plan.tasks_dense && idx + 1 < shown_steps && cursor_y < footer_top {
                    put_line(
                        out,
                        usize::from(inner_x),
                        usize::from(cursor_y),
                        &Line::of("│", track),
                        1,
                    )?;
                    cursor_y += 1;
                }
            }
            if plan.tasks_overflow && cursor_y < footer_top {
                let hidden = total.saturating_sub(shown_steps);
                let note = if shown_steps == 0 {
                    tr!("↳ Показано в чате", "↳ Shown in chat").to_owned()
                } else {
                    trf!("↳ +{} ещё · в чате", "↳ +{} more · in chat", hidden)
                };
                put_line(
                    out,
                    usize::from(inner_x),
                    usize::from(cursor_y),
                    &Line::of(clip(&note, inner_w), focus),
                    inner_w,
                )?;
                hits.push(
                    Rect::new(rail.x, cursor_y, rail.w, 1),
                    4049,
                    HitTarget::OverviewTasks,
                );
                cursor_y += 1;
            }
            cursor_y += 1;
        }
    }

    if !data.changes.is_empty() && cursor_y + 1 < footer_top {
        let header_hov = hovered_id == Some(4050);
        let mut head = Line::of(
            tr!("Изменения", "Changes"),
            if header_hov { hover_brand } else { fg.bold() },
        );
        let count_s = format!("{}", data.changes.len());
        let head_bg = if header_hov { hover_bg } else { surf };
        if inner_w > head.width() + count_s.width() + 1 {
            head.pad_to(inner_w.saturating_sub(count_s.width()), head_bg);
            head.push(count_s, if header_hov { hover_brand } else { dim });
        } else if header_hov {
            head.pad_to(inner_w, hover_bg);
        }
        put_line(
            out,
            usize::from(inner_x),
            usize::from(cursor_y),
            &head,
            inner_w,
        )?;
        hits.push(
            Rect::new(rail.x, cursor_y, rail.w, 1),
            4050,
            HitTarget::OverviewChanges,
        );
        cursor_y += 1;
        for (idx, (path, counts)) in data.changes.iter().enumerate() {
            if cursor_y >= footer_top {
                break;
            }
            let row_id = 4060 + idx as u64;
            let row_hov = hovered_id == Some(row_id);
            let row_bg = if row_hov { hover_bg } else { surf };
            let name_style = if row_hov { hover_brand } else { dim };
            let add_style = if row_hov {
                Style::fg(render::ADD).with_bg(render::CHIP_BG).bold()
            } else {
                add
            };
            let del_style = if row_hov {
                Style::fg(render::DEL).with_bg(render::CHIP_BG).bold()
            } else {
                del
            };
            let name = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| path.display().to_string());
            let mut row = Line::new();
            if let Some((plus, minus)) = counts {
                let plus_s = format!("+{plus}");
                let minus_s = format!("−{minus}");
                let stats_w = plus_s.width() + 2 + minus_s.width() + 1;
                let name_w = inner_w.saturating_sub(stats_w).max(6);
                row.push(clip(&name, name_w), name_style);
                row.pad_to(inner_w.saturating_sub(stats_w - 1), row_bg);
                row.push(plus_s, add_style);
                row.push("  ", row_bg);
                row.push(minus_s, del_style);
            } else {
                row.push(clip(&name, inner_w), name_style);
                row.pad_to(inner_w, row_bg);
            }
            put_line(
                out,
                usize::from(inner_x),
                usize::from(cursor_y),
                &row,
                inner_w,
            )?;
            hits.push(
                Rect::new(rail.x, cursor_y, rail.w, 1),
                row_id,
                HitTarget::OverviewChangeFile(idx),
            );
            cursor_y += 1;
        }
        cursor_y += 1;
    }

    // Connected MCP servers section (opened by clicking the MCP status button).
    if data.mcp_open && cursor_y + 1 < footer_top {
        let header_hov = hovered_id == Some(4092);
        let running = data.mcp.iter().filter(|m| m.running).count();
        let total = data.mcp.len();
        let has_issue = data.mcp.iter().any(|m| m.error || m.pending);
        let counter = format!("{running}/{total}");
        let mut head = Line::of("MCP ", if header_hov { hover_brand } else { fg.bold() });
        head.push("▾", if header_hov { hover_brand } else { dim });
        head.pad_to(
            inner_w.saturating_sub(counter.width()),
            if header_hov { hover_bg } else { surf },
        );
        head.push(
            counter,
            if header_hov {
                hover_brand
            } else if has_issue {
                warn
            } else if running > 0 {
                add
            } else {
                dim
            },
        );
        put_line(
            out,
            usize::from(inner_x),
            usize::from(cursor_y),
            &head,
            inner_w,
        )?;
        hits.push(
            Rect::new(rail.x, cursor_y, rail.w, 1),
            4092,
            HitTarget::OverviewToggleMcp,
        );
        cursor_y += 1;

        if data.mcp.is_empty() {
            if cursor_y < footer_top {
                put_line(
                    out,
                    usize::from(inner_x),
                    usize::from(cursor_y),
                    &Line::of(
                        clip(tr!("Нет подключённых MCP", "No connected MCP"), inner_w),
                        dim,
                    ),
                    inner_w,
                )?;
                hits.push(
                    Rect::new(rail.x, cursor_y, rail.w, 1),
                    4093,
                    HitTarget::OverviewMcp,
                );
                cursor_y += 1;
            }
        } else {
            for (idx, item) in data.mcp.iter().take(8).enumerate() {
                if cursor_y >= footer_top {
                    break;
                }
                let hit_id = 4093 + idx as u64;
                let row_hov = hovered_id == Some(hit_id);
                let (dot, dot_style) = if item.running {
                    ("● ", if row_hov { hover_brand } else { add })
                } else if item.pending {
                    ("◐ ", if row_hov { hover_brand } else { warn })
                } else if item.error {
                    ("✕ ", if row_hov { hover_brand } else { warn })
                } else {
                    ("○ ", if row_hov { hover_brand } else { dim })
                };
                let right_tag = if item.running {
                    if item.tools > 0 {
                        let verbose = trf!("{} инстр.", "{} tools", item.tools);
                        if 2 + item.name.width().min(12) + 1 + verbose.width() <= inner_w {
                            verbose
                        } else {
                            item.tools.to_string()
                        }
                    } else {
                        String::new()
                    }
                } else if item.pending {
                    tr!("согласие", "approve").to_owned()
                } else if item.error {
                    tr!("ошибка", "error").to_owned()
                } else {
                    tr!("выкл", "off").to_owned()
                };
                let right_w = right_tag.width();
                let name_budget = inner_w
                    .saturating_sub(2 + if right_w > 0 { right_w + 1 } else { 0 })
                    .max(4);
                let mut row = Line::of(dot, dot_style);
                row.push(
                    clip(&item.name, name_budget),
                    if row_hov {
                        hover_brand
                    } else if item.running {
                        fg
                    } else {
                        dim
                    },
                );
                if right_w > 0 {
                    row.pad_to(
                        inner_w.saturating_sub(right_w),
                        if row_hov { hover_bg } else { surf },
                    );
                    row.push(
                        right_tag,
                        if row_hov {
                            Style::brand().with_bg(render::CHIP_BG)
                        } else if item.pending || item.error {
                            warn
                        } else {
                            dim
                        },
                    );
                } else if row_hov {
                    row.pad_to(inner_w, hover_bg);
                }
                put_line(
                    out,
                    usize::from(inner_x),
                    usize::from(cursor_y),
                    &row,
                    inner_w,
                )?;
                hits.push(
                    Rect::new(rail.x, cursor_y, rail.w, 1),
                    hit_id,
                    HitTarget::OverviewMcp,
                );
                cursor_y += 1;
            }
        }
        cursor_y += 1;
    }

    // Workspace section: collapsible when Tasks need vertical room (click ▸/▾ to restore/collapse,
    // click folder name for /cd, right-click to open in Explorer).
    if plan.workspace_collapsed {
        if cursor_y < footer_top {
            let toggle_hov = hovered_id == Some(4071);
            let count = format!("({})", data.files.len());
            let prefix = "▸ ";
            let title_budget = inner_w.saturating_sub(prefix.width() + count.width() + 1);
            let label = format!("{}: {}", tr!("Папка", "Workspace"), data.project);
            let mut row = Line::of(prefix, if toggle_hov { hover_brand } else { focus });
            row.push(
                clip(&label, title_budget),
                if toggle_hov { hover_brand } else { dim },
            );
            row.pad_to(
                inner_w.saturating_sub(count.width()),
                if toggle_hov { hover_bg } else { surf },
            );
            row.push(
                count,
                if toggle_hov {
                    Style::brand().with_bg(render::CHIP_BG)
                } else {
                    dim
                },
            );
            put_line(
                out,
                usize::from(inner_x),
                usize::from(cursor_y),
                &row,
                inner_w,
            )?;
            hits.push(
                Rect::new(rail.x, cursor_y, rail.w, 1),
                4071,
                HitTarget::OverviewToggleWorkspace,
            );
        }
    } else if cursor_y + 3 < footer_top {
        let toggle_hov = hovered_id == Some(4071);
        let folder_hov = hovered_id == Some(4070);
        let mut ws_label = Line::of(
            tr!("Рабочая папка", "Workspace"),
            if toggle_hov { hover_brand } else { dim },
        );
        let fold_hint = "▾";
        ws_label.pad_to(
            inner_w.saturating_sub(fold_hint.width()),
            if toggle_hov { hover_bg } else { surf },
        );
        ws_label.push(fold_hint, if toggle_hov { hover_brand } else { dim });
        put_line(
            out,
            usize::from(inner_x),
            usize::from(cursor_y),
            &ws_label,
            inner_w,
        )?;
        hits.push(
            Rect::new(rail.x, cursor_y, rail.w, 1),
            4071,
            HitTarget::OverviewToggleWorkspace,
        );

        let mut proj = Line::of(
            clip(&data.project, inner_w.saturating_sub(2)),
            if folder_hov { hover_brand } else { fg.bold() },
        );
        if folder_hov {
            proj.pad_to(inner_w.saturating_sub(1), hover_bg);
            proj.push("⇄", hover_brand);
        }
        put_line(
            out,
            usize::from(inner_x),
            usize::from(cursor_y + 1),
            &proj,
            inner_w,
        )?;
        hits.push(
            Rect::new(rail.x, cursor_y + 1, rail.w, 1),
            4070,
            HitTarget::OverviewFolder,
        );
        cursor_y += 3;

        // Interactive files & subfolders list (click folder to expand, `+` or file to attach to chat)
        if cursor_y + 1 < footer_top {
            let max_rows = usize::from(footer_top.saturating_sub(cursor_y + 2));
            let mut subhead = Line::of(tr!("Файлы · клик в чат", "Files · click to add"), dim);
            if data.files.len() > max_rows && max_rows > 0 {
                let first = data
                    .files_scroll
                    .min(data.files.len().saturating_sub(max_rows))
                    + 1;
                let counter = format!("{first}/{}", data.files.len());
                if inner_w > counter.width() + 6 {
                    let keep = inner_w.saturating_sub(counter.width() + 1);
                    if subhead.width() > keep {
                        subhead = subhead.truncate(keep);
                    }
                    subhead.pad_to(inner_w.saturating_sub(counter.width()), surf);
                    subhead.push(counter, dim);
                }
            }
            put_line(
                out,
                usize::from(inner_x),
                usize::from(cursor_y),
                &subhead,
                inner_w,
            )?;
            cursor_y += 1;

            if data.files.is_empty() {
                if cursor_y < footer_top {
                    put_line(
                        out,
                        usize::from(inner_x),
                        usize::from(cursor_y),
                        &Line::of(tr!("(пусто)", "(empty)"), dim),
                        inner_w,
                    )?;
                }
            } else if max_rows > 0 {
                let scroll = data
                    .files_scroll
                    .min(data.files.len().saturating_sub(max_rows));
                let attach_w = 3usize; // " + "
                let main_w = inner_w.saturating_sub(attach_w).max(6);
                for (vis, entry) in data.files.iter().skip(scroll).take(max_rows).enumerate() {
                    let y = cursor_y + vis as u16;
                    if y >= footer_top {
                        break;
                    }
                    let row_id = 4200 + vis as u64 * 2;
                    let add_id = row_id + 1;
                    let row_hov = hovered_id == Some(row_id);
                    let add_hov = hovered_id == Some(add_id);
                    let indent = "  ".repeat(usize::from(entry.depth.min(3)));
                    if entry.is_dir {
                        let arrow = if entry.expanded { "▾ " } else { "▸ " };
                        let label = format!("{indent}{arrow}{}/", entry.name);
                        let row_style = if row_hov { hover_brand } else { fg };
                        let row_fill = if row_hov { hover_bg } else { surf };
                        let mut line = Line::of(clip(&label, main_w), row_style);
                        line.pad_to(main_w, row_fill);
                        let add_style = if add_hov {
                            hover_inv
                        } else if row_hov {
                            Style::brand().with_bg(render::CHIP_BG)
                        } else {
                            dim
                        };
                        line.push(" + ", add_style);
                        put_line(out, usize::from(inner_x), usize::from(y), &line, inner_w)?;
                        hits.push(
                            Rect::new(rail.x, y, (inner_x - rail.x) + main_w as u16, 1),
                            row_id,
                            HitTarget::OverviewToggleDir(entry.rel_path.clone()),
                        );
                        hits.push(
                            Rect::new(inner_x + main_w as u16, y, attach_w as u16 + 1, 1),
                            add_id,
                            HitTarget::OverviewAttachDir(entry.rel_path.clone()),
                        );
                    } else {
                        let label = format!("{indent}  {}", entry.name);
                        let row_style = if row_hov { hover_brand } else { dim };
                        let row_fill = if row_hov { hover_bg } else { surf };
                        let name_budget = if row_hov { main_w } else { inner_w };
                        let mut line = Line::of(clip(&label, name_budget), row_style);
                        if row_hov {
                            line.pad_to(main_w, row_fill);
                            line.push(" + ", hover_inv);
                        } else {
                            line.pad_to(inner_w, surf);
                        }
                        put_line(out, usize::from(inner_x), usize::from(y), &line, inner_w)?;
                        hits.push(
                            Rect::new(rail.x, y, rail.w, 1),
                            row_id,
                            HitTarget::OverviewAttachFile(entry.rel_path.clone()),
                        );
                    }
                }
            }
        }
    }

    // Bottom Context readout + smooth sub-cell progress bar
    if footer_top >= rail.y + 2 {
        let ctx_hov = hovered_id == Some(4090);
        let pct_warn = over_limit || context_percent.is_some_and(|p| p >= 85);
        let pct_label = match context_percent {
            Some(_) if over_limit => "100%+".to_owned(),
            Some(p) => {
                let pct_s = format!("{}%", p.min(100));
                match context_tokens {
                    Some(tok) if tok > 0 => {
                        let combined = format!("{} · {pct_s}", render::human(tok));
                        let title_w = tr!("Контекст", "Context").width();
                        if title_w + 1 + combined.width() <= inner_w {
                            combined
                        } else {
                            pct_s
                        }
                    }
                    _ => pct_s,
                }
            }
            None => "—".to_owned(),
        };
        let mut ctx_line = Line::of(
            tr!("Контекст", "Context"),
            if ctx_hov { hover_brand } else { dim },
        );
        let pad_to = inner_w.saturating_sub(pct_label.width());
        ctx_line.pad_to(pad_to, if ctx_hov { hover_bg } else { surf });
        ctx_line.push(
            pct_label,
            if ctx_hov {
                hover_brand
            } else if pct_warn {
                warn.bold()
            } else {
                focus
            },
        );
        put_line(
            out,
            usize::from(inner_x),
            usize::from(footer_top),
            &ctx_line,
            inner_w,
        )?;
        let bar_w = inner_w.min(22);
        let (full, half) = context_bar_steps(
            if over_limit {
                Some(100)
            } else {
                context_percent
            },
            bar_w,
        );
        let fill_style = if pct_warn { warn } else { focus };
        let mut bar = Line::new();
        if full > 0 {
            bar.push("━".repeat(full), fill_style);
        }
        if half {
            bar.push("╸", fill_style);
        }
        let empty = bar_w.saturating_sub(full + usize::from(half));
        if empty > 0 {
            bar.push("─".repeat(empty), track);
        }
        put_line(
            out,
            usize::from(inner_x),
            usize::from(footer_top + 1),
            &bar,
            inner_w,
        )?;
        hits.push(
            Rect::new(rail.x, footer_top, rail.w, 2),
            4090,
            HitTarget::OverviewContext,
        );
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tui12_10_access() {
        use crate::native::permissions::Mode;
        assert_eq!(
            Mode::ALL.map(|m| m.label()),
            ["Ask", "Approve for me", "Full Access"]
        );
        assert_eq!(Mode::default().identifier(), "auto");
        assert_eq!(
            [99, 100, 99, 120].map(|w| visible(true, w)),
            [false, true, false, true]
        );
        assert!(!visible(false, 120));
    }

    #[test]
    fn context_bar_fills_visibly_from_one_percent_to_full() {
        assert_eq!(context_bar_steps(None, 22), (0, false));
        assert_eq!(context_bar_steps(Some(0), 22), (0, false));
        // Even 1–2% must visibly fill at least half a cell (never appear dead/empty).
        assert_eq!(context_bar_steps(Some(1), 22), (0, true));
        assert_eq!(context_bar_steps(Some(2), 22), (0, true));
        assert_eq!(context_bar_steps(Some(3), 22), (1, false));
        assert_eq!(context_bar_steps(Some(50), 22), (11, false));
        assert_eq!(context_bar_steps(Some(100), 22), (22, false));
    }

    #[test]
    fn explorer_lists_folders_before_files_and_expands_subfolders() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        fs::create_dir_all(dir.path().join("src/nested"))?;
        fs::write(dir.path().join("src/main.rs"), "fn main() {}")?;
        fs::write(dir.path().join("src/nested/mod.rs"), "")?;
        fs::write(dir.path().join("README.md"), "# hi")?;
        fs::write(dir.path().join(".env"), "SECRET=1")?;

        let mut expanded = BTreeSet::new();
        let top = scan_explorer(dir.path(), &expanded);
        assert_eq!(top.len(), 2);
        assert_eq!(top[0].rel_path, "src");
        assert!(top[0].is_dir && !top[0].expanded);
        assert_eq!(top[1].rel_path, "README.md");
        assert!(!top[1].is_dir);

        expanded.insert("src".into());
        let open = scan_explorer(dir.path(), &expanded);
        assert_eq!(
            open.iter()
                .map(|e| (e.rel_path.as_str(), e.depth, e.is_dir))
                .collect::<Vec<_>>(),
            vec![
                ("src", 0, true),
                ("src/nested", 1, true),
                ("src/main.rs", 1, false),
                ("README.md", 0, false),
            ]
        );
        Ok(())
    }

    #[test]
    fn rail_plan_auto_collapses_workspace_for_tasks_and_overflows_when_reexpanded() {
        let files: Vec<ExplorerEntry> = (0..12)
            .map(|i| ExplorerEntry {
                rel_path: format!("file_{i}.rs"),
                name: format!("file_{i}.rs"),
                depth: 0,
                is_dir: false,
                expanded: false,
            })
            .collect();
        let make_steps = |n: usize| -> Vec<StepSummary> {
            (0..n)
                .map(|i| StepSummary {
                    title: format!("Task step {i}"),
                    done: i == 0,
                    active: i == 1,
                    recheck: false,
                })
                .collect()
        };

        // 1. No tasks: Workspace stays expanded, no overflow.
        let empty = OverviewData {
            project: "release".into(),
            files: files.clone(),
            ..Default::default()
        };
        let p_empty = plan_rail(30, &empty, WorkspaceFold::Auto);
        assert!(!p_empty.workspace_collapsed);
        assert!(!p_empty.tasks_overflow);

        // 2. 12 tasks + large Workspace on 30-row terminal -> Auto collapses Workspace so all 12 fit right!
        let medium = OverviewData {
            project: "release".into(),
            steps: make_steps(12),
            files: files.clone(),
            ..Default::default()
        };
        let p_auto = plan_rail(30, &medium, WorkspaceFold::Auto);
        assert!(p_auto.workspace_collapsed);
        assert!(p_auto.tasks_dense);
        assert_eq!(p_auto.tasks_shown, 12);
        assert!(!p_auto.tasks_overflow);

        // 3. User manually restores Workspace -> Workspace gets space and Tasks overflow to chat!
        let p_manual = plan_rail(30, &medium, WorkspaceFold::ManualExpanded);
        assert!(!p_manual.workspace_collapsed);
        assert!(p_manual.tasks_overflow);
        assert!(p_manual.tasks_shown < 12);

        // 4. Huge task list (24 tasks) on 24-row terminal -> collapses Workspace AND still overflows to chat!
        let huge = OverviewData {
            project: "release".into(),
            steps: make_steps(24),
            files,
            ..Default::default()
        };
        let p_huge = plan_rail(24, &huge, WorkspaceFold::Auto);
        assert!(p_huge.workspace_collapsed);
        assert!(p_huge.tasks_overflow);
    }

    #[test]
    fn overview_renders_connected_mcp_section_when_open() {
        let data = OverviewData {
            project: "demo".into(),
            mcp: vec![
                McpOverviewItem {
                    name: "context-mode".into(),
                    running: true,
                    tools: 6,
                    pending: false,
                    error: false,
                },
                McpOverviewItem {
                    name: "colab-mcp".into(),
                    running: true,
                    tools: 4,
                    pending: false,
                    error: false,
                },
            ],
            mcp_open: true,
            ..Default::default()
        };
        let plan = plan_rail(30, &data, WorkspaceFold::Auto);
        let mut out = Vec::new();
        let mut hits = HitMap::default();
        let mut scroll_rows = Vec::new();
        draw_rail(
            &mut out,
            Rect::new(92, 0, 28, 30),
            &data,
            plan,
            Some(12),
            Some(1200),
            false,
            None,
            &mut hits,
            0,
            false,
            &mut scroll_rows,
        )
        .unwrap();
        let rendered = String::from_utf8_lossy(&out);
        assert!(rendered.contains("MCP"));
        assert!(rendered.contains("2/2"));
        assert!(rendered.contains("context-mode"));
        assert!(rendered.contains("colab-mcp"));
        assert!(hits.hit(95, 5).is_some());
    }
}
