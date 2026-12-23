//! Anti-cheat-safe global hotkey listener.
//!
//! Uses only Windows' official `RegisterHotKey` / `UnregisterHotKey` + `WM_HOTKEY` message
//! queue — NO `SetWindowsHookEx` keyboard hooks and NO `GetAsyncKeyState` polling loops —
//! ensuring full compatibility with BattlEye (Rainbow Six Siege), EA Anticheat (Battlefield),
//! Easy Anti-Cheat, and Riot Vanguard.

use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HotkeyAction {
    SaveClip,
    ToggleRecording,
    ToggleMicMute,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HotkeyConfig {
    pub clip: String,
    pub record: String,
    pub mic_mute: String,
}

/// Starts an anti-cheat-safe background global hotkey listener using Win32 `RegisterHotKey`.
pub fn spawn_hotkey_listener(
    initial: HotkeyConfig,
    tx: Sender<HotkeyAction>,
) -> HotkeyHandle {
    let config = Arc::new(Mutex::new(initial));
    let stop = Arc::new(AtomicBool::new(false));
    #[cfg(windows)]
    {
        let cfg = Arc::clone(&config);
        let stop_flag = Arc::clone(&stop);
        std::thread::Builder::new()
            .name("replayo-hotkeys".into())
            .spawn(move || win::run_loop(cfg, stop_flag, tx))
            .ok();
    }
    #[cfg(not(windows))]
    let _ = tx;
    HotkeyHandle { config, stop }
}

pub struct HotkeyHandle {
    config: Arc<Mutex<HotkeyConfig>>,
    stop: Arc<AtomicBool>,
}

impl HotkeyHandle {
    pub fn update(&self, next: HotkeyConfig) {
        if let Ok(mut g) = self.config.lock() {
            *g = next;
        }
    }
}

impl Drop for HotkeyHandle {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ParsedShortcut {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub vk: u16,
}

/// Parses human-readable shortcuts like `"F8"`, `"Alt+F10"`, `"Ctrl+Shift+R"` into Win32 virtual keys.
pub fn parse_shortcut(spec: &str) -> Option<ParsedShortcut> {
    let mut ctrl = false;
    let mut alt = false;
    let mut shift = false;
    let mut main_key: Option<&str> = None;

    for raw in spec.split('+') {
        let part = raw.trim();
        if part.eq_ignore_ascii_case("ctrl") || part.eq_ignore_ascii_case("control") {
            ctrl = true;
        } else if part.eq_ignore_ascii_case("alt") || part.eq_ignore_ascii_case("menu") {
            alt = true;
        } else if part.eq_ignore_ascii_case("shift") {
            shift = true;
        } else if !part.is_empty() {
            main_key = Some(part);
        }
    }

    let key = main_key?;
    let vk = parse_vk(key)?;
    Some(ParsedShortcut {
        ctrl,
        alt,
        shift,
        vk,
    })
}

fn parse_vk(key: &str) -> Option<u16> {
    let upper = key.trim().to_ascii_uppercase();
    if let Some(num) = upper.strip_prefix('F').and_then(|n| n.parse::<u16>().ok())
        && (1..=24).contains(&num)
    {
        return Some(0x6F + num); // VK_F1..VK_F24
    }
    if upper.len() == 1 {
        let b = upper.as_bytes()[0];
        if b.is_ascii_alphanumeric() {
            return Some(u16::from(b));
        }
    }
    match upper.as_str() {
        "INSERT" | "INS" => Some(0x2D),
        "DELETE" | "DEL" => Some(0x2E),
        "HOME" => Some(0x24),
        "END" => Some(0x23),
        "PAGEUP" | "PGUP" => Some(0x21),
        "PAGEDOWN" | "PGDN" => Some(0x22),
        "PAUSE" => Some(0x13),
        "PRINTSCREEN" | "PRTSC" => Some(0x2C),
        "SPACE" => Some(0x20),
        "BACKTICK" | "`" | "~" => Some(0xC0),
        _ => None,
    }
}

#[cfg(windows)]
#[allow(unsafe_code)]
mod win {
    use super::{HotkeyAction, HotkeyConfig, ParsedShortcut, parse_shortcut};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc::Sender;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        HOT_KEY_MODIFIERS, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, RegisterHotKey,
        UnregisterHotKey,
    };
    use windows::Win32::UI::WindowsAndMessaging::{MSG, PM_REMOVE, PeekMessageW, WM_HOTKEY};

    const ID_CLIP: i32 = 1;
    const ID_RECORD: i32 = 2;
    const ID_MIC_MUTE: i32 = 3;

    pub fn run_loop(
        config: Arc<Mutex<HotkeyConfig>>,
        stop: Arc<AtomicBool>,
        tx: Sender<HotkeyAction>,
    ) {
        let mut active: [Option<ParsedShortcut>; 3] = [None; 3];
        let mut last_cfg: Option<HotkeyConfig> = None;

        while !stop.load(Ordering::Relaxed) {
            let cfg = config
                .lock()
                .map(|g| g.clone())
                .unwrap_or_else(|e| e.into_inner().clone());
            if last_cfg.as_ref() != Some(&cfg) {
                sync_registrations(&cfg, &mut active);
                last_cfg = Some(cfg);
            }

            let mut msg = MSG::default();
            loop {
                // SAFETY: Reading thread-local `WM_HOTKEY` messages registered by this thread.
                let has_msg = unsafe {
                    PeekMessageW(&mut msg, None, WM_HOTKEY, WM_HOTKEY, PM_REMOVE).as_bool()
                };
                if !has_msg {
                    break;
                }
                let action = match msg.wParam.0 as i32 {
                    ID_CLIP => Some(HotkeyAction::SaveClip),
                    ID_RECORD => Some(HotkeyAction::ToggleRecording),
                    ID_MIC_MUTE => Some(HotkeyAction::ToggleMicMute),
                    _ => None,
                };
                if let Some(act) = action {
                    let _ = tx.send(act);
                }
            }

            std::thread::sleep(Duration::from_millis(30));
        }

        unregister_all(&mut active);
    }

    fn sync_registrations(cfg: &HotkeyConfig, active: &mut [Option<ParsedShortcut>; 3]) {
        let desired = [
            (ID_CLIP, parse_shortcut(&cfg.clip)),
            (ID_RECORD, parse_shortcut(&cfg.record)),
            (ID_MIC_MUTE, parse_shortcut(&cfg.mic_mute)),
        ];
        for (idx, (id, next)) in desired.into_iter().enumerate() {
            if active[idx] == next {
                continue;
            }
            if active[idx].is_some() {
                // SAFETY: Unregistering thread-owned hotkey ID.
                let _ = unsafe { UnregisterHotKey(None, id) };
                active[idx] = None;
            }
            if let Some(sc) = next {
                let mods = build_modifiers(sc);
                // SAFETY: Registering standard thread-level Win32 global hotkey (`MOD_NOREPEAT`).
                if unsafe { RegisterHotKey(None, id, mods, u32::from(sc.vk)) }.is_ok() {
                    active[idx] = Some(sc);
                }
            }
        }
    }

    fn unregister_all(active: &mut [Option<ParsedShortcut>; 3]) {
        for (idx, id) in [ID_CLIP, ID_RECORD, ID_MIC_MUTE].into_iter().enumerate() {
            if active[idx].take().is_some() {
                // SAFETY: Unregistering thread-owned hotkey ID on shutdown.
                let _ = unsafe { UnregisterHotKey(None, id) };
            }
        }
    }

    fn build_modifiers(sc: ParsedShortcut) -> HOT_KEY_MODIFIERS {
        let mut mods = MOD_NOREPEAT;
        if sc.ctrl {
            mods |= MOD_CONTROL;
        }
        if sc.alt {
            mods |= MOD_ALT;
        }
        if sc.shift {
            mods |= MOD_SHIFT;
        }
        mods
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_function_and_modifier_hotkeys() {
        assert_eq!(
            parse_shortcut("F8"),
            Some(ParsedShortcut {
                ctrl: false,
                alt: false,
                shift: false,
                vk: 0x77
            })
        );
        assert_eq!(
            parse_shortcut("Alt+F10"),
            Some(ParsedShortcut {
                ctrl: false,
                alt: true,
                shift: false,
                vk: 0x79
            })
        );
        assert_eq!(
            parse_shortcut("Ctrl+Shift+R"),
            Some(ParsedShortcut {
                ctrl: true,
                alt: false,
                shift: true,
                vk: b'R' as u16
            })
        );
    }
}
