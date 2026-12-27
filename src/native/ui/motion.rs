//! Pure deterministic TUI animation primitives and color interpolation.
//!
//! All functions here are independent of terminal I/O and clocks so they can be
//! tested deterministically and degrade gracefully on `< 256`-color terminals.

use super::{
    render::{Line, Style},
    theme::{self, ColorDepth, Palette},
};
use crossterm::style::Color;
use std::{
    f32::consts::{PI, TAU},
    time::Duration,
};
use unicode_segmentation::UnicodeSegmentation;

/// Tick cadence for the idle header logo gleam (~90 ms per phase step).
pub(super) const LOGO_TICK_MS: u128 = 90;
/// Active sweep duration: 11 ticks (~1.0 s).
const LOGO_ACTIVE_TICKS: u64 = 11;
/// Full cycle length: 47 ticks (~4.23 s = ~1.0 s sweep + ~3.2 s calm pause).
const LOGO_CYCLE_TICKS: u64 = 47;

/// Active task spinner frames (all 1-column display width).
const TASK_FRAMES: [&str; 4] = ["◐", "◓", "◑", "◒"];

/// Extracts RGB channels from a `Color::Rgb`, returning `None` for ANSI colors.
pub(super) fn rgb_of(color: Color) -> Option<[f32; 3]> {
    match color {
        Color::Rgb { r, g, b } => Some([f32::from(r), f32::from(g), f32::from(b)]),
        _ => None,
    }
}

/// Linearly interpolates between two colors (`t` is clamped to `[0.0, 1.0]`).
pub(super) fn lerp_color(from: Color, to: Color, t: f32) -> Color {
    let t = if t.is_nan() { 0.0 } else { t.clamp(0.0, 1.0) };
    match (rgb_of(from), rgb_of(to)) {
        (Some(a), Some(b)) => Color::Rgb {
            r: (a[0] + (b[0] - a[0]) * t).round().clamp(0.0, 255.0) as u8,
            g: (a[1] + (b[1] - a[1]) * t).round().clamp(0.0, 255.0) as u8,
            b: (a[2] + (b[2] - a[2]) * t).round().clamp(0.0, 255.0) as u8,
        },
        _ => {
            if t >= 0.5 {
                to
            } else {
                from
            }
        }
    }
}

/// Smooth cosine pulse in `[0.0, 1.0]` with period `period`.
pub(super) fn smooth_pulse(phase: u64, period: u64) -> f32 {
    if period <= 1 {
        return 0.0;
    }
    let frac = (phase % period) as f32 / period as f32;
    0.5 - 0.5 * (frac * TAU).cos()
}

/// Returns whether environment flags request disabling terminal animations.
pub(super) fn env_disables_animations() -> bool {
    let no_color = std::env::var("NO_COLOR").ok();
    let reduced = std::env::var("REDUCED_MOTION").ok();
    let no_anim = std::env::var("KARRYCODE_NO_ANIMATION").ok();
    env_flag_disables(no_color.as_deref(), reduced.as_deref(), no_anim.as_deref())
}

fn env_flag_disables(no_color: Option<&str>, reduced: Option<&str>, no_anim: Option<&str>) -> bool {
    let truthy = |val: Option<&str>| {
        val.map(str::trim)
            .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"))
    };
    no_color.is_some_and(|v| !v.is_empty()) || truthy(reduced) || truthy(no_anim)
}

/// Returns a subtle highlight peak color derived from the active theme palette.
pub(super) fn shimmer_peak(p: &Palette) -> Color {
    lerp_color(p.focus, p.input_fg, 0.72)
}

/// Breathing foreground style between `base` and `peak`, degrading gracefully on `< 256` colors.
pub(super) fn breathing_style(
    phase: u64,
    period: u64,
    base: Color,
    peak: Color,
    bg: Option<Color>,
    bold: bool,
) -> Style {
    breathing_style_with_depth(
        phase,
        period,
        base,
        peak,
        bg,
        bold,
        theme::detect_color_depth(),
    )
}

fn breathing_style_with_depth(
    phase: u64,
    period: u64,
    base: Color,
    peak: Color,
    bg: Option<Color>,
    bold: bool,
    depth: ColorDepth,
) -> Style {
    if depth == ColorDepth::Ansi16 {
        let mut style = Style::brand();
        if let Some(bg) = bg {
            style = style.with_bg(bg);
        }
        return if bold { style.bold() } else { style };
    }
    let t = smooth_pulse(phase, period);
    Style {
        fg: Some(lerp_color(base, peak, t)),
        bg,
        bold: bold || t > 0.7,
        literal_colors: true,
        ..Style::plain()
    }
}

/// Renders `text` with a soft moving shimmer band (~5 graphemes wide).
pub(super) fn shimmer_text(
    text: &str,
    phase: u64,
    base: Color,
    peak: Color,
    bold_peak: bool,
) -> Line {
    shimmer_text_with_depth(
        text,
        phase,
        base,
        peak,
        bold_peak,
        theme::detect_color_depth(),
    )
}

fn shimmer_text_with_depth(
    text: &str,
    phase: u64,
    base: Color,
    peak: Color,
    bold_peak: bool,
    depth: ColorDepth,
) -> Line {
    let graphemes: Vec<&str> = text.graphemes(true).collect();
    if graphemes.is_empty() {
        return Line::new();
    }
    let count = graphemes.len();
    let cycle = (count + 10) as u64;
    let center = (phase % cycle) as f32 - 3.0;
    let mut line = Line::new();
    if depth == ColorDepth::Ansi16 {
        for (idx, g) in graphemes.iter().enumerate() {
            let dist = (idx as f32 - center).abs();
            let style = if bold_peak && dist <= 1.5 {
                Style::brand().bold()
            } else {
                Style::brand()
            };
            line.push(*g, style);
        }
        return line;
    }
    let radius = 3.0f32;
    for (idx, g) in graphemes.iter().enumerate() {
        let dist = (idx as f32 - center).abs();
        let k = if dist < radius {
            0.5 * (1.0 + (dist / radius * PI).cos())
        } else {
            0.0
        };
        let color = lerp_color(base, peak, k);
        let style = Style {
            fg: Some(color),
            bold: bold_peak && k > 0.65,
            literal_colors: true,
            ..Style::plain()
        };
        line.push(*g, style);
    }
    line
}

/// Indeterminate sliding highlight bar (`───╺━━━╸───`) for modal wait dialogs.
pub(super) fn progress_bar(width: usize, phase: u64, p: &Palette) -> Line {
    progress_bar_with_depth(width, phase, p, theme::detect_color_depth())
}

fn progress_bar_with_depth(width: usize, phase: u64, p: &Palette, depth: ColorDepth) -> Line {
    if width == 0 {
        return Line::new();
    }
    let peak = shimmer_peak(p);
    if width <= 3 {
        let style = breathing_style_with_depth(phase, 14, p.focus, peak, None, true, depth);
        return Line::of("━".repeat(width), style);
    }
    let travel = width - 1;
    let period = (travel * 2) as u64;
    let step = (phase % period) as usize;
    let head = if step <= travel {
        step as f32
    } else {
        (period as usize - step) as f32
    };
    let radius = (width as f32 * 0.18).clamp(2.2, 4.8);
    let track_style = if depth == ColorDepth::Ansi16 {
        Style::dim()
    } else {
        Style {
            fg: Some(p.border),
            literal_colors: true,
            ..Style::plain()
        }
    };
    let mut line = Line::new();
    for i in 0..width {
        let pos = i as f32;
        let dist = (pos - head).abs();
        if dist <= radius {
            let k = 0.5 * (1.0 + (dist / radius * PI).cos());
            let glyph = if k > 0.42 {
                "━"
            } else if pos < head {
                "╺"
            } else {
                "╸"
            };
            let style = if depth == ColorDepth::Ansi16 {
                if k > 0.55 {
                    Style::brand().bold()
                } else {
                    Style::brand()
                }
            } else {
                let color = if k > 0.55 {
                    lerp_color(p.focus, peak, (k - 0.55) / 0.45)
                } else {
                    lerp_color(p.border, p.focus, k / 0.55)
                };
                Style {
                    fg: Some(color),
                    bold: k > 0.78,
                    literal_colors: true,
                    ..Style::plain()
                }
            };
            line.push(glyph, style);
        } else {
            line.push("─", track_style);
        }
    }
    line
}

/// Pulsing spinner glyph and color for an `in_progress` step in Overview.
pub(super) fn task_spinner(phase: u64, p: &Palette) -> (&'static str, Color) {
    task_spinner_with_depth(phase, p, theme::detect_color_depth())
}

fn task_spinner_with_depth(phase: u64, p: &Palette, depth: ColorDepth) -> (&'static str, Color) {
    let glyph = TASK_FRAMES[(phase as usize) % TASK_FRAMES.len()];
    let color = if depth == ColorDepth::Ansi16 {
        super::render::BRAND
    } else {
        let t = smooth_pulse(phase, 12);
        lerp_color(p.focus, shimmer_peak(p), t * 0.85)
    };
    (glyph, color)
}

/// Diagonal gleam intensity in `[0.0, 1.0]` for the 16x16 half-block logo mark.
/// Sweeps for ~1.0 s once every ~4.2 s so idle screens stay calm.
pub(super) fn logo_shimmer_factor(col: usize, row: usize, phase: u64) -> f32 {
    logo_shimmer_factor_for(col, row, 16, phase)
}

/// Diagonal gleam intensity in `[0.0, 1.0]` for a square half-block logo of `size × size` pixels.
pub(super) fn logo_shimmer_factor_for(col: usize, row: usize, size: usize, phase: u64) -> f32 {
    let step = phase % LOGO_CYCLE_TICKS;
    if step >= LOGO_ACTIVE_TICKS || size == 0 {
        return 0.0;
    }
    let progress = step as f32 / (LOGO_ACTIVE_TICKS - 1) as f32;
    let front = -4.0 + progress * 38.0;
    let scale = 16.0 / size as f32;
    let diag = (col as f32 + row as f32) * scale;
    let band = 4.8f32;
    let dist = (diag - front).abs();
    if dist >= band {
        return 0.0;
    }
    0.5 * (1.0 + (dist / band * PI).cos())
}

pub(super) fn logo_shimmer_active(phase: u64) -> bool {
    (phase % LOGO_CYCLE_TICKS) < LOGO_ACTIVE_TICKS
}

pub(super) fn logo_poll_interval(phase: u64) -> Duration {
    if logo_shimmer_active(phase) {
        Duration::from_millis(LOGO_TICK_MS as u64)
    } else {
        Duration::from_millis(280)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::native::ui::theme::Theme;
    use unicode_width::UnicodeWidthStr;

    #[test]
    fn color_interpolation_and_pulse_stay_in_bounds() {
        let a = Color::Rgb {
            r: 20,
            g: 40,
            b: 60,
        };
        let b = Color::Rgb {
            r: 220,
            g: 240,
            b: 255,
        };
        assert_eq!(lerp_color(a, b, 0.0), a);
        assert_eq!(lerp_color(a, b, 1.0), b);
        assert_eq!(lerp_color(a, b, -5.0), a);
        assert_eq!(lerp_color(a, b, 5.0), b);
        assert_eq!(lerp_color(a, b, f32::NAN), a);
        assert_eq!(
            lerp_color(a, b, 0.5),
            Color::Rgb {
                r: 120,
                g: 140,
                b: 158,
            }
        );
        assert_eq!(rgb_of(Color::AnsiValue(12)), None);
        assert_eq!(lerp_color(Color::Cyan, Color::White, 0.25), Color::Cyan);
        assert_eq!(lerp_color(Color::Cyan, Color::White, 0.75), Color::White);

        assert_eq!(smooth_pulse(0, 0), 0.0);
        assert_eq!(smooth_pulse(0, 1), 0.0);
        for phase in 0..40 {
            let v = smooth_pulse(phase, 16);
            assert!((0.0..=1.0).contains(&v));
        }
        assert!(smooth_pulse(0, 16) < 0.01);
        assert!(smooth_pulse(8, 16) > 0.99);
    }

    #[test]
    fn shimmer_text_preserves_utf8_cyrillic_and_degrades_on_ansi16() {
        let p = Theme::Neutral.palette();
        let peak = shimmer_peak(&p);
        for text in ["", "Думаю…", "Thinking…", "Пишу код · Яе\u{301}界"] {
            for depth in [
                ColorDepth::TrueColor,
                ColorDepth::Ansi256,
                ColorDepth::Ansi16,
            ] {
                let line0 = shimmer_text_with_depth(text, 0, p.focus, peak, true, depth);
                let line5 = shimmer_text_with_depth(text, 5, p.focus, peak, true, depth);
                assert_eq!(line0.plain_text(), text);
                assert_eq!(line5.plain_text(), text);
                assert_eq!(line0.width(), text.width());
                if depth == ColorDepth::Ansi16 {
                    assert!(line5.spans().iter().all(|s| !s.style.literal_colors));
                }
            }
        }
        // Determinism check
        let a = shimmer_text_with_depth("Думаю…", 6, p.focus, peak, true, ColorDepth::TrueColor);
        let b = shimmer_text_with_depth("Думаю…", 6, p.focus, peak, true, ColorDepth::TrueColor);
        assert!(a == b);
    }

    #[test]
    fn progress_bar_handles_widths_zero_to_two_hundred_without_panic() {
        let p = Theme::Sage.palette();
        for width in 0..=200 {
            for depth in [ColorDepth::TrueColor, ColorDepth::Ansi16] {
                let bar = progress_bar_with_depth(width, width as u64 + 7, &p, depth);
                assert_eq!(bar.width(), width);
                assert!(
                    bar.plain_text()
                        .chars()
                        .all(|c| matches!(c, '─' | '╺' | '━' | '╸'))
                );
            }
        }
        let f0 = progress_bar_with_depth(24, 0, &p, ColorDepth::TrueColor);
        let f6 = progress_bar_with_depth(24, 6, &p, ColorDepth::TrueColor);
        assert!(f0 != f6);
    }

    #[test]
    fn task_spinner_and_logo_shimmer_follow_expected_cycles() {
        let p = Theme::Midnight.palette();
        for phase in 0..16 {
            let (glyph, _color) = task_spinner_with_depth(phase, &p, ColorDepth::TrueColor);
            assert_eq!(glyph.width(), 1);
        }
        // Logo shimmer sweeps during active window and rests at 0.0 during pause.
        let mut saw_peak = false;
        for step in 0..LOGO_ACTIVE_TICKS {
            for row in 0..16 {
                for col in 0..16 {
                    let f = logo_shimmer_factor(col, row, step);
                    assert!((0.0..=1.0).contains(&f));
                    if f > 0.9 {
                        saw_peak = true;
                    }
                }
            }
        }
        assert!(saw_peak);
        assert!(logo_shimmer_active(0));
        assert!(!logo_shimmer_active(LOGO_ACTIVE_TICKS));
        for step in LOGO_ACTIVE_TICKS..LOGO_CYCLE_TICKS {
            assert_eq!(logo_shimmer_factor(8, 8, step), 0.0);
        }
        assert_eq!(
            logo_shimmer_factor(8, 8, 3),
            logo_shimmer_factor(8, 8, 3 + LOGO_CYCLE_TICKS)
        );
    }

    #[test]
    fn env_flags_disable_animations_safely() {
        assert!(!env_flag_disables(None, None, None));
        assert!(!env_flag_disables(Some(""), Some("0"), Some("false")));
        assert!(env_flag_disables(Some("1"), None, None));
        assert!(env_flag_disables(Some("anything"), None, None));
        assert!(env_flag_disables(None, Some("1"), None));
        assert!(env_flag_disables(None, Some("true"), None));
        assert!(env_flag_disables(None, None, Some("1")));
        assert!(env_flag_disables(None, None, Some("TRUE")));
    }
}
