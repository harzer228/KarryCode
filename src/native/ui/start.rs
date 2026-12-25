//! Focus Studio start screen rendered on empty chat tabs.
use super::{
    clip,
    input::{HitMap, HitTarget},
    layout::{Rect, StartLayout},
    motion, put_line,
    render::{self, Line, Style},
};
use crate::native::appearance::Appearance;
use std::{
    fs,
    io::{self, Read as _},
    path::{Path, PathBuf},
};
use unicode_width::UnicodeWidthStr;

const START_CHIP_BASE_ID: u64 = 1040;
const START_UPDATE_ID: u64 = 1044;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(in crate::native) struct StartInfo {
    pub plugins: Vec<String>,
    pub mcp_count: usize,
    pub skills_count: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct StartChip {
    pub id: u64,
    pub cmd: &'static str,
    pub short_label: String,
    pub full_label: String,
}

pub(super) struct HeroContext<'a> {
    pub layout: StartLayout,
    pub directory: &'a Path,
    pub branch: Option<&'a str>,
    pub info: &'a StartInfo,
    pub appearance: Option<&'a Appearance>,
    pub phase: u64,
    pub animate_logo: bool,
    pub planning: bool,
    pub diagnose: bool,
    pub recovery: bool,
    pub temporary: bool,
    pub available_update: Option<&'a str>,
    pub hovered_id: Option<u64>,
}

/// Reads the current git branch or short detached commit hash directly from `.git/HEAD`
/// (supporting worktree/submodule `.git` files) without spawning an external `git` process.
pub(super) fn detect_git_branch(dir: &Path) -> Option<String> {
    let mut current = Some(dir);
    for _ in 0..16 {
        let base = current?;
        let dot_git = base.join(".git");
        if let Ok(meta) = fs::symlink_metadata(&dot_git)
            && !crate::safe_files::is_link(&meta)
        {
            let head_path = if meta.is_dir() {
                dot_git.join("HEAD")
            } else if meta.is_file() {
                resolve_gitdir_head(base, &dot_git)?
            } else {
                return None;
            };
            return parse_head_file(&head_path);
        }
        current = base.parent();
    }
    None
}

fn resolve_gitdir_head(base: &Path, dot_git_file: &Path) -> Option<PathBuf> {
    let raw = read_capped(dot_git_file, 512)?;
    let line = raw.lines().next()?.trim();
    let target = line.strip_prefix("gitdir:")?.trim();
    if target.is_empty() {
        return None;
    }
    let path = Path::new(target);
    let resolved = if path.is_absolute() {
        path.to_path_buf()
    } else {
        base.join(path)
    };
    Some(resolved.join("HEAD"))
}

fn parse_head_file(head_path: &Path) -> Option<String> {
    let raw = read_capped(head_path, 256)?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let name = if let Some(rest) = trimmed.strip_prefix("ref:") {
        let reference = rest.trim();
        reference
            .strip_prefix("refs/heads/")
            .or_else(|| reference.rsplit('/').next())
            .unwrap_or(reference)
    } else if trimmed.len() >= 7 && trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        &trimmed[..7]
    } else {
        return None;
    };
    let clean: String = name
        .chars()
        .filter(|ch| !ch.is_control())
        .take(24)
        .collect();
    (!clean.is_empty()).then_some(clean)
}

fn read_capped(path: &Path, cap: u64) -> Option<String> {
    let meta = fs::symlink_metadata(path).ok()?;
    if !meta.is_file() || crate::safe_files::is_link(&meta) {
        return None;
    }
    let mut raw = Vec::new();
    fs::File::open(path)
        .ok()?
        .take(cap)
        .read_to_end(&mut raw)
        .ok()?;
    String::from_utf8(raw).ok()
}

pub(super) fn chips_for_width(width: usize, recovery: bool, planning: bool) -> Vec<StartChip> {
    let specs: Vec<(&'static str, &str)> = if recovery {
        vec![
            ("/help", tr!("Справка", "Help")),
            ("/theme", tr!("Тема", "Theme")),
            ("/status", tr!("Контекст", "Context")),
        ]
    } else if planning {
        vec![
            ("/plan cancel", tr!("Выйти из плана", "Exit plan")),
            ("/provider", tr!("Подключения", "Providers")),
            ("/sessions", tr!("Недавние", "Recent")),
            ("/status", tr!("Контекст", "Context")),
        ]
    } else {
        vec![
            ("/plan", tr!("План", "Plan")),
            ("/provider", tr!("Подключения", "Providers")),
            ("/plugins", tr!("Плагины", "Plugins")),
            ("/sessions", tr!("Недавние", "Recent")),
        ]
    };

    let all: Vec<StartChip> = specs
        .into_iter()
        .enumerate()
        .map(|(idx, (cmd, suffix))| StartChip {
            id: START_CHIP_BASE_ID + idx as u64,
            cmd,
            short_label: format!(" {cmd} "),
            full_label: format!(" {cmd} · {suffix} "),
        })
        .collect();

    let use_full = all
        .iter()
        .map(|c| c.full_label.width())
        .sum::<usize>()
        .saturating_add(all.len().saturating_sub(1))
        <= width;

    let mut out = Vec::new();
    let mut used = 0usize;
    for chip in all {
        let w = if use_full {
            chip.full_label.width()
        } else {
            chip.short_label.width()
        };
        let gap = usize::from(!out.is_empty());
        if used + gap + w > width {
            break;
        }
        used += gap + w;
        out.push(chip);
    }
    out
}

fn brand_line(ctx: &HeroContext<'_>) -> Line {
    let mut line = Line::new();
    line.push("Karry", Style::fg(render::FG).bold());
    line.push("Code", Style::fg(render::BRAND).bold());
    line.push(format!(" v{}", crate::RELEASE_VERSION), Style::dim());
    if ctx.recovery {
        line.push("  ", Style::plain());
        line.push(
            tr!(" Безопасный ", " Recovery "),
            Style::fg(render::WARN).with_bg(render::CHIP_BG).bold(),
        );
    } else if ctx.temporary {
        line.push("  ", Style::plain());
        line.push(
            tr!(" Временный ", " Temporary "),
            Style::fg(render::WARN).with_bg(render::CHIP_BG).bold(),
        );
    } else if ctx.planning {
        line.push("  ", Style::plain());
        line.push(
            tr!(" План ", " Plan "),
            Style::brand().with_bg(render::CHIP_BG).bold(),
        );
    } else if ctx.diagnose {
        line.push("  ", Style::plain());
        line.push(
            tr!(" Диагностика ", " Diagnose "),
            Style::brand().with_bg(render::CHIP_BG).bold(),
        );
    }
    line
}

fn workspace_line(directory: &Path, branch: Option<&str>, max_w: usize) -> Line {
    let mut line = Line::new();
    let folder = directory
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| !name.is_empty())
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| crate::folders::display(directory));
    line.push(clip(&folder, max_w.min(28)), Style::fg(render::FG).bold());
    if let Some(branch) = branch {
        let branch_part = format!(" ⎇ {branch}");
        if line.width() + branch_part.width() <= max_w {
            line.push(branch_part, Style::fg(render::ADD));
        }
    }
    let full_path = crate::folders::display(directory);
    let remaining = max_w.saturating_sub(line.width());
    if remaining >= 16 && full_path != folder {
        let tail = render::tail(&full_path, remaining.saturating_sub(3));
        if !tail.is_empty() && tail != folder {
            line.push(" · ", Style::dim());
            line.push(tail, Style::dim());
        }
    }
    line
}

fn environment_line(info: &StartInfo, recovery: bool, max_w: usize) -> Line {
    let mut line = Line::new();
    if recovery {
        line.push("● ", Style::fg(render::WARN));
        line.push(
            clip(
                tr!(
                    "Безопасный запуск · плагины и MCP выключены",
                    "Recovery mode · plugins and MCP disabled"
                ),
                max_w.saturating_sub(2),
            ),
            Style::dim(),
        );
        return line;
    }

    line.push("● ", Style::fg(render::ADD));
    let mut parts: Vec<String> = Vec::new();
    match info.plugins.as_slice() {
        [] => {}
        [single] => parts.push(single.clone()),
        many => parts.push(trf!("{} плагин(а)", "{} plugins", many.len())),
    }
    if info.mcp_count > 0 {
        parts.push(format!("{} MCP", info.mcp_count));
    }
    if parts.is_empty() && info.skills_count > 0 {
        parts.push(trf!("{} скилл(ов)", "{} skills", info.skills_count));
    }
    parts.push(tr!("песочница активна", "sandbox ready").to_owned());
    let summary = parts.join(" · ");
    line.push(clip(&summary, max_w.saturating_sub(2)), Style::dim());
    line
}

fn update_notice_line(version: &str, max_w: usize, hovered: bool) -> Option<(Line, usize)> {
    let full = trf!(
        "↑ Доступно обновление {version} · /update",
        "↑ Update {version} available · /update"
    );
    let compact = trf!(
        "↑ Обновление {version} · /update",
        "↑ Update {version} · /update"
    );
    let short = format!("↑ {version} · /update");
    let text = if full.width() <= max_w {
        full
    } else if compact.width() <= max_w {
        compact
    } else if short.width() <= max_w {
        short
    } else if "↑ /update".width() <= max_w {
        "↑ /update".to_owned()
    } else {
        return None;
    };
    let w = text.width();
    let style = if hovered {
        Style::fg(render::BG).with_bg(render::WARN).bold()
    } else {
        Style::fg(render::WARN).bold()
    };
    Some((Line::of(text, style), w))
}

/// Draws the Focus Studio hero block above the centered composer.
/// Returns `Some((x, y))` for `logo_rect` when the built-in half-block `K—` mark was drawn.
pub(super) fn draw_hero(
    out: &mut Vec<u8>,
    ctx: &HeroContext<'_>,
    hits: &mut HitMap,
) -> io::Result<Option<(usize, usize)>> {
    let x = usize::from(ctx.layout.hero.x);
    let y = usize::from(ctx.layout.hero.y);
    let w = usize::from(ctx.layout.hero.w);
    let update_hovered = ctx.hovered_id == Some(START_UPDATE_ID);

    if ctx.layout.compact_hero {
        let mut top_line = brand_line(ctx);
        if let Some(version) = ctx.available_update {
            let remaining = w.saturating_sub(top_line.width() + 2);
            if let Some((badge, bw)) = update_notice_line(version, remaining, update_hovered) {
                top_line.push("  ", Style::plain());
                let badge_x = x + top_line.width();
                top_line.extend(badge);
                hits.push(
                    Rect::new(badge_x as u16, y as u16, bw as u16, 1),
                    START_UPDATE_ID,
                    HitTarget::StartAction("/update"),
                );
            }
        }
        put_line(out, x, y, &top_line, w)?;
        put_line(
            out,
            x,
            y + 1,
            &workspace_line(ctx.directory, ctx.branch, w),
            w,
        )?;
        put_line(
            out,
            x,
            y + 2,
            &environment_line(ctx.info, ctx.recovery, w),
            w,
        )?;
        return Ok(None);
    }

    let custom_logo = ctx
        .appearance
        .map(|appearance| &appearance.layout().logo)
        .filter(|rows| !rows.is_empty());
    let (mark_lines, logo_rect) = if let Some(rows) = custom_logo {
        let lines = (0..8)
            .map(|i| Line::of(rows.get(i).map_or("", String::as_str), Style::brand()))
            .collect();
        (lines, None)
    } else {
        let active = ctx.animate_logo && motion::logo_shimmer_active(ctx.phase);
        (render::logo_at(active.then_some(ctx.phase)), Some((x, y)))
    };

    let info_x = x + 19;
    let info_w = w.saturating_sub(19);
    let brand = brand_line(ctx);
    let workspace = workspace_line(ctx.directory, ctx.branch, info_w);
    let env = environment_line(ctx.info, ctx.recovery, info_w);
    let update_badge = ctx
        .available_update
        .and_then(|ver| update_notice_line(ver, info_w, update_hovered));

    for (row, mark_line) in mark_lines.iter().enumerate() {
        put_line(out, x, y + row, mark_line, 16)?;
        if info_w > 0 {
            match row {
                2 => put_line(out, info_x, y + row, &brand, info_w)?,
                3 => put_line(out, info_x, y + row, &workspace, info_w)?,
                4 => put_line(out, info_x, y + row, &env, info_w)?,
                5 => {
                    if let Some((badge, bw)) = &update_badge {
                        put_line(out, info_x, y + row, badge, info_w)?;
                        hits.push(
                            Rect::new(info_x as u16, (y + row) as u16, *bw as u16, 1),
                            START_UPDATE_ID,
                            HitTarget::StartAction("/update"),
                        );
                    }
                }
                _ => {}
            }
        }
    }
    Ok(logo_rect)
}

/// Draws the single quick-action chip bar directly below the centered composer.
pub(super) fn draw_chips(
    out: &mut Vec<u8>,
    rect: Rect,
    chips_y: u16,
    recovery: bool,
    planning: bool,
    hovered_id: Option<u64>,
    hits: &mut HitMap,
) -> io::Result<()> {
    let base_x = usize::from(rect.x);
    let max_w = usize::from(rect.w);
    let y = usize::from(chips_y);
    let chips = chips_for_width(max_w, recovery, planning);
    if chips.is_empty() {
        return Ok(());
    }
    let use_full = chips
        .iter()
        .map(|c| c.full_label.width())
        .sum::<usize>()
        .saturating_add(chips.len().saturating_sub(1))
        <= max_w;

    let mut cur_x = base_x;
    for (idx, chip) in chips.iter().enumerate() {
        if idx > 0 {
            cur_x += 1;
        }
        let text = if use_full {
            &chip.full_label
        } else {
            &chip.short_label
        };
        let chip_w = text.width();
        if cur_x.saturating_sub(base_x) + chip_w > max_w {
            break;
        }
        let hovered = hovered_id == Some(chip.id);
        let line = if hovered {
            Line::of(
                text.clone(),
                Style::fg(render::BG).with_bg(render::BRAND).bold(),
            )
        } else if let Some((cmd_part, rest)) = text.split_once(" · ") {
            let mut l = Line::new();
            l.push(cmd_part, Style::brand().with_bg(render::SURFACE));
            l.push(" · ", Style::dim().with_bg(render::SURFACE));
            l.push(rest, Style::fg(render::FG).with_bg(render::SURFACE));
            l
        } else {
            Line::of(text.clone(), Style::brand().with_bg(render::SURFACE))
        };
        put_line(out, cur_x, y, &line, chip_w)?;
        hits.push(
            Rect::new(cur_x as u16, chips_y, chip_w as u16, 1),
            chip.id,
            HitTarget::StartAction(chip.cmd),
        );
        cur_x += chip_w;
    }

    let hint = tr!("Enter отправить · @ файл", "Enter send · @ file");
    let used = cur_x.saturating_sub(base_x);
    let hint_w = hint.width();
    if used + 2 + hint_w <= max_w {
        let hint_x = base_x + max_w - hint_w;
        put_line(out, hint_x, y, &Line::of(hint, Style::dim()), hint_w)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detect_git_branch_handles_normal_detached_worktree_and_non_git() {
        let tmp = tempfile::tempdir().unwrap();
        assert_eq!(detect_git_branch(tmp.path()), None);

        // Normal .git/HEAD branch
        let repo = tmp.path().join("repo");
        let nested = repo.join("src/nested");
        fs::create_dir_all(repo.join(".git")).unwrap();
        fs::create_dir_all(&nested).unwrap();
        fs::write(repo.join(".git/HEAD"), "ref: refs/heads/feature/start-ui\n").unwrap();
        assert_eq!(
            detect_git_branch(&nested).as_deref(),
            Some("feature/start-ui")
        );

        // Detached HEAD returns 7-char hash
        fs::write(
            repo.join(".git/HEAD"),
            "0123456789abcdef0123456789abcdef01234567\n",
        )
        .unwrap();
        assert_eq!(detect_git_branch(&nested).as_deref(), Some("0123456"));

        // Worktree .git file pointing to separate gitdir
        let wt = tmp.path().join("wt");
        let gitdir = tmp.path().join("gitdir");
        fs::create_dir_all(&wt).unwrap();
        fs::create_dir_all(&gitdir).unwrap();
        fs::write(wt.join(".git"), "gitdir: ../gitdir\n").unwrap();
        fs::write(gitdir.join("HEAD"), "ref: refs/heads/release\n").unwrap();
        assert_eq!(detect_git_branch(&wt).as_deref(), Some("release"));
    }

    #[test]
    fn chips_adapt_to_width_recovery_and_plan_modes() {
        let wide = chips_for_width(88, false, false);
        assert_eq!(wide.len(), 4);
        assert_eq!(wide[0].cmd, "/plan");

        let medium = chips_for_width(50, false, false);
        assert_eq!(medium.len(), 4);

        let rec = chips_for_width(88, true, false);
        assert!(
            rec.iter()
                .all(|c| matches!(c.cmd, "/help" | "/theme" | "/status"))
        );

        let plan = chips_for_width(88, false, true);
        assert_eq!(plan[0].cmd, "/plan cancel");
        assert!(plan.iter().all(|c| c.cmd != "/plugins"));
    }
}
