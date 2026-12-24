//! Puts the start window on the screen.
#![allow(unsafe_code)]

use std::sync::mpsc::{Receiver, TryRecvError};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    DefWindowProcW, HTCAPTION, IDC_ARROW, LoadCursorW, LoadIconW, RegisterClassW,
    SetForegroundWindow, WM_CLOSE, WM_NCHITTEST, WNDCLASSW, WS_EX_APPWINDOW,
};
use windows::core::{PCWSTR, w};

use super::Stage;
use super::view::View;
use crate::overlay::layered::{LayeredWindow, active_monitor, see_real_pixels};

const CLASS: PCWSTR = w!("ReplayoStartWindow");

pub fn run(queue: &Receiver<Stage>, version: &str) -> windows::core::Result<()> {
    see_real_pixels();
    register_class();
    let (monitor, scale) = active_monitor();
    let view = View::new(version, scale);
    let (width, height) = view.size();
    let place = POINT {
        x: (monitor.left + monitor.right - width as i32) / 2,
        y: (monitor.top + monitor.bottom - height as i32) / 2,
    };
    let window =
        LayeredWindow::open(WS_EX_APPWINDOW, CLASS, w!("Replayo"), place, (width, height))?;

    let started = Instant::now();
    let mut stage = Stage::Starting;
    let mut in_front = false;
    let mut share = 0.0f32;
    loop {
        loop {
            match queue.try_recv() {
                Ok(next) => stage = next,
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => return Ok(()),
            }
        }
        // The bar follows the download smoothly instead of jumping.
        if let Stage::Downloading { done, total: Some(total), .. } = &stage {
            let real = *done as f32 / (*total).max(1) as f32;
            share += (real - share) * 0.2;
        }
        if let Some(picture) = view.draw(&stage, started.elapsed().as_secs_f32(), share) {
            window.show(&picture)?;
        }
        if !in_front {
            in_front = true;
            // SAFETY: The window belongs to this thread.
            let _ = unsafe { SetForegroundWindow(window.window) };
        }
        window.handle_messages();
        std::thread::sleep(Duration::from_millis(15));
    }
}

fn register_class() {
    // SAFETY: Reads the handle, icon and cursor of this program and registers a class with a
    // window procedure that lives as long as the program. Registering twice only fails.
    unsafe {
        let module = GetModuleHandleW(None).unwrap_or_default();
        let class = WNDCLASSW {
            lpfnWndProc: Some(window_proc),
            hInstance: module.into(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            // The program's own icon has the number 1.
            hIcon: LoadIconW(Some(module.into()), PCWSTR(std::ptr::without_provenance(1)))
                .unwrap_or_default(),
            lpszClassName: CLASS,
            ..Default::default()
        };
        RegisterClassW(&class);
    }
}

unsafe extern "system" fn window_proc(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match message {
        // Lets it be dragged by any part of it.
        WM_NCHITTEST => LRESULT(HTCAPTION as isize),
        // Closing it would not stop what it reports on.
        WM_CLOSE => LRESULT(0),
        // SAFETY: Passes on what Windows sent.
        _ => unsafe { DefWindowProcW(window, message, wparam, lparam) },
    }
}
