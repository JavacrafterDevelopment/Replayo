//! What Replayo does before its main window opens: install an update, and once, take away the copy
//! that older versions installed for all users of the computer.
//!
//! Updates are only installed here. Nothing is being recorded or exported yet, and no project is
//! open that a restart could interrupt.

use std::process::Command;
use std::sync::mpsc::channel;
use std::thread;
use std::time::{Duration, Instant};

use replayo_capture::old_install::{NotRemoved, OldInstall, set_installed_version};
use replayo_capture::splash::{Splash, Stage};
use replayo_core::settings::ReplayoSettings;
use replayo_updater::{AvailableUpdate, check_for_updates, install_update};

use crate::{APP_VERSION, update_channel};

/// Starts the version an update installed.
pub const UPDATED_ARG: &str = "--updated";
/// Starts Replayo to install an update the user asked for.
pub const UPDATE_NOW_ARG: &str = "--update-now";
/// The installer starts Replayo with this once it has finished.
const INSTALLED_ARG: &str = "--installed";

/// Longest that looking for an update may hold back the start.
const CHECK_TIMEOUT: Duration = Duration::from_secs(6);
/// Shorter than this, the window would only flash.
const SHOWN_AT_LEAST: Duration = Duration::from_millis(700);

/// How this process was started.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Reason {
    pub updated: bool,
    update_now: bool,
    installed: bool,
}

impl Reason {
    pub fn from_args(args: &[String]) -> Self {
        let has = |name: &str| args.iter().any(|a| a == name);
        Self {
            updated: has(UPDATED_ARG),
            update_now: has(UPDATE_NOW_ARG),
            installed: has(INSTALLED_ARG),
        }
    }

    /// Whether another copy that is still running is about to end.
    pub fn replaces_running_copy(self) -> bool {
        self != Self::default()
    }

    /// An updated version does not look for another update, so a release that calls itself older
    /// than it is cannot restart Replayo forever.
    fn looks_for_update(self, settings: &ReplayoSettings) -> bool {
        self.update_now || (settings.updates.auto_update && !self.updated)
    }
}

pub enum Next {
    /// Open the main window, and then close this one. The text tells what went wrong, if anything.
    Open(Splash, Option<String>),
    /// The new version has been started.
    Exit,
}

pub fn prepare(reason: Reason, settings: &mut ReplayoSettings) -> Next {
    log::info!("Start: {reason:?}");
    let shown = Instant::now();
    let splash = Splash::open(APP_VERSION);
    set_installed_version(APP_VERSION);
    let mut problem = remove_old_copy(&splash, settings);

    if reason.looks_for_update(settings) {
        splash.show(Stage::CheckingForUpdates);
        match find_update(settings) {
            Ok(Some(update)) => match install(&splash, &update, settings) {
                Ok(()) => return Next::Exit,
                Err(err) => {
                    log::error!("Update to {} not installed: {err}", update.version);
                    problem = Some(format!("Version {} was not installed: {err}", update.version));
                }
            },
            Ok(None) => {}
            // Being offline is no reason to bother anyone who did not ask.
            Err(err) => {
                log::warn!("No update check: {err}");
                if reason.update_now {
                    problem = Some(format!("Could not look for updates: {err}"));
                }
            }
        }
        thread::sleep(SHOWN_AT_LEAST.saturating_sub(shown.elapsed()));
    } else {
        log::info!("Not looking for an update at this start");
    }
    splash.show(Stage::Starting);
    Next::Open(splash, problem)
}

fn find_update(settings: &ReplayoSettings) -> Result<Option<AvailableUpdate>, String> {
    let (tx, rx) = channel();
    let channel = update_channel(settings);
    let token = settings.updates.github_token.clone();
    thread::Builder::new()
        .name("replayo-update-check".to_owned())
        .spawn(move || {
            let _ = tx.send(check_for_updates(APP_VERSION, channel, token.as_deref()));
        })
        .map_err(|e| e.to_string())?;
    rx.recv_timeout(CHECK_TIMEOUT).map_err(|_| "GitHub did not answer in time".to_owned())?
}

fn install(
    splash: &Splash,
    update: &AvailableUpdate,
    settings: &ReplayoSettings,
) -> Result<(), String> {
    let version = &update.version;
    log::info!("Installing version {version}");
    let progress = |done, total| {
        splash.show(Stage::Downloading { version: version.clone(), done, total });
    };
    progress(0, None);
    install_update(update, settings.updates.github_token.as_deref(), progress, || {
        splash.show(Stage::Installing { version: version.clone() });
    })?;
    restart(UPDATED_ARG)
}

/// Starts this program again. The new process waits for this one to end.
pub fn restart(arg: &str) -> Result<(), String> {
    std::env::current_exe()
        .and_then(|exe| Command::new(exe).arg(arg).spawn())
        .map(|child| log::info!("Started Replayo again as process {} with {arg}", child.id()))
        .map_err(|e| format!("Replayo could not start again: {e}"))
}

/// Asks once per version: Windows shows its question every time.
fn remove_old_copy(splash: &Splash, settings: &mut ReplayoSettings) -> Option<String> {
    let old = OldInstall::find()?;
    if settings.old_copy_kept_in.as_deref() == Some(APP_VERSION) {
        log::info!("The user keeps the old copy");
        return None;
    }
    splash.show(Stage::RemovingOldCopy);
    log::info!("Removing the copy that was installed for all users");
    let result = old.remove();
    settings.old_copy_kept_in = result.is_err().then(|| APP_VERSION.to_owned());
    if let Err(err) = settings.save() {
        log::warn!("Settings not saved: {err}");
    }
    let reason = match result {
        Ok(()) => {
            log::info!("The old copy is gone");
            return None;
        }
        Err(NotRemoved::Declined) => "Windows was not given permission".to_owned(),
        Err(NotRemoved::Failed(err)) => err,
    };
    log::warn!("The old copy is still installed: {reason}");
    Some(format!(
        "An older copy of Replayo is still on this PC ({reason}). You can remove it in Settings, \
         under Updates."
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn started_with(arg: &str) -> Reason {
        Reason::from_args(&["Replayo.exe".to_owned(), arg.to_owned()])
    }

    #[test]
    fn an_updated_version_does_not_update_again() {
        let mut settings = ReplayoSettings::default();
        assert!(Reason::default().looks_for_update(&settings));
        assert!(!started_with(UPDATED_ARG).looks_for_update(&settings));
        settings.updates.auto_update = false;
        assert!(!Reason::default().looks_for_update(&settings));
        assert!(started_with(UPDATE_NOW_ARG).looks_for_update(&settings));
    }

    #[test]
    fn only_a_replaced_copy_is_waited_for() {
        assert!(!Reason::default().replaces_running_copy());
        for arg in [UPDATED_ARG, UPDATE_NOW_ARG, INSTALLED_ARG] {
            assert!(started_with(arg).replaces_running_copy());
        }
    }
}
