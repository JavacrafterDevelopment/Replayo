# Replayo

A Windows-first Rust game clipping and multi-track recording studio inspired by Medal.tv, featuring cursor hover-to-scrub clip previews, separated process-isolated audio stems (**Game**, **Discord**, **Other System Audio**, **Microphone**), instant self-updating compatible with Javacrafter Launcher, and a seamlessly bundled non-linear **Video Editor**.

## Highlights

- **Automatic Game Recognition**: Detects active games via Win32 foreground/visible window monitoring paired with a built-in competitive & AAA catalog plus custom process rules.
- **Dashboard Hover-to-Scrub Preview**: Move your cursor left-to-right across any clip tile on the Clips & Library dashboard to smoothly scrub through frames before opening it.
- **Instant Replay + Plain Session Recording**: Rolling replay buffer defaulting to **30 seconds** (`F8`), plus full-session unlimited recording (`F9`) and instant microphone mute (`F10`). A small notice at the top right of the game tells how many seconds were saved. The last moments are kept in a temporary file rather than in RAM; a setting keeps them in RAM instead.
- **Hotkeys of Up to 3 Keys**: Press the keys you want in Settings (`F8`, `Fn+F8`, `Ctrl+F+Z`). They use Windows Raw Input and `RegisterHotKey`, never keyboard hooks.
- **Separated Audio Tracks + Bundled Video Editor**:
  - `V1 - Game Video`: the recorded picture (DXGI Desktop Duplication / GDI fallback, NVIDIA NVENC, Media Foundation H.264 or `craft-video`)
  - `A1 - Game Audio`: only the game
  - `A2 - Voice Chat`: only Discord or another voice app
  - `A3 - Other Sounds`: everything else playing on the PC, such as music or a browser
  - `A4 - Mic Input`: your microphone
  - Numbers follow the tracks in the clip: without voice chat, for example, the microphone is `A3 - Mic Input`.
  - Opening any clip in Replayo's embedded Video Editor tab loads all tracks directly onto a cohesive timeline for editing, mixing, and export inside the same window.
  - Exports are saved to `Videos\Replayo` unless you pick another folder. An export never replaces an earlier one there: a second one with the same name gets `_2`.
- **Detailed Log**: `%LOCALAPPDATA%\Replayo\logs\replayo.log` (`data\logs` for portable copies) tells which graphics card and driver were found, whether the card can record and why not, how many frames were captured and lost every ten seconds, and what sound, hotkeys, clips, updates and the editor did. `replayo.1.log` and `replayo.2.log` are the runs before. It never contains keys other than Replayo's hotkeys.
- **Portable & MSI Installer + Self-Update**:
  - Updates install in a small window while Replayo starts, without an administrator prompt.
  - Portable zip (`Replayo-windows-x64.zip` with `launcher-manifest.json` + SHA-256 verification) compatible with **Javacrafter Launcher** and Replayo's startup updater (`updates` branch `update.json`).
  - Versioned Windows x64 MSI installer (`Replayo-<version>-x64.msi`) via WiX Toolset v5:
    - Installs for the current user to `%LOCALAPPDATA%\Programs\Replayo`. A copy from version 0.3.2 or earlier in `Program Files` is removed on the first start, for which Windows asks permission once.
    - Defaults project, clip, and recording storage to `Documents\Replayo` (configurable in Settings).
    - Includes a dedicated built-in Windows uninstaller (`Replayo-Uninstaller.exe`, integrated with Windows Settings -> Apps -> Installed Apps & Start Menu) that deletes all app files, settings, logs, caches, shortcuts, and registry keys while keeping your saved clips & projects safe unless you explicitly opt in to delete them.

## Credits & Licensing

Replayo is dual-licensed under **MIT OR Apache-2.0**.

Replayo embeds runtime editor crates and assets from [FilmCraft](https://github.com/storytold/filmcraft) (`MIT OR Apache-2.0`) under `vendor/filmcraft/`. See `vendor/filmcraft/NOTICE` and `vendor/filmcraft/ATTRIBUTION.md` for attribution and third-party license details.