use replayo_core::{CustomGameRule, DetectedGame};

#[derive(Clone, Debug)]
pub struct RunningWindow {
    pub pid: u32,
    pub exe_name: String,
    pub exe_path: String,
    pub title: String,
    pub is_fullscreen: bool,
    pub resolution: (u32, u32),
}

/// Detects the active game (like Medal.tv: checks foreground window first, and if Replayo or
/// desktop shell is focused, checks visible running game windows).
pub fn detect_active_game(custom_rules: &[CustomGameRule]) -> Option<DetectedGame> {
    #[cfg(windows)]
    {
        win::detect_active_game_win(custom_rules)
    }
    #[cfg(not(windows))]
    {
        let _ = custom_rules;
        None
    }
}

/// Lists visible application windows so users can also manually pick a capture target or add a game rule.
pub fn list_visible_windows() -> Vec<RunningWindow> {
    #[cfg(windows)]
    {
        win::list_visible_windows_win()
    }
    #[cfg(not(windows))]
    {
        Vec::new()
    }
}

/// Finds root process IDs matching any executable name in `exe_names` (e.g. `Discord.exe`).
/// Selecting the root process of an Electron/Chromium app ensures WASAPI process-tree loopback
/// captures audio from all child renderer/audio utility processes.
pub fn find_root_pids_for_names(exe_names: &[String]) -> Vec<u32> {
    #[cfg(windows)]
    {
        win::find_root_pids_win(exe_names)
    }
    #[cfg(not(windows))]
    {
        let _ = exe_names;
        Vec::new()
    }
}

#[cfg(windows)]
#[allow(unsafe_code)]
mod win {
    use super::RunningWindow;
    use replayo_core::{CustomGameRule, DetectedGame, classify_process};
    use std::collections::{HashMap, HashSet};
    use std::path::Path;
    use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, RECT};
    use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow};
    use windows::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
    };
    use windows::Win32::System::Threading::{OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW};
    use windows::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetForegroundWindow, GetWindowRect, GetWindowTextLengthW, GetWindowTextW, GetWindowThreadProcessId, IsIconic,
        IsWindowVisible,
    };
    use windows::core::{BOOL, PWSTR};

    pub fn detect_active_game_win(custom_rules: &[CustomGameRule]) -> Option<DetectedGame> {
        // SAFETY: Win32 window handle query is read-only.
        let fg = unsafe { GetForegroundWindow() };
        if !fg.is_invalid()
            && let Some(info) = inspect_hwnd(fg)
            && let Some(game) = classify_process(
                &info.exe_name,
                &info.exe_path,
                &info.title,
                info.pid,
                info.is_fullscreen,
                info.resolution,
                custom_rules,
            )
        {
            return Some(game);
        }

        // If the foreground window is Replayo, Discord, or browser while a game runs in background,
        // inspect visible windows so the user still sees their active game detected.
        let windows = list_visible_windows_win();
        let mut best: Option<DetectedGame> = None;
        for w in windows {
            if let Some(game) = classify_process(
                &w.exe_name,
                &w.exe_path,
                &w.title,
                w.pid,
                w.is_fullscreen,
                w.resolution,
                custom_rules,
            ) {
                if game.from_catalog || game.is_fullscreen {
                    return Some(game);
                }
                if best.is_none() {
                    best = Some(game);
                }
            }
        }
        best
    }

    pub fn list_visible_windows_win() -> Vec<RunningWindow> {
        let mut out: Vec<RunningWindow> = Vec::new();
        let ptr = (&mut out as *mut Vec<RunningWindow>) as isize;
        // SAFETY: `ptr` points to `out` on the current stack frame for the duration of EnumWindows.
        let _ = unsafe { EnumWindows(Some(enum_cb), LPARAM(ptr)) };
        out
    }

    unsafe extern "system" fn enum_cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
        // SAFETY: `lparam` was passed by `list_visible_windows_win` and lives for this call.
        let out = unsafe { &mut *(lparam.0 as *mut Vec<RunningWindow>) };
        // SAFETY: read-only window visibility check.
        if unsafe { !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() } {
            return BOOL(1);
        }
        if let Some(info) = inspect_hwnd(hwnd)
            && !info.title.is_empty()
        {
            out.push(info);
        }
        BOOL(1)
    }

    fn inspect_hwnd(hwnd: HWND) -> Option<RunningWindow> {
        let mut pid = 0u32;
        // SAFETY: valid out pointer to stack u32.
        unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
        if pid == 0 {
            return None;
        }
        let title = window_title(hwnd);
        let exe_path = process_image_path(pid).unwrap_or_default();
        let exe_name = Path::new(&exe_path)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("")
            .to_string();
        if exe_name.is_empty() {
            return None;
        }
        let (is_fullscreen, resolution) = window_bounds(hwnd);
        Some(RunningWindow {
            pid,
            exe_name,
            exe_path,
            title,
            is_fullscreen,
            resolution,
        })
    }

    fn window_title(hwnd: HWND) -> String {
        // SAFETY: HWND checked valid by caller.
        let len = unsafe { GetWindowTextLengthW(hwnd) };
        if len <= 0 || len > 512 {
            return String::new();
        }
        let mut buf = vec![0u16; len as usize + 1];
        // SAFETY: buf has len + 1 capacity.
        let written = unsafe { GetWindowTextW(hwnd, &mut buf) };
        String::from_utf16_lossy(&buf[..written.max(0) as usize]).trim().to_string()
    }

    fn process_image_path(pid: u32) -> Option<String> {
        // SAFETY: opens process handle for read-only image path query and closes immediately.
        let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()? };
        let mut buf = vec![0u16; 1024];
        let mut len = buf.len() as u32;
        // SAFETY: valid handle and buffer pointer/length.
        let ok = unsafe {
            QueryFullProcessImageNameW(handle, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len).is_ok()
        };
        // SAFETY: handle is valid and owned here.
        let _ = unsafe { CloseHandle(handle) };
        ok.then(|| String::from_utf16_lossy(&buf[..len as usize]))
    }

    fn window_bounds(hwnd: HWND) -> (bool, (u32, u32)) {
        let mut rect = RECT::default();
        // SAFETY: valid RECT pointer.
        if unsafe { GetWindowRect(hwnd, &mut rect).is_err() } {
            return (false, (1920, 1080));
        }
        let w = (rect.right - rect.left).max(0) as u32;
        let h = (rect.bottom - rect.top).max(0) as u32;
        // SAFETY: valid HWND.
        let hmon = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
        let mut mi = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        // SAFETY: valid HMONITOR and MONITORINFO initialized with cbSize.
        if unsafe { GetMonitorInfoW(hmon, &mut mi).as_bool() } {
            let mon = mi.rcMonitor;
            let mw = (mon.right - mon.left).max(1) as u32;
            let mh = (mon.bottom - mon.top).max(1) as u32;
            let covers = rect.left <= mon.left + 2
                && rect.top <= mon.top + 2
                && rect.right >= mon.right - 2
                && rect.bottom >= mon.bottom - 2;
            return (covers, (w.max(mw), h.max(mh)));
        }
        (false, (w.max(1920), h.max(1080)))
    }

    pub fn find_root_pids_win(exe_names: &[String]) -> Vec<u32> {
        let targets: HashSet<String> = exe_names.iter().map(|s| s.trim().to_ascii_lowercase()).collect();
        if targets.is_empty() {
            return Vec::new();
        }
        // SAFETY: ToolHelp snapshot is read-only.
        let Ok(snap) = (unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) }) else {
            return Vec::new();
        };
        let mut entries: HashMap<u32, (u32, String)> = HashMap::new();
        let mut entry = PROCESSENTRY32W {
            dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        // SAFETY: `entry.dwSize` is initialized properly.
        if unsafe { Process32FirstW(snap, &mut entry).is_ok() } {
            loop {
                let end = entry.szExeFile.iter().position(|&c| c == 0).unwrap_or(entry.szExeFile.len());
                let name = String::from_utf16_lossy(&entry.szExeFile[..end]).to_ascii_lowercase();
                entries.insert(entry.th32ProcessID, (entry.th32ParentProcessID, name));
                // SAFETY: `entry.dwSize` stays valid.
                if unsafe { Process32NextW(snap, &mut entry).is_err() } {
                    break;
                }
            }
        }
        // SAFETY: snapshot handle is valid and owned here.
        let _ = unsafe { CloseHandle(snap) };

        let mut roots = Vec::new();
        for (&pid, (ppid, name)) in &entries {
            if targets.contains(name) {
                let parent_same = entries.get(ppid).is_some_and(|(_, pname)| targets.contains(pname));
                if !parent_same {
                    roots.push(pid);
                }
            }
        }
        roots.sort_unstable();
        roots
    }
}
