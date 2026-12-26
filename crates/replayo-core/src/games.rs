use crate::settings::CustomGameRule;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct GameEntry {
    pub name: &'static str,
    pub exe_names: &'static [&'static str],
    pub genre: &'static str,
    pub accent: [u8; 3],
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DetectedGame {
    pub name: String,
    pub exe_name: String,
    pub exe_path: String,
    pub pid: u32,
    pub window_title: String,
    pub is_fullscreen: bool,
    pub resolution: (u32, u32),
    pub accent: [u8; 3],
    pub from_catalog: bool,
    /// Native window handle (`HWND`) for per-window capture; `0` when unavailable.
    #[serde(default)]
    pub hwnd: isize,
}

/// Built-in game catalog so Replayo immediately recognizes popular titles like Medal.tv.
pub const KNOWN_GAMES: &[GameEntry] = &[
    GameEntry { name: "VALORANT", exe_names: &["VALORANT-Win64-Shipping.exe", "VALORANT.exe"], genre: "Tactical FPS", accent: [255, 70, 85] },
    GameEntry { name: "Counter-Strike 2", exe_names: &["cs2.exe"], genre: "Tactical FPS", accent: [240, 165, 42] },
    GameEntry { name: "League of Legends", exe_names: &["League of Legends.exe"], genre: "MOBA", accent: [200, 155, 60] },
    GameEntry { name: "Fortnite", exe_names: &["FortniteClient-Win64-Shipping.exe"], genre: "Battle Royale", accent: [45, 168, 255] },
    GameEntry { name: "Minecraft", exe_names: &["javaw.exe", "Minecraft.Windows.exe"], genre: "Sandbox", accent: [92, 184, 92] },
    GameEntry { name: "Apex Legends", exe_names: &["r5apex.exe", "r5apex_dx12.exe"], genre: "Battle Royale", accent: [218, 41, 42] },
    GameEntry { name: "Overwatch 2", exe_names: &["Overwatch.exe"], genre: "Hero Shooter", accent: [249, 158, 26] },
    GameEntry { name: "Rocket League", exe_names: &["RocketLeague.exe"], genre: "Sports", accent: [0, 136, 255] },
    GameEntry { name: "Marvel Rivals", exe_names: &["Marvel-Win64-Shipping.exe"], genre: "Hero Shooter", accent: [236, 56, 70] },
    GameEntry { name: "Deadlock", exe_names: &["deadlock.exe", "project8.exe"], genre: "MOBA Shooter", accent: [212, 175, 110] },
    GameEntry { name: "Call of Duty", exe_names: &["cod.exe", "cod22-cod.exe", "ModernWarfare.exe"], genre: "FPS", accent: [120, 195, 75] },
    GameEntry { name: "Grand Theft Auto V", exe_names: &["GTA5.exe", "GTA5_Enhanced.exe", "FiveM_GTAProcess.exe"], genre: "Action", accent: [76, 175, 80] },
    GameEntry { name: "Rainbow Six Siege", exe_names: &["RainbowSix.exe", "RainbowSix_Vulkan.exe", "RainbowSix_DX11.exe", "RainbowSix_BE.exe"], genre: "Tactical FPS", accent: [235, 180, 52] },
    GameEntry { name: "Battlefield", exe_names: &["bf2042.exe", "Battlefield2042.exe", "bfv.exe", "bf1.exe", "bf4.exe", "bf6.exe", "Battlefield.exe"], genre: "FPS", accent: [45, 182, 224] },
    GameEntry { name: "Escape from Tarkov", exe_names: &["EscapeFromTarkov.exe"], genre: "Extraction FPS", accent: [182, 155, 110] },
    GameEntry { name: "Rust", exe_names: &["RustClient.exe"], genre: "Survival", accent: [205, 65, 43] },
    GameEntry { name: "ELDEN RING", exe_names: &["eldenring.exe"], genre: "Action RPG", accent: [212, 175, 55] },
    GameEntry { name: "Cyberpunk 2077", exe_names: &["Cyberpunk2077.exe"], genre: "Action RPG", accent: [252, 238, 9] },
    GameEntry { name: "Baldur's Gate 3", exe_names: &["bg3.exe", "bg3_dx11.exe"], genre: "RPG", accent: [180, 120, 220] },
    GameEntry { name: "HELLDIVERS 2", exe_names: &["helldivers2.exe"], genre: "Co-op Shooter", accent: [255, 220, 40] },
    GameEntry { name: "Roblox", exe_names: &["RobloxPlayerBeta.exe"], genre: "Platform", accent: [235, 64, 52] },
    GameEntry { name: "World of Warcraft", exe_names: &["Wow.exe", "WowClassic.exe"], genre: "MMORPG", accent: [242, 184, 48] },
    GameEntry { name: "Genshin Impact", exe_names: &["GenshinImpact.exe"], genre: "Action RPG", accent: [100, 190, 255] },
    GameEntry { name: "Path of Exile 2", exe_names: &["PathOfExile.exe", "PathOfExileSteam.exe", "PathOfExile_x64.exe"], genre: "ARPG", accent: [195, 125, 70] },
    GameEntry { name: "Dota 2", exe_names: &["dota2.exe"], genre: "MOBA", accent: [220, 62, 48] },
    GameEntry { name: "PUBG: BATTLEGROUNDS", exe_names: &["TslGame.exe"], genre: "Battle Royale", accent: [242, 169, 0] },
    GameEntry { name: "Terraria", exe_names: &["Terraria.exe"], genre: "Sandbox", accent: [76, 175, 80] },
    GameEntry { name: "Stardew Valley", exe_names: &["Stardew Valley.exe"], genre: "Simulation", accent: [130, 195, 90] },
    GameEntry { name: "Destiny 2", exe_names: &["destiny2.exe"], genre: "Looter Shooter", accent: [140, 170, 220] },
    GameEntry { name: "Warframe", exe_names: &["Warframe.x64.exe"], genre: "Action", accent: [75, 185, 235] },
    GameEntry { name: "Sea of Thieves", exe_names: &["SoTGame.exe"], genre: "Adventure", accent: [45, 200, 165] },
    GameEntry { name: "Forza Horizon 5", exe_names: &["ForzaHorizon5.exe"], genre: "Racing", accent: [255, 65, 130] },
    GameEntry { name: "Ink-cognito", exe_names: &["Ink-cognito.exe", "ink-cognito.exe"], genre: "Multiplayer", accent: [124, 92, 252] },
];

/// Executables that should never be misidentified as games even when fullscreen.
const IGNORED_EXES: &[&str] = &[
    "replayo.exe",
    "replayo-uninstaller.exe",
    "explorer.exe",
    "dwm.exe",
    "shellexperiencehost.exe",
    "searchhost.exe",
    "startmenuexperiencehost.exe",
    "applicationframehost.exe",
    "taskmgr.exe",
    "lockapp.exe",
    "textinputhost.exe",
    "screenclippinghost.exe",
    "snippingtool.exe",
    "gamebar.exe",
    "nvidia overlay.exe",
    "nvidia share.exe",
    "discord.exe",
    "discordptb.exe",
    "discordcanary.exe",
    "vesktop.exe",
    "chrome.exe",
    "msedge.exe",
    "firefox.exe",
    "brave.exe",
    "opera.exe",
    "code.exe",
    "devenv.exe",
    "windowsterminal.exe",
    "cmd.exe",
    "powershell.exe",
    "pwsh.exe",
    "steam.exe",
    "steamwebhelper.exe",
    "epicgameslauncher.exe",
    "riotclientservices.exe",
    "battle.net.exe",
    "eadesktop.exe",
    "eabackgroundservice.exe",
    "eaanticheat.gameservicelauncher.exe",
    "ubisoftconnect.exe",
    "upc.exe",
    "beservice.exe",
    "easyanticheat_eos.exe",
    "easyanticheat.exe",
    "vgtray.exe",
    "launcher.exe",
    "obs64.exe",
    "spotify.exe",
    "vlc.exe",
    "notepad.exe",
    "mspaint.exe",
];

/// Classifies a foreground or visible window process into a detected game when appropriate.
pub fn classify_process(
    exe_name: &str,
    exe_path: &str,
    window_title: &str,
    pid: u32,
    is_fullscreen: bool,
    resolution: (u32, u32),
    custom_rules: &[CustomGameRule],
) -> Option<DetectedGame> {
    let exe_clean = exe_name.trim();
    if exe_clean.is_empty() {
        return None;
    }
    let exe_lower = exe_clean.to_ascii_lowercase();

    // 1. User-defined rules always take precedence (including explicit ignore rules).
    for rule in custom_rules {
        if rule.exe_name.eq_ignore_ascii_case(exe_clean) {
            if rule.ignore {
                return None;
            }
            let display = if rule.name.trim().is_empty() {
                strip_exe_suffix(exe_clean)
            } else {
                rule.name.trim().to_string()
            };
            return Some(DetectedGame {
                name: display,
                exe_name: exe_clean.to_string(),
                exe_path: exe_path.to_string(),
                pid,
                window_title: window_title.to_string(),
                is_fullscreen,
                resolution,
                accent: [124, 92, 252],
                from_catalog: false,
                hwnd: 0,
            });
        }
    }

    // 2. Never identify system shells, browsers, Discord, or Replayo itself as a game.
    if IGNORED_EXES.iter().any(|ignored| *ignored == exe_lower) {
        return None;
    }

    // 3. Special case for javaw.exe: only treat as Minecraft if window title matches.
    if exe_lower == "javaw.exe" {
        if window_title.to_ascii_lowercase().contains("minecraft") {
            return Some(DetectedGame {
                name: "Minecraft".into(),
                exe_name: exe_clean.to_string(),
                exe_path: exe_path.to_string(),
                pid,
                window_title: window_title.to_string(),
                is_fullscreen,
                resolution,
                accent: [92, 184, 92],
                from_catalog: true,
                hwnd: 0,
            });
        }
        return None;
    }

    // 4. Built-in game catalog match.
    for entry in KNOWN_GAMES {
        if entry.exe_names.iter().any(|e| e.eq_ignore_ascii_case(exe_clean)) {
            return Some(DetectedGame {
                name: entry.name.to_string(),
                exe_name: exe_clean.to_string(),
                exe_path: exe_path.to_string(),
                pid,
                window_title: window_title.to_string(),
                is_fullscreen,
                resolution,
                accent: entry.accent,
                from_catalog: true,
                hwnd: 0,
            });
        }
    }

    // 5. Game store folder heuristics (Steam / Epic Games / XboxGames / Riot Games) + fullscreen fallback.
    let lower_path = exe_path.replace('/', "\\").to_ascii_lowercase();
    if let Some(store_game) = extract_game_folder_name(exe_path, &lower_path) {
        return Some(DetectedGame {
            name: store_game,
            exe_name: exe_clean.to_string(),
            exe_path: exe_path.to_string(),
            pid,
            window_title: window_title.to_string(),
            is_fullscreen,
            resolution,
            accent: [245, 166, 35],
            from_catalog: false,
            hwnd: 0,
        });
    }

    if is_fullscreen && !window_title.trim().is_empty() && !lower_path.contains("\\windows\\") {
        let name = clean_window_or_exe_name(window_title, exe_clean);
        return Some(DetectedGame {
            name,
            exe_name: exe_clean.to_string(),
            exe_path: exe_path.to_string(),
            pid,
            window_title: window_title.to_string(),
            is_fullscreen,
            resolution,
            accent: [245, 166, 35],
            from_catalog: false,
            hwnd: 0,
        });
    }

    None
}

fn extract_game_folder_name(original_path: &str, lower_path: &str) -> Option<String> {
    let normalized = original_path.replace('/', "\\");
    for marker in ["\\steamapps\\common\\", "\\epic games\\", "\\xboxgames\\"] {
        if let Some(idx) = lower_path.find(marker) {
            let after = &normalized[idx + marker.len()..];
            if let Some(folder) = after.split('\\').next().map(str::trim).filter(|s| !s.is_empty()) {
                return Some(folder.to_string());
            }
        }
    }
    None
}

fn strip_exe_suffix(exe_name: &str) -> String {
    if exe_name.len() > 4 && exe_name[exe_name.len() - 4..].eq_ignore_ascii_case(".exe") {
        exe_name[..exe_name.len() - 4].to_string()
    } else {
        exe_name.to_string()
    }
}

fn clean_window_or_exe_name(window_title: &str, exe_name: &str) -> String {
    let trimmed = window_title.trim();
    if trimmed.len() >= 2 && trimmed.len() <= 48 {
        trimmed.to_string()
    } else {
        strip_exe_suffix(exe_name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_catalog_and_store_games_and_ignores_browsers() {
        let val = classify_process(
            "VALORANT-Win64-Shipping.exe",
            "C:\\Riot Games\\VALORANT\\live\\ShooterGame\\Binaries\\Win64\\VALORANT-Win64-Shipping.exe",
            "VALORANT  ",
            1234,
            true,
            (1920, 1080),
            &[],
        )
        .unwrap();
        assert_eq!(val.name, "VALORANT");
        assert!(val.from_catalog);

        let steam = classify_process(
            "MyCoolGame.exe",
            "D:\\SteamLibrary\\steamapps\\common\\My Cool Indie Game\\MyCoolGame.exe",
            "My Cool Indie Game",
            4321,
            false,
            (2560, 1440),
            &[],
        )
        .unwrap();
        assert_eq!(steam.name, "My Cool Indie Game");

        assert!(classify_process(
            "chrome.exe",
            "C:\\Program Files\\Google\\Chrome\\Application\\chrome.exe",
            "YouTube - Google Chrome",
            999,
            true,
            (1920, 1080),
            &[],
        )
        .is_none());
    }

    #[test]
    fn windows_own_overlays_are_not_games_unless_the_user_says_so() {
        let classify = |exe: &str, title: &str, rules: &[CustomGameRule]| {
            classify_process(exe, "", title, 18152, true, (3840, 2160), rules)
        };
        assert!(classify("TextInputHost.exe", "Windows Input Experience", &[]).is_none());
        assert!(classify("SnippingTool.exe", "Snipping Tool Overlay", &[]).is_none());
        assert!(classify("NVIDIA Overlay.exe", "NVIDIA GeForce Overlay", &[]).is_none());
        assert_eq!(classify("NewGame.exe", "New Game", &[]).unwrap().name, "New Game");

        let rule = CustomGameRule {
            name: "Mine".into(),
            exe_name: "TextInputHost.exe".into(),
            ignore: false,
        };
        assert_eq!(classify("TextInputHost.exe", "", &[rule]).unwrap().name, "Mine");
    }

    #[test]
    fn custom_rules_override_catalog_and_ignore() {
        let rules = vec![
            CustomGameRule {
                name: "Custom Sandbox".into(),
                exe_name: "sandbox.exe".into(),
                ignore: false,
            },
            CustomGameRule {
                name: String::new(),
                exe_name: "cs2.exe".into(),
                ignore: true,
            },
        ];
        let hit = classify_process("sandbox.exe", "C:\\Games\\sandbox.exe", "Sandbox", 10, false, (1920, 1080), &rules).unwrap();
        assert_eq!(hit.name, "Custom Sandbox");
        assert!(classify_process("cs2.exe", "C:\\cs2.exe", "CS2", 11, true, (1920, 1080), &rules).is_none());
    }
}
