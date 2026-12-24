//! Puts notices on the screen.

use std::sync::mpsc::{Receiver, TryRecvError};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::POINT;
use windows::Win32::UI::WindowsAndMessaging::{
    WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT,
};
use windows::core::w;

use super::layered::{LayeredWindow, active_monitor, see_real_pixels};
use super::pill::{Notice, Pill};

/// Distance of the picture's edge from the corner. The picture has a margin of its own.
const INSET: f32 = 2.0;

pub fn run(queue: &Receiver<Notice>) {
    see_real_pixels();
    let mut next = queue.recv().ok();
    while let Some(notice) = next {
        next = match play(notice, queue) {
            Ok(Some(newer)) => Some(newer),
            Ok(None) => queue.recv().ok(),
            Err(err) => {
                log::warn!("Clip notice not shown: {err}");
                queue.recv().ok()
            }
        };
    }
}

/// Shows `notice` until it is over or a newer one arrives, which is returned.
fn play(notice: Notice, queue: &Receiver<Notice>) -> windows::core::Result<Option<Notice>> {
    let (monitor, scale) = active_monitor();
    let Some(pill) = Pill::new(notice, scale) else {
        return Ok(None);
    };
    let (width, height) = pill.size();
    let inset = (INSET * scale) as i32;
    let place = POINT { x: monitor.right - width as i32 - inset, y: monitor.top + inset };
    // Without a title, so that it is never taken for Replayo's main window.
    let style = WS_EX_TRANSPARENT | WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW;
    let window = LayeredWindow::open(style, w!("STATIC"), w!(""), place, (width, height))?;

    let started = Instant::now();
    let mut still_shown = false;
    loop {
        let t = started.elapsed().as_secs_f32();
        if t >= Pill::DURATION {
            return Ok(None);
        }
        let moving = Pill::is_moving(t);
        if (moving || !still_shown)
            && let Some(picture) = pill.draw(t)
        {
            window.show(&picture)?;
            // A borderless game may be a topmost window too; the last one to ask is on top.
            window.raise()?;
            still_shown = !moving;
        }
        window.handle_messages();
        match queue.try_recv() {
            Ok(newer) => return Ok(Some(newer)),
            Err(TryRecvError::Disconnected) => return Ok(None),
            Err(TryRecvError::Empty) => {}
        }
        std::thread::sleep(Duration::from_millis(if moving { 8 } else { 25 }));
    }
}
