//! Starts the FilmCraft preview's graphics card pipelines without risking the window.
//!
//! The graphics driver compiles the preview's shaders, which can take many seconds and a lot of
//! stack, and a driver that faults on them ends the process. So they are built on a thread of their
//! own, and a [`StartMark`] left on disk tells the next run that this is where Replayo died.

use std::path::PathBuf;
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::Duration;

use eframe::egui_wgpu::RenderState;
use filmcraft_ui_egui::{GpuUnavailable, PreparedGpu, prepare_gpu};

/// The main thread of a Windows program has 1 MB unless told otherwise. Shader compilers need more.
const BUILD_STACK: usize = 32 << 20;
/// How long a driver may take to fault on work it has already accepted.
pub const SETTLE: Duration = Duration::from_secs(5);

pub type Prepared = Result<PreparedGpu, GpuUnavailable>;

/// Builds the pipelines in the background. `mark` stays on disk until they have settled.
pub fn build(render_state: RenderState, mark: MarkHeld, ctx: egui::Context) -> Receiver<Prepared> {
    let (tx, rx) = channel();
    let spawned = thread::Builder::new()
        .name("replayo-editor-graphics".to_owned())
        .stack_size(BUILD_STACK)
        .spawn(move || {
            let started = std::time::Instant::now();
            log::info!("The graphics driver starts building the editor's shaders");
            let prepared = prepare_gpu(render_state);
            let took = started.elapsed().as_millis();
            match &prepared {
                Ok(_) => log::info!("Editor graphics ready after {took} ms"),
                Err(err) => log::warn!("Editor graphics unavailable after {took} ms: {err:?}"),
            }
            let _ = tx.send(prepared);
            ctx.request_repaint();
            mark.settle();
            log::info!("The graphics card still works some seconds after starting the editor");
        });
    if let Err(err) = spawned {
        log::warn!("Editor graphics not started: {err}");
    }
    rx
}

/// A file that exists only while the graphics driver is doing something it has not yet proven it
/// can do. Finding it at startup means the last run ended there.
#[derive(Clone)]
pub struct StartMark {
    path: PathBuf,
    holders: Arc<Mutex<usize>>,
}

/// Keeps the file on disk until dropped.
pub struct MarkHeld(StartMark);

impl StartMark {
    pub fn new(path: PathBuf) -> Self {
        Self {
            path,
            holders: Arc::default(),
        }
    }

    /// Whether an earlier run ended while the file was held. Forgets it.
    pub fn take_failure(&self) -> bool {
        std::fs::remove_file(&self.path).is_ok()
    }

    pub fn hold(&self) -> MarkHeld {
        let mut holders = self.holders.lock().unwrap_or_else(PoisonError::into_inner);
        *holders += 1;
        if *holders == 1
            && let Err(err) = std::fs::write(&self.path, env!("CARGO_PKG_VERSION"))
        {
            log::warn!("Could not write {}: {err}", self.path.display());
        }
        MarkHeld(self.clone())
    }

    /// Replayo is closing normally, whatever is still running.
    pub fn clear(&self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

impl MarkHeld {
    /// Lets go once the driver has had time to fault. Blocks.
    fn settle(self) {
        thread::sleep(SETTLE);
    }

    pub fn settle_in_background(self) {
        let _ = thread::Builder::new()
            .name("replayo-editor-settle".to_owned())
            .spawn(move || self.settle());
    }
}

impl Drop for MarkHeld {
    fn drop(&mut self) {
        let mut holders = self.0.holders.lock().unwrap_or_else(PoisonError::into_inner);
        *holders -= 1;
        if *holders == 0 {
            self.0.clear();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_mark_lasts_until_the_last_holder_lets_go() {
        let path = std::env::temp_dir().join(format!("replayo-mark-{}", std::process::id()));
        let mark = StartMark::new(path.clone());
        assert!(!mark.take_failure());

        let (build, clip) = (mark.hold(), mark.hold());
        drop(build);
        assert!(path.exists());
        drop(clip);
        assert!(!path.exists());

        // A run that ends without letting go.
        std::mem::forget(mark.hold());
        let next_run = StartMark::new(path);
        assert!(next_run.take_failure());
        assert!(!next_run.take_failure());
    }
}
