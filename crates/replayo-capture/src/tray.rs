//! Native Windows system tray (notification area) icon for keeping Replayo running in the
//! background when the main window is closed with `X`.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayAction {
    Show,
    SaveClip,
    ToggleRecording,
    Quit,
}

/// Owns the system tray icon thread and collects actions clicked by the user.
pub struct SystemTray {
    actions: Arc<Mutex<VecDeque<TrayAction>>>,
    #[cfg(windows)]
    _inner: Option<win::TrayHandle>,
}

impl SystemTray {
    /// Starts the tray icon thread. `wake` is called whenever an action is queued so the UI
    /// thread wakes up even while the main window is hidden.
    pub fn start(wake: Arc<dyn Fn() + Send + Sync>) -> Self {
        let actions = Arc::new(Mutex::new(VecDeque::new()));
        #[cfg(windows)]
        let _inner = win::start(Arc::clone(&actions), wake);
        #[cfg(not(windows))]
        let _ = wake;
        Self {
            actions,
            #[cfg(windows)]
            _inner,
        }
    }

    pub fn poll_actions(&self) -> Vec<TrayAction> {
        let Ok(mut q) = self.actions.lock() else {
            return Vec::new();
        };
        q.drain(..).collect()
    }
}

#[cfg(windows)]
#[allow(unsafe_code)]
mod win {
    use std::collections::VecDeque;
    use std::ffi::c_void;
    use std::mem::size_of;
    use std::os::windows::ffi::OsStrExt;
    use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::thread::{self, JoinHandle};

    use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::Shell::{
        ExtractIconExW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NOTIFYICONDATAW,
        Shell_NotifyIconW,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyIcon, DestroyMenu,
        DestroyWindow, DispatchMessageW, GetCursorPos, GetMessageW, HICON, IDI_APPLICATION,
        LoadIconW, MF_SEPARATOR, MF_STRING, MSG, PostMessageW, PostQuitMessage, RegisterClassW,
        RegisterWindowMessageW, SetForegroundWindow, TPM_NONOTIFY, TPM_RETURNCMD, TPM_RIGHTBUTTON,
        TrackPopupMenu, TranslateMessage, WINDOW_EX_STYLE, WINDOW_STYLE, WM_APP, WM_CANCELMODE,
        WM_CLOSE, WM_CONTEXTMENU, WM_DESTROY, WM_LBUTTONDBLCLK, WM_LBUTTONUP, WM_NULL,
        WM_RBUTTONUP, WNDCLASSW,
    };
    use windows::core::{PCWSTR, w};

    use super::TrayAction;

    const WM_TRAY: u32 = WM_APP + 1;
    const TRAY_ICON_ID: u32 = 1;
    const MENU_SHOW: usize = 1;
    const MENU_SAVE_CLIP: usize = 2;
    const MENU_TOGGLE_RECORD: usize = 3;
    const MENU_QUIT: usize = 4;

    struct TrayShared {
        actions: Arc<Mutex<VecDeque<TrayAction>>>,
        wake: Arc<dyn Fn() + Send + Sync>,
        taskbar_created_msg: u32,
        icon: isize,
    }

    static TRAY_SHARED: Mutex<Option<TrayShared>> = Mutex::new(None);

    pub struct TrayHandle {
        hwnd: Arc<AtomicIsize>,
        stop_requested: Arc<AtomicBool>,
        thread: Option<JoinHandle<()>>,
    }

    impl Drop for TrayHandle {
        fn drop(&mut self) {
            self.stop_requested.store(true, Ordering::SeqCst);
            let raw = self.hwnd.load(Ordering::SeqCst);
            if raw != 0 {
                let hwnd = HWND(raw as *mut c_void);
                // SAFETY: `WM_CANCELMODE` dismisses any open popup menu so `WM_CLOSE` is processed promptly.
                unsafe {
                    let _ = PostMessageW(Some(hwnd), WM_CANCELMODE, WPARAM(0), LPARAM(0));
                    let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
                }
            }
            if let Some(handle) = self.thread.take() {
                let _ = handle.join();
            }
        }
    }

    pub fn start(
        actions: Arc<Mutex<VecDeque<TrayAction>>>,
        wake: Arc<dyn Fn() + Send + Sync>,
    ) -> Option<TrayHandle> {
        let hwnd_slot = Arc::new(AtomicIsize::new(0));
        let stop_requested = Arc::new(AtomicBool::new(false));
        let hwnd_for_thread = Arc::clone(&hwnd_slot);
        let stop_for_thread = Arc::clone(&stop_requested);
        let thread = thread::Builder::new()
            .name("replayo-tray".to_owned())
            .spawn(move || run_tray(actions, wake, hwnd_for_thread, stop_for_thread))
            .map_err(|err| log::warn!("System tray thread did not start: {err}"))
            .ok()?;
        Some(TrayHandle {
            hwnd: hwnd_slot,
            stop_requested,
            thread: Some(thread),
        })
    }

    fn finish_tray(hwnd_slot: &AtomicIsize) {
        hwnd_slot.store(0, Ordering::SeqCst);
        let old_icon = TRAY_SHARED
            .lock()
            .ok()
            .and_then(|mut slot| slot.take())
            .map_or(0, |shared| shared.icon);
        if old_icon != 0 {
            // SAFETY: Icon was created by `ExtractIconExW` or `LoadIconW` (DestroyIcon safely ignores shared icons).
            let _ = unsafe { DestroyIcon(HICON(old_icon as *mut c_void)) };
        }
    }

    fn create_tray_window() -> Option<HWND> {
        // SAFETY: Fetching the current executable module handle.
        let Ok(hinstance) = (unsafe { GetModuleHandleW(None) }) else {
            log::warn!("System tray could not get module handle");
            return None;
        };
        let class_name = w!("ReplayoTrayWindow");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(wnd_proc),
            hInstance: hinstance.into(),
            lpszClassName: class_name,
            ..Default::default()
        };
        // SAFETY: `wc` is fully initialized with a static class name and valid `wnd_proc`.
        unsafe { RegisterClassW(&wc) };

        // Must be a top-level hidden window (not `HWND_MESSAGE`) so it receives `TaskbarCreated`
        // broadcasts when Windows Explorer restarts.
        // SAFETY: Standard hidden window creation with no title so single-instance ignores it.
        match unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                class_name,
                w!(""),
                WINDOW_STYLE(0),
                0,
                0,
                0,
                0,
                None,
                None,
                Some(hinstance.into()),
                None,
            )
        } {
            Ok(hwnd) => Some(hwnd),
            Err(_) => {
                log::warn!("System tray window could not be created");
                None
            }
        }
    }

    fn run_tray(
        actions: Arc<Mutex<VecDeque<TrayAction>>>,
        wake: Arc<dyn Fn() + Send + Sync>,
        hwnd_slot: Arc<AtomicIsize>,
        stop_requested: Arc<AtomicBool>,
    ) {
        if stop_requested.load(Ordering::SeqCst) {
            return;
        }
        // SAFETY: Registering a standard Windows broadcast message name.
        let taskbar_created_msg = unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) };
        let icon = load_tray_icon();
        if let Ok(mut slot) = TRAY_SHARED.lock() {
            *slot = Some(TrayShared {
                actions,
                wake,
                taskbar_created_msg,
                icon: icon.0 as isize,
            });
        }

        if stop_requested.load(Ordering::SeqCst) {
            finish_tray(&hwnd_slot);
            return;
        }
        let Some(hwnd) = create_tray_window() else {
            finish_tray(&hwnd_slot);
            return;
        };
        hwnd_slot.store(hwnd.0 as isize, Ordering::SeqCst);
        if stop_requested.load(Ordering::SeqCst) {
            // SAFETY: `hwnd` was created on this thread and no message loop has started yet.
            let _ = unsafe { DestroyWindow(hwnd) };
            finish_tray(&hwnd_slot);
            return;
        }

        add_tray_icon(hwnd, icon);

        let mut msg = MSG::default();
        // SAFETY: Standard Win32 message loop for the thread-owned tray window.
        while unsafe { GetMessageW(&mut msg, None, 0, 0) }.as_bool() {
            // SAFETY: Dispatches retrieved message to `wnd_proc`.
            unsafe {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        finish_tray(&hwnd_slot);
    }

    fn load_tray_icon() -> HICON {
        if let Ok(exe) = std::env::current_exe() {
            let wide: Vec<u16> = exe.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
            let mut small = HICON::default();
            // SAFETY: `wide` is NUL-terminated and `small` holds 1 output icon handle.
            let count = unsafe {
                ExtractIconExW(PCWSTR(wide.as_ptr()), 0, None, Some(&raw mut small), 1)
            };
            if count > 0 && !small.is_invalid() {
                return small;
            }
        }
        // SAFETY: Standard system icon fallback.
        unsafe { LoadIconW(None, IDI_APPLICATION) }.unwrap_or_default()
    }

    fn notify_data(hwnd: HWND, icon: HICON) -> NOTIFYICONDATAW {
        let mut tip = [0u16; 128];
        for (dst, ch) in tip.iter_mut().zip("Replayo".encode_utf16()) {
            *dst = ch;
        }
        NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd,
            uID: TRAY_ICON_ID,
            uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
            uCallbackMessage: WM_TRAY,
            hIcon: icon,
            szTip: tip,
            ..Default::default()
        }
    }

    fn add_tray_icon(hwnd: HWND, icon: HICON) {
        let data = notify_data(hwnd, icon);
        // SAFETY: `data` has initialized `cbSize`, valid `hwnd`, and NUL-terminated tooltip.
        if !unsafe { Shell_NotifyIconW(NIM_ADD, &data) }.as_bool() {
            log::warn!("Shell_NotifyIconW(NIM_ADD) failed");
        }
    }

    fn remove_tray_icon(hwnd: HWND) {
        let data = notify_data(hwnd, HICON::default());
        // SAFETY: Removes the tray icon owned by `hwnd` with id `TRAY_ICON_ID`.
        let _ = unsafe { Shell_NotifyIconW(NIM_DELETE, &data) };
    }

    fn push_action(action: TrayAction) {
        let target = TRAY_SHARED.lock().ok().and_then(|slot| {
            slot.as_ref()
                .map(|shared| (Arc::clone(&shared.actions), Arc::clone(&shared.wake)))
        });
        let Some((actions, wake)) = target else {
            return;
        };
        if let Ok(mut q) = actions.lock() {
            q.push_back(action);
        }
        wake();
    }

    fn show_context_menu(hwnd: HWND) {
        // SAFETY: Standard Win32 popup menu creation and display on the tray window thread.
        let Ok(menu) = (unsafe { CreatePopupMenu() }) else {
            return;
        };
        // SAFETY: Appending static menu items to a freshly created popup menu.
        unsafe {
            let _ = AppendMenuW(menu, MF_STRING, MENU_SHOW, w!("Open Replayo"));
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
            let _ = AppendMenuW(menu, MF_STRING, MENU_SAVE_CLIP, w!("Save Clip"));
            let _ = AppendMenuW(menu, MF_STRING, MENU_TOGGLE_RECORD, w!("Start / Stop Recording"));
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
            let _ = AppendMenuW(menu, MF_STRING, MENU_QUIT, w!("Quit Replayo"));
        }

        let mut pt = POINT::default();
        // SAFETY: `pt` is a valid stack POINT; `SetForegroundWindow` ensures the menu dismisses cleanly.
        let chosen = unsafe {
            let _ = SetForegroundWindow(hwnd);
            let _ = GetCursorPos(&mut pt);
            let id = TrackPopupMenu(
                menu,
                TPM_RIGHTBUTTON | TPM_NONOTIFY | TPM_RETURNCMD,
                pt.x,
                pt.y,
                Some(0),
                hwnd,
                None,
            );
            let _ = DestroyMenu(menu);
            let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
            id.0 as usize
        };

        let action = match chosen {
            MENU_SHOW => Some(TrayAction::Show),
            MENU_SAVE_CLIP => Some(TrayAction::SaveClip),
            MENU_TOGGLE_RECORD => Some(TrayAction::ToggleRecording),
            MENU_QUIT => Some(TrayAction::Quit),
            _ => None,
        };
        if let Some(action) = action {
            push_action(action);
        }
    }

    unsafe extern "system" fn wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        if msg == WM_TRAY {
            let event = (lparam.0 & 0xFFFF) as u32;
            match event {
                WM_LBUTTONUP | WM_LBUTTONDBLCLK => push_action(TrayAction::Show),
                WM_RBUTTONUP | WM_CONTEXTMENU => show_context_menu(hwnd),
                _ => {}
            }
            return LRESULT(0);
        }
        if msg == WM_DESTROY {
            remove_tray_icon(hwnd);
            // SAFETY: Ends the tray thread's `GetMessageW` loop after removing the icon.
            unsafe { PostQuitMessage(0) };
            return LRESULT(0);
        }
        let taskbar_recreated = TRAY_SHARED.lock().ok().and_then(|slot| {
            let shared = slot.as_ref()?;
            (shared.taskbar_created_msg != 0 && msg == shared.taskbar_created_msg)
                .then_some(shared.icon)
        });
        if let Some(icon_raw) = taskbar_recreated {
            let icon = HICON(icon_raw as *mut c_void);
            add_tray_icon(hwnd, icon);
            return LRESULT(0);
        }
        // SAFETY: Standard default window procedure forwarding.
        unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
    }
}
