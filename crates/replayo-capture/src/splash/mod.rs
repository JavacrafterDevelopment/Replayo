//! The small window shown while Replayo looks for updates, installs one and starts.
//!
//! It is drawn without the graphics card, so it is there at once and works on every computer.

mod view;
#[cfg(windows)]
mod window;

use std::sync::mpsc::Sender;
use std::thread::JoinHandle;

/// What Replayo is doing before its main window opens.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Stage {
    CheckingForUpdates,
    Downloading { version: String, done: u64, total: Option<u64> },
    Installing { version: String },
    /// Taking away the copy that was installed for all users of the computer.
    RemovingOldCopy,
    Starting,
}

/// The window closes when this is dropped.
pub struct Splash {
    stages: Option<Sender<Stage>>,
    thread: Option<JoinHandle<()>>,
}

impl Splash {
    /// `version` is the one that is running.
    pub fn open(version: &str) -> Self {
        #[cfg(windows)]
        {
            let (stages, queue) = std::sync::mpsc::channel();
            let version = version.to_owned();
            let thread = std::thread::Builder::new()
                .name("replayo-splash".to_owned())
                .spawn(move || {
                    if let Err(err) = window::run(&queue, &version) {
                        log::warn!("Start window not shown: {err}");
                    }
                });
            Self { stages: Some(stages), thread: thread.ok() }
        }
        #[cfg(not(windows))]
        {
            let _ = version;
            Self { stages: None, thread: None }
        }
    }

    pub fn show(&self, stage: Stage) {
        if let Some(stages) = &self.stages {
            let _ = stages.send(stage);
        }
    }
}

impl Drop for Splash {
    fn drop(&mut self) {
        self.stages = None;
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}
