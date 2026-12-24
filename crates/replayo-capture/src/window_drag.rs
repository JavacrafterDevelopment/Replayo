//! Keeps Replayo's window smooth while it is dragged past the edge of the screen. For every step
//! Windows asks to paint what comes back into view, and the window waits until all of it is drawn
//! again, although Windows still has the picture.
#![allow(unsafe_code)]

use std::cell::Cell;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Gdi::{GetUpdateRect, ValidateRect};
use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::{
    WM_EXITSIZEMOVE, WM_MOVING, WM_NCDESTROY, WM_PAINT, WM_SIZING, WM_WINDOWPOSCHANGED,
};

const SUBCLASS: usize = 0x5265_706C;

thread_local! {
    /// The user is dragging the window of this thread.
    static MOVING: Cell<bool> = const { Cell::new(false) };
    static WAY: Cell<u8> = const { Cell::new(0) };
}

/// Leaves the picture of `window`, which this thread owns, as it is while the user drags it.
pub fn keep_picture_while_dragged(window: isize) {
    let way = std::env::var("REPLAYO_DRAG").unwrap_or_default();
    WAY.set(u8::from(way.contains('a')) | u8::from(way.contains('b')) << 1);
    // SAFETY: `procedure` is a plain function. Windows refuses a window that does not exist or
    // belongs to another thread.
    let done = unsafe { SetWindowSubclass(HWND(window as *mut _), Some(procedure), SUBCLASS, 0) };
    if !done.as_bool() {
        log::warn!("The window may be slow to follow when it is dragged past the edge of the screen");
    }
}

unsafe extern "system" fn procedure(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _id: usize,
    _data: usize,
) -> LRESULT {
    match message {
        WM_MOVING => MOVING.set(true),
        WM_SIZING | WM_EXITSIZEMOVE => MOVING.set(false),
        // SAFETY: Windows calls this with a window that exists, on its own thread.
        WM_PAINT if WAY.get() & 2 != 0 && MOVING.get() && unsafe { GetUpdateRect(window, None, false) }.as_bool() => {
            // SAFETY: As above.
            let _ = unsafe { ValidateRect(Some(window), None) };
            return LRESULT(0);
        }
        // SAFETY: As above, with the function that was given to `SetWindowSubclass`.
        WM_NCDESTROY => _ = unsafe { RemoveWindowSubclass(window, Some(procedure), SUBCLASS) },
        _ => {}
    }
    // SAFETY: Passes the message on as it came.
    let result = unsafe { DefSubclassProc(window, message, wparam, lparam) };
    if message == WM_WINDOWPOSCHANGED && MOVING.get() && WAY.get() & 1 != 0 {
        // SAFETY: As above.
        let _ = unsafe { ValidateRect(Some(window), None) };
    }
    result
}
