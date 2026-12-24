//! Keeps the window smooth while the user drags it. Windows moves the picture of a window without
//! help, but asks for each step on the thread that draws, so every picture drawn during a drag
//! makes the window trail the pointer.

use std::time::Duration;

use egui::Pos2;

/// How often the window is drawn again for what changes by itself, such as the sound meters.
const LIVE_REFRESH: Duration = Duration::from_millis(66);
/// The same while the window is being dragged.
const REFRESH_IN_MOTION: Duration = Duration::from_millis(500);

/// Has a new place of the window alone draw nothing: no picture depends on it. eframe would
/// otherwise draw everything again for every step of a drag.
pub fn draw_nothing_for_moves(ctx: &egui::Context) {
    ctx.set_window_move_needs_pass(false);
}

/// Has Windows keep the picture of the window during a drag, also of what was past the edge of the
/// screen.
#[cfg(windows)]
pub fn keep_picture_while_dragged(cc: &eframe::CreationContext<'_>) {
    use eframe::wgpu::rwh::{HasWindowHandle, RawWindowHandle};
    if let Ok(handle) = cc.window_handle()
        && let RawWindowHandle::Win32(window) = handle.as_raw()
    {
        replayo_capture::window_drag::keep_picture_while_dragged(window.hwnd.get());
    }
}

/// Notices from one picture to the next that the window is being dragged.
#[derive(Default)]
pub struct WindowMotion {
    last_place: Option<Pos2>,
}

impl WindowMotion {
    /// Asks for the next picture, later while the window moves.
    pub fn request_live_refresh(&mut self, ctx: &egui::Context) {
        let place = ctx.input(|i| i.viewport().outer_rect).map(|rect| rect.min);
        ctx.request_repaint_after(self.refresh_after(place));
    }

    fn refresh_after(&mut self, place: Option<Pos2>) -> Duration {
        let before = std::mem::replace(&mut self.last_place, place);
        match (before, place) {
            (Some(before), Some(place)) if before != place => REFRESH_IN_MOTION,
            _ => LIVE_REFRESH,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_moved_window_needs_no_new_picture() {
        let ctx = egui::Context::default();
        assert!(ctx.window_move_needs_pass(), "eframe's default");
        draw_nothing_for_moves(&ctx);
        assert!(!ctx.window_move_needs_pass());
    }

    #[test]
    fn meters_wait_only_while_the_window_moves() {
        let mut motion = WindowMotion::default();
        let at = |x: f32| Some(Pos2::new(x, 40.0));
        assert_eq!(motion.refresh_after(at(10.0)), LIVE_REFRESH, "the first picture");
        assert_eq!(motion.refresh_after(at(10.0)), LIVE_REFRESH);
        assert_eq!(motion.refresh_after(at(25.0)), REFRESH_IN_MOTION);
        assert_eq!(motion.refresh_after(at(60.0)), REFRESH_IN_MOTION);
        assert_eq!(motion.refresh_after(at(60.0)), LIVE_REFRESH, "let go or held still");
    }

    #[test]
    fn a_minimized_window_is_not_dragged() {
        let mut motion = WindowMotion::default();
        assert_eq!(motion.refresh_after(Some(Pos2::ZERO)), LIVE_REFRESH);
        assert_eq!(motion.refresh_after(None), LIVE_REFRESH, "it has no place");
        assert_eq!(motion.refresh_after(Some(Pos2::new(5.0, 5.0))), LIVE_REFRESH);
    }
}
