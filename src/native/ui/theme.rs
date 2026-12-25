use super::render::{self, Style};
use anyhow::Result;
use crossterm::style::Color;
use serde::{Deserialize, Serialize};
use std::{cell::Cell, fs, io::Read, path::Path, sync::OnceLock};

#[derive(Clone, Copy, Default, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(in crate::native) enum Theme {
    #[default]
    Neutral,
    Sage,
    ClaudeInspired,
    Midnight,
    HighContrast,
    CatppuccinMocha,
    Cappuccino,
    Everforest,
    TokyoNight,
    Dracula,
    Gruvbox,
    Nord,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::native) enum ColorDepth {
    TrueColor,
    Ansi256,
    Ansi16,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::native) struct Palette {
    pub bg: Color,
    pub surface: Color,
    pub fg: Color,
    pub dim: Color,
    pub focus: Color,
    pub border: Color,
    pub input_bg: Color,
    pub input_fg: Color,
    pub settings_bg: Color,
    pub divider: Color,
    pub chip_bg: Color,
    pub code_bg: Color,
    pub code_fg: Color,
    pub warn: Color,
    pub add: Color,
    pub del: Color,
}

thread_local! {
    static CURRENT: Cell<Theme> = const { Cell::new(Theme::Neutral) };
    static OVERLAY: Cell<[Option<Color>; 7]> = const { Cell::new([None; 7]) };
}

const ROLES: [Color; 7] = [
    render::BRAND,
    render::FG,
    render::DIM,
    render::LINE,
    render::CODE,
    render::CODEFG,
    render::WARN,
];

const fn rgb(hex: u32) -> Color {
    Color::Rgb {
        r: ((hex >> 16) & 0xff) as u8,
        g: ((hex >> 8) & 0xff) as u8,
        b: (hex & 0xff) as u8,
    }
}

pub(in crate::native) fn detect_color_depth() -> ColorDepth {
    static DEPTH: OnceLock<ColorDepth> = OnceLock::new();
    *DEPTH.get_or_init(|| {
        if let Ok(ct) = std::env::var("COLORTERM") {
            let ct = ct.to_ascii_lowercase();
            if ct.contains("truecolor") || ct.contains("24bit") {
                return ColorDepth::TrueColor;
            }
        }
        if let Ok(term) = std::env::var("TERM") {
            let term = term.to_ascii_lowercase();
            if term == "dumb" || term == "linux" || term.starts_with("vt10") {
                return ColorDepth::Ansi16;
            }
            if term.contains("direct") || term.contains("kitty") || term.contains("wezterm") {
                return ColorDepth::TrueColor;
            }
            if term.contains("256color") {
                return ColorDepth::Ansi256;
            }
        }
        if cfg!(windows) {
            ColorDepth::TrueColor
        } else {
            ColorDepth::Ansi256
        }
    })
}

pub(in crate::native) fn quantize(color: Color, depth: ColorDepth) -> Color {
    let Color::Rgb { r, g, b } = color else {
        return color;
    };
    match depth {
        ColorDepth::TrueColor => color,
        ColorDepth::Ansi256 => {
            if r.abs_diff(g) <= 8 && g.abs_diff(b) <= 8 && r.abs_diff(b) <= 8 {
                let gray = (u16::from(r) + u16::from(g) + u16::from(b)) / 3;
                if gray < 8 {
                    return Color::AnsiValue(16);
                }
                if gray > 248 {
                    return Color::AnsiValue(231);
                }
                let idx = (((gray - 8) * 24) / 247).min(23) as u8;
                return Color::AnsiValue(232 + idx);
            }
            let level = |v: u8| -> u8 { ((u16::from(v) * 5 + 127) / 255).min(5) as u8 };
            let idx = 16 + 36 * level(r) + 6 * level(g) + level(b);
            Color::AnsiValue(idx)
        }
        ColorDepth::Ansi16 => {
            let max = r.max(g).max(b);
            let min = r.min(g).min(b);
            let chroma = max - min;
            if chroma < 28 {
                return match max {
                    0..=48 => Color::Black,
                    49..=120 => Color::DarkGrey,
                    121..=200 => Color::Grey,
                    _ => Color::White,
                };
            }
            let bright = max > 170;
            if r >= g && r >= b {
                if g > 130 && b < 140 {
                    if bright {
                        Color::Yellow
                    } else {
                        Color::DarkYellow
                    }
                } else if b > 140 {
                    if bright {
                        Color::Magenta
                    } else {
                        Color::DarkMagenta
                    }
                } else if bright {
                    Color::Red
                } else {
                    Color::DarkRed
                }
            } else if g >= r && g >= b {
                if b > 150 {
                    if bright { Color::Cyan } else { Color::DarkCyan }
                } else if bright {
                    Color::Green
                } else {
                    Color::DarkGreen
                }
            } else if bright {
                Color::Blue
            } else {
                Color::DarkBlue
            }
        }
    }
}

#[derive(Serialize, Deserialize)]
struct SavedTheme {
    version: u8,
    theme: Theme,
}

impl Theme {
    pub(in crate::native) const ALL: [Self; 12] = [
        Self::Neutral,
        Self::Sage,
        Self::ClaudeInspired,
        Self::Midnight,
        Self::HighContrast,
        Self::CatppuccinMocha,
        Self::Cappuccino,
        Self::Everforest,
        Self::TokyoNight,
        Self::Dracula,
        Self::Gruvbox,
        Self::Nord,
    ];

    pub(in crate::native) fn label(self) -> &'static str {
        match self {
            Self::Neutral => tr!("Нейтральная", "Neutral"),
            Self::Sage => "KarryCode Sage",
            Self::ClaudeInspired => tr!("В стиле Claude Code", "Claude Code Inspired"),
            Self::Midnight => "Midnight",
            Self::HighContrast => tr!("Высокий контраст", "High Contrast"),
            Self::CatppuccinMocha => "Catppuccin Mocha",
            Self::Cappuccino => tr!("Капучино", "Cappuccino"),
            Self::Everforest => "Everforest",
            Self::TokyoNight => "Tokyo Night",
            Self::Dracula => "Dracula",
            Self::Gruvbox => "Gruvbox",
            Self::Nord => "Nord",
        }
    }

    pub(in crate::native) const fn palette(self) -> Palette {
        match self {
            Self::Neutral => Palette {
                bg: rgb(0x141619),
                surface: rgb(0x1D2025),
                fg: rgb(0xE1E5EB),
                dim: rgb(0xA3ACB9),
                focus: rgb(0xAFCCF7),
                border: rgb(0x71869F),
                input_bg: rgb(0x181C21),
                input_fg: rgb(0xF2F5FA),
                settings_bg: rgb(0x20262E),
                divider: rgb(0x343F4E),
                chip_bg: rgb(0x2C3643),
                code_bg: rgb(0x1D2025),
                code_fg: rgb(0xD6DEEB),
                warn: rgb(0xEFACAC),
                add: rgb(0x99D1BD),
                del: rgb(0xC4B8DD),
            },
            Self::Sage => Palette {
                bg: rgb(0x131715),
                surface: rgb(0x1B221F),
                fg: rgb(0xECF0EA),
                dim: rgb(0x7C8A82),
                focus: rgb(0xB5D6B2),
                border: rgb(0x4A5E50),
                input_bg: rgb(0x171D1A),
                input_fg: rgb(0xF2F7F0),
                settings_bg: rgb(0x1E2622),
                divider: rgb(0x314037),
                chip_bg: rgb(0x28352D),
                code_bg: rgb(0x1E2524),
                code_fg: rgb(0xC8D6CC),
                warn: rgb(0xD6A878),
                add: rgb(0x8ED3B4),
                del: rgb(0xD4A1BE),
            },
            Self::ClaudeInspired => Palette {
                bg: rgb(0x191514),
                surface: rgb(0x251F1D),
                fg: rgb(0xEFE8DF),
                dim: rgb(0xB4A39A),
                focus: rgb(0xD97757),
                border: rgb(0x896254),
                input_bg: rgb(0x1F1A18),
                input_fg: rgb(0xFAF4EC),
                settings_bg: rgb(0x292220),
                divider: rgb(0x453530),
                chip_bg: rgb(0x382B27),
                code_bg: rgb(0x2B2321),
                code_fg: rgb(0xE5C4B5),
                warn: rgb(0xFFBD80),
                add: rgb(0x9ED1A8),
                del: rgb(0xE39B9B),
            },
            Self::Midnight => Palette {
                bg: rgb(0x111622),
                surface: rgb(0x1A2233),
                fg: rgb(0xE4EBF8),
                dim: rgb(0xA3B4D2),
                focus: rgb(0x8FBCFF),
                border: rgb(0x64799E),
                input_bg: rgb(0x151C2B),
                input_fg: rgb(0xF0F5FF),
                settings_bg: rgb(0x1E283B),
                divider: rgb(0x31415E),
                chip_bg: rgb(0x283650),
                code_bg: rgb(0x202A3D),
                code_fg: rgb(0xCCDBF5),
                warn: rgb(0xFFD897),
                add: rgb(0x8ED3B4),
                del: rgb(0xD4A1BE),
            },
            Self::HighContrast => Palette {
                bg: rgb(0x000000),
                surface: rgb(0x141414),
                fg: rgb(0xF2F2F2),
                dim: rgb(0xC5C5C5),
                focus: rgb(0xFFFFFF),
                border: rgb(0x969696),
                input_bg: rgb(0x0B0B0B),
                input_fg: rgb(0xFFFFFF),
                settings_bg: rgb(0x1A1A1A),
                divider: rgb(0x525252),
                chip_bg: rgb(0x2A2A2A),
                code_bg: rgb(0x262626),
                code_fg: rgb(0xFFFFFF),
                warn: rgb(0xFFE191),
                add: rgb(0x80FF9E),
                del: rgb(0xFF8FB8),
            },
            Self::CatppuccinMocha => Palette {
                bg: rgb(0x1E1E2E),
                surface: rgb(0x26263A),
                fg: rgb(0xCDD6F4),
                dim: rgb(0xA6ADC8),
                focus: rgb(0xCBA6F7),
                border: rgb(0x7F849C),
                input_bg: rgb(0x181825),
                input_fg: rgb(0xE4EAFF),
                settings_bg: rgb(0x29293D),
                divider: rgb(0x45475A),
                chip_bg: rgb(0x313244),
                code_bg: rgb(0x242436),
                code_fg: rgb(0xB4BEFE),
                warn: rgb(0xFAB387),
                add: rgb(0xA6E3A1),
                del: rgb(0xF38BA8),
            },
            Self::Cappuccino => Palette {
                bg: rgb(0x1B1613),
                surface: rgb(0x26201B),
                fg: rgb(0xEFE5DC),
                dim: rgb(0xB8A698),
                focus: rgb(0xD8A47F),
                border: rgb(0x8A7465),
                input_bg: rgb(0x211B17),
                input_fg: rgb(0xFAF2EA),
                settings_bg: rgb(0x2B241E),
                divider: rgb(0x453830),
                chip_bg: rgb(0x3A2F27),
                code_bg: rgb(0x2A221D),
                code_fg: rgb(0xE7C8AE),
                warn: rgb(0xEBB96C),
                add: rgb(0x97C99E),
                del: rgb(0xE2928B),
            },
            Self::Everforest => Palette {
                bg: rgb(0x272E33),
                surface: rgb(0x2E383C),
                fg: rgb(0xD3C6AA),
                dim: rgb(0xA7B2A8),
                focus: rgb(0xA7C080),
                border: rgb(0x7A8478),
                input_bg: rgb(0x232A2E),
                input_fg: rgb(0xE8DFC8),
                settings_bg: rgb(0x333C43),
                divider: rgb(0x495156),
                chip_bg: rgb(0x3C4841),
                code_bg: rgb(0x2F393C),
                code_fg: rgb(0xD8CAAD),
                warn: rgb(0xDBBC7F),
                add: rgb(0x83C092),
                del: rgb(0xE67E80),
            },
            Self::TokyoNight => Palette {
                bg: rgb(0x1A1B26),
                surface: rgb(0x24283B),
                fg: rgb(0xC0CAF5),
                dim: rgb(0x9AA5CE),
                focus: rgb(0x7AA2F7),
                border: rgb(0x636DA6),
                input_bg: rgb(0x16161E),
                input_fg: rgb(0xDCE4FF),
                settings_bg: rgb(0x292E42),
                divider: rgb(0x3B4261),
                chip_bg: rgb(0x333B57),
                code_bg: rgb(0x222638),
                code_fg: rgb(0xBB9AF7),
                warn: rgb(0xE0AF68),
                add: rgb(0x9ECE6A),
                del: rgb(0xF7768E),
            },
            Self::Dracula => Palette {
                bg: rgb(0x282A36),
                surface: rgb(0x313444),
                fg: rgb(0xF8F8F2),
                dim: rgb(0xB4BEDD),
                focus: rgb(0xBD93F9),
                border: rgb(0x7482B8),
                input_bg: rgb(0x21222C),
                input_fg: rgb(0xFFFFFF),
                settings_bg: rgb(0x343746),
                divider: rgb(0x44475A),
                chip_bg: rgb(0x44475A),
                code_bg: rgb(0x2E303E),
                code_fg: rgb(0x8BE9FD),
                warn: rgb(0xF1FA8C),
                add: rgb(0x50FA7B),
                del: rgb(0xFF79C6),
            },
            Self::Gruvbox => Palette {
                bg: rgb(0x1D2021),
                surface: rgb(0x282828),
                fg: rgb(0xEBDBB2),
                dim: rgb(0xBDAE93),
                focus: rgb(0xFABD2F),
                border: rgb(0x8A7C6F),
                input_bg: rgb(0x242424),
                input_fg: rgb(0xFBF1C7),
                settings_bg: rgb(0x32302F),
                divider: rgb(0x504945),
                chip_bg: rgb(0x3C3836),
                code_bg: rgb(0x2C2A29),
                code_fg: rgb(0x8EC07C),
                warn: rgb(0xFE8019),
                add: rgb(0xB8BB26),
                del: rgb(0xFB4934),
            },
            Self::Nord => Palette {
                bg: rgb(0x2E3440),
                surface: rgb(0x3B4252),
                fg: rgb(0xECEFF4),
                dim: rgb(0xB5C0D0),
                focus: rgb(0x88C0D0),
                border: rgb(0x74829E),
                input_bg: rgb(0x272C36),
                input_fg: rgb(0xF4F7FC),
                settings_bg: rgb(0x3B4252),
                divider: rgb(0x4C566A),
                chip_bg: rgb(0x434C5E),
                code_bg: rgb(0x343B49),
                code_fg: rgb(0x8FBCBB),
                warn: rgb(0xEBCB8B),
                add: rgb(0xA3BE8C),
                del: rgb(0xE4828A),
            },
        }
    }

    pub(in crate::native) fn load(work: &Path) -> Self {
        fs::File::open(work.join("oc-state/karrycode-agent/appearance.json"))
            .ok()
            .and_then(|file| {
                let mut bytes = Vec::new();
                file.take(257).read_to_end(&mut bytes).ok()?;
                if bytes.len() > 256 {
                    return None;
                }
                if let Ok(saved) = serde_json::from_slice::<SavedTheme>(&bytes)
                    && saved.version >= 2
                {
                    return Some(saved.theme);
                }
                // Migrate legacy unversioned default `"sage"` to the new Neutral palette;
                // preserve any other explicitly saved legacy theme.
                match serde_json::from_slice::<Self>(&bytes).ok()? {
                    Self::Sage => Some(Self::Neutral),
                    other => Some(other),
                }
            })
            .unwrap_or_default()
    }

    pub(in crate::native) fn save(self, work: &Path) -> Result<()> {
        let dir = work.join("oc-state/karrycode-agent");
        fs::create_dir_all(&dir)?;
        let mut draft = tempfile::NamedTempFile::new_in(&dir)?;
        serde_json::to_writer(
            draft.as_file_mut(),
            &SavedTheme {
                version: 2,
                theme: self,
            },
        )?;
        draft.as_file().sync_all()?;
        draft.persist(dir.join("appearance.json"))?;
        Ok(())
    }

    pub(super) fn preview(self, style: Style) -> Style {
        let p = self.palette();
        let convert = |color| map_color(color, &p);
        Style {
            fg: style.fg.map(convert),
            bg: style.bg.map(convert),
            literal_colors: true,
            ..style
        }
    }
}

fn map_color(color: Color, p: &Palette) -> Color {
    match color {
        c if c == render::BRAND => p.focus,
        c if c == render::FG => p.fg,
        c if c == render::DIM => p.dim,
        c if c == render::LINE => p.border,
        c if c == render::CODE => p.code_bg,
        c if c == render::CODEFG => p.code_fg,
        c if c == render::WARN => p.warn,
        c if c == render::BG => p.bg,
        c if c == render::SURFACE => p.surface,
        c if c == render::INPUT_BG => p.input_bg,
        c if c == render::INPUT_FG => p.input_fg,
        c if c == render::SETTINGS_BG => p.settings_bg,
        c if c == render::DIVIDER => p.divider,
        c if c == render::CHIP_BG => p.chip_bg,
        c if c == render::ADD => p.add,
        c if c == render::DEL => p.del,
        other => other,
    }
}

pub(super) fn raw_palette() -> Palette {
    let mut p = CURRENT.get().palette();
    let overlay = OVERLAY.get();
    if let Some(c) = overlay[0] {
        p.focus = c;
    }
    if let Some(c) = overlay[1] {
        p.fg = c;
    }
    if let Some(c) = overlay[2] {
        p.dim = c;
    }
    if let Some(c) = overlay[3] {
        p.border = c;
    }
    if let Some(c) = overlay[4] {
        p.code_bg = c;
    }
    if let Some(c) = overlay[5] {
        p.code_fg = c;
    }
    if let Some(c) = overlay[6] {
        p.warn = c;
    }
    p
}

pub(in crate::native) fn palette() -> Palette {
    let p = raw_palette();
    let depth = detect_color_depth();
    Palette {
        bg: quantize(p.bg, depth),
        surface: quantize(p.surface, depth),
        fg: quantize(p.fg, depth),
        dim: quantize(p.dim, depth),
        focus: quantize(p.focus, depth),
        border: quantize(p.border, depth),
        input_bg: quantize(p.input_bg, depth),
        input_fg: quantize(p.input_fg, depth),
        settings_bg: quantize(p.settings_bg, depth),
        divider: quantize(p.divider, depth),
        chip_bg: quantize(p.chip_bg, depth),
        code_bg: quantize(p.code_bg, depth),
        code_fg: quantize(p.code_fg, depth),
        warn: quantize(p.warn, depth),
        add: quantize(p.add, depth),
        del: quantize(p.del, depth),
    }
}

pub(super) fn logo_colors() -> ([f32; 3], [f32; 3]) {
    let theme = CURRENT.get();
    let raw_p = theme.palette();
    let rgb_of = |color| match color {
        Color::Rgb { r, g, b } => [r.into(), g.into(), b.into()],
        _ => [175., 204., 247.],
    };
    let overlay = OVERLAY.get();
    let shade = if theme == Theme::Sage && overlay[4].is_none() {
        [30., 40., 34.]
    } else {
        rgb_of(overlay[4].unwrap_or(raw_p.code_bg))
    };
    let accent = rgb_of(overlay[0].unwrap_or(raw_p.focus));
    (shade, accent)
}

pub(super) fn set(theme: Theme) {
    CURRENT.set(theme);
}

pub(super) fn set_overlay(colors: [Option<Color>; 7]) {
    OVERLAY.set(colors);
}

pub(super) fn resolve(style: Style) -> Style {
    let depth = detect_color_depth();
    if style.literal_colors {
        return Style {
            fg: style.fg.map(|c| quantize(c, depth)),
            bg: style.bg.map(|c| quantize(c, depth)),
            ..style
        };
    }
    let builtin = CURRENT.get().preview(style);
    let convert = |original: Option<Color>, fallback: Option<Color>| {
        original
            .and_then(|color| ROLES.iter().position(|role| *role == color))
            .and_then(|index| OVERLAY.get()[index])
            .or(fallback)
            .map(|c| quantize(c, depth))
    };
    Style {
        fg: convert(style.fg, builtin.fg),
        bg: convert(style.bg, builtin.bg),
        ..builtin
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn theme_round_trips_and_unknown_id_uses_neutral() -> Result<()> {
        let work = tempfile::tempdir()?;
        assert_eq!(Theme::load(work.path()), Theme::Neutral);
        Theme::Sage.save(work.path())?;
        assert_eq!(Theme::load(work.path()), Theme::Sage);
        Theme::ClaudeInspired.save(work.path())?;
        assert_eq!(Theme::load(work.path()), Theme::ClaudeInspired);
        // Legacy unversioned `"sage"` default migrates cleanly to Neutral; `"midnight"` stays Midnight.
        fs::write(
            work.path().join("oc-state/karrycode-agent/appearance.json"),
            b"\"sage\"",
        )?;
        assert_eq!(Theme::load(work.path()), Theme::Neutral);
        fs::write(
            work.path().join("oc-state/karrycode-agent/appearance.json"),
            b"\"midnight\"",
        )?;
        assert_eq!(Theme::load(work.path()), Theme::Midnight);
        fs::write(
            work.path().join("oc-state/karrycode-agent/appearance.json"),
            b"\"obsolete\"",
        )?;
        assert_eq!(Theme::load(work.path()), Theme::Neutral);
        Ok(())
    }

    #[test]
    fn tui12_08_neutral_default_and_limited_palette() -> Result<()> {
        let work = tempfile::tempdir()?;
        assert_eq!(Theme::load(work.path()), Theme::Neutral);
        Theme::Sage.save(work.path())?;
        assert_eq!(Theme::load(work.path()), Theme::Sage);
        let p = Theme::Neutral.palette();
        assert_eq!(
            p.bg,
            Color::Rgb {
                r: 0x14,
                g: 0x16,
                b: 0x19
            }
        );
        assert_eq!(
            p.surface,
            Color::Rgb {
                r: 0x1D,
                g: 0x20,
                b: 0x25
            }
        );
        assert_eq!(
            p.fg,
            Color::Rgb {
                r: 0xE1,
                g: 0xE5,
                b: 0xEB
            }
        );
        assert_eq!(
            p.dim,
            Color::Rgb {
                r: 0xA3,
                g: 0xAC,
                b: 0xB9
            }
        );
        assert_eq!(
            p.focus,
            Color::Rgb {
                r: 0xAF,
                g: 0xCC,
                b: 0xF7
            }
        );
        assert_eq!(
            p.border,
            Color::Rgb {
                r: 0x71,
                g: 0x86,
                b: 0x9F
            }
        );
        assert_eq!(
            p.input_bg,
            Color::Rgb {
                r: 0x18,
                g: 0x1C,
                b: 0x21
            }
        );
        assert_eq!(
            p.input_fg,
            Color::Rgb {
                r: 0xF2,
                g: 0xF5,
                b: 0xFA
            }
        );
        assert_eq!(
            p.settings_bg,
            Color::Rgb {
                r: 0x20,
                g: 0x26,
                b: 0x2E
            }
        );
        assert_eq!(
            p.divider,
            Color::Rgb {
                r: 0x34,
                g: 0x3F,
                b: 0x4E
            }
        );
        assert_eq!(
            p.chip_bg,
            Color::Rgb {
                r: 0x2C,
                g: 0x36,
                b: 0x43
            }
        );
        assert!(matches!(
            quantize(p.focus, ColorDepth::Ansi256),
            Color::AnsiValue(_)
        ));
        assert!(!matches!(
            quantize(p.focus, ColorDepth::Ansi16),
            Color::Rgb { .. }
        ));
        Ok(())
    }

    fn relative_luminance(color: Color) -> f64 {
        let Color::Rgb { r, g, b } = color else {
            panic!("expected RGB color");
        };
        let chan = |v: u8| {
            let s = f64::from(v) / 255.0;
            if s <= 0.03928 {
                s / 12.92
            } else {
                ((s + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * chan(r) + 0.7152 * chan(g) + 0.0722 * chan(b)
    }

    fn contrast_ratio(a: Color, b: Color) -> f64 {
        let la = relative_luminance(a);
        let lb = relative_luminance(b);
        let (hi, lo) = if la >= lb { (la, lb) } else { (lb, la) };
        (hi + 0.05) / (lo + 0.05)
    }

    #[test]
    fn all_twelve_themes_round_trip_and_meet_contrast() -> Result<()> {
        assert_eq!(Theme::ALL.len(), 12);
        let work = tempfile::tempdir()?;
        for theme in Theme::ALL {
            theme.save(work.path())?;
            assert_eq!(Theme::load(work.path()), theme);
            assert!(!theme.label().is_empty());
            let p = theme.palette();
            assert!(
                contrast_ratio(p.fg, p.bg) >= 7.0,
                "{theme:?}: fg/bg contrast too low: {:.2}",
                contrast_ratio(p.fg, p.bg)
            );
            assert!(
                contrast_ratio(p.input_fg, p.input_bg) >= 7.0,
                "{theme:?}: input_fg/input_bg contrast too low: {:.2}",
                contrast_ratio(p.input_fg, p.input_bg)
            );
            assert!(
                contrast_ratio(p.focus, p.bg) >= 4.5,
                "{theme:?}: focus/bg contrast too low: {:.2}",
                contrast_ratio(p.focus, p.bg)
            );
            assert!(
                contrast_ratio(p.warn, p.bg) >= 4.5,
                "{theme:?}: warn/bg contrast too low: {:.2}",
                contrast_ratio(p.warn, p.bg)
            );
            assert!(
                contrast_ratio(p.code_fg, p.code_bg) >= 4.5,
                "{theme:?}: code_fg/code_bg contrast too low: {:.2}",
                contrast_ratio(p.code_fg, p.code_bg)
            );
            assert!(
                contrast_ratio(p.add, p.bg) >= 4.5,
                "{theme:?}: add/bg contrast too low: {:.2}",
                contrast_ratio(p.add, p.bg)
            );
            assert!(
                contrast_ratio(p.del, p.bg) >= 4.5,
                "{theme:?}: del/bg contrast too low: {:.2}",
                contrast_ratio(p.del, p.bg)
            );
        }
        Ok(())
    }
}
