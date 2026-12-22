use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::Mutex;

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

/// Starts a background global hotkey listener on Windows supporting both `RegisterHotKey`
/// and `GetAsyncKeyState` polling fallback (so games using RawInput/DirectInput don't swallow keys).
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
    Some(ParsedShortcut { ctrl, alt, shift, vk })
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
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_CONTROL, VK_MENU, VK_SHIFT};

    pub fn run_loop(config: Arc<Mutex<HotkeyConfig>>, stop: Arc<AtomicBool>, tx: Sender<HotkeyAction>) {
        let mut prev_down = [false; 3];
        while !stop.load(Ordering::Relaxed) {
            let cfg = config
                .lock()
                .map(|g| g.clone())
                .unwrap_or_else(|e| e.into_inner().clone());
            let parsed = [
                (parse_shortcut(&cfg.clip), HotkeyAction::SaveClip),
                (parse_shortcut(&cfg.record), HotkeyAction::ToggleRecording),
                (parse_shortcut(&cfg.mic_mute), HotkeyAction::ToggleMicMute),
            ];
            for (idx, (sc, action)) in parsed.into_iter().enumerate() {
                let down = sc.is_some_and(is_pressed);
                if down && !prev_down[idx] {
                    let _ = tx.send(action);
                }
                prev_down[idx] = down;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
    }

    fn is_key_down(vk: i32) -> bool {
        // SAFETY: GetAsyncKeyState is safe for any virtual key code.
        (unsafe { GetAsyncKeyState(vk) } as u16 & 0x8000) != 0
    }

    fn is_pressed(sc: ParsedShortcut) -> bool {
        if !is_key_down(i32::from(sc.vk)) {
            return false;
        }
        let ctrl = is_key_down(i32::from(VK_CONTROL.0));
        let alt = is_key_down(i32::from(VK_MENU.0));
        let shift = is_key_down(i32::from(VK_SHIFT.0));
        ctrl == sc.ctrl && alt == sc.alt && shift == sc.shift
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_function_and_modifier_hotkeys() {
        assert_eq!(
            parse_shortcut("F8"),
            Some(ParsedShortcut { ctrl: false, alt: false, shift: false, vk: 0x77 })
        );
        assert_eq!(
            parse_shortcut("Alt+F10"),
            Some(ParsedShortcut { ctrl: false, alt: true, shift: false, vk: 0x79 })
        );
        assert_eq!(
            parse_shortcut("Ctrl+Shift+R"),
            Some(ParsedShortcut { ctrl: true, alt: false, shift: true, vk: b'R' as u16 })
        );
    }
}
