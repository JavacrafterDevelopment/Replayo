//! Windows with soft edges, drawn by Replayo itself.
#![allow(unsafe_code)]

use tiny_skia::Pixmap;
use windows::Win32::Foundation::{COLORREF, HWND, POINT, RECT, SIZE};
use windows::Win32::Graphics::Gdi::{
    AC_SRC_ALPHA, AC_SRC_OVER, BITMAPINFO, BITMAPINFOHEADER, BLENDFUNCTION, CreateCompatibleDC,
    CreateDIBSection, DIB_RGB_COLORS, DeleteDC, DeleteObject, GetMonitorInfoW, HBITMAP, HDC,
    HGDIOBJ, MONITOR_DEFAULTTOPRIMARY, MONITORINFO, MonitorFromWindow, SelectObject,
};
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForMonitor, MDT_EFFECTIVE_DPI,
    SetThreadDpiAwarenessContext,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, DispatchMessageW, GetForegroundWindow, HWND_TOPMOST, MSG,
    PM_REMOVE, PeekMessageW, SW_SHOWNOACTIVATE, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
    SetWindowPos, ShowWindow, ULW_ALPHA, UpdateLayeredWindow, WINDOW_EX_STYLE, WS_EX_LAYERED,
    WS_POPUP,
};
use windows::core::PCWSTR;

/// Lets this thread place windows by real pixels, whatever the scaling of the display.
pub fn see_real_pixels() {
    // SAFETY: Only changes how this thread sees coordinates.
    unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
}

/// Area of the monitor with the window in use, and that monitor's scaling.
pub fn active_monitor() -> (RECT, f32) {
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    let (mut dpi, mut dpi_y) = (96, 96);
    // SAFETY: Asks which window is in front and where its monitor lies. Every pointer is to a
    // local variable of the right type.
    unsafe {
        let monitor = MonitorFromWindow(GetForegroundWindow(), MONITOR_DEFAULTTOPRIMARY);
        let _ = GetMonitorInfoW(monitor, &mut info);
        let _ = GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi, &mut dpi_y);
    }
    (info.rcMonitor, dpi as f32 / 96.0)
}

/// A window whose every pixel, including how transparent it is, comes from a picture.
pub struct LayeredWindow {
    pub window: HWND,
    dc: HDC,
    bitmap: HBITMAP,
    replaced: HGDIOBJ,
    /// Pixels of `bitmap`.
    pixels: *mut u8,
    size: SIZE,
}

impl LayeredWindow {
    pub fn open(
        style: WINDOW_EX_STYLE,
        class: PCWSTR,
        title: PCWSTR,
        place: POINT,
        (width, height): (u32, u32),
    ) -> windows::core::Result<Self> {
        let size = SIZE { cx: width as i32, cy: height as i32 };
        let format = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: size.cx,
                // Negative: the first row is the top one.
                biHeight: -size.cy,
                biPlanes: 1,
                biBitCount: 32,
                ..Default::default()
            },
            ..Default::default()
        };
        // SAFETY: The caller names a class that exists, by constant strings. The bitmap stays selected in `dc` until both
        // are freed together, and what was created before a failure is freed here.
        unsafe {
            let window = CreateWindowExW(
                style | WS_EX_LAYERED,
                class,
                title,
                WS_POPUP,
                place.x,
                place.y,
                size.cx,
                size.cy,
                None,
                None,
                None,
                None,
            )?;
            let dc = CreateCompatibleDC(None);
            let mut pixels = std::ptr::null_mut();
            match CreateDIBSection(Some(dc), &format, DIB_RGB_COLORS, &mut pixels, None, 0) {
                Ok(bitmap) => Ok(Self {
                    window,
                    dc,
                    bitmap,
                    replaced: SelectObject(dc, bitmap.into()),
                    pixels: pixels.cast(),
                    size,
                }),
                Err(err) => {
                    let _ = DeleteDC(dc);
                    let _ = DestroyWindow(window);
                    Err(err)
                }
            }
        }
    }

    pub fn show(&self, picture: &Pixmap) -> windows::core::Result<()> {
        let bytes = self.size.cx as usize * self.size.cy as usize * 4;
        debug_assert_eq!(bytes, picture.data().len());
        // SAFETY: The bitmap has `bytes` bytes, and GDI does not use it outside of calls below.
        let target = unsafe { std::slice::from_raw_parts_mut(self.pixels, bytes) };
        for (to, from) in target.as_chunks_mut::<4>().0.iter_mut().zip(picture.data().as_chunks::<4>().0) {
            *to = [from[2], from[1], from[0], from[3]];
        }
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: 255,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        // SAFETY: Window, device context and bitmap live as long as `self`; every pointer is to a
        // variable that outlives the call.
        unsafe {
            UpdateLayeredWindow(
                self.window,
                None,
                None,
                Some(&self.size),
                Some(self.dc),
                Some(&POINT::default()),
                COLORREF(0),
                Some(&blend),
                ULW_ALPHA,
            )?;
            let _ = ShowWindow(self.window, SW_SHOWNOACTIVATE);
        }
        Ok(())
    }

    /// Puts the window over all others.
    pub fn raise(&self) -> windows::core::Result<()> {
        // SAFETY: The window lives as long as `self`.
        unsafe {
            SetWindowPos(
                self.window,
                Some(HWND_TOPMOST),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            )
        }
    }

    pub fn handle_messages(&self) {
        let mut msg = MSG::default();
        // SAFETY: `msg` outlives the calls, and this thread owns the window.
        unsafe {
            while PeekMessageW(&mut msg, Some(self.window), 0, 0, PM_REMOVE).as_bool() {
                DispatchMessageW(&msg);
            }
        }
    }
}

impl Drop for LayeredWindow {
    fn drop(&mut self) {
        // SAFETY: `open` created all of these on this thread, and nothing uses them any more.
        unsafe {
            SelectObject(self.dc, self.replaced);
            let _ = DeleteObject(self.bitmap.into());
            let _ = DeleteDC(self.dc);
            let _ = DestroyWindow(self.window);
        }
    }
}
