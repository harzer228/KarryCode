//! Click-through Computer Use indicator. Build the text and keycaps once,
//! then animate only the pointer. The layered window takes premultiplied BGRA.
use std::{
    mem::size_of,
    ptr,
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::{HWND, POINT, RECT, SIZE},
    Graphics::Gdi::*,
    UI::{HiDpi::GetDpiForWindow, WindowsAndMessaging::*},
};

const WIDTH: f32 = 397.0;
const HEIGHT: f32 = 72.0;
const KEYS: [(i32, i32, &str); 2] = [(311, 34, "Ctrl"), (349, 28, "F8")];
const STOP_BOUNDS: [f32; 4] = [242.0, 18.0, 306.0, 54.0];

pub(super) fn work_area() -> Option<RECT> {
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    unsafe {
        let monitor = MonitorFromWindow(GetForegroundWindow(), MONITOR_DEFAULTTOPRIMARY);
        (GetMonitorInfoW(monitor, &mut info) != 0).then_some(info.rcWork)
    }
}

fn mix(from: u32, to: u32, amount: f32) -> u32 {
    let t = (amount.clamp(0.0, 1.0) * 256.0) as u32;
    let channel = |shift: u32| {
        ((((from >> shift) & 255) * (256 - t) + ((to >> shift) & 255) * t) >> 8) << shift
    };
    channel(0) | channel(8) | channel(16)
}

// Signed distance to a rounded rectangle from its center.
fn rounded(x: f32, y: f32, w: f32, h: f32, radius: f32) -> f32 {
    let dx = x.abs() - w + radius;
    let dy = y.abs() - h + radius;
    dx.max(dy).min(0.0) + (dx.max(0.0).powi(2) + dy.max(0.0).powi(2)).sqrt() - radius
}

fn surface(x: f32, y: f32, scale: f32, stop_hovered: bool) -> u32 {
    let dx = x - WIDTH / 2.0;
    let dy = y - HEIGHT / 2.0;
    let d = rounded(dx, dy, WIDTH / 2. - 8., 28., 17.);
    let edge = |distance: f32| (0.5 - distance * scale).clamp(0., 1.);
    let cover = edge(d);
    let shadow = 0.46 * (1. - (d - dy * 0.035) / 7.).clamp(0., 1.).powi(2);
    let alpha = (255. * (cover + (1. - cover) * shadow)) as u32;
    let glow = (1. - ((x - 37.) / 148.).powi(2) - (dy / 96.).powi(2))
        .max(0.)
        .powi(3);
    let mut color = mix(0x171a26, 0x153445, glow);
    let rim = mix(0x424558, 0x68e4da, glow * 0.75);
    color = mix(rim, color, edge(d + 1.));
    color = mix(color, 0x404352, edge(rounded(x - 234.5, dy, 0.5, 14., 0.5)));
    if stop_hovered {
        let pill = rounded(x - 274., dy, 30., 14., 8.);
        if pill < 1. {
            color = mix(color, 0xff6b7c, edge(pill) * 0.75);
            color = mix(color, 0x421d2a, edge(pill + 1.));
        }
    }
    let stop_dot = if stop_hovered { 0xff5e72 } else { 0xff8593 };
    color = mix(color, stop_dot, edge(rounded(x - 255., dy, 4., 4., 1.8)));
    for (left, width, _) in KEYS {
        let half = width as f32 * 0.5;
        let key = rounded(x - left as f32 - half, dy, half, 12., 6.);
        if key < 1. {
            color = mix(color, 0x55596d, edge(key));
            color = mix(
                color,
                mix(0x383c50, 0x2a2e40, (dy + 12.) / 24.),
                edge(key + 1.),
            );
        }
    }
    alpha << 24 | mix(0, color, cover)
}

// The pointer is a tilted arrowhead lit by a moving point on its orbit.
fn pointer(x: f32, y: f32, phase: f32, scale: f32, light: (f32, f32)) -> u32 {
    let r = (x * x + y * y).sqrt();
    let mut rgb = mix(
        0x171a26,
        0x153445,
        (1. - (x / 148.).powi(2) - (y / 96.).powi(2))
            .max(0.)
            .powi(3),
    );
    let ring = (r - 16.).abs();
    let spot = ((x - light.0).powi(2) + (y - light.1).powi(2)).sqrt();
    let aura = (1. - spot / 15.).max(0.).powi(2) * ((22. - r) / 5.).clamp(0., 1.);
    let trail = if x * light.1 > y * light.0 {
        (1. - spot / 30.).max(0.).powi(2)
    } else {
        aura
    };
    rgb = mix(
        rgb,
        0x43f3d9,
        (1. - r / 22.).max(0.) * (0.23 + 0.16 * phase) + aura * 0.52,
    );
    rgb = mix(
        rgb,
        0x8df8eb,
        (0.5 + (0.45 + trail * 0.38 - ring) * scale).clamp(0., 1.) * (0.34 + trail),
    );
    rgb = mix(rgb, 0xcaffff, (2.1 - spot) * scale + 0.5);
    // Two mirrored wings meet at a notch. Measure the antialiased edge in pixels.
    let u = (x * 0.61 + y * 0.792) + 10.;
    let v = (x * 0.792 - y * 0.61).abs();
    let distance = (v * 0.909 - u * 0.416).max((u - 12. - v * 0.60) * 0.857);
    let fold = (x * 0.792 - y * 0.61) * scale;
    let tint = mix(0xf1ffff, mix(0x26caba, 0xabfff7, 0.5 + fold), u / 18.);
    rgb = mix(rgb, tint, 0.5 - distance * scale);
    0xff000000 | rgb
}

pub(super) struct Panel {
    dc: HDC,
    bitmap: HBITMAP,
    previous: HGDIOBJ,
    pixels: *mut u32,
    size: SIZE,
    origin: POINT,
    scale: f32,
    started: Instant,
    last: Option<Instant>,
    animate: bool,
    stop_hovered: bool,
}

impl Drop for Panel {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.dc, self.previous);
            DeleteObject(self.bitmap);
            DeleteDC(self.dc);
        }
    }
}

impl Panel {
    pub(super) fn new(hwnd: HWND, area: RECT) -> Option<Self> {
        let dpi = unsafe { GetDpiForWindow(hwnd) }.max(96);
        let scale = (dpi as f32 / 96.).min((area.right - area.left) as f32 / WIDTH);
        let mut enabled = 0i32;
        let animate = unsafe {
            SystemParametersInfoW(
                SPI_GETCLIENTAREAANIMATION,
                0,
                ptr::from_mut(&mut enabled).cast(),
                0,
            ) != 0
                && enabled != 0
        };
        let mut panel = Self::canvas(scale, animate)?;
        panel.origin.x = area.left + (area.right - area.left - panel.size.cx) / 2;
        panel.origin.y = area.top + (5. * scale) as i32;
        panel.paint(
            tr!("Управляет компьютером", "Controlling computer"),
            tr!("Стоп", "Stop"),
        )?;
        Some(panel)
    }

    fn canvas(scale: f32, animate: bool) -> Option<Self> {
        if !(0.5..=6.).contains(&scale) {
            return None;
        }
        let size = SIZE {
            cx: (WIDTH * scale).round() as i32,
            cy: (HEIGHT * scale).round() as i32,
        };
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: size.cx,
                biHeight: -size.cy,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB,
                ..Default::default()
            },
            ..Default::default()
        };
        unsafe {
            let dc = CreateCompatibleDC(ptr::null_mut());
            if dc.is_null() {
                return None;
            }
            let mut bits = ptr::null_mut();
            let bitmap = CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut bits, ptr::null_mut(), 0);
            let previous = if bitmap.is_null() {
                ptr::null_mut()
            } else {
                SelectObject(dc, bitmap)
            };
            if previous.is_null() {
                if !bitmap.is_null() {
                    DeleteObject(bitmap);
                }
                DeleteDC(dc);
                return None;
            }
            Some(Self {
                dc,
                bitmap,
                previous,
                pixels: bits.cast(),
                size,
                origin: POINT::default(),
                scale,
                started: Instant::now(),
                last: None,
                animate,
                stop_hovered: false,
            })
        }
    }

    fn bits(&mut self) -> &mut [u32] {
        // The top-down 32-bit DIB has exactly four bytes per pixel, without padding.
        unsafe {
            GdiFlush();
            std::slice::from_raw_parts_mut(self.pixels, (self.size.cx * self.size.cy) as usize)
        }
    }

    fn label(
        &self,
        text: &str,
        bounds: [i32; 4],
        height: i32,
        color: u32,
        center: bool,
    ) -> Option<()> {
        let [left, top, right, bottom] = bounds.map(|n| (n as f32 * self.scale).round() as i32);
        let mut rect = RECT {
            left,
            top,
            right,
            bottom,
        };
        let face: Vec<_> = "Segoe UI\0".encode_utf16().collect();
        let text: Vec<_> = text.encode_utf16().collect();
        unsafe {
            let font = CreateFontW(
                -(height as f32 * self.scale).round() as i32,
                0,
                0,
                0,
                if height == 12 { FW_NORMAL } else { FW_SEMIBOLD } as i32,
                0,
                0,
                0,
                DEFAULT_CHARSET.into(),
                0,
                0,
                ANTIALIASED_QUALITY.into(),
                0,
                face.as_ptr(),
            );
            if font.is_null() {
                return None;
            }
            let old = SelectObject(self.dc, font);
            SetBkMode(self.dc, TRANSPARENT as i32);
            SetTextColor(self.dc, color.swap_bytes() >> 8);
            let result = DrawTextW(
                self.dc,
                text.as_ptr(),
                text.len() as i32,
                &mut rect,
                DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX | if center { DT_CENTER } else { DT_LEFT },
            );
            SelectObject(self.dc, old);
            DeleteObject(font);
            (result != 0).then_some(())
        }
    }

    pub(super) fn stop_rect(&self) -> RECT {
        RECT {
            left: self.origin.x + (STOP_BOUNDS[0] * self.scale).floor() as i32,
            top: self.origin.y + (STOP_BOUNDS[1] * self.scale).floor() as i32,
            right: self.origin.x + (STOP_BOUNDS[2] * self.scale).ceil() as i32,
            bottom: self.origin.y + (STOP_BOUNDS[3] * self.scale).ceil() as i32,
        }
    }

    pub(super) fn set_stop_hovered(&mut self, hovered: bool) {
        if self.stop_hovered == hovered {
            return;
        }
        self.stop_hovered = hovered;
        let _ = self.paint(
            tr!("Управляет компьютером", "Controlling computer"),
            tr!("Стоп", "Stop"),
        );
        self.last = None;
    }

    fn paint(&mut self, status: &str, stop: &str) -> Option<()> {
        let scale = self.scale;
        let hovered = self.stop_hovered;
        let width = self.size.cx as usize;
        for (y, line) in self.bits().chunks_exact_mut(width).enumerate() {
            for (x, pixel) in line.iter_mut().enumerate() {
                *pixel = surface(
                    (x as f32 + 0.5) / scale,
                    (y as f32 + 0.5) / scale,
                    scale,
                    hovered,
                );
            }
        }
        self.label("KarryCode", [65, 17, 222, 36], 15, 0xf6faff, false)?;
        self.label(status, [65, 36, 228, 54], 12, 0xb9cddd, false)?;
        self.label(
            stop,
            [265, 22, 303, 50],
            13,
            if hovered { 0xffd2da } else { 0xff9aa8 },
            true,
        )?;
        for (left, w, text) in KEYS {
            self.label(text, [left, 24, left + w, 48], 13, 0xf1f3ff, true)?;
        }
        // GDI may clear the alpha byte under text. All labels lie inside this opaque strip.
        for line in self
            .bits()
            .chunks_exact_mut(width)
            .skip((16. * scale) as usize)
            .take((40. * scale) as usize)
        {
            for pixel in &mut line[(64. * scale) as usize..((WIDTH - 19.) * scale) as usize] {
                *pixel |= 0xff000000;
            }
        }
        Some(())
    }

    fn orbit(&mut self, seconds: f32) {
        let angle = seconds * 2.45 - 0.78;
        let light = (16. * angle.cos(), 16. * angle.sin());
        let phase = (1. + (angle * 2.).cos()) * 0.5;
        let scale = self.scale;
        let width = self.size.cx as usize;
        let pixels = self.bits();
        for row in (14. * scale) as usize..(58. * scale) as usize {
            for col in (15. * scale) as usize..(59. * scale) as usize {
                let x = (col as f32 + 0.5) / scale - 37.;
                let y = (row as f32 + 0.5) / scale - 36.;
                if x * x + y * y <= 22. * 22. {
                    pixels[row * width + col] = pointer(x, y, phase, scale, light);
                }
            }
        }
    }

    pub(super) fn present(&mut self, hwnd: HWND) -> bool {
        if self
            .last
            .is_some_and(|last| !self.animate || last.elapsed() < Duration::from_millis(40))
        {
            return true;
        }
        self.orbit(if self.animate {
            self.started.elapsed().as_secs_f32()
        } else {
            0.
        });
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: 255,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        self.last = Some(Instant::now());
        unsafe {
            UpdateLayeredWindow(
                hwnd,
                ptr::null_mut(),
                &self.origin,
                &self.size,
                self.dc,
                &POINT::default(),
                0,
                &blend,
                ULW_ALPHA,
            ) != 0
        }
    }
}

#[test]
fn overlay_has_transparent_corners_and_animates_only_the_pointer() {
    for scale in [1.0, 1.25, 1.5, 2.0] {
        let mut panel = Panel::canvas(scale, true).unwrap();
        panel.paint("Управляет компьютером", "Стоп").unwrap();
        let width = panel.size.cx as usize;
        panel.orbit(0.);
        let first = panel.bits().to_vec();
        assert_eq!(first[0], 0);
        assert!(
            first[width * (36. * scale) as usize..]
                [(65. * scale) as usize..((WIDTH - 21.) * scale) as usize]
                .iter()
                .all(|pixel| pixel >> 24 == 255)
        );
        panel.orbit(1.);
        assert_ne!(first, panel.bits());
        for (i, &pixel) in panel.bits().iter().enumerate() {
            if i % width >= (60. * scale) as usize {
                assert_eq!(pixel, first[i]);
            }
        }
    }
}
