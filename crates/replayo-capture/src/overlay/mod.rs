//! The small notice at the top right of the screen that tells, over the game, that a clip was
//! saved.
//!
//! It is an ordinary window of Replayo that lies on top, lets every click through and never takes
//! the keyboard. Nothing is injected into the game, so it shows over borderless and windowed games
//! but not over exclusive fullscreen.

pub(crate) mod draw;
#[cfg(windows)]
pub(crate) mod layered;
mod pill;
#[cfg(windows)]
mod window;

use std::sync::mpsc::Sender;

pub use pill::Notice;

/// Shows notices on a thread of its own, one at a time.
#[derive(Clone)]
pub struct Overlay {
    notices: Option<Sender<Notice>>,
}

impl Overlay {
    pub fn start() -> Self {
        #[cfg(windows)]
        {
            let (notices, queue) = std::sync::mpsc::channel();
            let thread = std::thread::Builder::new()
                .name("replayo-overlay".to_owned())
                .spawn(move || window::run(&queue));
            Self {
                notices: thread
                    .map(|_| notices)
                    .map_err(|err| log::warn!("Clip notices are not shown: {err}"))
                    .ok(),
            }
        }
        #[cfg(not(windows))]
        Self { notices: None }
    }

    /// Shows `notice`, replacing the one on screen.
    pub fn show(&self, notice: Notice) {
        log::debug!("Notice over the game: {notice:?}");
        if let Some(notices) = &self.notices {
            let _ = notices.send(notice);
        }
    }
}
