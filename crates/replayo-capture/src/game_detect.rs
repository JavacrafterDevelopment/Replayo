//! Anti-cheat-safe game and open-application detection.
//!
//! Uses only read-only OS window enumeration (`EnumWindows`) and process table snapshots
//! (`CreateToolhelp32Snapshot`) — NEVER calls `OpenProcess`, `ReadProcessMemory`, or DLL
//! injection on any game process, keeping Replayo compatible with kernel anti-cheats such as
//! BattlEye (Rainbow Six Siege), EA Anticheat / Javelin (Battlefield), Easy Anti-Cheat, and
//! Riot Vanguard.

use replayo_core::{CustomGameRule, DetectedGame};

#[derive(Clone, Debug)]
pub struct RunningWindow {
    pub pid: u32,
    pub hwnd: isize,
    pub exe_name: String,
    pub exe_path: String,
    pub title: String,
    /// The window of an app, which is not a part of Windows, covers its whole screen.
    pub is_fullscreen: bool,
    pub resolution: (u32, u32),
}

/// A configured voice-chat application (such as Discord, Vesktop, or TeamSpeak)
/// that is currently running on the computer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DetectedVoiceApp {
    pub name: String,
    pub exe_name: String,
    pub pid: u32,
}

/// Converts a voice-app executable name into a clean display name (e.g., `Discord.exe` -> `Discord`).
pub fn friendly_voice_app_name(exe_name: &str) -> String {
    let trimmed = exe_name.trim();
    match trimmed.to_ascii_lowercase().as_str() {
        "discord.exe" => "Discord".to_owned(),
        "discordptb.exe" => "Discord PTB".to_owned(),
        "discordcanary.exe" => "Discord Canary".to_owned(),
        "vesktop.exe" => "Vesktop".to_owned(),
        "teamspeak.exe" | "ts3client_win64.exe" => "TeamSpeak".to_owned(),
        _ => {
            if trimmed.len() > 4 && trimmed[trimmed.len() - 4..].eq_ignore_ascii_case(".exe") {
                trimmed[..trimmed.len() - 4].to_owned()
            } else {
                trimmed.to_owned()
            }
        }
    }
}

/// Detects the active game (foreground window first, then visible game windows, then minimized
/// game windows so Alt+Tabbing out of exclusive fullscreen keeps tracking the game) without
/// calling `OpenProcess`.
pub fn detect_active_game(
    custom_rules: &[CustomGameRule],
    prev_game_pid: Option<u32>,
) -> Option<DetectedGame> {
    #[cfg(windows)]
    {
        win::detect_active_game_win(custom_rules, prev_game_pid)
    }
    #[cfg(not(windows))]
    {
        let _ = (custom_rules, prev_game_pid);
        None
    }
}

/// Returns true when the given native window handle is currently minimized (`IsIconic`).
pub fn is_window_minimized(hwnd: isize) -> bool {
    #[cfg(windows)]
    {
        win::is_window_minimized_win(hwnd)
    }
    #[cfg(not(windows))]
    {
        let _ = hwnd;
        false
    }
}

/// Returns true when the foreground window belongs to `pid`.
pub fn is_pid_foreground(pid: u32) -> bool {
    #[cfg(windows)]
    {
        win::is_pid_foreground_win(pid)
    }
    #[cfg(not(windows))]
    {
        let _ = pid;
        true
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
    find_open_voice_apps(exe_names)
        .into_iter()
        .map(|app| app.pid)
        .collect()
}

/// Finds currently running voice-chat apps matching `exe_names`, returning one root entry per app.
pub fn find_open_voice_apps(exe_names: &[String]) -> Vec<DetectedVoiceApp> {
    #[cfg(windows)]
    {
        win::find_open_voice_apps_win(exe_names)
    }
    #[cfg(not(windows))]
    {
        let _ = exe_names;
        Vec::new()
    }
}

#[cfg(windows)]
pub(crate) use win::pids_of_same_executable;

#[cfg(windows)]
#[allow(unsafe_code)]
mod win {
    use super::{DetectedVoiceApp, RunningWindow, friendly_voice_app_name};
    use crate::app_window::{is_app_window, is_part_of_windows};
    use replayo_core::{CustomGameRule, DetectedGame, classify_process};
    use std::collections::{HashMap, HashSet};
    use std::ffi::c_void;
    use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, RECT};
    use windows::Win32::Graphics::Gdi::{
        GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow,
    };
    use windows::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
        TH32CS_SNAPPROCESS,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetForegroundWindow, GetWindowRect, GetWindowTextLengthW, GetWindowTextW,
        GetWindowThreadProcessId, IsIconic, IsWindowVisible,
    };
    use windows::core::BOOL;

    pub fn is_window_minimized_win(hwnd: isize) -> bool {
        if hwnd == 0 {
            return false;
        }
        // SAFETY: Read-only Win32 minimized check; invalid handles return false.
        unsafe { IsIconic(HWND(hwnd as *mut c_void)).as_bool() }
    }

    pub fn is_pid_foreground_win(pid: u32) -> bool {
        // SAFETY: Read-only Win32 foreground window lookup.
        let fg = unsafe { GetForegroundWindow() };
        if fg.is_invalid() {
            return false;
        }
        let mut fg_pid = 0u32;
        // SAFETY: Valid out pointer to stack `u32`.
        unsafe { GetWindowThreadProcessId(fg, Some(&mut fg_pid)) };
        fg_pid == pid
    }

    /// Captures a read-only OS process table snapshot (`pid -> (parent_pid, exe_name)`).
    /// Never opens handles to any target process (`OpenProcess` is not called), ensuring
    /// anti-cheat compatibility with BattlEye, EA Anticheat, EAC, and Vanguard.
    fn snapshot_processes() -> HashMap<u32, (u32, String)> {
        let mut entries = HashMap::new();
        // SAFETY: ToolHelp process snapshot is a read-only kernel table query.
        let Ok(snap) = (unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) }) else {
            return entries;
        };
        let mut entry = PROCESSENTRY32W {
            dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        // SAFETY: `entry.dwSize` is initialized before calling `Process32FirstW`.
        if unsafe { Process32FirstW(snap, &mut entry).is_ok() } {
            loop {
                let end = entry
                    .szExeFile
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(entry.szExeFile.len());
                let name = String::from_utf16_lossy(&entry.szExeFile[..end]);
                entries.insert(entry.th32ProcessID, (entry.th32ParentProcessID, name));
                // SAFETY: `entry.dwSize` remains valid across `Process32NextW` iterations.
                if unsafe { Process32NextW(snap, &mut entry).is_err() } {
                    break;
                }
            }
        }
        // SAFETY: `snap` is a valid owned snapshot handle.
        let _ = unsafe { CloseHandle(snap) };
        entries
    }

    /// Process IDs of other running copies of this executable, matched by file name.
    pub fn pids_of_same_executable() -> Vec<u32> {
        let own_pid = std::process::id();
        let procs = snapshot_processes();
        let Some((_, own_name)) = procs.get(&own_pid) else {
            return Vec::new();
        };
        procs
            .iter()
            .filter(|(pid, (_, name))| **pid != own_pid && name.eq_ignore_ascii_case(own_name))
            .map(|(pid, _)| *pid)
            .collect()
    }

    pub fn detect_active_game_win(
        custom_rules: &[CustomGameRule],
        prev_game_pid: Option<u32>,
    ) -> Option<DetectedGame> {
        let procs = snapshot_processes();
        // Pass 1: foreground window.
        // SAFETY: Win32 foreground window query is read-only.
        let fg = unsafe { GetForegroundWindow() };
        if !fg.is_invalid()
            && let Some(info) = inspect_hwnd(fg, &procs)
            && let Some(game) = game_in(&info, custom_rules)
        {
            return Some(game);
        }

        // Pass 2: visible non-minimized windows (borderless/windowed games behind Discord/browser).
        let windows = list_windows_with_procs(&procs, true);
        let mut best: Option<DetectedGame> = None;
        for (_, w) in windows.iter().filter(|(hwnd, _)| !is_iconic(*hwnd)) {
            if let Some(game) = game_in(w, custom_rules) {
                if game.from_catalog || game.is_fullscreen {
                    return Some(game);
                }
                if best.is_none() {
                    best = Some(game);
                }
            }
        }
        if best.is_some() {
            return best;
        }

        // Pass 3: minimized windows (e.g., exclusive-fullscreen game minimized during Alt+Tab).
        // Keep tracking the game so Replayo does not switch to "Desktop Capture" mid-Alt-Tab.
        for (_, mut w) in windows.into_iter().filter(|(hwnd, _)| is_iconic(*hwnd)) {
            if prev_game_pid == Some(w.pid) {
                w.is_fullscreen = true;
            }
            if let Some(game) = game_in(&w, custom_rules) {
                if game.from_catalog || prev_game_pid == Some(w.pid) {
                    return Some(game);
                }
            }
        }
        None
    }

    fn is_iconic(hwnd: HWND) -> bool {
        // SAFETY: Read-only minimized window check.
        unsafe { IsIconic(hwnd).as_bool() }
    }

    fn game_in(window: &RunningWindow, custom_rules: &[CustomGameRule]) -> Option<DetectedGame> {
        let mut game = classify_process(
            &window.exe_name,
            &window.exe_path,
            &window.title,
            window.pid,
            window.is_fullscreen,
            window.resolution,
            custom_rules,
        )?;
        game.hwnd = window.hwnd;
        Some(game)
    }

    pub fn list_visible_windows_win() -> Vec<RunningWindow> {
        let procs = snapshot_processes();
        list_windows_with_procs(&procs, false)
            .into_iter()
            .filter(|(hwnd, _)| is_app_window(*hwnd))
            .map(|(_, window)| window)
            .collect()
    }

    struct EnumCtx<'a> {
        procs: &'a HashMap<u32, (u32, String)>,
        include_minimized: bool,
        out: Vec<(HWND, RunningWindow)>,
    }

    fn list_windows_with_procs(
        procs: &HashMap<u32, (u32, String)>,
        include_minimized: bool,
    ) -> Vec<(HWND, RunningWindow)> {
        let mut ctx = EnumCtx {
            procs,
            include_minimized,
            out: Vec::new(),
        };
        let ptr = (&mut ctx as *mut EnumCtx<'_>) as isize;
        // SAFETY: `ptr` points to `ctx` on the current stack frame for the duration of `EnumWindows`.
        let _ = unsafe { EnumWindows(Some(enum_cb), LPARAM(ptr)) };
        ctx.out
    }

    unsafe extern "system" fn enum_cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
        // SAFETY: `lparam` was passed by `list_windows_with_procs` and lives for this call.
        let ctx = unsafe { &mut *(lparam.0 as *mut EnumCtx<'_>) };
        // SAFETY: read-only window visibility check.
        let visible = unsafe { IsWindowVisible(hwnd).as_bool() };
        if !visible || (!ctx.include_minimized && is_iconic(hwnd)) {
            return BOOL(1);
        }
        if let Some(info) = inspect_hwnd(hwnd, ctx.procs)
            && !info.title.is_empty()
        {
            ctx.out.push((hwnd, info));
        }
        BOOL(1)
    }

    fn inspect_hwnd(hwnd: HWND, procs: &HashMap<u32, (u32, String)>) -> Option<RunningWindow> {
        let mut pid = 0u32;
        // SAFETY: valid out pointer to stack `u32`.
        unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
        // Replayo's own windows are never a game. Asking one for its title also waits for the UI
        // thread, which at exit is itself waiting for the capture thread that runs this.
        if pid == 0 || pid == std::process::id() {
            return None;
        }
        let title = window_title(hwnd);
        let exe_name = procs.get(&pid).map(|(_, n)| n.clone()).unwrap_or_default();
        if exe_name.is_empty() {
            return None;
        }
        let (covers_screen, resolution) = window_bounds(hwnd);
        let is_fullscreen =
            !is_iconic(hwnd) && covers_screen && is_app_window(hwnd) && !is_part_of_windows(pid);
        Some(RunningWindow {
            pid,
            hwnd: hwnd.0 as isize,
            exe_name,
            exe_path: String::new(),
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
        // SAFETY: buf has `len + 1` capacity.
        let written = unsafe { GetWindowTextW(hwnd, &mut buf) };
        String::from_utf16_lossy(&buf[..written.max(0) as usize])
            .trim()
            .to_string()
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
        // SAFETY: valid HMONITOR and MONITORINFO initialized with `cbSize`.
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

    pub fn find_open_voice_apps_win(exe_names: &[String]) -> Vec<DetectedVoiceApp> {
        let targets: HashSet<String> = exe_names
            .iter()
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty())
            .collect();
        if targets.is_empty() {
            return Vec::new();
        }
        let entries = snapshot_processes();
        let mut found: Vec<DetectedVoiceApp> = Vec::new();
        let mut seen_exes: HashSet<String> = HashSet::new();

        let mut candidates: Vec<(u32, u32, &String)> = entries
            .iter()
            .map(|(&pid, (ppid, name))| (pid, *ppid, name))
            .collect();
        candidates.sort_by_key(|(pid, _, _)| *pid);

        for (pid, ppid, name) in candidates {
            let lower = name.to_ascii_lowercase();
            if !targets.contains(&lower) {
                continue;
            }
            let parent_same = entries
                .get(&ppid)
                .is_some_and(|(_, pname)| targets.contains(&pname.to_ascii_lowercase()));
            if !parent_same && seen_exes.insert(lower) {
                found.push(DetectedVoiceApp {
                    name: friendly_voice_app_name(name),
                    exe_name: name.clone(),
                    pid,
                });
            }
        }
        found
    }
}

#[cfg(test)]
mod tests {
    use super::friendly_voice_app_name;

    #[test]
    fn maps_voice_process_names_to_clean_labels() {
        assert_eq!(friendly_voice_app_name("Discord.exe"), "Discord");
        assert_eq!(friendly_voice_app_name("DiscordPTB.exe"), "Discord PTB");
        assert_eq!(friendly_voice_app_name("vesktop.exe"), "Vesktop");
        assert_eq!(friendly_voice_app_name("ts3client_win64.exe"), "TeamSpeak");
        assert_eq!(friendly_voice_app_name("Mumble.exe"), "Mumble");
    }
}
