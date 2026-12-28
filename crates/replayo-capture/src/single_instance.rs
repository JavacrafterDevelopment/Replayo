//! Keeps one Replayo running at a time. Every extra copy would hold its own replay buffer, screen
//! capture and audio streams, so launching Replayo again brings the running window forward instead.
//!
//! Also hosts named-event IPC so `Replayo.exe --quit` (used by Javacrafter Launcher's Stop button
//! and the MSI uninstaller) can ask the running copy to exit cleanly instead of closing its window
//! to the system tray or force-terminating it.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

/// Exit code for `--quit` when the running copy was asked to exit cleanly.
pub const QUIT_ASKED: i32 = 0;
/// Exit code for `--quit` when no running copy of Replayo was found.
pub const QUIT_NOT_RUNNING: i32 = 1;
/// Exit code for `--quit` when the running copy is busy (recording, exporting, or has unsaved
/// editor changes) and will prompt in its own window instead of exiting immediately.
/// Matches Javacrafter Launcher's `QUIT_DEFERRED`.
pub const QUIT_DEFERRED: i32 = 2;

/// IPC commands delivered from another Replayo invocation (e.g. second launch or `--quit`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstanceCommand {
    Show,
    Quit,
}

/// Outcome of calling [`request_quit`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuitSignal {
    Asked,
    Busy,
    NotRunning,
}

impl QuitSignal {
    pub fn exit_code(self) -> i32 {
        match self {
            Self::Asked => QUIT_ASKED,
            Self::NotRunning => QUIT_NOT_RUNNING,
            Self::Busy => QUIT_DEFERRED,
        }
    }
}

type WakeCallback = Arc<dyn Fn() + Send + Sync>;

struct ControlInner {
    commands: Mutex<VecDeque<InstanceCommand>>,
    wake: Mutex<Option<WakeCallback>>,
    busy: AtomicBool,
    #[cfg(windows)]
    busy_event: Mutex<Option<Arc<win::OwnedEvent>>>,
}

/// Clonable handle for polling single-instance commands and reporting busy state to `--quit`.
#[derive(Clone)]
pub struct InstanceControl {
    inner: Arc<ControlInner>,
}

impl Default for InstanceControl {
    fn default() -> Self {
        Self::new()
    }
}

impl InstanceControl {
    pub fn new() -> Self {
        Self {
            inner: Arc::new(ControlInner {
                commands: Mutex::new(VecDeque::new()),
                wake: Mutex::new(None),
                busy: AtomicBool::new(false),
                #[cfg(windows)]
                busy_event: Mutex::new(None),
            }),
        }
    }

    pub fn set_wake(&self, wake: WakeCallback) {
        if let Ok(mut slot) = self.inner.wake.lock() {
            *slot = Some(wake);
        }
    }

    pub fn push_command(&self, cmd: InstanceCommand) {
        if let Ok(mut q) = self.inner.commands.lock() {
            q.push_back(cmd);
        }
        let wake = self.inner.wake.lock().ok().and_then(|slot| slot.clone());
        if let Some(wake) = wake {
            wake();
        }
    }

    pub fn poll_commands(&self) -> Vec<InstanceCommand> {
        let Ok(mut q) = self.inner.commands.lock() else {
            return Vec::new();
        };
        q.drain(..).collect()
    }

    pub fn set_busy(&self, busy: bool) {
        let prev = self.inner.busy.swap(busy, Ordering::SeqCst);
        #[cfg(windows)]
        if prev != busy
            && let Ok(slot) = self.inner.busy_event.lock()
            && let Some(event) = slot.as_ref()
        {
            event.set_state(busy);
        }
        #[cfg(not(windows))]
        let _ = prev;
    }

    #[cfg(any(test, windows))]
    pub fn is_busy(&self) -> bool {
        self.inner.busy.load(Ordering::SeqCst)
    }

    #[cfg(windows)]
    fn attach_busy_event(&self, event: Arc<win::OwnedEvent>) {
        event.set_state(self.is_busy());
        if let Ok(mut slot) = self.inner.busy_event.lock() {
            *slot = Some(event);
        }
    }
}

/// What this process should do about other copies of Replayo.
pub enum Launch {
    /// No other copy is running: start, and keep the guard for the life of the process.
    Start(InstanceGuard),
    /// A running copy was brought to the front: exit.
    AlreadyRunning,
}

/// Held by the running copy; released when it exits.
pub struct InstanceGuard {
    control: InstanceControl,
    #[cfg(windows)]
    _ipc: Option<win::IpcListener>,
    #[cfg(windows)]
    _mutex: Option<win::OwnedMutex>,
}

impl InstanceGuard {
    pub fn control(&self) -> InstanceControl {
        self.control.clone()
    }

    pub fn poll_commands(&self) -> Vec<InstanceCommand> {
        self.control.poll_commands()
    }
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
        Launch::Start(InstanceGuard {
            control: InstanceControl::new(),
        })
    }
}

/// Asks an already-running Replayo instance to quit cleanly (bypassing minimize-to-tray).
pub fn request_quit() -> QuitSignal {
    #[cfg(windows)]
    {
        win::request_quit()
    }
    #[cfg(not(windows))]
    {
        QuitSignal::NotRunning
    }
}

#[cfg(windows)]
#[allow(unsafe_code)]
mod win {
    use std::sync::Arc;
    use std::thread::{self, JoinHandle};
    use std::time::{Duration, Instant};

    use windows::Win32::Foundation::{
        CloseHandle, HANDLE, HWND, LPARAM, WAIT_ABANDONED, WAIT_OBJECT_0,
    };
    use windows::Win32::System::Threading::{
        CreateEventW, CreateMutexW, EVENT_MODIFY_STATE, INFINITE, OpenEventW, ReleaseMutex,
        ResetEvent, SYNCHRONIZATION_SYNCHRONIZE, SetEvent, WaitForMultipleObjects,
        WaitForSingleObject,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetWindowTextLengthW, GetWindowTextW, GetWindowThreadProcessId, IsIconic,
        IsWindowVisible, SW_RESTORE, SW_SHOW, SetForegroundWindow, ShowWindow,
    };
    use windows::core::{BOOL, PCWSTR, w};

    use super::{InstanceCommand, InstanceControl, InstanceGuard, Launch, QuitSignal};
    use crate::game_detect::pids_of_same_executable;

    const MUTEX_NAME: PCWSTR = w!("Local\\JavacrafterDevelopment.Replayo.Instance");
    const SHOW_EVENT_NAME: PCWSTR = w!("Local\\JavacrafterDevelopment.Replayo.Show");
    const QUIT_EVENT_NAME: PCWSTR = w!("Local\\JavacrafterDevelopment.Replayo.Quit");
    const BUSY_EVENT_NAME: PCWSTR = w!("Local\\JavacrafterDevelopment.Replayo.Busy");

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

    /// Thread-safe owner for a Win32 event handle.
    pub(super) struct OwnedEvent(isize);

    impl OwnedEvent {
        fn create(manual_reset: bool, name: Option<PCWSTR>) -> Option<Self> {
            let result = match name {
                // SAFETY: `name` is a valid NUL-terminated wide string with default security.
                Some(name) => unsafe { CreateEventW(None, manual_reset, false, name) },
                // SAFETY: creating an unnamed event with default security.
                None => unsafe { CreateEventW(None, manual_reset, false, PCWSTR::null()) },
            };
            result.ok().map(|h| Self(h.0 as isize))
        }

        fn raw(&self) -> HANDLE {
            HANDLE(self.0 as *mut std::ffi::c_void)
        }

        pub(super) fn signal(&self) {
            // SAFETY: `self.0` is a valid event handle until drop.
            let _ = unsafe { SetEvent(self.raw()) };
        }

        pub(super) fn set_state(&self, signaled: bool) {
            // SAFETY: `self.0` is a valid manual-reset event handle until drop.
            let _ = unsafe {
                if signaled {
                    SetEvent(self.raw())
                } else {
                    ResetEvent(self.raw())
                }
            };
        }
    }

    impl Drop for OwnedEvent {
        fn drop(&mut self) {
            // SAFETY: `self.0` is owned exclusively by this wrapper (shared via `Arc`).
            let _ = unsafe { CloseHandle(self.raw()) };
        }
    }

    pub(super) struct IpcListener {
        stop: Arc<OwnedEvent>,
        thread: Option<JoinHandle<()>>,
    }

    impl Drop for IpcListener {
        fn drop(&mut self) {
            self.stop.signal();
            if let Some(handle) = self.thread.take() {
                let _ = handle.join();
            }
        }
    }

    pub(super) fn start_listener(
        show_name: PCWSTR,
        quit_name: PCWSTR,
        busy_name: PCWSTR,
        control: InstanceControl,
    ) -> Option<IpcListener> {
        let stop = Arc::new(OwnedEvent::create(true, None)?);
        let show = Arc::new(OwnedEvent::create(false, Some(show_name))?);
        let quit = Arc::new(OwnedEvent::create(false, Some(quit_name))?);
        let busy = Arc::new(OwnedEvent::create(true, Some(busy_name))?);
        control.attach_busy_event(busy);

        let stop_t = Arc::clone(&stop);
        let show_t = Arc::clone(&show);
        let quit_t = Arc::clone(&quit);
        let thread = thread::Builder::new()
            .name("replayo-instance".to_owned())
            .spawn(move || listen_events(&stop_t, &show_t, &quit_t, &control))
            .map_err(|err| log::warn!("Single-instance IPC listener did not start: {err}"))
            .ok()?;
        Some(IpcListener {
            stop,
            thread: Some(thread),
        })
    }

    fn listen_events(
        stop: &OwnedEvent,
        show: &OwnedEvent,
        quit: &OwnedEvent,
        control: &InstanceControl,
    ) {
        let handles = [stop.raw(), show.raw(), quit.raw()];
        loop {
            // SAFETY: all handles stay alive via `Arc`s held by this thread for the whole loop.
            let waited = unsafe { WaitForMultipleObjects(&handles, false, INFINITE) };
            match waited {
                w if w == WAIT_OBJECT_0 => break,
                w if w.0 == WAIT_OBJECT_0.0 + 1 => control.push_command(InstanceCommand::Show),
                w if w.0 == WAIT_OBJECT_0.0 + 2 => control.push_command(InstanceCommand::Quit),
                _ => break,
            }
        }
    }

    fn signal_event(name: PCWSTR) -> bool {
        // SAFETY: `name` is a NUL-terminated wide string; handle is closed before returning.
        let Ok(handle) = (unsafe { OpenEventW(EVENT_MODIFY_STATE, false, name) }) else {
            return false;
        };
        // SAFETY: `handle` was opened with `EVENT_MODIFY_STATE` and is valid until `CloseHandle`.
        let ok = unsafe { SetEvent(handle) }.is_ok();
        // SAFETY: closing owned event handle.
        let _ = unsafe { CloseHandle(handle) };
        ok
    }

    fn is_event_signaled(name: PCWSTR) -> bool {
        // SAFETY: `name` is a NUL-terminated wide string; handle is closed before returning.
        let Ok(handle) = (unsafe { OpenEventW(SYNCHRONIZATION_SYNCHRONIZE, false, name) }) else {
            return false;
        };
        // SAFETY: `handle` was opened with `SYNCHRONIZATION_SYNCHRONIZE` for a zero-timeout poll.
        let signaled = unsafe { WaitForSingleObject(handle, 0) } == WAIT_OBJECT_0;
        // SAFETY: closing owned event handle.
        let _ = unsafe { CloseHandle(handle) };
        signaled
    }

    pub(super) fn request_quit_named(quit_name: PCWSTR, busy_name: PCWSTR) -> QuitSignal {
        let busy = is_event_signaled(busy_name);
        if !signal_event(quit_name) {
            return QuitSignal::NotRunning;
        }
        if busy {
            QuitSignal::Busy
        } else {
            QuitSignal::Asked
        }
    }

    pub fn request_quit() -> QuitSignal {
        request_quit_named(QUIT_EVENT_NAME, BUSY_EVENT_NAME)
    }

    pub fn claim(after_update: bool) -> Launch {
        match claim_named(MUTEX_NAME, after_update, UNRESPONSIVE_AFTER, show_running_window) {
            Launch::Start(mut guard) => {
                guard._ipc = start_listener(
                    SHOW_EVENT_NAME,
                    QUIT_EVENT_NAME,
                    BUSY_EVENT_NAME,
                    guard.control(),
                );
                Launch::Start(guard)
            }
            Launch::AlreadyRunning => Launch::AlreadyRunning,
        }
    }

    pub(super) fn claim_named(
        name: PCWSTR,
        after_update: bool,
        give_up_after: Duration,
        show_running: impl Fn() -> bool,
    ) -> Launch {
        let start = |mutex| {
            Launch::Start(InstanceGuard {
                control: InstanceControl::new(),
                _ipc: None,
                _mutex: mutex,
            })
        };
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
        let signaled = signal_event(SHOW_EVENT_NAME);
        let mut search = Search {
            pids: pids_of_same_executable(),
            found: None,
        };
        let ptr = (&mut search as *mut Search) as isize;
        // SAFETY: `ptr` points to `search`, which outlives the synchronous `EnumWindows` call.
        let _ = unsafe { EnumWindows(Some(find_window), LPARAM(ptr)) };
        let Some(hwnd) = search.found else {
            return signaled;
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

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;

    use super::{
        InstanceCommand, InstanceControl, QUIT_ASKED, QUIT_DEFERRED, QUIT_NOT_RUNNING, QuitSignal,
    };

    #[test]
    fn quit_signal_exit_codes_match_launcher_contract() {
        assert_eq!(QuitSignal::Asked.exit_code(), QUIT_ASKED);
        assert_eq!(QuitSignal::NotRunning.exit_code(), QUIT_NOT_RUNNING);
        assert_eq!(QuitSignal::Busy.exit_code(), QUIT_DEFERRED);
        assert_eq!(QUIT_DEFERRED, 2);
    }

    #[test]
    fn instance_control_queues_commands_wakes_and_tracks_busy() {
        let control = InstanceControl::new();
        let woke = Arc::new(AtomicBool::new(false));
        let woke_c = Arc::clone(&woke);
        control.set_wake(Arc::new(move || woke_c.store(true, Ordering::SeqCst)));

        control.push_command(InstanceCommand::Show);
        control.push_command(InstanceCommand::Quit);
        assert!(woke.load(Ordering::SeqCst));
        assert_eq!(
            control.poll_commands(),
            vec![InstanceCommand::Show, InstanceCommand::Quit]
        );
        assert!(control.poll_commands().is_empty());

        assert!(!control.is_busy());
        control.set_busy(true);
        assert!(control.is_busy());
        control.set_busy(false);
        assert!(!control.is_busy());
    }

    #[cfg(windows)]
    #[test]
    fn second_launch_shows_the_first_and_a_hung_first_is_not_waited_on_forever() {
        use std::time::Duration;
        use windows::core::w;

        use super::{Launch, win::claim_named};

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

    #[cfg(windows)]
    #[test]
    fn quit_named_event_reports_not_running_asked_and_busy() {
        use std::time::{Duration, Instant};
        use windows::core::{HSTRING, PCWSTR};

        use super::win::{request_quit_named, start_listener};

        let suffix = std::process::id();
        let show_s = HSTRING::from(format!("Local\\Replayo.Test.Show.{suffix}"));
        let quit_s = HSTRING::from(format!("Local\\Replayo.Test.Quit.{suffix}"));
        let busy_s = HSTRING::from(format!("Local\\Replayo.Test.Busy.{suffix}"));
        let (show, quit, busy) = (
            PCWSTR(show_s.as_ptr()),
            PCWSTR(quit_s.as_ptr()),
            PCWSTR(busy_s.as_ptr()),
        );

        assert_eq!(request_quit_named(quit, busy), QuitSignal::NotRunning);

        let control = InstanceControl::new();
        let listener = start_listener(show, quit, busy, control.clone()).expect("ipc listener");
        let wait_for_quit = || {
            let started = Instant::now();
            while started.elapsed() < Duration::from_secs(2) {
                if control.poll_commands().contains(&InstanceCommand::Quit) {
                    return true;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            false
        };

        assert_eq!(request_quit_named(quit, busy), QuitSignal::Asked);
        assert!(wait_for_quit(), "listener should deliver the first Quit command");

        control.set_busy(true);
        assert_eq!(request_quit_named(quit, busy), QuitSignal::Busy);
        assert!(wait_for_quit(), "listener should deliver the second Quit command");

        drop(listener);
        assert_eq!(request_quit_named(quit, busy), QuitSignal::NotRunning);
    }
}
