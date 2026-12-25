//! Tells the windows of apps from the ones Windows and graphics drivers keep over the whole
//! screen. Those are invisible or let clicks through, but count as visible, so they look like a
//! game in full screen. Only the system is asked: no process is opened.

#[cfg(windows)]
pub use win::{is_app_window, is_part_of_windows};

/// Whether `image_path` is inside `windows_dir` (`C:\Windows`). The path starts with a volume
/// instead of a drive letter: `\Device\HarddiskVolume3\Windows\System32\mstsc.exe`.
#[cfg(any(windows, test))]
fn is_in_folder(image_path: &str, windows_dir: &str) -> bool {
    let Some(in_volume) = image_path.splitn(4, '\\').nth(3) else {
        return false;
    };
    let folder = windows_dir
        .split_once(":\\")
        .map_or(windows_dir, |(_, folder)| folder)
        .trim_matches('\\');
    !folder.is_empty()
        && in_volume.get(..folder.len()).is_some_and(|start| start.eq_ignore_ascii_case(folder))
        && in_volume[folder.len()..].starts_with('\\')
}

#[cfg(windows)]
#[allow(unsafe_code)]
mod win {
    use super::is_in_folder;
    use std::ffi::c_void;
    use windows::Wdk::System::SystemInformation::{
        NtQuerySystemInformation, SYSTEM_INFORMATION_CLASS,
    };
    use windows::Win32::Foundation::{HWND, UNICODE_STRING};
    use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
    use windows::Win32::System::SystemInformation::GetSystemWindowsDirectoryW;
    use windows::Win32::UI::WindowsAndMessaging::{
        GWL_EXSTYLE, GetWindowLongPtrW, WINDOW_EX_STYLE, WS_EX_APPWINDOW, WS_EX_LAYERED,
        WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TRANSPARENT,
    };
    use windows::core::PWSTR;

    /// Whether the user can see this window and switch to it, as with the windows in Alt+Tab.
    pub fn is_app_window(hwnd: HWND) -> bool {
        // SAFETY: reads the window's style; a closed window gives 0.
        let style = WINDOW_EX_STYLE(unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) } as u32);
        let click_through = style.contains(WS_EX_LAYERED | WS_EX_TRANSPARENT);
        let not_switchable = !style.contains(WS_EX_APPWINDOW)
            && (style.contains(WS_EX_TOOLWINDOW) || style.contains(WS_EX_NOACTIVATE));
        !click_through && !not_switchable && !is_cloaked(hwnd)
    }

    /// Whether Windows draws nothing of this window, although it counts as visible.
    fn is_cloaked(hwnd: HWND) -> bool {
        let mut cloaked = 0u32;
        // SAFETY: the attribute is one `u32`, and `cloaked` is that size.
        let read = unsafe {
            DwmGetWindowAttribute(
                hwnd,
                DWMWA_CLOAKED,
                (&raw mut cloaked).cast::<c_void>(),
                size_of::<u32>() as u32,
            )
        };
        read.is_ok() && cloaked != 0
    }

    /// Whether the program is in the Windows folder, such as Remote Desktop or a screen saver.
    pub fn is_part_of_windows(pid: u32) -> bool {
        let mut dir = [0u16; 260];
        // SAFETY: the call gets the buffer's real length.
        let len = unsafe { GetSystemWindowsDirectoryW(Some(&mut dir)) } as usize;
        let Some(dir) = dir.get(..len) else {
            return false;
        };
        image_path(pid).is_some_and(|path| is_in_folder(&path, &String::from_utf16_lossy(dir)))
    }

    /// `SystemProcessIdInformation`, which the Windows headers leave out.
    const PROCESS_ID_INFORMATION: SYSTEM_INFORMATION_CLASS = SYSTEM_INFORMATION_CLASS(88);

    #[repr(C)]
    struct ProcessIdInformation {
        process_id: usize,
        image_name: UNICODE_STRING,
    }

    /// Where the program of a process is. The system answers this without a handle to the process.
    fn image_path(pid: u32) -> Option<String> {
        let mut buf = [0u16; 1024];
        let mut info = ProcessIdInformation {
            process_id: pid as usize,
            image_name: UNICODE_STRING {
                Length: 0,
                MaximumLength: size_of_val(&buf) as u16,
                Buffer: PWSTR(buf.as_mut_ptr()),
            },
        };
        // SAFETY: `info` has the layout and size of this query, and its buffer outlives the call.
        let status = unsafe {
            NtQuerySystemInformation(
                PROCESS_ID_INFORMATION,
                (&raw mut info).cast::<c_void>(),
                size_of::<ProcessIdInformation>() as u32,
                std::ptr::null_mut(),
            )
        };
        let path = buf.get(..usize::from(info.image_name.Length) / 2)?;
        (status.is_ok() && !path.is_empty()).then(|| String::from_utf16_lossy(path))
    }

    #[cfg(test)]
    mod tests {
        use super::{image_path, is_app_window, is_part_of_windows};
        use windows::Win32::Foundation::HWND;
        use windows::Win32::Graphics::Dwm::{DWMWA_CLOAK, DwmSetWindowAttribute};
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, WINDOW_EX_STYLE, WS_EX_LAYERED, WS_EX_NOACTIVATE,
            WS_EX_TOOLWINDOW, WS_EX_TRANSPARENT, WS_POPUP, WS_VISIBLE,
        };
        use windows::core::{BOOL, w};

        fn open_window(style: WINDOW_EX_STYLE) -> HWND {
            // SAFETY: "STATIC" is a window class of Windows itself, and nothing is passed to it.
            unsafe {
                CreateWindowExW(
                    style,
                    w!("STATIC"),
                    w!("Replayo test"),
                    WS_POPUP | WS_VISIBLE,
                    0,
                    0,
                    64,
                    64,
                    None,
                    None,
                    None,
                    None,
                )
            }
            .unwrap()
        }

        fn close(hwnd: HWND) {
            // SAFETY: this thread made the window.
            unsafe { DestroyWindow(hwnd) }.unwrap();
        }

        #[test]
        fn a_window_that_windows_hides_is_not_an_app_window() {
            let hwnd = open_window(WINDOW_EX_STYLE(0));
            assert!(is_app_window(hwnd));
            let hide = BOOL(1);
            // SAFETY: the attribute is one `BOOL`, and `hide` is that size.
            unsafe {
                DwmSetWindowAttribute(
                    hwnd,
                    DWMWA_CLOAK,
                    (&raw const hide).cast(),
                    size_of::<BOOL>() as u32,
                )
            }
            .unwrap();
            assert!(!is_app_window(hwnd));
            close(hwnd);
        }

        #[test]
        fn an_overlay_is_not_an_app_window() {
            for style in [WS_EX_TOOLWINDOW, WS_EX_NOACTIVATE, WS_EX_LAYERED | WS_EX_TRANSPARENT] {
                let hwnd = open_window(style);
                assert!(!is_app_window(hwnd), "{style:?}");
                close(hwnd);
            }
        }

        #[test]
        fn finds_where_a_program_is_without_opening_it() {
            let own = std::env::current_exe().unwrap();
            let own_name = own.file_name().unwrap().to_string_lossy();
            let path = image_path(std::process::id()).unwrap();
            assert!(path.ends_with(own_name.as_ref()), "{path}");
            assert!(!is_part_of_windows(std::process::id()));

            let mut child = std::process::Command::new("ping.exe")
                .args(["-n", "30", "127.0.0.1"])
                .stdout(std::process::Stdio::null())
                .spawn()
                .unwrap();
            let found = is_part_of_windows(child.id());
            child.kill().unwrap();
            child.wait().unwrap();
            assert!(found);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::is_in_folder;

    #[test]
    fn only_programs_in_the_windows_folder_are_part_of_windows() {
        let in_windows = |path| is_in_folder(path, "C:\\Windows");
        assert!(in_windows(
            "\\Device\\HarddiskVolume3\\Windows\\SystemApps\\Client.CBS\\TextInputHost.exe"
        ));
        assert!(in_windows("\\Device\\HarddiskVolume3\\WINDOWS\\System32\\mstsc.exe"));
        // Unreal Engine puts games in a folder of this name.
        assert!(!in_windows("\\Device\\HarddiskVolume3\\Games\\Mine\\Windows\\Mine.exe"));
        assert!(!in_windows("\\Device\\HarddiskVolume3\\WindowsGames\\Mine.exe"));
        assert!(!in_windows("Registry"));
        assert!(!in_windows(""));
        assert!(!is_in_folder("\\Device\\HarddiskVolume3\\Mine.exe", ""));
    }
}
