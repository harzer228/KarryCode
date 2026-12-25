pub(super) const PAUSE_COMMAND: &str = "/__desktop_pause";
pub(super) const STOP_COMMAND: &str = "/__desktop_stop";

#[cfg(windows)]
mod indicator;

#[cfg(windows)]
mod windows {
    use anyhow::{Context, Result, bail, ensure};
    use serde_json::Value;
    use std::{
        io::Read,
        mem::size_of,
        path::PathBuf,
        process::{Command, Stdio},
        sync::{
            Arc, OnceLock,
            atomic::{AtomicBool, AtomicU64, Ordering},
            mpsc,
        },
        thread,
        time::{Duration, Instant},
    };
    use windows_sys::Win32::{
        Foundation::{CloseHandle, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM},
        Security::{GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation},
        System::{
            Console::GetConsoleWindow,
            LibraryLoader::GetModuleHandleW,
            StationsAndDesktops::{
                CloseDesktop, DESKTOP_READOBJECTS, GetUserObjectInformationW, OpenInputDesktop,
                UOI_NAME,
            },
            Threading::{
                OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION,
                QueryFullProcessImageNameW,
            },
        },
        UI::{
            HiDpi::{
                DPI_AWARENESS_CONTEXT, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
                SetThreadDpiAwarenessContext,
            },
            Input::KeyboardAndMouse::*,
            WindowsAndMessaging::*,
        },
    };

    #[derive(Default)]
    pub struct Access {
        approved: bool,
        browser: bool,
        desktop: bool,
        denied: bool,
        stopped: bool,
        indicator: Option<Indicator>,
    }

    impl Access {
        fn needs_consent(&self, mode: super::super::permissions::Mode) -> bool {
            !self.approved && mode != super::super::permissions::Mode::Full
        }

        pub fn paused(&self) -> bool {
            self.stopped
                || self.denied
                || self
                    .indicator
                    .as_ref()
                    .is_some_and(|indicator| indicator.stop.load(Ordering::Acquire))
        }

        pub fn end_turn(&mut self) {
            if let Some(indicator) = self.indicator.take()
                && indicator.stop.load(Ordering::Acquire)
            {
                self.stopped = true;
                self.approved = false;
                self.browser = false;
                self.desktop = false;
            }
        }

        pub fn stop(&mut self) {
            self.stopped = true;
            self.approved = false;
            self.browser = false;
            self.desktop = false;
            self.end_turn();
        }

        pub fn reset_chat(&mut self) {
            self.end_turn();
            self.approved = false;
            self.browser = false;
            self.desktop = false;
            self.denied = false;
        }

        pub fn resume(&mut self) {
            *self = Self::default();
        }

        pub fn pause(&mut self) {
            self.end_turn();
            self.stopped = true;
        }

        pub fn unpause(&mut self) {
            self.stopped = false;
            self.denied = false;
        }

        pub fn browsers(&self) -> bool {
            self.browser && !self.paused()
        }

        pub fn menu(
            &mut self,
            screen: &mut super::super::ui::Screen,
            enabled: bool,
        ) -> Result<bool> {
            if self.paused() {
                self.end_turn();
            }
            let yes = tr!("да", "yes");
            let no = tr!("нет", "no");
            let state = if !enabled {
                tr!("Выкл. · /setting", "Off · /setting")
            } else if self.paused() {
                tr!("Пауза", "Paused")
            } else {
                tr!("Включено", "On")
            };
            let apps = if self.approved {
                yes
            } else if !self.needs_consent(screen.permission_mode()) {
                "Full Access"
            } else {
                no
            };
            let options = [
                if self.paused() {
                    tr!("Возобновить", "Resume")
                } else {
                    tr!("Приостановить", "Pause")
                }
                .into(),
                tr!("Остановить и отозвать доступ", "Stop and revoke access").into(),
                trf!("Приложения · {apps}", "Applications · {apps}"),
                trf!(
                    "Личные браузеры · {}",
                    "Personal browsers · {}",
                    if self.browser { yes } else { no }
                ),
                trf!(
                    "Весь рабочий стол · {}",
                    "Entire desktop · {}",
                    if self.desktop { yes } else { no }
                ),
            ];
            match screen.choose(&format!("Computer Use · {state}"), &options)? {
                Some(0) if self.paused() => self.unpause(),
                Some(0) => self.pause(),
                Some(1) => self.stop(),
                Some(2) => self.approved = false,
                Some(3) => self.browser = false,
                Some(4) => self.desktop = false,
                _ => return Ok(false),
            }
            self.end_turn();
            Ok(true)
        }

        pub fn expanded(
            &mut self,
            screen: &mut super::super::ui::Screen,
            browser: bool,
            purpose: &str,
        ) -> Result<()> {
            let approved = if browser {
                &mut self.browser
            } else {
                &mut self.desktop
            };
            if *approved {
                return Ok(());
            }
            let reason = purpose.trim();
            ensure!(
                !reason.is_empty()
                    && reason.chars().count() <= 300
                    && !reason.chars().any(char::is_control),
                "{}",
                tr!(
                    "Укажи цель доступа в reason (до 300 символов).",
                    "Supply a reason for access (up to 300 characters)."
                )
            );
            let title = if browser {
                tr!(
                    "Личные браузеры · доступ для чата",
                    "Personal browsers · allow for chat"
                )
            } else {
                tr!(
                    "Весь рабочий стол · доступ для чата",
                    "Entire desktop · allow for chat"
                )
            };
            *approved = screen.review(title, reason)?;
            ensure!(*approved, "{}", tr!("Доступ отклонён.", "Access denied."));
            Ok(())
        }

        pub fn authorize(
            &mut self,
            screen: &mut super::super::ui::Screen,
            mode: super::super::permissions::Mode,
            enabled: bool,
        ) -> Result<Arc<AtomicBool>> {
            ensure!(
                enabled,
                tr!(
                    "Управление выключено в /setting.",
                    "Desktop control is off in /setting."
                )
            );
            ensure!(
                !self.paused(),
                tr!(
                    "Управление остановлено. Возобновить его можно в /computer.",
                    "Desktop control is paused. Resume it in /computer."
                )
            );
            unlocked_desktop()?;
            if self.needs_consent(mode) {
                self.approved = screen.review(
                    tr!("Разрешить доступ к приложениям?", "Allow application control?"),
                    tr!(
                        "На текущий чат. Модель может получить названия окон, элементы интерфейса и снимки, затем выполнить ввод. Остановить можно клавишами Ctrl+F8.",
                        "For this conversation. The model can receive window titles, controls and screenshots, then send input. Press Ctrl+F8 to stop."
                    ),
                )?;
                self.denied = !self.approved;
                ensure!(
                    self.approved,
                    tr!(
                        "Пользователь отклонил доступ к рабочему столу.",
                        "The user declined desktop access."
                    )
                );
            }
            if self.indicator.is_none() {
                self.indicator = Some(Indicator::start()?);
                screen.desktop_active(true);
            }
            Ok(Arc::clone(&self.indicator.as_ref().unwrap().stop))
        }
    }

    const WM_MOUSELEAVE: u32 = 0x02A3;

    struct StopButtonState {
        stop: Arc<AtomicBool>,
        hovered: AtomicBool,
        tracking: AtomicBool,
    }

    unsafe extern "system" fn stop_button_wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        match msg {
            WM_MOUSEACTIVATE => MA_NOACTIVATE as LRESULT,
            WM_SETCURSOR => {
                unsafe {
                    SetCursor(LoadCursorW(std::ptr::null_mut(), IDC_HAND));
                }
                1
            }
            WM_MOUSEMOVE => {
                let ptr =
                    unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const StopButtonState;
                if !ptr.is_null() {
                    let state = unsafe { &*ptr };
                    state.hovered.store(true, Ordering::Release);
                    if !state.tracking.swap(true, Ordering::AcqRel) {
                        let mut tme = TRACKMOUSEEVENT {
                            cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                            dwFlags: TME_LEAVE,
                            hwndTrack: hwnd,
                            dwHoverTime: 0,
                        };
                        unsafe {
                            TrackMouseEvent(&mut tme);
                        }
                    }
                }
                0
            }
            WM_MOUSELEAVE => {
                let ptr =
                    unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const StopButtonState;
                if !ptr.is_null() {
                    let state = unsafe { &*ptr };
                    state.hovered.store(false, Ordering::Release);
                    state.tracking.store(false, Ordering::Release);
                }
                0
            }
            WM_LBUTTONDOWN => {
                let ptr =
                    unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const StopButtonState;
                if !ptr.is_null() {
                    let state = unsafe { &*ptr };
                    state.stop.store(true, Ordering::Release);
                }
                0
            }
            WM_NCDESTROY => {
                let ptr =
                    unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) } as *const StopButtonState;
                if !ptr.is_null() {
                    drop(unsafe { Arc::from_raw(ptr) });
                }
                unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
            }
            _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
        }
    }

    fn stop_button_class() -> *const u16 {
        static CLASS: OnceLock<Vec<u16>> = OnceLock::new();
        CLASS
            .get_or_init(|| {
                let name: Vec<u16> = "KarryCodeDesktopStopButton\0".encode_utf16().collect();
                let wc = WNDCLASSEXW {
                    cbSize: size_of::<WNDCLASSEXW>() as u32,
                    lpfnWndProc: Some(stop_button_wnd_proc),
                    hInstance: unsafe { GetModuleHandleW(std::ptr::null()) },
                    lpszClassName: name.as_ptr(),
                    ..Default::default()
                };
                unsafe {
                    RegisterClassExW(&wc);
                }
                name
            })
            .as_ptr()
    }

    struct Indicator {
        stop: Arc<AtomicBool>,
        worker: Option<thread::JoinHandle<()>>,
        #[cfg(test)]
        handle: usize,
        #[cfg(test)]
        stop_handle: usize,
    }

    impl Indicator {
        fn start() -> Result<Self> {
            let stop = Arc::new(AtomicBool::new(false));
            let stop_requested = Arc::clone(&stop);
            let (send, receive) = mpsc::sync_channel(1);
            let worker = thread::spawn(move || {
                let _dpi = DpiContext::physical_pixels();
                let Some(area) = super::indicator::work_area() else {
                    let _ = send.send((0, 0));
                    return;
                };
                let class: Vec<_> = "STATIC".encode_utf16().chain([0]).collect();
                let title: Vec<_> = tr!(
                    "KarryCode управляет ПК   •   Ctrl+F8 — стоп",
                    "KarryCode desktop control   •   Ctrl+F8 to stop"
                )
                .encode_utf16()
                .chain([0])
                .collect();
                let hwnd = unsafe {
                    CreateWindowExW(
                        WS_EX_TOPMOST
                            | WS_EX_TOOLWINDOW
                            | WS_EX_NOACTIVATE
                            | WS_EX_TRANSPARENT
                            | WS_EX_LAYERED,
                        class.as_ptr(),
                        title.as_ptr(),
                        WS_POPUP,
                        area.left,
                        area.top,
                        1,
                        1,
                        std::ptr::null_mut(),
                        std::ptr::null_mut(),
                        std::ptr::null_mut(),
                        std::ptr::null(),
                    )
                };
                if hwnd.is_null() {
                    let _ = send.send((0, 0));
                    return;
                }
                let Some(mut panel) = super::indicator::Panel::new(hwnd, area) else {
                    unsafe {
                        DestroyWindow(hwnd);
                    }
                    let _ = send.send((0, 0));
                    return;
                };
                let stop_state = Arc::new(StopButtonState {
                    stop: Arc::clone(&stop_requested),
                    hovered: AtomicBool::new(false),
                    tracking: AtomicBool::new(false),
                });
                let stop_rect = panel.stop_rect();
                let stop_title: Vec<_> = tr!("Стоп", "Stop").encode_utf16().chain([0]).collect();
                let stop_hwnd = unsafe {
                    CreateWindowExW(
                        WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_LAYERED,
                        stop_button_class(),
                        stop_title.as_ptr(),
                        WS_POPUP,
                        stop_rect.left,
                        stop_rect.top,
                        (stop_rect.right - stop_rect.left).max(1),
                        (stop_rect.bottom - stop_rect.top).max(1),
                        std::ptr::null_mut(),
                        std::ptr::null_mut(),
                        GetModuleHandleW(std::ptr::null()),
                        std::ptr::null(),
                    )
                };
                if !stop_hwnd.is_null() {
                    unsafe {
                        SetWindowLongPtrW(
                            stop_hwnd,
                            GWLP_USERDATA,
                            Arc::into_raw(Arc::clone(&stop_state)) as isize,
                        );
                        SetLayeredWindowAttributes(stop_hwnd, 0, 1, LWA_ALPHA);
                    }
                }
                let registered = panel.present(hwnd)
                    && unsafe {
                        RegisterHotKey(hwnd, 1, MOD_CONTROL | MOD_NOREPEAT, u32::from(VK_F8)) != 0
                    };
                if registered {
                    unsafe {
                        ShowWindow(hwnd, SW_SHOWNOACTIVATE);
                        if !stop_hwnd.is_null() {
                            ShowWindow(stop_hwnd, SW_SHOWNOACTIVATE);
                        }
                    }
                    let _ = send.send((hwnd as usize, stop_hwnd as usize));
                    let mut message = MSG::default();
                    while !stop_requested.load(Ordering::Acquire) {
                        while unsafe {
                            PeekMessageW(&mut message, std::ptr::null_mut(), 0, 0, PM_REMOVE)
                        } != 0
                        {
                            if matches!(message.message, WM_HOTKEY | WM_CLOSE | WM_QUIT) {
                                stop_requested.store(true, Ordering::Release);
                                break;
                            }
                            unsafe {
                                TranslateMessage(&message);
                                DispatchMessageW(&message);
                            }
                        }
                        panel.set_stop_hovered(stop_state.hovered.load(Ordering::Acquire));
                        if !stop_requested.load(Ordering::Acquire) && !panel.present(hwnd) {
                            stop_requested.store(true, Ordering::Release);
                            break;
                        }
                        thread::sleep(Duration::from_millis(15));
                    }
                    unsafe {
                        UnregisterHotKey(hwnd, 1);
                    }
                } else {
                    let _ = send.send((0, 0));
                }
                unsafe {
                    if !stop_hwnd.is_null() {
                        DestroyWindow(stop_hwnd);
                    }
                    DestroyWindow(hwnd);
                }
            });
            let (handle, stop_handle) = receive
                .recv_timeout(Duration::from_secs(2))
                .unwrap_or_default();
            let indicator = Self {
                stop,
                worker: Some(worker),
                #[cfg(test)]
                handle,
                #[cfg(test)]
                stop_handle,
            };
            #[cfg(not(test))]
            let _ = stop_handle;
            ensure!(
                handle != 0,
                tr!(
                    "Не удалось показать индикатор или зарегистрировать клавишу остановки.",
                    "Could not show the indicator or register the emergency stop shortcut."
                )
            );
            Ok(indicator)
        }
    }

    impl Drop for Indicator {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Release);
            if let Some(worker) = self.worker.take() {
                let _ = worker.join();
            }
        }
    }

    fn unlocked_desktop() -> Result<()> {
        let desktop = unsafe { OpenInputDesktop(0, 0, DESKTOP_READOBJECTS) };
        let mut name = [0u16; 64];
        let mut needed = 0;
        let unlocked = if desktop.is_null() {
            false
        } else {
            let status = unsafe {
                GetUserObjectInformationW(
                    desktop,
                    UOI_NAME,
                    name.as_mut_ptr().cast(),
                    size_of::<[u16; 64]>() as u32,
                    &mut needed,
                )
            };
            unsafe {
                CloseDesktop(desktop);
            }
            status != 0
                && name
                    .iter()
                    .copied()
                    .take_while(|&unit| unit != 0)
                    .eq("Default".encode_utf16())
        };
        ensure!(
            unlocked,
            tr!(
                "Разблокируй рабочий стол Windows.",
                "Unlock the Windows desktop."
            )
        );
        Ok(())
    }

    struct DpiContext(DPI_AWARENESS_CONTEXT);

    impl DpiContext {
        fn physical_pixels() -> Self {
            Self(unsafe {
                SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2)
            })
        }
    }

    impl Drop for DpiContext {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe {
                    SetThreadDpiAwarenessContext(self.0);
                }
            }
        }
    }

    fn running(stop: &AtomicBool) -> Result<()> {
        ensure!(
            !stop.load(Ordering::Acquire),
            tr!(
                "Управление остановлено пользователем.",
                "Desktop control was stopped by the user."
            )
        );
        Ok(())
    }

    #[derive(Clone)]
    pub struct Window {
        handle: usize,
        pid: u32,
        pub title: String,
        pub process: String,
    }

    impl Window {
        pub fn id(&self) -> String {
            format!("{:x}-{}", self.handle, self.pid)
        }

        pub fn private_browser(&self) -> bool {
            let mut class = [0u16; 128];
            let n = unsafe {
                GetClassNameW(self.handle as HWND, class.as_mut_ptr(), class.len() as i32)
            };
            let class = String::from_utf16_lossy(&class[..n.max(0) as usize]);
            browser_process(&self.process)
                || class.starts_with("MozillaWindowClass")
                || class.starts_with("Chrome_WidgetWin")
                    && !matches!(
                        self.process.to_ascii_lowercase().as_str(),
                        "code.exe" | "slack.exe" | "discord.exe" | "teams.exe"
                    )
        }

        pub fn describe(&self) -> String {
            let title: String = self.title.chars().filter(|ch| !ch.is_control()).collect();
            format!(
                "{} | {} (PID {}) | {title}",
                self.id(),
                self.process,
                self.pid
            )
        }
    }

    fn browser_process(process: &str) -> bool {
        matches!(
            process.to_ascii_lowercase().as_str(),
            "" | "chrome.exe"
                | "chromium.exe"
                | "msedge.exe"
                | "brave.exe"
                | "firefox.exe"
                | "opera.exe"
                | "opera_gx.exe"
                | "browser.exe"
                | "vivaldi.exe"
                | "iexplore.exe"
                | "waterfox.exe"
                | "librewolf.exe"
                | "zen.exe"
                | "arc.exe"
                | "tor.exe"
                | "floorp.exe"
                | "msedgewebview2.exe"
        )
    }

    fn observation_worker(script: &str, image: bool, stop: &AtomicBool) -> Result<String> {
        running(stop)?;
        let limit = if image { 4 * 1024 * 1024 } else { 512 * 1024 };
        let executable = std::env::var_os("SystemRoot")
            .map(PathBuf::from)
            .context(tr!(
                "Папка Windows недоступна",
                "Windows directory is unavailable"
            ))?
            .join("System32/WindowsPowerShell/v1.0/powershell.exe");
        use std::os::windows::process::CommandExt;
        let mut command = Command::new(executable);
        command
            .creation_flags(0x08000000)
            .args(["-NoProfile", "-NonInteractive", "-Command", script])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let mut process = crate::native::tasks::ProcessTree::spawn(command)?;
        let output = process
            .child_mut()
            .stdout
            .take()
            .context(tr!("Нет вывода наблюдения", "Missing observation output"))?;
        let reader = thread::spawn(move || -> std::io::Result<Vec<u8>> {
            let mut bytes = Vec::new();
            output.take((limit + 1) as u64).read_to_end(&mut bytes)?;
            Ok(bytes)
        });
        let deadline = Instant::now() + Duration::from_secs(10);
        let status = loop {
            running(stop)?;
            if let Some(status) = process.child_mut().try_wait()? {
                break status;
            }
            ensure!(
                Instant::now() < deadline,
                tr!(
                    "Время ожидания наблюдения истекло",
                    "Window observation timed out"
                )
            );
            thread::sleep(Duration::from_millis(35));
        };
        ensure!(
            status.success(),
            tr!(
                "Не удалось прочитать выбранное окно",
                "Could not read the selected window"
            )
        );
        let bytes = reader.join().map_err(|_| {
            anyhow::anyhow!(tr!(
                "Наблюдение за окном остановлено",
                "Window observation stopped"
            ))
        })??;
        let text = String::from_utf8_lossy(&bytes);
        ensure!(
            text.len() <= limit && !text.trim().is_empty(),
            tr!(
                "Наблюдение пустое или слишком большое",
                "Window observation is empty or too large"
            )
        );

        running(stop)?;
        Ok(text.trim().to_owned())
    }

    fn monitor_rects() -> Vec<[i32; 4]> {
        use windows_sys::Win32::Graphics::Gdi::{EnumDisplayMonitors, HDC, HMONITOR};
        unsafe extern "system" fn collect_monitor(
            _: HMONITOR,
            _: HDC,
            rect: *mut RECT,
            user: LPARAM,
        ) -> i32 {
            let r = unsafe { &*rect };
            unsafe { &mut *(user as *mut Vec<[i32; 4]>) }.push([r.left, r.top, r.right, r.bottom]);
            1
        }
        let mut monitors = Vec::new();
        unsafe {
            EnumDisplayMonitors(
                std::ptr::null_mut(),
                std::ptr::null(),
                Some(collect_monitor),
                std::ptr::from_mut(&mut monitors) as LPARAM,
            );
        }
        monitors
    }

    pub fn overview(
        browsers: bool,
        vision: bool,
        stop: &AtomicBool,
    ) -> Result<(String, Option<String>)> {
        let _dpi = DpiContext::physical_pixels();
        let bounds = unsafe {
            [
                GetSystemMetrics(SM_XVIRTUALSCREEN),
                GetSystemMetrics(SM_YVIRTUALSCREEN),
                GetSystemMetrics(SM_CXVIRTUALSCREEN),
                GetSystemMetrics(SM_CYVIRTUALSCREEN),
            ]
        };
        compose_overview(list(), bounds, browsers, vision, stop)
    }

    // Only the handles of approved windows reach PrintWindow. Never capture the
    // raw desktop and try to obscure browser pixels after the fact.
    fn compose_overview(
        candidates: Vec<Window>,
        bounds: [i32; 4],
        browsers: bool,
        vision: bool,
        stop: &AtomicBool,
    ) -> Result<(String, Option<String>)> {
        running(stop)?;
        let [left, top, width, height] = bounds;
        ensure!(width > 0 && height > 0, "Invalid virtual screen bounds");
        let foreground = unsafe { GetForegroundWindow() } as usize;
        let mut windows = Vec::new();
        let mut layers = Vec::new();
        for window in candidates {
            let mut r = RECT::default();
            let hwnd = window.handle as HWND;
            if unsafe { IsIconic(hwnd) } != 0
                || unsafe { GetWindowRect(hwnd, &mut r) } == 0
                || r.right <= left
                || r.bottom <= top
                || r.left >= left.saturating_add(width)
                || r.top >= top.saturating_add(height)
            {
                continue;
            }
            let hidden = !browsers && window.private_browser();
            let (handle, pid) = if hidden {
                (0, 0)
            } else {
                if Session::new(window.clone()).hwnd().is_err() {
                    continue;
                }
                windows.push(serde_json::json!({
                    "window": window.describe(), "rect": [r.left,r.top,r.right,r.bottom],
                    "focused": foreground == window.handle
                }));
                (window.handle, window.pid)
            };
            // Only numeric fields enter the child process. Zero denotes a mask.
            layers.push(format!(
                "@({handle},{pid},{},{},{},{})",
                r.left, r.top, r.right, r.bottom
            ));
        }
        let text = serde_json::json!({
            "virtual_screen_xywh": bounds, "monitors_ltrb": monitor_rects(), "windows": windows
        })
        .to_string();
        let image = if vision {
            layers.reverse();
            let layers = layers
                .into_iter()
                .map(|layer| format!(",{layer}"))
                .collect::<Vec<_>>()
                .join("; ");
            let script = format!(
                "$ErrorActionPreference='Stop'; $layers=@({layers}); $originX={left}; $originY={top}; $width={width}; $height={height}; {SNAP_API} {OVERVIEW}"
            );
            Some(observation_worker(&script, true, stop)?)
        } else {
            None
        };
        running(stop)?;
        Ok((text, image))
    }

    pub fn find(id: &str) -> Option<Window> {
        let foreground = unsafe { GetForegroundWindow() } as usize;
        let windows = list();
        if id.is_empty() {
            return windows
                .into_iter()
                .find(|window| window.handle == foreground);
        }
        let mut matches = windows.into_iter().filter(|window| {
            window.id() == id
                || window.process.eq_ignore_ascii_case(id)
                || window.pid.to_string() == id
        });
        let window = matches.next()?;
        matches.next().is_none().then_some(window)
    }

    fn regular_process(pid: u32) -> bool {
        let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        if process.is_null() {
            return false;
        }
        let mut token = std::ptr::null_mut();
        let opened = unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut token) };
        unsafe { CloseHandle(process) };
        if opened == 0 {
            return false;
        }
        let mut elevation = TOKEN_ELEVATION::default();
        let mut returned = 0;
        let status = unsafe {
            GetTokenInformation(
                token,
                TokenElevation,
                std::ptr::from_mut(&mut elevation).cast(),
                size_of::<TOKEN_ELEVATION>() as u32,
                &mut returned,
            )
        };
        unsafe { CloseHandle(token) };
        status != 0 && elevation.TokenIsElevated == 0
    }

    fn process_name(pid: u32) -> String {
        let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        if process.is_null() {
            return String::new();
        }
        let mut path = [0u16; 1024];
        let mut length = path.len() as u32;
        let found =
            unsafe { QueryFullProcessImageNameW(process, 0, path.as_mut_ptr(), &mut length) } != 0;
        unsafe {
            CloseHandle(process);
        }
        if found {
            let path = String::from_utf16_lossy(&path[..length as usize]);
            path.rsplit('\\').next().unwrap_or("").to_owned()
        } else {
            String::new()
        }
    }

    unsafe extern "system" fn collect(hwnd: HWND, param: LPARAM) -> i32 {
        let entries = unsafe { &mut *(param as *mut Vec<Window>) };
        if entries.len() >= 80 {
            return 0;
        }
        if unsafe { IsWindowVisible(hwnd) } == 0 {
            return 1;
        }
        let mut name = [0u16; 256];
        let count = unsafe { GetWindowTextW(hwnd, name.as_mut_ptr(), name.len() as i32) };
        if count > 0 {
            let mut pid = 0;
            unsafe {
                GetWindowThreadProcessId(hwnd, &mut pid);
            }
            if pid != std::process::id()
                && hwnd != unsafe { GetConsoleWindow() }
                && regular_process(pid)
            {
                entries.push(Window {
                    handle: hwnd as usize,
                    pid,
                    title: String::from_utf16_lossy(&name[..count as usize]),
                    process: process_name(pid),
                });
            }
        }
        1
    }
    pub fn list() -> Vec<Window> {
        let mut windows = Vec::new();
        unsafe {
            EnumWindows(Some(collect), &mut windows as *mut Vec<Window> as LPARAM);
        }
        windows
    }

    pub struct Session {
        pub window: Window,
        observed: Option<Observation>,
    }
    struct Observation {
        id: u64,
        captured: Instant,
        rect: RECT,
        foreground: usize,
        tree: Vec<Value>,
    }

    static NEXT_OBSERVATION: AtomicU64 = AtomicU64::new(1);

    impl Session {
        pub fn new(window: Window) -> Self {
            Self {
                window,
                observed: None,
            }
        }
        fn verified_handle(&self) -> Result<HWND> {
            let hwnd = self.window.handle as HWND;
            let mut current_pid = 0;
            unsafe {
                GetWindowThreadProcessId(hwnd, &mut current_pid);
            }
            ensure!(
                current_pid == self.window.pid
                    && regular_process(current_pid)
                    && process_name(current_pid).eq_ignore_ascii_case(&self.window.process)
                    && unsafe { IsWindowVisible(hwnd) } != 0,
                "{}",
                tr!(
                    "Окно закрыто или сменился процесс.",
                    "Window closed or process changed."
                )
            );
            Ok(hwnd)
        }
        fn hwnd(&self) -> Result<(HWND, RECT)> {
            let hwnd = self.verified_handle()?;
            let mut rect = RECT::default();
            ensure!(
                unsafe { IsIconic(hwnd) } == 0 && unsafe { GetWindowRect(hwnd, &mut rect) } != 0,
                tr!(
                    "Выбранное окно больше не видно",
                    "Selected window is no longer visible"
                )
            );
            Ok((hwnd, rect))
        }
        pub fn focus(&mut self, stop: &AtomicBool) -> Result<()> {
            running(stop)?;
            let hwnd = self.verified_handle()?;
            self.observed = None;
            if unsafe { IsIconic(hwnd) } != 0 {
                unsafe {
                    ShowWindowAsync(hwnd, SW_RESTORE);
                }
                let deadline = Instant::now() + Duration::from_secs(1);
                while unsafe { IsIconic(hwnd) } != 0 && Instant::now() < deadline {
                    running(stop)?;
                    thread::sleep(Duration::from_millis(15));
                }
            }
            self.hwnd()?;
            running(stop)?;
            if unsafe { GetForegroundWindow() } != hwnd {
                unsafe {
                    SetForegroundWindow(hwnd);
                }
                // A different input queue can process activation asynchronously.
                let deadline = Instant::now() + Duration::from_millis(450);
                while unsafe { GetForegroundWindow() } != hwnd && Instant::now() < deadline {
                    running(stop)?;
                    thread::sleep(Duration::from_millis(15));
                }
            }
            running(stop)?;
            ensure!(
                unsafe { GetForegroundWindow() } == hwnd && self.hwnd()?.0 == hwnd,
                "{}",
                tr!(
                    "Windows не передала фокус. Выбери окно и повтори наблюдение.",
                    "Windows refused focus. Select the window and observe again."
                )
            );
            Ok(())
        }

        pub fn observe(
            &mut self,
            screenshot: bool,
            stop: &AtomicBool,
        ) -> Result<(String, Option<String>)> {
            running(stop)?;
            let _dpi = DpiContext::physical_pixels();
            self.observed = None;
            let expression = if screenshot {
                format!("$expectedPid={}; {SNAP_API} {CAPTURE}", self.window.pid)
            } else {
                UIA.to_owned()
            };
            let script = format!(
                "$h=[IntPtr]::new([int64]{}); $ErrorActionPreference='Stop'; [Console]::OutputEncoding=[Text.Encoding]::UTF8; {expression}",
                self.window.handle
            );
            let mut retried = false;
            let (rect, foreground, text) = loop {
                let (_, rect) = self.hwnd()?;
                let foreground = unsafe { GetForegroundWindow() } as usize;
                let text = observation_worker(&script, screenshot, stop)?;
                let (_, current_rect) = self.hwnd()?;
                running(stop)?;
                if same_rect(rect, current_rect)
                    && foreground == unsafe { GetForegroundWindow() } as usize
                {
                    break (rect, foreground, text);
                }
                ensure!(
                    !retried,
                    "{}",
                    tr!(
                        "Окно или фокус изменились. Повтори наблюдение.",
                        "The window or focus changed. Observe again."
                    )
                );
                retried = true;
            };
            let tree = if screenshot {
                Vec::new()
            } else {
                serde_json::from_str::<Vec<Value>>(&text)?
            };
            let id = NEXT_OBSERVATION.fetch_add(1, Ordering::Relaxed);
            self.observed = Some(Observation {
                id,
                captured: Instant::now(),
                rect,
                foreground,
                tree,
            });
            let caption = trf!(
                "Окно: {} · наблюдение {id} · фокус: {}",
                "Window: {} · observation {id} · focused: {}",
                self.window.describe(),
                foreground == self.window.handle
            );
            if screenshot {
                Ok((
                    format!(
                        "{caption} · {}×{}",
                        rect.right - rect.left,
                        rect.bottom - rect.top
                    ),
                    Some(text.trim().to_owned()),
                ))
            } else {
                Ok((
                    format!(
                        "{caption}\n{}",
                        text.chars().take(12000).collect::<String>()
                    ),
                    None,
                ))
            }
        }
        pub fn input(&mut self, args: &Value, stop: &AtomicBool) -> Result<String> {
            running(stop)?;
            let _dpi = DpiContext::physical_pixels();
            let (hwnd, rect) = self.hwnd()?;
            let observation = self.observed.take().context(tr!(
                "Сначала прочитай окно.",
                "Observe the window before requesting input."
            ))?;
            let focused = unsafe { GetForegroundWindow() } as usize;
            ensure!(
                args["window"]
                    .as_str()
                    .is_some_and(|id| id == self.window.id()),
                "{}",
                tr!("Указано другое окно.", "Window ID mismatch.")
            );
            if args["observation"].as_u64() != Some(observation.id)
                || observation.captured.elapsed() > Duration::from_secs(90)
                || !same_rect(observation.rect, rect)
                || focused != observation.foreground
            {
                // A stale request must never be replayed. Return fresh coordinates
                // for a separate decision even if the target has moved.
                let (fresh, _) = self.observe(false, stop)?;
                bail!(
                    "{}",
                    trf!(
                        "Наблюдение устарело. Ввод отменён. Проверь новое состояние.\n{fresh}",
                        "Stale observation. Input canceled. Review the refreshed state.\n{fresh}"
                    )
                );
            }
            ensure!(
                focused == hwnd as usize,
                "{}",
                tr!(
                    "Сначала переключи фокус через computer_observe с operation=focus, затем проверь новое наблюдение.",
                    "Use computer_observe with operation=focus first, then verify the new observation."
                )
            );
            let action = args["operation"].as_str().unwrap_or("");
            let events = match action {
                "click" | "double_click" | "right_click" | "scroll" | "drag" => {
                    let coords = if let Some(element) = args["element"].as_u64() {
                        let node = observation
                            .tree
                            .iter()
                            .find(|node| node["id"].as_u64() == Some(element))
                            .context(tr!(
                                "Элемент отсутствует в наблюдении.",
                                "Element is absent from the observation."
                            ))?;
                        ensure!(
                            node["enabled"].as_bool() == Some(true),
                            tr!(
                                "Элемент недоступен для ввода.",
                                "The element is unavailable for input."
                            )
                        );
                        (
                            node["x"].as_i64().unwrap_or_default()
                                + node["width"].as_i64().unwrap_or_default() / 2
                                - i64::from(rect.left),
                            node["y"].as_i64().unwrap_or_default()
                                + node["height"].as_i64().unwrap_or_default() / 2
                                - i64::from(rect.top),
                        )
                    } else {
                        coordinates(args, "x", "y")?
                    };
                    let start = checked_point(hwnd, rect, coords)?;
                    let mut events = vec![absolute_mouse(start)];
                    match action {
                        "double_click" => {
                            for _ in 0..2 {
                                events.extend([
                                    mouse(MOUSEEVENTF_LEFTDOWN, 0),
                                    mouse(MOUSEEVENTF_LEFTUP, 0),
                                ]);
                            }
                        }
                        "right_click" => events.extend([
                            mouse(MOUSEEVENTF_RIGHTDOWN, 0),
                            mouse(MOUSEEVENTF_RIGHTUP, 0),
                        ]),
                        "click" => events
                            .extend([mouse(MOUSEEVENTF_LEFTDOWN, 0), mouse(MOUSEEVENTF_LEFTUP, 0)]),
                        "drag" => {
                            let end =
                                checked_point(hwnd, rect, coordinates(args, "end_x", "end_y")?)?;
                            events.extend([
                                mouse(MOUSEEVENTF_LEFTDOWN, 0),
                                absolute_mouse(end),
                                mouse(MOUSEEVENTF_LEFTUP, 0),
                            ]);
                        }
                        _ => events.push(mouse(
                            MOUSEEVENTF_WHEEL,
                            args["delta"].as_i64().unwrap_or(-120).clamp(-960, 960) as u32,
                        )),
                    }
                    events
                }
                "type" => {
                    let text = args["text"]
                        .as_str()
                        .context(tr!("Нет текста для ввода", "Missing text"))?;
                    ensure!(
                        !text.is_empty()
                            && text.chars().count() <= 500
                            && !text.chars().any(char::is_control),
                        tr!(
                            "Введи до 500 печатных символов",
                            "Enter up to 500 printable characters"
                        )
                    );
                    text.encode_utf16()
                        .flat_map(|code| {
                            [
                                keyboard(0, code, KEYEVENTF_UNICODE),
                                keyboard(0, code, KEYEVENTF_UNICODE | KEYEVENTF_KEYUP),
                            ]
                        })
                        .collect()
                }
                "key" => {
                    let spec = args["key"]
                        .as_str()
                        .context(tr!("Не указана клавиша", "Missing key"))?;
                    let parts: Vec<_> = spec.split('+').collect();
                    ensure!(
                        !parts.is_empty() && parts.len() <= 3,
                        tr!("Сочетание клавиш не поддерживается", "Unsupported shortcut")
                    );
                    let mut keys = Vec::new();
                    for part in parts {
                        keys.push(match part {
                            "Ctrl" => VK_CONTROL,
                            "Shift" => VK_SHIFT,
                            "Enter" => VK_RETURN,
                            "Escape" => VK_ESCAPE,
                            "Tab" => VK_TAB,
                            "Up" => VK_UP,
                            "Down" => VK_DOWN,
                            "Left" => VK_LEFT,
                            "Right" => VK_RIGHT,
                            "Home" => VK_HOME,
                            "End" => VK_END,
                            "Backspace" => VK_BACK,
                            "Delete" => VK_DELETE,
                            "PageUp" => VK_PRIOR,
                            "PageDown" => VK_NEXT,
                            "Space" => VK_SPACE,
                            one if one.len() == 1 && one.as_bytes()[0].is_ascii_alphanumeric() => {
                                u16::from(one.as_bytes()[0].to_ascii_uppercase())
                            }
                            _ => bail!(tr!(
                                "Сочетание клавиш не поддерживается",
                                "Unsupported shortcut"
                            )),
                        });
                    }
                    keys.iter()
                        .map(|&key| keyboard(key, 0, 0))
                        .chain(
                            keys.iter()
                                .rev()
                                .map(|&key| keyboard(key, 0, KEYEVENTF_KEYUP)),
                        )
                        .collect()
                }
                _ => bail!(tr!(
                    "Неизвестное действие на рабочем столе",
                    "Unknown desktop input"
                )),
            };
            ensure!(
                unsafe { GetForegroundWindow() } == hwnd && same_rect(rect, self.hwnd()?.1),
                "{}",
                tr!(
                    "Окно переместилось или потеряло фокус.",
                    "Selected window moved or lost focus"
                )
            );
            running(stop)?;
            unlocked_desktop()?;
            let sent = unsafe {
                SendInput(
                    events.len() as u32,
                    events.as_ptr(),
                    size_of::<INPUT>() as i32,
                )
            };
            if sent as usize != events.len() {
                let releases: Vec<_> = events[sent as usize..]
                    .iter()
                    .copied()
                    .filter(|event| unsafe {
                        match event.r#type {
                            INPUT_KEYBOARD => event.Anonymous.ki.dwFlags & KEYEVENTF_KEYUP != 0,
                            INPUT_MOUSE => {
                                event.Anonymous.mi.dwFlags
                                    & (MOUSEEVENTF_LEFTUP | MOUSEEVENTF_RIGHTUP)
                                    != 0
                            }
                            _ => false,
                        }
                    })
                    .collect();
                if !releases.is_empty() {
                    unsafe {
                        SendInput(
                            releases.len() as u32,
                            releases.as_ptr(),
                            size_of::<INPUT>() as i32,
                        );
                    }
                }
                bail!(tr!("Windows отклонила ввод.", "Windows rejected input."));
            }
            Ok(tr!(
                "Ввод отправлен. Проверь результат новым наблюдением.",
                "Input sent. Observe again to verify the result."
            )
            .into())
        }
    }
    fn same_rect(a: RECT, b: RECT) -> bool {
        [a.left, a.right, a.top, a.bottom] == [b.left, b.right, b.top, b.bottom]
    }

    fn coordinates(args: &Value, x: &str, y: &str) -> Result<(i64, i64)> {
        let pair = args[x].as_i64().zip(args[y].as_i64());
        pair.context(tr!("Укажи координаты точки.", "Provide point coordinates."))
    }

    fn checked_point(hwnd: HWND, rect: RECT, (x, y): (i64, i64)) -> Result<POINT> {
        ensure!(
            x >= 0
                && y >= 0
                && x < i64::from(rect.right - rect.left)
                && y < i64::from(rect.bottom - rect.top),
            tr!(
                "Точка за пределами окна.",
                "Point is outside the selected window."
            )
        );
        let point = POINT {
            x: rect.left + x as i32,
            y: rect.top + y as i32,
        };
        ensure!(
            unsafe { GetAncestor(WindowFromPoint(point), GA_ROOT) } == hwnd,
            tr!(
                "Точку перекрывает другое окно.",
                "Point is covered by another window."
            )
        );
        Ok(point)
    }

    fn absolute_mouse(point: POINT) -> INPUT {
        let mut event = mouse(
            MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
            0,
        );
        unsafe {
            let x = GetSystemMetrics(SM_XVIRTUALSCREEN);
            let y = GetSystemMetrics(SM_YVIRTUALSCREEN);
            let width = GetSystemMetrics(SM_CXVIRTUALSCREEN).max(1);
            let height = GetSystemMetrics(SM_CYVIRTUALSCREEN).max(1);
            event.Anonymous.mi.dx = (((i64::from(point.x) - i64::from(x)) * 65536
                + i64::from(width) / 2)
                / i64::from(width))
            .clamp(0, 65535) as i32;
            event.Anonymous.mi.dy = (((i64::from(point.y) - i64::from(y)) * 65536
                + i64::from(height) / 2)
                / i64::from(height))
            .clamp(0, 65535) as i32;
        }
        event
    }

    fn keyboard(vk: u16, scan: u16, flags: u32) -> INPUT {
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: vk,
                    wScan: scan,
                    dwFlags: flags,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        }
    }
    fn mouse(flags: u32, data: u32) -> INPUT {
        INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT {
                    dx: 0,
                    dy: 0,
                    mouseData: data,
                    dwFlags: flags,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        }
    }
    const UIA: &str = r#"Add-Type -AssemblyName UIAutomationClient,UIAutomationTypes;
$element=[Windows.Automation.AutomationElement]::FromHandle($h);
$count=0; $walker=[Windows.Automation.TreeWalker]::ControlViewWalker;
$queue=New-Object 'System.Collections.Generic.Queue[Windows.Automation.AutomationElement]';
$items=New-Object Collections.Generic.List[object];
$queue.Enqueue($element); while($queue.Count -gt 0 -and $count -lt 80) {
  $node=$queue.Dequeue(); $item=$node.Current;
  if (-not $item.IsPassword -and -not $item.IsOffscreen) {
    $bounds=$item.BoundingRectangle;
    if (-not $bounds.IsEmpty) {
      $name = [string]$item.Name;
      if ($name.Length -gt 180) { $name=$name.Substring(0,180); }
      $items.Add(@{id=$count;role=$item.ControlType.ProgrammaticName;label=$name;
        x=[int]$bounds.X;y=[int]$bounds.Y;width=[int]$bounds.Width;height=[int]$bounds.Height;
        focused=$item.HasKeyboardFocus;enabled=$item.IsEnabled});
    }
  }
  $count++; $child=$walker.GetFirstChild($node);
  while($child -and $queue.Count -lt 120) { $queue.Enqueue($child); $child=$walker.GetNextSibling($child) }
}
ConvertTo-Json -Compress -InputObject @($items.ToArray())"#;
    const SNAP_API: &str = r#"Add-Type -AssemblyName System.Drawing;
Add-Type -TypeDefinition 'using System; using System.Runtime.InteropServices;
public static class Snap {
[StructLayout(LayoutKind.Sequential)] public struct R { public int Left, Top, Right, Bottom; }
[DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr h, out R r);
[DllImport("user32.dll")] public static extern IntPtr SetThreadDpiAwarenessContext(IntPtr context);
[DllImport("user32.dll")] public static extern bool PrintWindow(IntPtr h, IntPtr dc, uint flags);
[DllImport("user32.dll")] static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
public static bool Owned(IntPtr h, uint expected) {
    uint pid;
    return GetWindowThreadProcessId(h, out pid) != 0 && pid == expected;
}
}';
$null=[Snap]::SetThreadDpiAwarenessContext([IntPtr]::new(-4));"#;

    const OVERVIEW: &str = r#"
$scale=[Math]::Min(1.0, [Math]::Min(1920.0/$width, 1080.0/$height))
$canvas=[Drawing.Bitmap]::new([int][Math]::Ceiling($width*$scale), [int][Math]::Ceiling($height*$scale))
$view=[Drawing.Graphics]::FromImage($canvas)
$view.Clear([Drawing.Color]::FromArgb(26,32,42))
foreach ($layer in $layers) {
    $h=[IntPtr]::new([int64]$layer[0]); $expected=[uint32]$layer[1]
    $x=$layer[2]; $y=$layer[3]; $w=$layer[4]-$x; $t=$layer[5]-$y
    if ($w -lt 1 -or $t -lt 1) { continue }
    $rect=[Drawing.Rectangle]::new([int](($x-$originX)*$scale), [int](($y-$originY)*$scale), [int][Math]::Ceiling($w*$scale), [int][Math]::Ceiling($t*$scale))
    $view.FillRectangle([Drawing.Brushes]::DimGray,$rect)
    if ($expected -eq 0 -or ([long]$w*$t) -gt 16777216 -or -not [Snap]::Owned($h,$expected)) { continue }
    $r=New-Object 'Snap+R'
    if (-not [Snap]::GetWindowRect($h,[ref]$r) -or $r.Left -ne $x -or $r.Top -ne $y -or $r.Right -ne $layer[4] -or $r.Bottom -ne $layer[5]) { continue }
    $frame=[Drawing.Bitmap]::new($w,$t)
    try {
        $g=[Drawing.Graphics]::FromImage($frame)
        $dc=$g.GetHdc()
        try { $ok=[Snap]::PrintWindow($h,$dc,2) } finally { $g.ReleaseHdc($dc); $g.Dispose() }
        if ($ok -and [Snap]::Owned($h,$expected)) { $view.DrawImage($frame,$rect) }
    } finally { $frame.Dispose() }
}
$view.Dispose()
$stream=New-Object IO.MemoryStream
$canvas.Save($stream,[Drawing.Imaging.ImageFormat]::Jpeg)
[Convert]::ToBase64String($stream.ToArray())
$stream.Dispose(); $canvas.Dispose()"#;

    const CAPTURE: &str = r#"
if (-not [Snap]::Owned($h,$expectedPid)) { throw 'Window changed' };
$r=New-Object 'Snap+R'; if (-not [Snap]::GetWindowRect($h,[ref]$r)) { throw 'Window closed' };
$w=$r.Right-$r.Left; $height=$r.Bottom-$r.Top;
if ($w -lt 1 -or $height -lt 1 -or $w -gt 4000 -or $height -gt 2400) { throw 'Window too large' };
$bitmap=New-Object Drawing.Bitmap($w,$height); $gfx=[Drawing.Graphics]::FromImage($bitmap);
$dc=$gfx.GetHdc(); try { if (-not [Snap]::PrintWindow($h,$dc,2)) { throw 'Capture blocked' } } finally { $gfx.ReleaseHdc($dc); $gfx.Dispose() }
$stream=New-Object IO.MemoryStream; $bitmap.Save($stream,[Drawing.Imaging.ImageFormat]::Jpeg);
[Convert]::ToBase64String($stream.ToArray()); $stream.Dispose(); $bitmap.Dispose()"#;
    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn browser_consent_is_separate_and_revocable() {
            assert!(browser_process("CHROME.EXE"));
            assert!(browser_process("browser.exe"));
            assert!(!browser_process("notepad.exe"));
            let mut access = Access {
                approved: true,
                desktop: true,
                ..Default::default()
            };
            assert!(!access.browsers());
            access.browser = true;
            access.pause();
            assert!(!access.browsers());
            access.unpause();
            assert!(access.browsers());
            access.stop();
            access.unpause();
            assert!(!access.browsers() && !access.desktop && !access.approved);
        }

        #[test]
        fn desktop_consent_applies_to_one_chat_and_stop_needs_user_resume() {
            use crate::native::permissions::Mode;
            let mut access = Access::default();
            assert!(access.needs_consent(Mode::Ask));
            assert!(access.needs_consent(Mode::Auto));
            assert!(!access.needs_consent(Mode::Full));
            access.approved = true;
            assert!(!access.needs_consent(Mode::Auto));
            access.reset_chat();
            assert!(access.needs_consent(Mode::Auto));
            access.stop();
            access.reset_chat();
            assert!(access.paused());
            access.resume();
            assert!(!access.paused());
        }

        #[test]
        #[ignore = "uses input only in two disposable test windows on an interactive desktop"]
        fn controls_two_synthetic_windows() -> Result<()> {
            let _dpi = DpiContext::physical_pixels();
            let (send, receive) = mpsc::channel();
            let fixture = thread::spawn(move || {
                let _dpi = DpiContext::physical_pixels();
                let mut handles = [0usize; 2];
                for (i, slot) in handles.iter_mut().enumerate() {
                    let title = format!("KarryCode fixture {i}\0")
                        .encode_utf16()
                        .collect::<Vec<_>>();
                    let hwnd = unsafe {
                        CreateWindowExW(
                            WS_EX_TOPMOST,
                            windows_sys::w!("EDIT"),
                            title.as_ptr(),
                            WS_OVERLAPPEDWINDOW | ES_MULTILINE as u32,
                            60 + i as i32 * 390,
                            90,
                            360,
                            180,
                            std::ptr::null_mut(),
                            std::ptr::null_mut(),
                            std::ptr::null_mut(),
                            std::ptr::null(),
                        )
                    };
                    if hwnd.is_null() {
                        return;
                    }
                    *slot = hwnd as usize;
                    unsafe {
                        ShowWindow(hwnd, SW_SHOW);
                    }
                }
                if send.send(handles).is_err() {
                    return;
                }
                let mut message = MSG::default();
                while unsafe { GetMessageW(&mut message, std::ptr::null_mut(), 0, 0) } > 0 {
                    unsafe {
                        TranslateMessage(&message);
                        DispatchMessageW(&message);
                    }
                    if handles.iter().all(|h| unsafe { IsWindow(*h as HWND) } == 0) {
                        break;
                    }
                }
            });
            let handles = receive.recv_timeout(Duration::from_secs(3))?;
            let mut cursor = POINT::default();
            let restore_cursor = unsafe { GetCursorPos(&mut cursor) } != 0;
            let result = (|| -> Result<()> {
                use base64::Engine;
                let [a, b] = [0, 1].map(|i| Window {
                    handle: handles[i],
                    pid: std::process::id(),
                    process: process_name(std::process::id()),
                    title: format!("KarryCode fixture {i}"),
                });
                let indicator = Indicator::start()?;
                let stop = &indicator.stop;
                let mut editor = Session::new(a.clone());
                let mut other = Session::new(b.clone());
                // Simulate selecting the fixture before asking it to switch windows.
                // Never send a click to a different process or an obscured target.
                let deadline = Instant::now() + Duration::from_secs(2);
                while Instant::now() < deadline {
                    let (hwnd, rect) = other.hwnd()?;
                    if checked_point(hwnd, rect, (60, 80)).is_ok() {
                        break;
                    }
                    thread::sleep(Duration::from_millis(40));
                }
                if !handles.contains(&(unsafe { GetForegroundWindow() } as usize)) {
                    let (hwnd, rect) = other.hwnd()?;
                    let target =
                        checked_point(hwnd, rect, (60, 80)).context("Select second test window")?;
                    let select = [
                        absolute_mouse(target),
                        mouse(MOUSEEVENTF_LEFTDOWN, 0),
                        mouse(MOUSEEVENTF_LEFTUP, 0),
                    ];
                    ensure!(
                        unsafe { SendInput(3, select.as_ptr(), size_of::<INPUT>() as i32) } == 3,
                        "Could not select fixture"
                    );
                    thread::sleep(Duration::from_millis(120));
                }
                editor.focus(stop).context("Activate first test window")?;
                let (before, _) = editor
                    .observe(false, stop)
                    .context("Inspect first fixture")?;
                ensure!(before.contains("fixture 0"), "Missing first fixture");
                let old = editor.observed.as_ref().unwrap().id;
                other.focus(stop)?;
                let stale = serde_json::json!({"window":a.id(),"operation":"type","text":"STALE","observation":old});
                ensure!(
                    editor.input(&stale, stop).is_err(),
                    "Focus change did not invalidate input"
                );
                let mut hidden = b.clone();
                hidden.process = "chrome.exe".into();
                let (metadata, image) =
                    compose_overview(vec![a.clone(), hidden], [0, 0, 850, 320], false, true, stop)?;
                ensure!(
                    metadata.contains("fixture 0") && !metadata.contains("fixture 1"),
                    "A protected title leaked"
                );
                let jpeg = base64::engine::general_purpose::STANDARD
                    .decode(image.context("Missing composite")?)?;
                let rgb = image::load_from_memory(&jpeg)?.to_rgb8();
                ensure!(rgb.dimensions() == (850, 320), "Wrong desktop image size");
                ensure!(
                    rgb.get_pixel(680, 205)
                        .0
                        .iter()
                        .all(|v| (100..=110).contains(v)),
                    "Protected area is not masked"
                );
                ensure!(
                    rgb.get_pixel(240, 205)
                        .0
                        .iter()
                        .any(|v| !(100..=110).contains(v)),
                    "Approved area was not drawn"
                );
                editor.focus(stop)?;
                editor
                    .observe(false, stop)
                    .context("Before moving fixture")?;
                let old = editor.observed.as_ref().unwrap().id;
                ensure!(
                    unsafe {
                        SetWindowPos(
                            handles[0] as HWND,
                            std::ptr::null_mut(),
                            65,
                            95,
                            0,
                            0,
                            SWP_NOSIZE | SWP_NOZORDER,
                        )
                    } != 0,
                    "Failed moving fixture"
                );
                ensure!(editor.input(&serde_json::json!({"observation":old,"window":a.id(),"operation":"type","text":"STALE"}),stop).is_err(),"Moved window accepted stale input");
                let perform = |session: &mut Session, mut args: Value| -> Result<()> {
                    session
                        .observe(false, stop)
                        .with_context(|| format!("Observe for {}", args["operation"]))?;
                    args["observation"] = serde_json::json!(session.observed.as_ref().unwrap().id);
                    args["window"] = serde_json::json!(session.window.id());
                    session
                        .input(&args, stop)
                        .with_context(|| format!("Fixture input {}", args["operation"]))?;
                    thread::sleep(Duration::from_millis(100));
                    Ok(())
                };
                perform(
                    &mut editor,
                    serde_json::json!({"operation":"key","key":"Ctrl+A"}),
                )?;
                perform(
                    &mut editor,
                    serde_json::json!({"operation":"type","text":"Проверка 123"}),
                )?;
                let mut text = [0u16; 64];
                let n = unsafe { GetWindowTextW(handles[0] as HWND, text.as_mut_ptr(), 64) };
                ensure!(
                    String::from_utf16_lossy(&text[..n as usize]).contains("Проверка 123"),
                    "Text did not reach the active edit control (length {n})"
                );
                perform(
                    &mut editor,
                    serde_json::json!({"operation":"double_click","x":34,"y":44}),
                )?;
                other.focus(stop)?;
                perform(
                    &mut other,
                    serde_json::json!({"operation":"right_click","x":34,"y":47}),
                )?;
                unsafe {
                    PostMessageW(handles[1] as HWND, WM_CANCELMODE, 0, 0);
                }
                thread::sleep(Duration::from_millis(100));
                ensure!(
                    handles.contains(&(unsafe { GetForegroundWindow() } as usize)),
                    "Test lost foreground"
                );
                let keys = [VK_CONTROL, VK_F8];
                ensure!(
                    keys.iter()
                        .all(|k| unsafe { GetAsyncKeyState(i32::from(*k)) } >= 0),
                    "Physical key is busy"
                );
                let chord = keys
                    .iter()
                    .map(|k| keyboard(*k, 0, 0))
                    .chain(keys.iter().rev().map(|k| keyboard(*k, 0, KEYEVENTF_KEYUP)))
                    .collect::<Vec<_>>();
                ensure!(
                    unsafe {
                        SendInput(
                            chord.len() as u32,
                            chord.as_ptr(),
                            size_of::<INPUT>() as i32,
                        )
                    } == chord.len() as u32,
                    "Could not send emergency chord"
                );
                let deadline = Instant::now() + Duration::from_secs(2);
                while !stop.load(Ordering::Acquire) && Instant::now() < deadline {
                    thread::sleep(Duration::from_millis(15));
                }
                ensure!(
                    stop.load(Ordering::Acquire),
                    "The registered emergency chord did not stop input"
                );
                ensure!(
                    other.observe(false, stop).is_err(),
                    "Queued observation survived stop"
                );
                Ok(())
            })();
            for handle in handles {
                unsafe {
                    PostMessageW(handle as HWND, WM_CANCELMODE, 0, 0);
                    PostMessageW(handle as HWND, WM_CLOSE, 0, 0);
                }
            }
            if restore_cursor {
                unsafe {
                    SetCursorPos(cursor.x, cursor.y);
                }
            }
            fixture
                .join()
                .map_err(|_| anyhow::anyhow!("Synthetic windows failed"))?;
            result
        }

        #[test]
        #[ignore = "requires an interactive Windows desktop"]
        fn observes_a_synthetic_window() -> Result<()> {
            let (send, receive) = std::sync::mpsc::channel();
            let fixture = thread::spawn(move || {
                let title: Vec<_> = "KarryCode window smoke test\0".encode_utf16().collect();
                let class: Vec<_> = "STATIC\0".encode_utf16().collect();
                let hwnd = unsafe {
                    CreateWindowExW(
                        0,
                        class.as_ptr(),
                        title.as_ptr(),
                        WS_OVERLAPPEDWINDOW,
                        80,
                        80,
                        400,
                        180,
                        std::ptr::null_mut(),
                        std::ptr::null_mut(),
                        std::ptr::null_mut(),
                        std::ptr::null_mut(),
                    )
                };
                if hwnd.is_null() {
                    let _ = send.send(0);
                    return;
                }
                unsafe {
                    ShowWindow(hwnd, SW_SHOWNOACTIVATE);
                }
                let _ = send.send(hwnd as usize);
                let mut message = MSG::default();
                while unsafe { GetMessageW(&mut message, std::ptr::null_mut(), 0, 0) } > 0 {
                    unsafe {
                        TranslateMessage(&message);
                        DispatchMessageW(&message);
                    }
                    if unsafe { IsWindow(hwnd) } == 0 {
                        break;
                    }
                }
            });
            let handle = receive.recv_timeout(Duration::from_secs(2))?;
            ensure!(handle != 0, "Could not create the test window");
            let mut session = Session::new(Window {
                handle,
                pid: std::process::id(),
                title: "KarryCode window smoke test".into(),
                process: process_name(std::process::id()),
            });
            let result = (|| -> Result<()> {
                let before = unsafe { GetForegroundWindow() };
                let mut access = Access {
                    approved: true,
                    browser: true,
                    desktop: true,
                    indicator: Some(Indicator::start()?),
                    ..Access::default()
                };
                let indicator = access.indicator.as_ref().unwrap();
                let hwnd = indicator.handle as HWND;
                let stop_hwnd = indicator.stop_handle as HWND;
                let flags = unsafe { GetWindowLongW(hwnd, GWL_EXSTYLE) } as u32;
                assert_eq!(
                    flags & (WS_EX_TRANSPARENT | WS_EX_NOACTIVATE),
                    WS_EX_TRANSPARENT | WS_EX_NOACTIVATE
                );
                assert!(!stop_hwnd.is_null());
                let stop_flags = unsafe { GetWindowLongW(stop_hwnd, GWL_EXSTYLE) } as u32;
                assert_eq!(
                    stop_flags & (WS_EX_TRANSPARENT | WS_EX_NOACTIVATE | WS_EX_LAYERED),
                    WS_EX_NOACTIVATE | WS_EX_LAYERED
                );
                assert_ne!(unsafe { IsWindowVisible(hwnd) }, 0);
                assert_ne!(unsafe { IsWindowVisible(stop_hwnd) }, 0);
                assert_ne!(unsafe { GetForegroundWindow() }, hwnd);
                assert_ne!(unsafe { GetForegroundWindow() }, stop_hwnd);
                if !before.is_null() && unsafe { IsWindow(before) } != 0 {
                    assert_eq!(unsafe { GetForegroundWindow() }, before);
                }
                // Windows must reserve the displayed chord until the indicator exits.
                let free = unsafe {
                    RegisterHotKey(std::ptr::null_mut(), 73, MOD_CONTROL, u32::from(VK_F8)) != 0
                };
                if free {
                    unsafe {
                        UnregisterHotKey(std::ptr::null_mut(), 73);
                    }
                }
                assert!(!free, "Ctrl+F8 was not reserved by the indicator");
                let stop = Arc::clone(&indicator.stop);
                ensure!(
                    unsafe { PostMessageW(stop_hwnd, WM_LBUTTONDOWN, 0, 0) } != 0,
                    "Could not click the test indicator stop button"
                );
                let deadline = Instant::now() + Duration::from_secs(2);
                while !access.paused() && Instant::now() < deadline {
                    thread::sleep(Duration::from_millis(10));
                }
                ensure!(access.paused(), "Mouse click on Stop was not observed");
                if !before.is_null() && unsafe { IsWindow(before) } != 0 {
                    assert_eq!(unsafe { GetForegroundWindow() }, before);
                }
                access.end_turn();
                // Verify Ctrl+F8 hotkey still stops a restarted indicator as well.
                access.resume();
                access.approved = true;
                access.indicator = Some(Indicator::start()?);
                let indicator2 = access.indicator.as_ref().unwrap();
                ensure!(
                    unsafe { PostMessageW(indicator2.handle as HWND, WM_HOTKEY, 1, 0) } != 0,
                    "Could not signal the test indicator"
                );
                let deadline = Instant::now() + Duration::from_secs(2);
                while !access.paused() && Instant::now() < deadline {
                    thread::sleep(Duration::from_millis(10));
                }
                ensure!(access.paused(), "Hotkey stop was not observed");
                access.end_turn();
                unsafe {
                    assert_ne!(
                        RegisterHotKey(std::ptr::null_mut(), 73, MOD_CONTROL, u32::from(VK_F8)),
                        0
                    );
                    UnregisterHotKey(std::ptr::null_mut(), 73);
                }
                assert!(!access.approved && !access.browser && !access.desktop);
                assert!(session.observe(false, &stop).is_err());
                let (text, _) = session.observe(false, &AtomicBool::new(false))?;
                assert!(text.contains("KarryCode window smoke test"));
                let stale = serde_json::json!({"window": session.window.id(), "observation": 0, "operation":"key", "key":"Enter"});
                let previous_id = session.observed.as_ref().unwrap().id;
                assert!(session.input(&stale, &AtomicBool::new(false)).is_err());
                ensure!(
                    session
                        .observed
                        .as_ref()
                        .is_some_and(|o| o.id != previous_id),
                    "Missing refreshed observation"
                );
                let (_, image) = session.observe(true, &AtomicBool::new(false))?;
                ensure!(
                    image.is_some_and(|image| image.starts_with("/9j/")),
                    "No captured JPEG"
                );
                Ok(())
            })();
            unsafe {
                PostMessageW(handle as HWND, WM_CLOSE, 0, 0);
            }
            fixture
                .join()
                .map_err(|_| anyhow::anyhow!("Test window stopped"))?;
            result
        }
    }
}
#[cfg(windows)]
pub use windows::*;
