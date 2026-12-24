//! Windows Terminal may consume Ctrl+V without producing a paste event for images.
//! Only sample that chord in a focused composer. No keyboard hooks, no polling of clipboard data.
use super::{Duration, Event, Instant};
use std::cell::RefCell;
use windows_sys::Win32::UI::{Input::KeyboardAndMouse::*, WindowsAndMessaging::*};

#[derive(Default)]
struct State {
    window: usize,
    held: bool,
    lost_focus: bool,
    image: Option<(Instant, bool, u32)>,
    chord_at: Option<Instant>,
    terminal: bool,
}
thread_local! { static STATE: RefCell<State> = RefCell::new(State {
    terminal: std::env::var_os("WT_SESSION").is_some(), ..Default::default()
}); }
pub(super) fn enabled() -> bool {
    STATE.with_borrow(|s| s.terminal)
}

fn foreground() -> usize {
    let mut name = [0u16; 64];
    unsafe {
        let hwnd = GetForegroundWindow();
        let size = GetClassNameW(hwnd, name.as_mut_ptr(), name.len() as i32);
        if size > 0
            && String::from_utf16_lossy(&name[..size as usize]) == "CASCADIA_HOSTING_WINDOW_CLASS"
        {
            return hwnd as usize;
        }
    }
    0
}

pub(super) fn track(event: &Event) {
    if !enabled() {
        return;
    }
    STATE.with_borrow_mut(|s| s.track(event, foreground));
}

impl State {
    fn track(&mut self, event: &Event, current_window: impl FnOnce() -> usize) {
        match event {
            Event::FocusLost => {
                self.window = 0;
                self.image = None;
                self.chord_at = None;
                self.held = true;
                self.lost_focus = true;
            }
            // Panes in a split terminal share one foreground HWND. A mouse
            // report, buffered paste or key release cannot restore focus.
            Event::Mouse(_) if self.lost_focus => {}
            Event::Key(k) if k.kind == super::KeyEventKind::Release => {}
            Event::FocusGained | Event::Key(_) | Event::Mouse(_) => {
                self.lost_focus = false;
                if self.window == 0 || matches!(event, Event::FocusGained) {
                    self.window = current_window();
                }
                if matches!(event,Event::Key(k) if super::is_composer_paste_key(*k)) {
                    self.held = true;
                    self.chord_at = Some(Instant::now());
                }
            }
            Event::Paste(_) => self.held = true,
            _ => {}
        }
    }
}

#[test]
fn inactive_pane_cannot_rearm_paste_by_mouse_motion_or_buffered_events() {
    use super::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseEvent, MouseEventKind};
    let mut state = State::default();
    state.track(&Event::FocusGained, || 31);
    assert_eq!(state.window, 31);
    state.track(&Event::FocusLost, || unreachable!());
    for ev in [
        Event::Mouse(MouseEvent {
            kind: MouseEventKind::Moved,
            column: 1,
            row: 1,
            modifiers: KeyModifiers::NONE,
        }),
        Event::Paste("pending".into()),
        Event::Key(KeyEvent::new_with_kind(
            KeyCode::Char('v'),
            KeyModifiers::CONTROL,
            KeyEventKind::Release,
        )),
    ] {
        state.track(&ev, || panic!("Inactive pane checked foreground"));
        assert_eq!(state.window, 0);
    }
    state.track(&Event::FocusGained, || 31);
    assert_eq!(state.window, 31);
}

fn down(key: u16) -> bool {
    unsafe { GetAsyncKeyState(i32::from(key)) < 0 }
}

fn paste_chord_down() -> bool {
    let ctrl_v = down(VK_CONTROL)
        && down(VK_V)
        && ![VK_MENU, VK_SHIFT, VK_LWIN, VK_RWIN].into_iter().any(down);
    let ctrl_shift_v = down(VK_CONTROL)
        && down(VK_SHIFT)
        && down(VK_V)
        && ![VK_MENU, VK_LWIN, VK_RWIN].into_iter().any(down);
    let shift_insert = down(VK_SHIFT)
        && down(VK_INSERT)
        && ![VK_CONTROL, VK_MENU, VK_LWIN, VK_RWIN]
            .into_iter()
            .any(down);
    ctrl_v || ctrl_shift_v || shift_insert
}

pub(super) fn note_paste_chord() {
    STATE.with_borrow_mut(|s| {
        if s.lost_focus {
            return;
        }
        if s.terminal {
            if s.window == 0 {
                s.window = foreground();
            }
            if s.window == 0 || s.window != foreground() {
                return;
            }
        }
        if paste_chord_down() {
            s.chord_at = Some(Instant::now());
        }
    });
}

pub(super) fn paste_chord_recent(window: Duration) -> bool {
    note_paste_chord();
    STATE.with_borrow(|s| !s.lost_focus && s.chord_at.is_some_and(|at| at.elapsed() < window))
}

pub(super) fn pressed() -> bool {
    STATE.with_borrow_mut(|s| {
        if !s.terminal || s.window == 0 || s.window != foreground() {
            return false;
        }
        let chord = down(VK_CONTROL)
            && down(VK_V)
            && ![VK_MENU, VK_SHIFT, VK_LWIN, VK_RWIN].into_iter().any(down);
        let previous = std::mem::replace(&mut s.held, chord);
        if chord {
            s.chord_at = Some(Instant::now());
        }
        chord && !previous
    })
}

fn sequence() -> u32 {
    unsafe { windows_sys::Win32::System::DataExchange::GetClipboardSequenceNumber() }
}

pub(super) fn attached(fallback: bool) {
    STATE.with_borrow_mut(|s| s.image = Some((Instant::now(), fallback, sequence())));
}

impl State {
    fn duplicate(&mut self, terminal: bool, current: u32) -> bool {
        self.image.take().is_some_and(|(at, fallback, attached)| {
            (fallback || terminal)
                && current == attached
                && at.elapsed() < Duration::from_millis(150)
        })
    }
}

pub(super) fn duplicate(terminal: bool) -> bool {
    STATE.with_borrow_mut(|s| s.image.is_some() && s.duplicate(terminal, sequence()))
}

#[test]
fn deduplicate_only_matching_clipboard_events() {
    let mut state = State::default();
    for (fallback, terminal, sequence, duplicate) in [
        (true, false, 1, true),
        (true, true, 1, true),
        (false, true, 1, true),
        (false, false, 1, false),
        (true, true, 2, false),
    ] {
        state.image = Some((Instant::now(), fallback, 1));
        assert_eq!(state.duplicate(terminal, sequence), duplicate);
        assert!(!state.duplicate(terminal, sequence));
    }
}
