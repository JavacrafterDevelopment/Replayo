//! Takes away the copy of Replayo that versions up to 0.3.2 installed for all users of the
//! computer.
//!
//! That copy lies in Program Files, where every update needs an administrator. Newer versions
//! install for the current user only. Windows treats the two as different programs, so installing
//! the new one leaves the old one behind, and only an administrator may remove it: this is the
//! last time Replayo asks for one.

/// Why the old copy is still there.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NotRemoved {
    /// The user answered no to Windows' question.
    Declined,
    Failed(String),
}

#[cfg(windows)]
pub use win::{OldInstall, set_installed_version};

#[cfg(not(windows))]
pub struct OldInstall;

#[cfg(not(windows))]
impl OldInstall {
    pub fn find() -> Option<Self> {
        None
    }

    pub fn remove(&self) -> Result<(), NotRemoved> {
        Ok(())
    }
}

/// Tells Windows' list of installed apps which version is installed now.
#[cfg(not(windows))]
pub fn set_installed_version(_version: &str) {}

#[cfg(windows)]
#[allow(unsafe_code)]
mod win {
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};

    use windows::Win32::Foundation::{
        CloseHandle, ERROR_CANCELLED, ERROR_SUCCESS, HWND, LPARAM, WAIT_OBJECT_0, WPARAM,
    };
    use windows::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, REG_SZ, RRF_RT_REG_SZ, RegGetValueW,
        RegSetKeyValueW,
    };
    use windows::Win32::System::Threading::{
        GetExitCodeProcess, OpenMutexW, OpenProcess, PROCESS_NAME_WIN32,
        PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_TERMINATE, QueryFullProcessImageNameW,
        SYNCHRONIZATION_SYNCHRONIZE, TerminateProcess, WaitForSingleObject,
    };
    use windows::Win32::UI::Shell::{
        SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetWindowTextLengthW, GetWindowThreadProcessId, IsWindowVisible,
        PostMessageW, SW_HIDE, WM_CLOSE,
    };
    use windows::core::{BOOL, HSTRING, PCWSTR, PWSTR, w};

    use super::NotRemoved;
    use crate::game_detect::pids_of_same_executable;

    const REPLAYO_KEY: PCWSTR = w!("Software\\JavacrafterDevelopment\\Replayo");
    const APPS_KEY: PCWSTR =
        w!("Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\Replayo");

    /// Longest wait for the installer that just ran, and for the removal.
    const INSTALLER_TIMEOUT: Duration = Duration::from_secs(120);
    const REMOVAL_TIMEOUT_MS: u32 = 180_000;

    pub struct OldInstall {
        product_code: String,
        dir: PathBuf,
    }

    impl OldInstall {
        /// The old copy, unless there is none or this is it.
        pub fn find() -> Option<Self> {
            let product_code = read_text(HKEY_LOCAL_MACHINE, REPLAYO_KEY, w!("ProductCode"))?;
            let dir = PathBuf::from(read_text(HKEY_LOCAL_MACHINE, REPLAYO_KEY, w!("InstallDir"))?);
            let own = std::env::current_exe().ok()?;
            log::info!("A copy for all users is installed in {}", dir.display());
            // It becomes part of a command that an administrator runs.
            let is_code = product_code.len() == 38
                && product_code.starts_with('{')
                && product_code.ends_with('}')
                && product_code[1..37].bytes().all(|b| b.is_ascii_hexdigit() || b == b'-');
            (is_code && !is_inside(&own, &dir)).then_some(Self { product_code, dir })
        }

        /// Closes and removes the old copy. Settings, clips and projects stay. Windows asks the
        /// user for permission.
        pub fn remove(&self) -> Result<(), NotRemoved> {
            let done = AtomicBool::new(false);
            std::thread::scope(|scope| {
                // The old updater starts the old copy again as soon as the installer has ended.
                scope.spawn(|| {
                    while !done.load(Ordering::Relaxed) {
                        self.close_old_copies();
                        std::thread::sleep(Duration::from_millis(250));
                    }
                });
                wait_for_installer();
                log::info!("Asking Windows Installer to remove {}", self.product_code);
                let result = self.uninstall();
                done.store(true, Ordering::Relaxed);
                result
            })
        }

        fn uninstall(&self) -> Result<(), NotRemoved> {
            // Without the property the old installer would delete the settings as well.
            let arguments =
                HSTRING::from(format!("/x {} /qn /norestart REPLAYO_SKIP_CA=1", self.product_code));
            let mut info = SHELLEXECUTEINFOW {
                cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
                fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC,
                lpVerb: w!("runas"),
                lpFile: w!("msiexec.exe"),
                lpParameters: PCWSTR(arguments.as_ptr()),
                nShow: SW_HIDE.0,
                ..Default::default()
            };
            // SAFETY: `info` and the strings it points to outlive the call.
            if let Err(err) = unsafe { ShellExecuteExW(&mut info) } {
                return Err(if err.code() == ERROR_CANCELLED.to_hresult() {
                    NotRemoved::Declined
                } else {
                    NotRemoved::Failed(err.to_string())
                });
            }
            let mut code = u32::MAX;
            // SAFETY: The handle is ours because of `SEE_MASK_NOCLOSEPROCESS`, and closed once.
            unsafe {
                if WaitForSingleObject(info.hProcess, REMOVAL_TIMEOUT_MS) == WAIT_OBJECT_0 {
                    let _ = GetExitCodeProcess(info.hProcess, &mut code);
                }
                let _ = CloseHandle(info.hProcess);
            }
            log::info!("Windows Installer ended with code {code}");
            match code {
                // Removed, not installed any more, or removed except for files in use.
                0 | 1605 | 3010 => Ok(()),
                code => Err(NotRemoved::Failed(format!("Windows Installer error {code}"))),
            }
        }

        /// Asks old copies with a window to close, which saves what they record. One without a
        /// window has nothing to lose: it only waits for this process to end.
        fn close_old_copies(&self) {
            for pid in pids_of_same_executable() {
                // SAFETY: The process may have ended, which makes the calls fail. The handle is
                // closed once.
                unsafe {
                    let access = PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_TERMINATE;
                    let Ok(process) = OpenProcess(access, false, pid) else {
                        continue;
                    };
                    let mut path = [0u16; 1024];
                    let mut len = path.len() as u32;
                    let known = QueryFullProcessImageNameW(
                        process,
                        PROCESS_NAME_WIN32,
                        PWSTR(path.as_mut_ptr()),
                        &mut len,
                    );
                    let path = PathBuf::from(String::from_utf16_lossy(&path[..len as usize]));
                    if known.is_ok() && is_inside(&path, &self.dir) && !ask_to_close(pid) {
                        log::info!("Ending the old copy (process {pid}), which has no window");
                        let _ = TerminateProcess(process, 0);
                    }
                    let _ = CloseHandle(process);
                }
            }
        }
    }

    fn is_inside(file: &Path, dir: &Path) -> bool {
        let lower = |p: &Path| p.to_string_lossy().trim_end_matches('\\').to_lowercase();
        file.parent().is_some_and(|parent| lower(parent) == lower(dir))
    }

    /// Whether the process has a window, which is then asked to close.
    fn ask_to_close(pid: u32) -> bool {
        struct Search {
            pid: u32,
            found: bool,
        }
        unsafe extern "system" fn visit(window: HWND, search: LPARAM) -> BOOL {
            // SAFETY: `search` points to the `Search` below, which outlives `EnumWindows`.
            let search = unsafe { &mut *(search.0 as *mut Search) };
            let mut pid = 0;
            // SAFETY: Reads the state of a window that may be gone by now, and posts a message.
            unsafe {
                GetWindowThreadProcessId(window, Some(&mut pid));
                if pid == search.pid
                    && IsWindowVisible(window).as_bool()
                    && GetWindowTextLengthW(window) > 0
                {
                    search.found = true;
                    let _ = PostMessageW(Some(window), WM_CLOSE, WPARAM(0), LPARAM(0));
                }
            }
            BOOL(1)
        }
        let mut search = Search { pid, found: false };
        // SAFETY: `search` outlives the call.
        let _ = unsafe { EnumWindows(Some(visit), LPARAM(&raw mut search as isize)) };
        search.found
    }

    /// Windows runs one installation at a time, and this process may have been started by one.
    fn wait_for_installer() {
        let started = Instant::now();
        while started.elapsed() < INSTALLER_TIMEOUT {
            // SAFETY: Only looks whether the installer's lock exists, and closes the handle.
            let running = unsafe {
                OpenMutexW(SYNCHRONIZATION_SYNCHRONIZE, false, w!("Global\\_MSIExecute"))
                    .map(|lock| CloseHandle(lock))
                    .is_ok()
            };
            if !running {
                log::debug!("No installer is running after {} ms", started.elapsed().as_millis());
                return;
            }
            std::thread::sleep(Duration::from_millis(300));
        }
    }

    fn read_text(root: HKEY, key: PCWSTR, name: PCWSTR) -> Option<String> {
        let mut text = [0u16; 1024];
        let mut size = size_of_val(&text) as u32;
        // SAFETY: `text` has room for `size` bytes, and the names are constant strings.
        let result = unsafe {
            RegGetValueW(
                root,
                key,
                name,
                RRF_RT_REG_SZ,
                None,
                Some(text.as_mut_ptr().cast()),
                Some(&mut size),
            )
        };
        let len = text.iter().position(|&c| c == 0)?;
        (result == ERROR_SUCCESS && len > 0).then(|| String::from_utf16_lossy(&text[..len]))
    }

    /// Tells Windows' list of installed apps which version is installed now.
    pub fn set_installed_version(version: &str) {
        let text = HSTRING::from(version);
        let size = (text.len() as u32 + 1) * 2;
        for (key, name) in [(APPS_KEY, w!("DisplayVersion")), (REPLAYO_KEY, w!("Version"))] {
            // Portable copies have no such entry, and must not get one.
            if read_text(HKEY_CURRENT_USER, key, name).is_some_and(|old| old != version) {
                // SAFETY: `text` is NUL-terminated and `size` bytes long with its NUL.
                let result = unsafe {
                    RegSetKeyValueW(
                        HKEY_CURRENT_USER,
                        key,
                        name,
                        REG_SZ.0,
                        Some(text.as_ptr().cast()),
                        size,
                    )
                };
                if result != ERROR_SUCCESS {
                    log::warn!("Installed version not updated: {result:?}");
                }
            }
        }
    }
}
