//! Cross-platform path resolution, CLI parsing, safety guards, and filesystem cleanup logic
//! for the dedicated Replayo MSI uninstaller.

use std::fs;
use std::path::{Component, Path, PathBuf};

/// WiX UpgradeCode shared across all Replayo MSI releases.
#[cfg_attr(not(windows), allow(dead_code))]
pub const REPLAYO_UPGRADE_CODE: &str = "{9C4F7A38-8D2E-4F19-A8B3-7D5E2B14C0F9}";

/// Parsed command-line options for `Replayo-Uninstaller.exe`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UninstallArgs {
    /// Invoked from Windows Settings -> Apps -> Installed Apps (Add/Remove Programs).
    pub from_arp: bool,
    /// Run non-interactively (never deletes clips unless `delete_clips` is also set).
    pub silent: bool,
    /// Called by the MSI CustomAction during direct `msiexec /x`: cleans user app data and
    /// runtime state without invoking `msiexec` again or deleting clips.
    pub cleanup_only: bool,
    /// Running as the temporary copy in `%TEMP%` so `INSTALLFOLDER` can be deleted.
    pub elevated_temp: bool,
    /// Explicitly delete saved clips/projects (only ever true when user confirms in UI or flag).
    pub delete_clips: bool,
    pub install_dir: Option<PathBuf>,
    pub user_local_appdata: Option<PathBuf>,
    pub user_appdata: Option<PathBuf>,
    pub user_profile: Option<PathBuf>,
    pub clips_dir: Option<PathBuf>,
}

/// Resolved target paths for a Replayo uninstall operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UninstallTargets {
    pub install_dir: Option<PathBuf>,
    pub local_app_data: Option<PathBuf>,
    pub roaming_app_data: Option<PathBuf>,
    pub clips_dir: Option<PathBuf>,
    pub shortcut_files: Vec<PathBuf>,
    pub shortcut_dirs: Vec<PathBuf>,
}

/// Summary of filesystem cleanup results.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CleanupReport {
    pub removed_paths: Vec<PathBuf>,
    pub clips_deleted: bool,
    pub warnings: Vec<String>,
}

impl UninstallArgs {
    pub fn parse<I, S>(iter: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let mut args = Self::default();
        let mut it = iter.into_iter().skip(1);
        while let Some(raw) = it.next() {
            match raw.as_ref() {
                "--from-arp" => args.from_arp = true,
                "--silent" | "--quiet" | "/S" | "/quiet" => args.silent = true,
                "--cleanup-only" => args.cleanup_only = true,
                "--elevated-temp" => args.elevated_temp = true,
                "--delete-clips" => args.delete_clips = true,
                "--install-dir" => {
                    if let Some(v) = it.next() {
                        args.install_dir = non_empty_path(v.as_ref());
                    }
                }
                "--user-local-appdata" => {
                    if let Some(v) = it.next() {
                        args.user_local_appdata = non_empty_path(v.as_ref());
                    }
                }
                "--user-appdata" => {
                    if let Some(v) = it.next() {
                        args.user_appdata = non_empty_path(v.as_ref());
                    }
                }
                "--user-profile" => {
                    if let Some(v) = it.next() {
                        args.user_profile = non_empty_path(v.as_ref());
                    }
                }
                "--clips-dir" => {
                    if let Some(v) = it.next() {
                        args.clips_dir = non_empty_path(v.as_ref());
                    }
                }
                _ => {}
            }
        }
        args
    }

    /// Serializes forwarded context flags when relaunching as an elevated temp copy.
    #[cfg_attr(not(windows), allow(dead_code))]
    pub fn to_forwarded_args(&self, targets: &UninstallTargets) -> Vec<String> {
        let mut out = vec!["--elevated-temp".to_owned()];
        if self.from_arp {
            out.push("--from-arp".to_owned());
        }
        if self.silent {
            out.push("--silent".to_owned());
        }
        if self.delete_clips {
            out.push("--delete-clips".to_owned());
        }
        if let Some(p) = &targets.install_dir {
            out.push("--install-dir".to_owned());
            out.push(p.to_string_lossy().into_owned());
        }
        if let Some(p) = &self.user_local_appdata.as_ref().or(
            targets
                .local_app_data
                .as_ref()
                .and_then(|d| d.parent().map(Path::to_path_buf))
                .as_ref(),
        ) {
            out.push("--user-local-appdata".to_owned());
            out.push(p.to_string_lossy().into_owned());
        }
        if let Some(p) = &self.user_appdata.as_ref().or(
            targets
                .roaming_app_data
                .as_ref()
                .and_then(|d| d.parent().map(Path::to_path_buf))
                .as_ref(),
        ) {
            out.push("--user-appdata".to_owned());
            out.push(p.to_string_lossy().into_owned());
        }
        if let Some(p) = &self.user_profile {
            out.push("--user-profile".to_owned());
            out.push(p.to_string_lossy().into_owned());
        }
        if let Some(p) = &targets.clips_dir {
            out.push("--clips-dir".to_owned());
            out.push(p.to_string_lossy().into_owned());
        }
        out
    }
}

fn non_empty_path(raw: &str) -> Option<PathBuf> {
    let trimmed = raw.trim().trim_matches('"').trim_end_matches(['\\', '/']);
    if trimmed.is_empty() {
        None
    } else {
        Some(PathBuf::from(trimmed))
    }
}

/// Reads the user-configured `clipsDir` from `<local_app_data>/Replayo/settings.json` if present.
pub fn read_configured_clips_dir(replayo_local_data: &Path) -> Option<PathBuf> {
    let settings_file = replayo_local_data.join("settings.json");
    let raw = fs::read_to_string(settings_file).ok()?;
    let val: serde_json::Value = serde_json::from_str(&raw).ok()?;
    val.get("clipsDir")
        .and_then(serde_json::Value::as_str)
        .and_then(non_empty_path)
}

/// Resolves all Replayo application directories, shortcuts, and clips/projects storage folder.
pub fn resolve_targets(args: &UninstallArgs) -> UninstallTargets {
    let local_base = args.user_local_appdata.clone().or_else(dirs::data_local_dir);
    let roaming_base = args.user_appdata.clone().or_else(dirs::data_dir);
    let user_profile = args.user_profile.clone().or_else(dirs::home_dir);

    let local_app_data = local_base.as_ref().map(|b| b.join("Replayo"));
    let roaming_app_data = roaming_base.as_ref().map(|b| b.join("Replayo"));

    let default_docs_replayo = dirs::document_dir()
        .map(|d| d.join("Replayo"))
        .or_else(|| user_profile.as_ref().map(|h| h.join("Documents").join("Replayo")));

    let clips_dir = args
        .clips_dir
        .clone()
        .or_else(|| {
            local_app_data
                .as_deref()
                .and_then(read_configured_clips_dir)
        })
        .or(default_docs_replayo);

    let install_dir = args.install_dir.clone().or_else(infer_install_dir);

    let mut shortcut_files = Vec::new();
    let mut shortcut_dirs = Vec::new();

    if let Some(profile) = &user_profile {
        shortcut_files.push(profile.join("Desktop").join("Replayo.lnk"));
    }
    if let Ok(public_dir) = std::env::var("PUBLIC")
        && let Some(pub_path) = non_empty_path(&public_dir)
    {
        shortcut_files.push(pub_path.join("Desktop").join("Replayo.lnk"));
    }
    if let Some(roaming) = &roaming_base {
        shortcut_dirs.push(
            roaming
                .join("Microsoft")
                .join("Windows")
                .join("Start Menu")
                .join("Programs")
                .join("Replayo"),
        );
    }
    if let Ok(program_data) = std::env::var("ProgramData")
        && let Some(pd_path) = non_empty_path(&program_data)
    {
        shortcut_dirs.push(
            pd_path
                .join("Microsoft")
                .join("Windows")
                .join("Start Menu")
                .join("Programs")
                .join("Replayo"),
        );
    }

    UninstallTargets {
        install_dir,
        local_app_data,
        roaming_app_data,
        clips_dir,
        shortcut_files,
        shortcut_dirs,
    }
}

fn infer_install_dir() -> Option<PathBuf> {
    if let Ok(exe) = std::env::current_exe()
        && let Some(parent) = exe.parent()
    {
        let looks_like_install = parent.join("Replayo.exe").exists()
            || parent.join("msi-install.marker").exists();
        if looks_like_install {
            return Some(parent.to_path_buf());
        }
    }
    // Versions up to 0.3.2 are in Program Files.
    let program_files = std::env::var("ProgramFiles").ok().and_then(|pf| non_empty_path(&pf));
    [dirs::data_local_dir().map(|local| local.join("Programs")), program_files]
        .into_iter()
        .flatten()
        .map(|programs| programs.join("Replayo"))
        .find(|dir| dir.exists())
}

/// Validates that `path` is safe to remove as a Replayo app/install folder (never a root or OS dir).
pub fn is_safe_app_dir(path: &Path) -> bool {
    if !has_safe_depth(path) {
        return false;
    }
    let Some(leaf) = path.file_name().and_then(|s| s.to_str()) else {
        return false;
    };
    leaf.eq_ignore_ascii_case("Replayo")
}

/// Validates that a user-chosen clips/projects directory is not a system root, home folder,
/// `Documents` root, `Desktop`, `Program Files`, or `Windows` before recursive deletion.
pub fn is_safe_clips_dir_to_delete(path: &Path) -> bool {
    if !has_safe_depth(path) {
        return false;
    }
    let Some(leaf) = path.file_name().and_then(|s| s.to_str()) else {
        return false;
    };
    let lower = leaf.to_ascii_lowercase();
    let forbidden = [
        "users",
        "windows",
        "program files",
        "program files (x86)",
        "programdata",
        "documents",
        "my documents",
        "desktop",
        "downloads",
        "videos",
        "pictures",
        "music",
        "appdata",
        "local",
        "roaming",
        "temp",
        "home",
    ];
    if forbidden.contains(&lower.as_str()) {
        return false;
    }
    if let Some(home) = dirs::home_dir()
        && paths_equal_normalized(path, &home)
    {
        return false;
    }
    if let Some(docs) = dirs::document_dir()
        && paths_equal_normalized(path, &docs)
    {
        return false;
    }
    true
}

fn has_safe_depth(path: &Path) -> bool {
    let normal_count = path
        .components()
        .filter(|c| matches!(c, Component::Normal(_)))
        .count();
    normal_count >= 2 && path.is_absolute()
}

fn paths_equal_normalized(a: &Path, b: &Path) -> bool {
    let na = a.to_string_lossy().replace('/', "\\").trim_end_matches('\\').to_ascii_lowercase();
    let nb = b.to_string_lossy().replace('/', "\\").trim_end_matches('\\').to_ascii_lowercase();
    na == nb
}

/// Performs filesystem cleanup of Replayo's app data, leftover install files, shortcuts, temp
/// installer artifacts, and — ONLY when `delete_clips` is true — the clips/projects folder.
pub fn perform_filesystem_cleanup(
    targets: &UninstallTargets,
    remove_install_dir: bool,
    delete_clips: bool,
) -> CleanupReport {
    let mut report = CleanupReport::default();

    if let Some(local_data) = &targets.local_app_data
        && is_safe_app_dir(local_data)
    {
        remove_dir_if_exists(local_data, &mut report);
    }

    if let Some(roaming_data) = &targets.roaming_app_data
        && is_safe_app_dir(roaming_data)
    {
        remove_dir_if_exists(roaming_data, &mut report);
    }

    for shortcut in &targets.shortcut_files {
        if shortcut.exists() {
            match fs::remove_file(shortcut) {
                Ok(()) => report.removed_paths.push(shortcut.clone()),
                Err(e) => report
                    .warnings
                    .push(format!("Could not remove {}: {e}", shortcut.display())),
            }
        }
    }

    for dir in &targets.shortcut_dirs {
        if is_safe_app_dir(dir) {
            remove_dir_if_exists(dir, &mut report);
        }
    }

    if remove_install_dir
        && let Some(install_dir) = &targets.install_dir
        && is_safe_app_dir(install_dir)
    {
        remove_dir_if_exists(install_dir, &mut report);
    }

    cleanup_temp_msi_downloads(&std::env::temp_dir(), &mut report);

    if delete_clips && let Some(clips) = &targets.clips_dir {
        if is_safe_clips_dir_to_delete(clips) {
            if clips.exists() {
                match fs::remove_dir_all(clips) {
                    Ok(()) => {
                        report.removed_paths.push(clips.clone());
                        report.clips_deleted = true;
                    }
                    Err(e) => report.warnings.push(format!(
                        "Could not remove clips folder {}: {e}",
                        clips.display()
                    )),
                }
            }
        } else {
            report.warnings.push(format!(
                "Skipped deleting unsafe clips path: {}",
                clips.display()
            ));
        }
    }

    report
}

fn remove_dir_if_exists(dir: &Path, report: &mut CleanupReport) {
    if !dir.exists() {
        return;
    }
    match fs::remove_dir_all(dir) {
        Ok(()) => report.removed_paths.push(dir.to_path_buf()),
        Err(e) => report
            .warnings
            .push(format!("Could not remove {}: {e}", dir.display())),
    }
}

/// Removes downloaded updater MSI installers left in `%TEMP%` (`Replayo-*.msi`).
pub fn cleanup_temp_msi_downloads(temp_dir: &Path, report: &mut CleanupReport) {
    let Ok(entries) = fs::read_dir(temp_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
        if name.starts_with("replayo-") && (name.ends_with(".msi") || name.ends_with(".msi.sha256"))
        {
            match fs::remove_file(&path) {
                Ok(()) => report.removed_paths.push(path),
                Err(e) => report
                    .warnings
                    .push(format!("Could not remove temp file {}: {e}", path.display())),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_test_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "replayo_uninstaller_test_{name}_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp test dir");
        dir
    }

    #[test]
    fn parses_cli_flags_and_paths() {
        let args = UninstallArgs::parse([
            "Replayo-Uninstaller.exe",
            "--from-arp",
            "--silent",
            "--install-dir",
            "/opt/Replayo",
            "--clips-dir",
            "/tmp/MyClips",
        ]);
        assert!(args.from_arp);
        assert!(args.silent);
        assert!(!args.delete_clips);
        assert!(!args.cleanup_only);
        assert_eq!(args.install_dir, Some(PathBuf::from("/opt/Replayo")));
        assert_eq!(args.clips_dir, Some(PathBuf::from("/tmp/MyClips")));
    }

    #[test]
    fn reads_custom_clips_dir_from_settings_json() {
        let dir = temp_test_dir("settings_clips");
        fs::write(
            dir.join("settings.json"),
            r#"{"clipsDir": "/tmp/custom-replayo-clips"}"#,
        )
        .unwrap();
        assert_eq!(
            read_configured_clips_dir(&dir),
            Some(PathBuf::from("/tmp/custom-replayo-clips"))
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn safety_guards_protect_system_and_root_folders() {
        let root = if cfg!(windows) {
            Path::new(r"C:\")
        } else {
            Path::new("/")
        };
        assert!(!is_safe_clips_dir_to_delete(root));
        assert!(!is_safe_clips_dir_to_delete(
            &root.join("Users").join("Alice").join("Documents")
        ));
        assert!(!is_safe_clips_dir_to_delete(
            &root.join("Users").join("Alice").join("Desktop")
        ));
        assert!(is_safe_clips_dir_to_delete(
            &root
                .join("Users")
                .join("Alice")
                .join("Documents")
                .join("Replayo")
        ));
        assert!(is_safe_clips_dir_to_delete(
            &root.join("data").join("GameClips")
        ));
        assert!(is_safe_app_dir(&root.join("tmp").join("local").join("Replayo")));
        assert!(!is_safe_app_dir(
            &root.join("tmp").join("local").join("OtherApp")
        ));
    }

    #[test]
    fn cleanup_removes_app_data_and_preserves_clips_by_default() {
        let root = temp_test_dir("preserve_clips");
        let local_app = root.join("local").join("Replayo");
        let roaming_app = root.join("roaming").join("Replayo");
        let install_dir = root.join("prog").join("Replayo");
        let clips_dir = root.join("docs").join("Replayo");
        let shortcut = root.join("Replayo.lnk");

        for d in [&local_app, &roaming_app, &install_dir, &clips_dir] {
            fs::create_dir_all(d).unwrap();
            fs::write(d.join("file.txt"), b"data").unwrap();
        }
        fs::write(&shortcut, b"lnk").unwrap();

        let targets = UninstallTargets {
            install_dir: Some(install_dir.clone()),
            local_app_data: Some(local_app.clone()),
            roaming_app_data: Some(roaming_app.clone()),
            clips_dir: Some(clips_dir.clone()),
            shortcut_files: vec![shortcut.clone()],
            shortcut_dirs: Vec::new(),
        };

        let report = perform_filesystem_cleanup(&targets, true, false);
        assert!(!local_app.exists(), "local app data must be removed");
        assert!(!roaming_app.exists(), "roaming app data must be removed");
        assert!(!install_dir.exists(), "install dir must be removed");
        assert!(!shortcut.exists(), "shortcut must be removed");
        assert!(clips_dir.exists(), "clips must be preserved by default");
        assert!(!report.clips_deleted);

        let report2 = perform_filesystem_cleanup(&targets, true, true);
        assert!(
            !clips_dir.exists(),
            "clips must be deleted when user opts in"
        );
        assert!(report2.clips_deleted);

        let _ = fs::remove_dir_all(&root);
    }
}
