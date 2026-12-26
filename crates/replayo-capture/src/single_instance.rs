//! Keeps one Replayo running at a time. Every extra copy would hold its own replay buffer, screen
//! capture and audio streams, so launching Replayo again brings the running window forward instead.

/// What this process should do about other copies of Replayo.
pub enum Launch {
    /// No other copy is running: start, and keep the guard for the life of the process.
    Start(InstanceGuard),
    /// A running copy was brought to the front: exit.
    AlreadyRunning,
}

/// Held by the running copy; released when it exits.
pub struct InstanceGuard {
    #[cfg(windows)]
    _mutex: Option<win::OwnedMutex>,
}

/// Claims the single running instance. `after_update` is set when the updater relaunched Replayo:
/// the copy still on screen is then the outgoing one, so wait for it to exit rather than show it.
pub fn claim(after_update: bool) -> Launch {
    #[cfg(windows)]
    {
        win::claim(after_update)
    }
    #[cfg(not(windows))]
    {
        let _ = after_update;
        Launch::Start(InstanceGuard {})
    }
}

#[cfg(windows)]
#[allow(unsafe_code)]
mod win {
    use std::time::{Duration, Instant};

    use windows::Win32::Foundation::{
        CloseHandle, HANDLE, HWND, LPARAM, WAIT_ABANDONED, WAIT_OBJECT_0,
    };
    use windows::Win32::System::Threading::{CreateMutexW, ReleaseMutex, WaitForSingleObject};
    use windows::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetWindowTextLengthW, GetWindowTextW, GetWindowThreadProcessId, IsIconic,
        IsWindowVisible, SW_RESTORE, SW_SHOW, SetForegroundWindow, ShowWindow,
    };
    use windows::core::{BOOL, PCWSTR, w};

    use super::{InstanceGuard, Launch};
    use crate::game_detect::pids_of_same_executable;

    const MUTEX_NAME: PCWSTR = w!("Local\\JavacrafterDevelopment.Replayo.Instance");
    /// How long another copy may hold the claim without ever showing a window, which means it hung
    /// while starting or exiting. After that this copy starts anyway, so Replayo always opens.
    const UNRESPONSIVE_AFTER: Duration = Duration::from_secs(12);
    const POLL_MS: u32 = 150;

    pub struct OwnedMutex(HANDLE);

    impl OwnedMutex {
        fn open(name: PCWSTR) -> Option<Self> {
            // SAFETY: `name` is a NUL-terminated wide string; no security attributes are passed.
            unsafe { CreateMutexW(None, false, name) }.ok().map(Self)
        }

        /// Whether this thread owns the mutex after waiting up to `ms`.
        fn acquire(&self, ms: u32) -> bool {
            // SAFETY: `self.0` is a valid mutex handle until drop.
            let res = unsafe { WaitForSingleObject(self.0, ms) };
            res == WAIT_OBJECT_0 || res == WAIT_ABANDONED
        }
    }

    impl Drop for OwnedMutex {
        fn drop(&mut self) {
            // SAFETY: releasing a mutex this thread does not own only returns an error, and the
            // handle is owned by `self`.
            unsafe {
                let _ = ReleaseMutex(self.0);
                let _ = CloseHandle(self.0);
            }
        }
    }

    pub fn claim(after_update: bool) -> Launch {
        claim_named(MUTEX_NAME, after_update, UNRESPONSIVE_AFTER, show_running_window)
    }

    pub(super) fn claim_named(
        name: PCWSTR,
        after_update: bool,
        give_up_after: Duration,
        show_running: impl Fn() -> bool,
    ) -> Launch {
        let start = |mutex| Launch::Start(InstanceGuard { _mutex: mutex });
        let Some(mutex) = OwnedMutex::open(name) else {
            return start(None);
        };
        let began = Instant::now();
        let mut wait_ms = 0;
        while !mutex.acquire(wait_ms) {
            if !after_update && show_running() {
                log::info!("Replayo is open already; showing its window");
                return Launch::AlreadyRunning;
            }
            if began.elapsed() >= give_up_after {
                log::warn!("Another Replayo process is not responding; starting a new one");
                return start(None);
            }
            wait_ms = POLL_MS;
        }
        log::debug!("This is the only Replayo, after waiting {} ms", began.elapsed().as_millis());
        start(Some(mutex))
    }

    struct Search {
        pids: Vec<u32>,
        found: Option<HWND>,
    }

    fn show_running_window() -> bool {
        let mut search = Search {
            pids: pids_of_same_executable(),
            found: None,
        };
        let ptr = (&mut search as *mut Search) as isize;
        // SAFETY: `ptr` points to `search`, which outlives the synchronous `EnumWindows` call.
        let _ = unsafe { EnumWindows(Some(find_window), LPARAM(ptr)) };
        let Some(hwnd) = search.found else {
            return false;
        };
        // SAFETY: plain window-management calls; a stale handle only makes them fail.
        unsafe {
            if !IsWindowVisible(hwnd).as_bool() {
                let _ = ShowWindow(hwnd, SW_SHOW);
            }
            if IsIconic(hwnd).as_bool() {
                let _ = ShowWindow(hwnd, SW_RESTORE);
            }
            let _ = SetForegroundWindow(hwnd);
        }
        true
    }

    fn window_title(hwnd: HWND) -> String {
        // SAFETY: Read-only window title length query.
        let len = unsafe { GetWindowTextLengthW(hwnd) };
        if len <= 0 || len > 128 {
            return String::new();
        }
        let mut buf = vec![0u16; len as usize + 1];
        // SAFETY: `buf` has capacity `len + 1` for the title and NUL terminator.
        let written = unsafe { GetWindowTextW(hwnd, &mut buf) };
        String::from_utf16_lossy(&buf[..written.max(0) as usize])
    }

    unsafe extern "system" fn find_window(hwnd: HWND, lparam: LPARAM) -> BOOL {
        // SAFETY: `lparam` is the `Search` passed by `show_running_window`, alive for this call.
        let search = unsafe { &mut *(lparam.0 as *mut Search) };
        let mut pid = 0u32;
        // SAFETY: `pid` is a valid out pointer.
        unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
        if !search.pids.contains(&pid) {
            return BOOL(1);
        }
        // Replayo's main window is titled "Replayo" even while hidden in the system tray;
        // overlay, splash, and tray helper windows have empty titles.
        if window_title(hwnd) == "Replayo" {
            search.found = Some(hwnd);
            return BOOL(0);
        }
        BOOL(1)
    }
}

#[cfg(all(test, windows))]
mod tests {
    use std::time::Duration;

    use windows::core::w;

    use super::{Launch, win::claim_named};

    #[test]
    fn second_launch_shows_the_first_and_a_hung_first_is_not_waited_on_forever() {
        let name = w!("Local\\Replayo.Test.SingleInstance");
        let wait = Duration::from_millis(400);
        let first = claim_named(name, false, wait, || false);
        assert!(matches!(first, Launch::Start(_)));
        // A mutex is re-entrant on its own thread, so the second launch runs on another one.
        let second = |shows: bool| {
            std::thread::spawn(move || {
                matches!(
                    claim_named(w!("Local\\Replayo.Test.SingleInstance"), false, wait, || shows),
                    Launch::AlreadyRunning
                )
            })
            .join()
            .expect("second launch")
        };
        assert!(second(true), "a running window is shown and the second copy exits");
        assert!(!second(false), "a copy with no window does not block launching");
        drop(first);
        assert!(!second(true), "the claim is free once the first copy exits");
    }
}
