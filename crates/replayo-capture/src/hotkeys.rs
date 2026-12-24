//! Global hotkeys of up to three keys, safe with anti-cheat software.
//!
//! Listens through two official Windows channels, neither of which touches a game: Raw Input tells
//! Replayo's own window which keys go down and up, and `RegisterHotKey` additionally takes the
//! combinations it supports, so that other programs do not react to them. There is no
//! `SetWindowsHookEx` keyboard hook and no `GetAsyncKeyState` polling.
#![cfg_attr(not(windows), allow(dead_code))]

use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

/// Most keys one hotkey can consist of.
pub const MAX_KEYS: usize = 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HotkeyAction {
    SaveClip,
    ToggleRecording,
    ToggleMicMute,
}

impl HotkeyAction {
    fn name(self) -> &'static str {
        match self {
            Self::SaveClip => "save a clip",
            Self::ToggleRecording => "start or stop recording",
            Self::ToggleMicMute => "mute the microphone",
        }
    }
}

const ACTIONS: [HotkeyAction; 3] = [
    HotkeyAction::SaveClip,
    HotkeyAction::ToggleRecording,
    HotkeyAction::ToggleMicMute,
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HotkeyConfig {
    pub clip: String,
    pub record: String,
    pub mic_mute: String,
}

/// What became of asking the user to press a new hotkey.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum HotkeyRecorder {
    #[default]
    Idle,
    /// Waiting for keys; holds the name of those pressed so far.
    Listening(String),
    /// The keys were released.
    Recorded(String),
}

/// A Windows virtual-key code, or [`CONSUMER`] plus the HID usage of a special key without one.
type Key = u16;

const SHIFT: Key = 0x10;
const CTRL: Key = 0x11;
const ALT: Key = 0x12;
const ESCAPE: Key = 0x1B;
const WIN: Key = 0x5B;
/// The Fn key, on the few keyboards that tell Windows about it.
const FN: Key = 0xFF;
const CONSUMER: Key = 0x1000;

const KEY_NAMES: &[(&str, Key)] = &[
    ("Ctrl", CTRL),
    ("Control", CTRL),
    ("Alt", ALT),
    ("Menu", ALT),
    ("Shift", SHIFT),
    ("Win", WIN),
    ("Fn", FN),
    ("Insert", 0x2D),
    ("Ins", 0x2D),
    ("Delete", 0x2E),
    ("Del", 0x2E),
    ("Home", 0x24),
    ("End", 0x23),
    ("PageUp", 0x21),
    ("PgUp", 0x21),
    ("PageDown", 0x22),
    ("PgDn", 0x22),
    ("Left", 0x25),
    ("Up", 0x26),
    ("Right", 0x27),
    ("Down", 0x28),
    ("Pause", 0x13),
    ("PrintScreen", 0x2C),
    ("PrtSc", 0x2C),
    ("Space", 0x20),
    ("Escape", ESCAPE),
    ("Tab", 0x09),
    ("Enter", 0x0D),
    ("Backspace", 0x08),
    ("CapsLock", 0x14),
    ("ScrollLock", 0x91),
    ("NumLock", 0x90),
    ("AppMenu", 0x5D),
    ("Num0", 0x60),
    ("Num1", 0x61),
    ("Num2", 0x62),
    ("Num3", 0x63),
    ("Num4", 0x64),
    ("Num5", 0x65),
    ("Num6", 0x66),
    ("Num7", 0x67),
    ("Num8", 0x68),
    ("Num9", 0x69),
    ("NumMultiply", 0x6A),
    ("NumPlus", 0x6B),
    ("NumMinus", 0x6D),
    ("NumDecimal", 0x6E),
    ("NumDivide", 0x6F),
    ("Backtick", 0xC0),
    ("`", 0xC0),
    ("~", 0xC0),
    ("-", 0xBD),
    ("=", 0xBB),
    ("[", 0xDB),
    ("]", 0xDD),
    ("\\", 0xDC),
    (";", 0xBA),
    ("'", 0xDE),
    (",", 0xBC),
    (".", 0xBE),
    ("/", 0xBF),
    ("<", 0xE2),
    ("Browser Back", 0xA6),
    ("Browser Forward", 0xA7),
    ("Browser Refresh", 0xA8),
    ("Browser Stop", 0xA9),
    ("Browser Search", 0xAA),
    ("Browser Favorites", 0xAB),
    ("Browser Home", 0xAC),
    ("Volume Mute", 0xAD),
    ("Volume Down", 0xAE),
    ("Volume Up", 0xAF),
    ("Next Track", 0xB0),
    ("Previous Track", 0xB1),
    ("Stop Media", 0xB2),
    ("Play/Pause", 0xB3),
    ("Mail", 0xB4),
    ("Media Player", 0xB5),
    ("My Computer", 0xB6),
    ("Calculator", 0xB7),
    ("Brightness Up", CONSUMER | 0x6F),
    ("Brightness Down", CONSUMER | 0x70),
    ("Mic Mute Key", CONSUMER | 0xCF),
];

/// Special keys that Windows also reports by a virtual-key code, by their HID consumer usage.
const CONSUMER_TO_VK: &[(u16, Key)] = &[
    (0xB5, 0xB0),
    (0xB6, 0xB1),
    (0xB7, 0xB2),
    (0xCD, 0xB3),
    (0xE2, 0xAD),
    (0xE9, 0xAF),
    (0xEA, 0xAE),
    (0x183, 0xB5),
    (0x18A, 0xB4),
    (0x192, 0xB7),
    (0x194, 0xB6),
    (0x221, 0xAA),
    (0x223, 0xAC),
    (0x224, 0xA6),
    (0x225, 0xA7),
    (0x226, 0xA9),
    (0x227, 0xA8),
    (0x22A, 0xAB),
];

fn consumer_key(usage: u16) -> Key {
    CONSUMER_TO_VK
        .iter()
        .find(|(u, _)| *u == usage)
        .map_or(CONSUMER | (usage & 0xFFF), |&(_, vk)| vk)
}

fn parse_key(name: &str) -> Option<Key> {
    if let Some(&(_, key)) = KEY_NAMES.iter().find(|(n, _)| n.eq_ignore_ascii_case(name)) {
        return Some(key);
    }
    let upper = name.to_ascii_uppercase();
    if let [b] = upper.as_bytes()
        && b.is_ascii_alphanumeric()
    {
        return Some(u16::from(*b));
    }
    if let Some(number) = upper.strip_prefix("KEY 0X") {
        return u16::from_str_radix(number, 16).ok();
    }
    let number: u16 = upper.strip_prefix('F')?.parse().ok()?;
    (1..=24).contains(&number).then_some(0x6F + number)
}

fn key_name(key: Key) -> String {
    match key {
        0x30..=0x39 | 0x41..=0x5A => char::from(key as u8).to_string(),
        0x70..=0x87 => format!("F{}", key - 0x6F),
        _ => KEY_NAMES
            .iter()
            .find(|(_, k)| *k == key)
            .map_or_else(|| format!("Key 0x{key:X}"), |(n, _)| (*n).to_owned()),
    }
}

fn is_modifier(key: Key) -> bool {
    matches!(key, CTRL | ALT | SHIFT | WIN | FN)
}

/// Keys that have to be held together, in the order they are written.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Shortcut(Vec<Key>);

impl Shortcut {
    /// Reads names like `"F8"`, `"Alt+F10"` or `"Ctrl+F+Z"`.
    fn parse(spec: &str) -> Option<Self> {
        let mut keys = Vec::new();
        for name in spec.split('+').map(str::trim).filter(|n| !n.is_empty()) {
            let key = parse_key(name)?;
            if !keys.contains(&key) {
                keys.push(key);
            }
        }
        (1..=MAX_KEYS).contains(&keys.len()).then_some(Self(keys))
    }

    /// Modifiers come first whichever key was pressed first.
    fn from_pressed(keys: &[Key]) -> Self {
        let rank = |key: &Key| [FN, CTRL, WIN, ALT, SHIFT].iter().position(|m| m == key).unwrap_or(9);
        let mut keys = keys.to_vec();
        keys.sort_by_key(rank);
        Self(keys)
    }

    fn name(&self) -> String {
        self.0.iter().map(|&k| key_name(k)).collect::<Vec<_>>().join("+")
    }

    fn is_part_of(&self, other: &Self) -> bool {
        self != other && self.0.iter().all(|k| other.0.contains(k))
    }

    /// The one key besides modifiers, if `RegisterHotKey` can take this combination and nobody
    /// needs it for typing.
        fn registrable_key(&self) -> Option<Key> {
        let mut plain = self.0.iter().copied().filter(|&k| !is_modifier(k));
        let key = plain.next().filter(|&k| k < FN)?;
        let types_text = matches!(key, 0x08..=0x0D | 0x20 | 0x30..=0x5A | 0x60..=0x6F | 0xBA..=0xE2)
            && !self.0.iter().any(|k| matches!(*k, CTRL | ALT | WIN));
        (plain.next().is_none() && !self.0.contains(&FN) && !types_text).then_some(key)
    }
}

/// The usual spelling of a hotkey, or `None` if it cannot be used.
pub fn normalize_hotkey(spec: &str) -> Option<String> {
    Shortcut::parse(spec).map(|s| s.name())
}

/// Decides from keys going down and up which hotkey was pressed.
struct Engine {
    bindings: [Option<Shortcut>; 3],
    /// Changes with every new set of bindings.
    generation: u64,
    /// Keys held now, with when each last reported being down.
    held: Vec<(Key, Instant)>,
    fired: [Option<Instant>; 3],
    recorder: HotkeyRecorder,
    /// The most keys held together since recording began.
    recorded: Vec<Key>,
    quiet_until: Option<Instant>,
    tx: Sender<HotkeyAction>,
}

impl Engine {
    /// A held key repeats sooner than this. Later means its release was missed.
    const REPEAT: Duration = Duration::from_millis(1_100);
    /// The same press can arrive through both channels.
    const SAME_PRESS: Duration = Duration::from_millis(300);
    /// After recording a hotkey, so that its last keys do not trigger it.
    const QUIET: Duration = Duration::from_millis(500);

    fn new(config: &HotkeyConfig, tx: Sender<HotkeyAction>) -> Self {
        let mut engine = Self {
            bindings: Default::default(),
            generation: 0,
            held: Vec::new(),
            fired: [None; 3],
            recorder: HotkeyRecorder::Idle,
            recorded: Vec::new(),
            quiet_until: None,
            tx,
        };
        engine.configure(config);
        engine
    }

    fn configure(&mut self, config: &HotkeyConfig) {
        let bindings =
            [&config.clip, &config.record, &config.mic_mute].map(|spec| Shortcut::parse(spec));
        if bindings != self.bindings {
            for ((action, binding), spec) in
                ACTIONS.iter().zip(&bindings).zip([&config.clip, &config.record, &config.mic_mute])
            {
                match binding {
                    Some(shortcut) => log::info!("Hotkey to {}: {}", action.name(), shortcut.name()),
                    None => log::warn!("No hotkey to {}: \"{spec}\" is not usable", action.name()),
                }
            }
            self.bindings = bindings;
            self.generation += 1;
        }
    }

    fn is_recording(&self) -> bool {
        matches!(self.recorder, HotkeyRecorder::Listening(_))
    }

    fn start_recorder(&mut self) {
        log::info!("Waiting for a new hotkey to be pressed");
        self.held.clear();
        self.recorded.clear();
        self.recorder = HotkeyRecorder::Listening(String::new());
        self.generation += 1;
    }

    fn end_recorder(&mut self, result: HotkeyRecorder, now: Instant) {
        match &result {
            HotkeyRecorder::Recorded(name) => log::info!("New hotkey: {name}"),
            _ => log::info!("No new hotkey was chosen"),
        }
        self.recorder = result;
        self.held.clear();
        self.quiet_until = Some(now + Self::QUIET);
        self.generation += 1;
    }

    /// `is_down` asks Windows whether a key is really held, in case its release was missed.
    fn key_down(&mut self, key: Key, now: Instant, is_down: impl Fn(Key) -> bool) {
        if let Some((_, last)) = self.held.iter_mut().find(|(k, _)| *k == key) {
            let repeated = now.duration_since(*last) < Self::REPEAT;
            *last = now;
            if repeated {
                return;
            }
        } else {
            self.held.push((key, now));
        }
        if self.is_recording() {
            self.record_down(key, now);
            return;
        }

        let holds = |k: &Key| *k == key || self.held.iter().any(|(h, _)| h == k);
        let pressed = |s: &Shortcut| s.0.contains(&key) && s.0.iter().all(holds);
        // Alt and Win make other shortcuts of a key. Ctrl and Shift are held for playing.
        let other_shortcut =
            |s: &Shortcut| [ALT, WIN].iter().any(|m| holds(m) && !s.0.contains(m) && is_down(*m));
        let best = self
            .bindings
            .iter()
            .enumerate()
            .filter_map(|(i, s)| Some((i, s.as_ref().filter(|s| pressed(s))?)))
            .max_by_key(|(i, s)| (s.0.len(), ACTIONS.len() - i));
        let Some((index, shortcut)) = best else {
            return;
        };
        let missed: Vec<Key> =
            shortcut.0.iter().copied().filter(|&k| k != key && !is_down(k)).collect();
        if missed.is_empty() {
            if other_shortcut(shortcut) {
                log::info!("Hotkey {} ignored: Alt or Win is held too", shortcut.name());
            } else {
                self.fire(index, now, "raw input");
            }
        } else {
            log::info!("Hotkey {} ignored: not all of its keys are held", shortcut.name());
            self.held.retain(|(k, _)| !missed.contains(k));
        }
    }

    fn key_up(&mut self, key: Key, now: Instant) {
        self.held.retain(|(k, _)| *k != key);
        // One modifier alone is not a hotkey; keep waiting for the rest of it.
        if self.is_recording() && self.recorded.iter().any(|&k| !is_modifier(k)) {
            let name = Shortcut::from_pressed(&self.recorded).name();
            self.end_recorder(HotkeyRecorder::Recorded(name), now);
        } else if self.is_recording() {
            self.recorded.retain(|k| *k != key);
            self.show_recorded();
        }
    }

    fn record_down(&mut self, key: Key, now: Instant) {
        if key == ESCAPE && self.recorded.is_empty() {
            self.end_recorder(HotkeyRecorder::Idle, now);
            return;
        }
        if self.recorded.len() < MAX_KEYS && !self.recorded.contains(&key) {
            self.recorded.push(key);
        }
        self.show_recorded();
    }

    fn show_recorded(&mut self) {
        self.recorder = HotkeyRecorder::Listening(Shortcut::from_pressed(&self.recorded).name());
    }

    /// `source` is the channel that reported the hotkey.
    fn fire(&mut self, index: usize, now: Instant, source: &str) {
        let quiet = self.is_recording() || self.quiet_until.is_some_and(|until| now < until);
        let same_press =
            self.fired[index].is_some_and(|at| now.duration_since(at) < Self::SAME_PRESS);
        let name = ACTIONS[index].name();
        if quiet {
            log::info!("Hotkey to {name} ignored: a new hotkey is or was just being chosen");
        } else if same_press {
            log::debug!("Hotkey to {name} also arrived through {source}");
        } else {
            log::info!("Hotkey to {name} pressed ({source})");
            self.fired[index] = Some(now);
            if self.tx.send(ACTIONS[index]).is_err() {
                log::error!("Nobody listens to the hotkeys any more");
            }
        }
    }

    /// The combinations for `RegisterHotKey`. It cannot tell a combination from a longer one that
    /// contains it, so those are left to Raw Input.
        fn to_register(&self) -> [Option<(Shortcut, Key)>; 3] {
        let recording = self.is_recording();
        std::array::from_fn(|i| {
            let shortcut = self.bindings[i].as_ref().filter(|_| !recording)?;
            let key = shortcut.registrable_key()?;
            let contained = self.bindings.iter().flatten().any(|other| shortcut.is_part_of(other));
            (!contained).then(|| (shortcut.clone(), key))
        })
    }
}

type SharedEngine = Arc<Mutex<Engine>>;

fn lock(engine: &Mutex<Engine>) -> MutexGuard<'_, Engine> {
    engine.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Starts listening on a thread of its own, until the returned handle is dropped.
pub fn spawn_hotkey_listener(initial: HotkeyConfig, tx: Sender<HotkeyAction>) -> HotkeyHandle {
    let engine = Arc::new(Mutex::new(Engine::new(&initial, tx)));
    #[cfg(windows)]
    {
        let engine = Arc::downgrade(&engine);
        if let Err(err) = std::thread::Builder::new()
            .name("replayo-hotkeys".into())
            .spawn(move || win::run_loop(&engine))
        {
            log::error!("Hotkeys do not work: {err}");
        }
    }
    HotkeyHandle { engine }
}

pub struct HotkeyHandle {
    engine: SharedEngine,
}

impl HotkeyHandle {
    pub fn update(&self, next: &HotkeyConfig) {
        lock(&self.engine).configure(next);
    }

    /// Takes the next keys the user presses as a new hotkey instead of acting on them.
    pub fn start_recorder(&self) {
        lock(&self.engine).start_recorder();
    }

    pub fn cancel_recorder(&self) {
        let mut engine = lock(&self.engine);
        if engine.recorder != HotkeyRecorder::Idle {
            engine.end_recorder(HotkeyRecorder::Idle, Instant::now());
        }
    }

    /// State of the recorder. A finished hotkey is returned once.
    pub fn poll_recorder(&self) -> HotkeyRecorder {
        let mut engine = lock(&self.engine);
        if engine.is_recording() {
            engine.recorder.clone()
        } else {
            std::mem::take(&mut engine.recorder)
        }
    }
}

#[cfg(windows)]
#[allow(unsafe_code)]
mod win {
    use std::collections::HashMap;
    use std::ffi::c_void;
    use std::sync::{Mutex, Weak};
    use std::time::{Duration, Instant};

    use windows::Win32::Devices::HumanInterfaceDevice::{
        HIDP_STATUS_SUCCESS, HidP_GetUsages, HidP_Input, PHIDP_PREPARSED_DATA,
    };
    use windows::Win32::Foundation::{HANDLE, HWND};
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        GetAsyncKeyState, HOT_KEY_MODIFIERS, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT,
        MOD_WIN, RegisterHotKey, UnregisterHotKey,
    };
    use windows::Win32::UI::Input::{
        GetRawInputData, GetRawInputDeviceInfoW, GetRegisteredRawInputDevices, HRAWINPUT,
        RAWHID, RAWINPUT, RAWINPUTDEVICE, RAWINPUTHEADER, RAWKEYBOARD, RID_INPUT,
        RIDEV_INPUTSINK, RIDI_PREPARSEDDATA, RIM_TYPEHID, RIM_TYPEKEYBOARD,
        RegisterRawInputDevices,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, DispatchMessageW, HWND_MESSAGE, MSG,
        MsgWaitForMultipleObjects, PM_REMOVE, PeekMessageW, QS_ALLINPUT, RI_KEY_BREAK,
        WINDOW_EX_STYLE, WINDOW_STYLE, WM_HOTKEY, WM_INPUT,
    };
    use windows::core::w;

    use super::{ACTIONS, ALT, CONSUMER, CTRL, Engine, FN, Key, SHIFT, WIN, consumer_key, lock};

    /// Usage pages and usages: keyboards, and the media and brightness keys of any device.
    const DEVICES: [(u16, u16); 2] = [(0x01, 0x06), (0x0C, 0x01)];

    pub fn run_loop(engine: &Weak<Mutex<Engine>>) {
        // SAFETY: "STATIC" is a system window class and all strings are constants.
        let window = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("STATIC"),
                w!("Replayo hotkeys"),
                WINDOW_STYLE(0),
                0,
                0,
                0,
                0,
                Some(HWND_MESSAGE),
                None,
                None,
                None,
            )
        };
        let window = match window {
            Ok(window) => window,
            Err(err) => {
                log::error!("Hotkeys do not work: {err}");
                return;
            }
        };
        let mut listener = Listener::default();
        let mut generation = None;
        let mut checked: Option<Instant> = None;

        while let Some(engine) = engine.upgrade() {
            // The interface registers keyboards for itself when it starts, which replaces ours.
            if checked.is_none_or(|at| at.elapsed() > Duration::from_secs(2)) {
                register_raw_input(window);
                checked = Some(Instant::now());
            }
            let current = lock(&engine).generation;
            if generation != Some(current) {
                generation = Some(current);
                listener.register_hotkeys(&engine);
            }

            let mut msg = MSG::default();
            // SAFETY: `msg` outlives the calls, and this thread owns the window.
            while unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE) }.as_bool() {
                match msg.message {
                    WM_HOTKEY => {
                        if let Some(index) = msg.wParam.0.checked_sub(1).filter(|&i| i < 3) {
                            lock(&engine).fire(index, Instant::now(), "RegisterHotKey");
                        }
                    }
                    WM_INPUT => listener.raw_input(&engine, HRAWINPUT(msg.lParam.0 as *mut c_void)),
                    _ => {}
                }
                // SAFETY: `msg` was filled by `PeekMessageW`. Raw input is freed by this call.
                unsafe { DispatchMessageW(&msg) };
            }
            drop(engine);
            // SAFETY: Waits for messages of this thread only.
            unsafe { MsgWaitForMultipleObjects(None, false, 50, QS_ALLINPUT) };
        }

        listener.unregister_hotkeys();
        // SAFETY: This thread created the window.
        let _ = unsafe { DestroyWindow(window) };
    }

    fn register_raw_input(window: HWND) {
        const SIZE: u32 = size_of::<RAWINPUTDEVICE>() as u32;
        let mut known = [RAWINPUTDEVICE::default(); 16];
        let mut count = known.len() as u32;
        // SAFETY: `known` has room for `count` entries of `SIZE` bytes.
        let found =
            unsafe { GetRegisteredRawInputDevices(Some(known.as_mut_ptr()), &mut count, SIZE) };
        let known = known.get(..found as usize).unwrap_or_default();
        for (page, usage) in DEVICES {
            let ours = known.iter().any(|d| {
                (d.usUsagePage, d.usUsage, d.hwndTarget) == (page, usage, window)
            });
            if ours {
                continue;
            }
            let device = RAWINPUTDEVICE {
                usUsagePage: page,
                usUsage: usage,
                dwFlags: RIDEV_INPUTSINK,
                hwndTarget: window,
            };
            // SAFETY: `device` is fully initialized and `window` belongs to this thread.
            match unsafe { RegisterRawInputDevices(&[device], SIZE) } {
                Ok(()) => log::debug!("Listening to raw input {page:#x}/{usage:#x}"),
                Err(err) => log::warn!("Raw input {page:#x}/{usage:#x} is not available: {err}"),
            }
        }
    }

    fn is_down(key: Key) -> bool {
        // SAFETY: Only reads the state of one key.
        let held = |vk: Key| unsafe { GetAsyncKeyState(i32::from(vk)) } < 0;
        // Windows does not know the state of keys without a virtual-key code.
        key >= FN || held(key) || (key == WIN && held(0x5C))
    }

    #[derive(Default)]
    struct Listener {
        registered: [bool; 3],
        /// Layout of each device's reports, and the special keys it last reported as held.
        devices: HashMap<isize, (Vec<u64>, Vec<u16>)>,
        buffer: Vec<u64>,
    }

    impl Listener {
        fn register_hotkeys(&mut self, engine: &Mutex<Engine>) {
            self.unregister_hotkeys();
            let wanted = lock(engine).to_register();
            for (i, entry) in wanted.iter().enumerate() {
                let Some((shortcut, key)) = entry else {
                    log::debug!("The hotkey to {} is left to raw input", ACTIONS[i].name());
                    continue;
                };
                let modifiers = [(CTRL, MOD_CONTROL), (ALT, MOD_ALT), (SHIFT, MOD_SHIFT), (WIN, MOD_WIN)]
                    .into_iter()
                    .filter(|(k, _)| shortcut.0.contains(k))
                    .fold(MOD_NOREPEAT, |all: HOT_KEY_MODIFIERS, (_, m)| all | m);
                // SAFETY: Registers a hotkey for this thread, under an id only it uses.
                match unsafe { RegisterHotKey(None, i as i32 + 1, modifiers, u32::from(*key)) } {
                    Ok(()) => {
                        log::debug!("Windows reserved the hotkey {} for Replayo", shortcut.name());
                        self.registered[i] = true;
                    }
                    // Raw input still sees it, so it works, but the other program reacts as well.
                    Err(err) => log::warn!(
                        "Another program has the hotkey {} too: {err}",
                        shortcut.name()
                    ),
                }
            }
        }

        fn unregister_hotkeys(&mut self) {
            for (i, registered) in self.registered.iter_mut().enumerate() {
                if std::mem::take(registered) {
                    // SAFETY: This thread registered the id.
                    let _ = unsafe { UnregisterHotKey(None, i as i32 + 1) };
                }
            }
        }

        fn raw_input(&mut self, engine: &Mutex<Engine>, input: HRAWINPUT) {
            const HEADER: u32 = size_of::<RAWINPUTHEADER>() as u32;
            let mut size = 0;
            // SAFETY: Without a buffer this only writes the size.
            unsafe { GetRawInputData(input, RID_INPUT, None, &mut size, HEADER) };
            self.buffer.clear();
            self.buffer
                .resize((size as usize).max(size_of::<RAWINPUT>()).div_ceil(8), 0);
            let data = self.buffer.as_mut_ptr();
            // SAFETY: `data` has room for `size` bytes and is aligned for `RAWINPUT`.
            let read =
                unsafe { GetRawInputData(input, RID_INPUT, Some(data.cast()), &mut size, HEADER) };
            if read == u32::MAX || read < HEADER {
                return;
            }
            // SAFETY: The buffer is at least as large as `RAWINPUT`, aligned, and zero where
            // Windows wrote nothing; every bit pattern is valid for the fields read below.
            let raw = unsafe { &*data.cast::<RAWINPUT>() };
            if raw.header.dwType == RIM_TYPEKEYBOARD.0 {
                // SAFETY: The type says that the union holds a keyboard.
                keyboard(engine, &unsafe { raw.data.keyboard });
            } else if raw.header.dwType == RIM_TYPEHID.0 {
                let start = std::mem::offset_of!(RAWINPUT, data)
                    + std::mem::offset_of!(RAWHID, bRawData);
                // SAFETY: The type says that the union holds a HID report.
                let hid = unsafe { raw.data.hid };
                let device = raw.header.hDevice;
                // SAFETY: Any initialized memory can be read as bytes.
                let bytes = unsafe {
                    std::slice::from_raw_parts(data.cast::<u8>(), self.buffer.len() * 8)
                };
                let end = start + hid.dwSizeHid as usize * hid.dwCount as usize;
                let reports = bytes.get(start..end.min(read as usize)).unwrap_or_default().to_vec();
                for report in reports.chunks_exact((hid.dwSizeHid as usize).max(1)) {
                    self.special_keys(engine, device, report.to_vec());
                }
            }
        }

        fn special_keys(&mut self, engine: &Mutex<Engine>, device: HANDLE, mut report: Vec<u8>) {
            let (layout, held) = self
                .devices
                .entry(device.0 as isize)
                .or_insert_with(|| (report_layout(device), Vec::new()));
            if layout.is_empty() {
                return;
            }
            let mut usages = [0u16; 32];
            let mut count = usages.len() as u32;
            // SAFETY: `layout` is what Windows returned for this device, and `usages` has room for
            // `count` entries.
            let status = unsafe {
                HidP_GetUsages(
                    HidP_Input,
                    0x0C,
                    None,
                    usages.as_mut_ptr(),
                    &mut count,
                    PHIDP_PREPARSED_DATA(layout.as_ptr() as isize),
                    &mut report,
                )
            };
            // Other reports of the same device, such as those of a volume wheel.
            if status != HIDP_STATUS_SUCCESS {
                return;
            }
            let now_held: Vec<u16> =
                usages[..count as usize].iter().copied().filter(|&u| u != 0).collect();
            let before = std::mem::replace(held, now_held.clone());
            let mut engine = lock(engine);
            let now = Instant::now();
            for usage in before.iter().filter(|u| !now_held.contains(u)) {
                engine.key_up(consumer_key(*usage), now);
            }
            for usage in now_held.iter().filter(|u| !before.contains(u)) {
                engine.key_down(consumer_key(*usage), now, is_down);
            }
        }
    }

    fn report_layout(device: HANDLE) -> Vec<u64> {
        let mut size = 0;
        // SAFETY: Without a buffer this only writes the size.
        unsafe { GetRawInputDeviceInfoW(Some(device), RIDI_PREPARSEDDATA, None, &mut size) };
        let mut layout = vec![0u64; (size as usize).div_ceil(8)];
        let data = layout.as_mut_ptr().cast::<c_void>();
        // SAFETY: `data` has room for `size` bytes.
        let read = unsafe {
            GetRawInputDeviceInfoW(Some(device), RIDI_PREPARSEDDATA, Some(data), &mut size)
        };
        if read == u32::MAX {
            layout.clear();
        }
        layout
    }

    fn keyboard(engine: &Mutex<Engine>, event: &RAWKEYBOARD) {
        let key = match event.VKey {
            // Reported as "no key" with a scan code of its own. Every other "no key" is part of a
            // longer key code.
            0xFF if event.MakeCode == 0x63 => FN,
            0 | 0xFF.. => return,
            0x5C => WIN,
            0xA0 | 0xA1 => SHIFT,
            0xA2 | 0xA3 => CTRL,
            0xA4 | 0xA5 => ALT,
            key => key,
        };
        debug_assert!(key < CONSUMER);
        let mut engine = lock(engine);
        if u32::from(event.Flags) & RI_KEY_BREAK == 0 {
            engine.key_down(key, Instant::now(), is_down);
        } else {
            engine.key_up(key, Instant::now());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::{Receiver, channel};

    struct Keyboard {
        engine: Engine,
        actions: Receiver<HotkeyAction>,
        now: Instant,
    }

    impl Keyboard {
        fn new(clip: &str, record: &str, mic_mute: &str) -> Self {
            let (tx, actions) = channel();
            let config = HotkeyConfig {
                clip: clip.into(),
                record: record.into(),
                mic_mute: mic_mute.into(),
            };
            Self { engine: Engine::new(&config, tx), actions, now: Instant::now() }
        }

        fn down(&mut self, name: &str) -> Vec<HotkeyAction> {
            self.now += Duration::from_millis(40);
            self.engine.key_down(parse_key(name).unwrap(), self.now, |_| true);
            self.actions.try_iter().collect()
        }

        fn up(&mut self, name: &str) {
            self.now += Duration::from_millis(40);
            self.engine.key_up(parse_key(name).unwrap(), self.now);
        }

        fn record(&mut self, keys: &[&str]) -> HotkeyRecorder {
            self.engine.start_recorder();
            for key in keys {
                assert_eq!(self.down(key), []);
            }
            for key in keys {
                self.up(key);
            }
            std::mem::take(&mut self.engine.recorder)
        }
    }

    #[test]
    fn names_survive_a_round_trip() {
        for name in ["F8", "Fn+F8", "Alt+F10", "Ctrl+F+Z", "Ctrl+Shift+S", "Play/Pause", "Num5", "F24"] {
            assert_eq!(normalize_hotkey(name).as_deref(), Some(name));
        }
        assert_eq!(normalize_hotkey("control + f + z").as_deref(), Some("Ctrl+F+Z"));
        assert_eq!(normalize_hotkey(&key_name(CONSUMER | 0x29F)).as_deref(), Some("Key 0x129F"));
        assert_eq!(normalize_hotkey("Ctrl+Shift+F+Z"), None);
        assert_eq!(normalize_hotkey("Ctrl+Nonsense"), None);
        assert_eq!(normalize_hotkey(""), None);
        for (_, key) in KEY_NAMES {
            assert_eq!(parse_key(&key_name(*key)), Some(*key));
        }
    }

    #[test]
    fn one_press_acts_once_and_works_while_moving() {
        let mut kb = Keyboard::new("F8", "F9", "F10");
        assert_eq!(kb.down("W"), []);
        assert_eq!(kb.down("Shift"), []);
        assert_eq!(kb.down("F8"), [HotkeyAction::SaveClip]);
        for _ in 0..20 {
            assert_eq!(kb.down("F8"), []);
        }
        kb.up("F8");
        kb.now += Duration::from_secs(1);
        assert_eq!(kb.down("F8"), [HotkeyAction::SaveClip]);
        // Alt+F8 belongs to some other program.
        assert_eq!(kb.down("Alt"), []);
        assert_eq!(kb.down("F9"), []);
    }

    #[test]
    fn three_keys_have_to_be_held_together_in_any_order() {
        let mut kb = Keyboard::new("Ctrl+F+Z", "F+Z", "Fn+F8");
        assert_eq!(kb.down("Z"), []);
        assert_eq!(kb.down("Ctrl"), []);
        assert_eq!(kb.down("F"), [HotkeyAction::SaveClip]);
        kb.up("Ctrl");
        kb.up("F");
        assert_eq!(kb.down("F"), [HotkeyAction::ToggleRecording]);
        assert_eq!(kb.down("F8"), []);
        kb.up("F8");
        assert_eq!(kb.down("Fn"), []);
        assert_eq!(kb.down("F8"), [HotkeyAction::ToggleMicMute]);
    }

    #[test]
    fn a_missed_release_neither_blocks_nor_triggers() {
        let mut kb = Keyboard::new("Ctrl+F8", "F9", "");
        kb.down("Ctrl");
        kb.now += Duration::from_secs(5);
        // Ctrl was released while a window of an administrator had the keyboard.
        kb.engine.key_down(parse_key("F8").unwrap(), kb.now, |k| k != CTRL);
        assert_eq!(kb.actions.try_iter().count(), 0);
        kb.down("F9");
        kb.now += Duration::from_secs(5);
        assert_eq!(kb.down("F9"), [HotkeyAction::ToggleRecording]);
    }

    #[test]
    fn recording_takes_what_was_held_and_does_not_act_on_it() {
        let mut kb = Keyboard::new("F8", "F9", "F10");
        let recorded = |s: &str| HotkeyRecorder::Recorded(s.to_owned());
        assert_eq!(kb.record(&["F8"]), recorded("F8"));
        assert_eq!(kb.record(&["Fn", "F8"]), recorded("Fn+F8"));
        assert_eq!(kb.record(&["F", "Ctrl", "Z"]), recorded("Ctrl+F+Z"));
        assert_eq!(kb.record(&["Ctrl", "Shift", "F", "Z"]), recorded("Ctrl+Shift+F"));
        assert_eq!(kb.record(&["Escape"]), HotkeyRecorder::Idle);
        // A modifier alone is not enough.
        assert_eq!(kb.record(&["Shift"]), HotkeyRecorder::Listening(String::new()));
    }

    #[test]
    fn only_combinations_nobody_types_with_are_taken_from_other_programs() {
        let takes = |spec| Shortcut::parse(spec).unwrap().registrable_key().is_some();
        assert!(takes("F8") && takes("Alt+F10") && takes("Ctrl+S") && takes("Play/Pause"));
        assert!(!takes("F") && !takes("Shift+F") && !takes("Ctrl+F+Z") && !takes("Fn+F8"));
        let kb = Keyboard::new("F8", "Ctrl+F8", "F10");
        assert_eq!(
            kb.engine.to_register().map(|r| r.map(|(s, _)| s.name())),
            [None, Some("Ctrl+F8".to_owned()), Some("F10".to_owned())]
        );
        assert_eq!(consumer_key(0xCD), parse_key("Play/Pause").unwrap());
        assert_eq!(key_name(consumer_key(0x70)), "Brightness Down");
    }
}
