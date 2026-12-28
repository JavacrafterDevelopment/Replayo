//! Dedicated native Windows uninstaller for Replayo MSI installations.
//!
//! Features:
//! - Launched from Windows Settings -> Apps -> Installed Apps (Remove Apps), Start Menu,
//!   `%LOCALAPPDATA%\Programs\Replayo\Replayo-Uninstaller.exe`, or Replayo Settings.
//! - Copies itself to `%TEMP%` so the install directory can be removed cleanly. It asks for
//!   administrator permission (`runas`) only if a copy from version 0.3.2 or earlier, which was
//!   installed for all users, is still there, and then keeps using the original user's folders.
//! - Removes the MSI package, program files, shortcuts, registry entries, settings, logs,
//!   caches, and FilmCraft autosave data.
//! - Preserves saved clips, recordings, and projects unless the user explicitly checks
//!   "Also delete saved clips, recordings, and Video Editor projects" and confirms.
//! - Supports `--cleanup-only` (invoked by MSI CustomAction on direct `msiexec /x` removal)
//!   and `--silent` (invoked by `QuietUninstallString`).

#![cfg_attr(all(target_os = "windows", not(debug_assertions)), windows_subsystem = "windows")]

mod cleanup;

use cleanup::{UninstallArgs, resolve_targets};

fn main() {
    let args = UninstallArgs::parse(std::env::args());
    let targets = resolve_targets(&args);

    #[cfg(windows)]
    {
        win::run(args, targets);
    }
    #[cfg(not(windows))]
    {
        if args.cleanup_only || args.silent {
            let delete_clips = !args.cleanup_only && args.delete_clips;
            let report = cleanup::perform_filesystem_cleanup(&targets, !args.cleanup_only, delete_clips);
            println!(
                "Replayo uninstaller cleaned {} path(s) (clips_deleted={}).",
                report.removed_paths.len(),
                report.clips_deleted
            );
        } else {
            eprintln!("Replayo-Uninstaller GUI is only available on Windows.");
        }
    }
}

#[cfg(windows)]
#[allow(unsafe_code)]
mod win {
    use std::ffi::c_void;
    use std::fs;
    use std::mem::size_of;
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::process::CommandExt;
    use std::path::Path;
    use std::process::Command;
    use std::sync::OnceLock;
    use std::thread;
    use std::time::{Duration, Instant};

    use windows::Win32::Foundation::{
        CloseHandle, HANDLE, HINSTANCE, HWND, LPARAM, LRESULT, WAIT_OBJECT_0, WPARAM,
    };
    use windows::Win32::Graphics::Gdi::{
        COLOR_WINDOW, CreateFontW, DeleteObject, FONT_CHARSET, FONT_CLIP_PRECISION,
        FONT_OUTPUT_PRECISION, FONT_QUALITY, FW_BOLD, FW_NORMAL, HBRUSH, HFONT,
    };
    use windows::Win32::Security::{
        GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation,
    };
    use windows::Win32::System::ApplicationInstallationAndServicing::MsiEnumRelatedProductsW;
    use windows::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
        TH32CS_SNAPPROCESS,
    };
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, KEY_WRITE, REG_VALUE_TYPE,
        RegCloseKey, RegDeleteTreeW, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW,
    };
    use windows::Win32::System::Threading::{
        EVENT_MODIFY_STATE, GetCurrentProcess, OpenEventW, OpenProcess, OpenProcessToken,
        PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
        PROCESS_TERMINATE, QueryFullProcessImageNameW, SetEvent, TerminateProcess,
        WaitForSingleObject,
    };
    use windows::Win32::UI::Controls::{ICC_STANDARD_CLASSES, INITCOMMONCONTROLSEX, InitCommonControlsEx};
    use windows::Win32::UI::Input::KeyboardAndMouse::EnableWindow;
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::{
        BM_GETCHECK, BS_AUTOCHECKBOX, BS_DEFPUSHBUTTON, BS_PUSHBUTTON, CW_USEDEFAULT,
        CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW,
        GetSystemMetrics, HMENU, IDC_ARROW, IDYES, LoadCursorW, LoadIconW, MB_DEFBUTTON2,
        MB_ICONERROR, MB_ICONINFORMATION, MB_ICONWARNING, MB_OK, MB_YESNO, MSG, MessageBoxW,
        PostQuitMessage, RegisterClassW, SM_CXSCREEN, SM_CYSCREEN, SW_SHOW, SendMessageW,
        SetWindowTextW, ShowWindow, TranslateMessage, WINDOW_EX_STYLE, WINDOW_STYLE, WM_CLOSE,
        WM_COMMAND, WM_DESTROY, WM_SETFONT, WNDCLASSW, WS_CAPTION, WS_CHILD, WS_SYSMENU,
        WS_TABSTOP, WS_VISIBLE,
    };
    use windows::core::{PCWSTR, PWSTR, w};

    use crate::cleanup::{
        CleanupReport, REPLAYO_UPGRADE_CODE, UninstallArgs, UninstallTargets,
        perform_filesystem_cleanup,
    };

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    const IDC_CHECK_CLIPS: isize = 1001;
    const IDC_BTN_UNINSTALL: isize = 1002;
    const IDC_BTN_CANCEL: isize = 1003;
    const BST_CHECKED: usize = 1;

    static UI_STATE: OnceLock<UiHandles> = OnceLock::new();

    struct UiHandles {
        targets: UninstallTargets,
        checkbox: isize,
        uninstall_btn: isize,
        cancel_btn: isize,
        status_label: isize,
    }

    pub fn run(args: UninstallArgs, targets: UninstallTargets) {
        if args.cleanup_only {
            stop_running_replayo(targets.install_dir.as_deref());
            let _ = perform_filesystem_cleanup(&targets, false, false);
            cleanup_user_registry();
            return;
        }

        if !args.elevated_temp && needs_temp_relaunch(&targets) {
            if let Err(err) = relaunch_from_temp(&args, &targets)
                && !args.silent
            {
                show_message_box(
                    HWND::default(),
                    "Replayo Uninstaller",
                    &format!("The Replayo uninstaller could not start:\n\n{err}"),
                    MB_OK | MB_ICONERROR,
                );
            }
            return;
        }

        if args.silent {
            let _ = run_full_uninstall(&targets, args.delete_clips);
            if args.elevated_temp {
                schedule_self_delete();
            }
            return;
        }

        show_uninstall_window(targets);

        if args.elevated_temp {
            schedule_self_delete();
        }
    }

    fn to_wide(s: &str) -> Vec<u16> {
        std::ffi::OsStr::new(s)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    }

    fn is_process_elevated() -> bool {
        let mut token = HANDLE::default();
        // SAFETY: Querying our own process token with `TOKEN_QUERY`.
        let opened = unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) };
        if opened.is_err() {
            return false;
        }
        let mut elev = TOKEN_ELEVATION::default();
        let mut ret_len = 0u32;
        // SAFETY: `elev` is properly sized for `TOKEN_ELEVATION` query on valid token handle.
        let ok = unsafe {
            GetTokenInformation(
                token,
                TokenElevation,
                Some((&mut elev as *mut TOKEN_ELEVATION).cast::<c_void>()),
                size_of::<TOKEN_ELEVATION>() as u32,
                &mut ret_len,
            )
            .is_ok()
        };
        // SAFETY: Closing owned token handle opened above.
        unsafe {
            let _ = CloseHandle(token);
        }
        ok && elev.TokenIsElevated != 0
    }

    /// Versions up to 0.3.2 were installed for all users, and only an administrator may remove them.
    fn needs_administrator() -> bool {
        !is_process_elevated()
            && read_reg_string(
                HKEY_LOCAL_MACHINE,
                "Software\\JavacrafterDevelopment\\Replayo",
                "ProductCode",
            )
            .is_some()
    }

    fn needs_temp_relaunch(targets: &UninstallTargets) -> bool {
        if needs_administrator() {
            return true;
        }
        let Ok(exe) = std::env::current_exe() else {
            return false;
        };
        if let Some(install_dir) = &targets.install_dir {
            let exe_s = exe.to_string_lossy().to_ascii_lowercase();
            let inst_s = install_dir.to_string_lossy().to_ascii_lowercase();
            if !inst_s.is_empty() && exe_s.starts_with(&inst_s) {
                return true;
            }
        }
        false
    }

    fn quote_win_arg(arg: &str) -> String {
        if arg.contains([' ', '\t', '"']) {
            let escaped = arg.replace('"', "\\\"");
            format!("\"{escaped}\"")
        } else {
            arg.to_owned()
        }
    }

    fn relaunch_from_temp(args: &UninstallArgs, targets: &UninstallTargets) -> Result<(), String> {
        let current = std::env::current_exe().map_err(|e| format!("current_exe: {e}"))?;
        let temp_exe = std::env::temp_dir()
            .join(format!("Replayo-Uninstaller-{}.exe", std::process::id()));
        fs::copy(&current, &temp_exe)
            .map_err(|e| format!("copy uninstaller to temp {}: {e}", temp_exe.display()))?;

        let forwarded = args.to_forwarded_args(targets);
        let params: String = forwarded
            .iter()
            .map(|a| quote_win_arg(a))
            .collect::<Vec<_>>()
            .join(" ");

        let verb = to_wide(if needs_administrator() { "runas" } else { "open" });
        let file = to_wide(&temp_exe.to_string_lossy());
        let param_w = to_wide(&params);

        // SAFETY: All wide string buffers live for the duration of `ShellExecuteW`.
        let res = unsafe {
            ShellExecuteW(
                None,
                PCWSTR(verb.as_ptr()),
                PCWSTR(file.as_ptr()),
                PCWSTR(param_w.as_ptr()),
                PCWSTR::null(),
                SW_SHOW,
            )
        };
        if (res.0 as isize) <= 32 {
            let _ = fs::remove_file(&temp_exe);
            return Err("Windows did not start it, or permission was not given.".to_owned());
        }
        Ok(())
    }

    fn schedule_self_delete() {
        let Ok(exe) = std::env::current_exe() else {
            return;
        };
        let path_str = exe.to_string_lossy().replace('"', "");
        let cmd = format!("ping 127.0.0.1 -n 3 > nul & del /F /Q \"{path_str}\"");
        let _ = Command::new("cmd.exe")
            .args(["/C", &cmd])
            .creation_flags(CREATE_NO_WINDOW)
            .spawn();
    }

    const QUIT_EVENT_NAME: PCWSTR = w!("Local\\JavacrafterDevelopment.Replayo.Quit");
    const GRACEFUL_STOP_TIMEOUT: Duration = Duration::from_secs(4);

    fn normalize_win_path(raw: &str) -> String {
        raw.trim()
            .strip_prefix(r"\\?\")
            .unwrap_or(raw.trim())
            .replace('/', "\\")
            .trim_end_matches('\\')
            .to_ascii_lowercase()
    }

    fn process_matches_install_dir(pid: u32, prefix: Option<&str>) -> bool {
        let Some(prefix) = prefix else {
            return true;
        };
        // SAFETY: Querying process image path with minimal read permission.
        let Ok(proc_h) = (unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) })
        else {
            return true;
        };
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        // SAFETY: `buf` holds `len` writable UTF-16 code units; handle is closed right after.
        let ok = unsafe {
            let res = QueryFullProcessImageNameW(
                proc_h,
                PROCESS_NAME_WIN32,
                PWSTR(buf.as_mut_ptr()),
                &mut len,
            );
            let _ = CloseHandle(proc_h);
            res.is_ok()
        };
        if !ok {
            return true;
        }
        let path = normalize_win_path(&String::from_utf16_lossy(&buf[..len as usize]));
        path.starts_with(prefix)
    }

    fn find_replayo_pids(install_dir: Option<&Path>) -> Vec<u32> {
        let prefix = install_dir
            .map(|d| normalize_win_path(&d.to_string_lossy()))
            .filter(|p| !p.is_empty())
            .map(|p| format!("{p}\\"));
        // SAFETY: Read-only process snapshot via ToolHelp32.
        let Ok(snap) = (unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) }) else {
            return Vec::new();
        };
        let mut entry = PROCESSENTRY32W {
            dwSize: size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        let mut pids = Vec::new();
        // SAFETY: `entry.dwSize` initialized to `size_of::<PROCESSENTRY32W>()`.
        if unsafe { Process32FirstW(snap, &mut entry).is_ok() } {
            loop {
                let end = entry
                    .szExeFile
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(entry.szExeFile.len());
                let name = String::from_utf16_lossy(&entry.szExeFile[..end]);
                if name.eq_ignore_ascii_case("Replayo.exe")
                    && process_matches_install_dir(entry.th32ProcessID, prefix.as_deref())
                {
                    pids.push(entry.th32ProcessID);
                }
                // SAFETY: `entry.dwSize` stays initialized across iteration.
                if unsafe { Process32NextW(snap, &mut entry).is_err() } {
                    break;
                }
            }
        }
        // SAFETY: Closing owned ToolHelp snapshot handle.
        unsafe {
            let _ = CloseHandle(snap);
        }
        pids
    }

    fn signal_quit_event() {
        // SAFETY: Opening Replayo's named auto-reset quit event if it is running.
        let Ok(event) = (unsafe { OpenEventW(EVENT_MODIFY_STATE, false, QUIT_EVENT_NAME) }) else {
            return;
        };
        // SAFETY: Setting and closing the owned event handle.
        unsafe {
            let _ = SetEvent(event);
            let _ = CloseHandle(event);
        }
    }

    fn wait_or_terminate(pid: u32, deadline: Instant) {
        // SAFETY: Opening Replayo process for waiting and fallback termination.
        let Ok(proc_h) = (unsafe { OpenProcess(PROCESS_SYNCHRONIZE | PROCESS_TERMINATE, false, pid) })
        else {
            return;
        };
        let wait_ms = deadline
            .saturating_duration_since(Instant::now())
            .as_millis()
            .min(u32::MAX as u128) as u32;
        // SAFETY: Valid process handle with `PROCESS_SYNCHRONIZE` and `PROCESS_TERMINATE`.
        unsafe {
            if WaitForSingleObject(proc_h, wait_ms) != WAIT_OBJECT_0 {
                let _ = TerminateProcess(proc_h, 0);
                let _ = WaitForSingleObject(proc_h, 4_000);
            }
            let _ = CloseHandle(proc_h);
        }
    }

    fn stop_running_replayo(install_dir: Option<&Path>) {
        let pids = find_replayo_pids(install_dir);
        if pids.is_empty() {
            return;
        }
        signal_quit_event();
        let deadline = Instant::now() + GRACEFUL_STOP_TIMEOUT;
        for pid in pids {
            wait_or_terminate(pid, deadline);
        }
        thread::sleep(Duration::from_millis(250));
    }

    fn find_installed_product_codes() -> Vec<String> {
        let mut codes = Vec::new();
        let upgrade_w = to_wide(REPLAYO_UPGRADE_CODE);
        let mut idx = 0u32;
        loop {
            let mut buf = [0u16; 64];
            // SAFETY: `upgrade_w` is NUL-terminated and `buf` holds 64 UTF-16 code units (>= 39 required by MSI).
            let err = unsafe {
                MsiEnumRelatedProductsW(
                    PCWSTR(upgrade_w.as_ptr()),
                    Some(0),
                    idx,
                    PWSTR(buf.as_mut_ptr()),
                )
            };
            if err != 0 {
                break;
            }
            let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
            let code = String::from_utf16_lossy(&buf[..len]);
            if !code.is_empty() && !codes.iter().any(|c: &String| c.eq_ignore_ascii_case(&code)) {
                codes.push(code);
            }
            idx += 1;
        }

        if let Some(reg_code) = read_reg_string(
            HKEY_LOCAL_MACHINE,
            "Software\\JavacrafterDevelopment\\Replayo",
            "ProductCode",
        ) && !codes.iter().any(|c| c.eq_ignore_ascii_case(&reg_code))
        {
            codes.push(reg_code);
        }
        codes
    }

    fn read_reg_string(root: HKEY, subkey: &str, value_name: &str) -> Option<String> {
        let sub_w = to_wide(subkey);
        let val_w = to_wide(value_name);
        let mut hkey = HKEY::default();
        // SAFETY: Read-only registry key open with NUL-terminated path.
        if unsafe { RegOpenKeyExW(root, PCWSTR(sub_w.as_ptr()), Some(0), KEY_READ, &mut hkey) }
            .is_err()
        {
            return None;
        }
        let mut reg_type = REG_VALUE_TYPE::default();
        let mut byte_len = 0u32;
        // SAFETY: First query gets required buffer byte size.
        let size_ok = unsafe {
            RegQueryValueExW(
                hkey,
                PCWSTR(val_w.as_ptr()),
                None,
                Some(&mut reg_type),
                None,
                Some(&mut byte_len),
            )
            .is_ok()
        };
        if !size_ok || byte_len < 2 {
            // SAFETY: Closing opened registry key.
            unsafe {
                let _ = RegCloseKey(hkey);
            }
            return None;
        }
        let mut buf = vec![0u8; byte_len as usize];
        // SAFETY: Buffer has exact `byte_len` bytes queried above.
        let read_ok = unsafe {
            RegQueryValueExW(
                hkey,
                PCWSTR(val_w.as_ptr()),
                None,
                Some(&mut reg_type),
                Some(buf.as_mut_ptr()),
                Some(&mut byte_len),
            )
            .is_ok()
        };
        // SAFETY: Closing opened registry key.
        unsafe {
            let _ = RegCloseKey(hkey);
        }
        if !read_ok {
            return None;
        }
        let u16s: Vec<u16> = buf[..(byte_len as usize).min(buf.len())]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&pair| u16::from_le_bytes(pair))
            .take_while(|&w| w != 0)
            .collect();
        let text = String::from_utf16_lossy(&u16s).trim().to_owned();
        if text.is_empty() { None } else { Some(text) }
    }

    fn delete_reg_tree(root: HKEY, subkey: &str) {
        let sub_w = to_wide(subkey);
        // SAFETY: Deleting Replayo-owned registry subtree.
        let _ = unsafe { RegDeleteTreeW(root, PCWSTR(sub_w.as_ptr())) };
    }

    fn delete_reg_value(root: HKEY, subkey: &str, value_name: &str) {
        let sub_w = to_wide(subkey);
        let val_w = to_wide(value_name);
        let mut hkey = HKEY::default();
        // SAFETY: Opening Run key with write access to delete Replayo startup entry if present.
        if unsafe { RegOpenKeyExW(root, PCWSTR(sub_w.as_ptr()), Some(0), KEY_WRITE, &mut hkey) }
            .is_ok()
        {
            // SAFETY: Deleting named value on valid opened key.
            let _ = unsafe { RegDeleteValueW(hkey, PCWSTR(val_w.as_ptr())) };
            // SAFETY: Closing opened registry key.
            unsafe {
                let _ = RegCloseKey(hkey);
            }
        }
    }

    fn cleanup_user_registry() {
        delete_reg_tree(HKEY_CURRENT_USER, "Software\\JavacrafterDevelopment\\Replayo");
        delete_reg_value(
            HKEY_CURRENT_USER,
            "Software\\Microsoft\\Windows\\CurrentVersion\\Run",
            "Replayo",
        );
        delete_reg_value(
            HKEY_CURRENT_USER,
            "Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\StartupApproved\\Run",
            "Replayo",
        );
        delete_reg_tree(
            HKEY_CURRENT_USER,
            "Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\Replayo",
        );
    }

    fn cleanup_all_registry() {
        cleanup_user_registry();
        delete_reg_tree(HKEY_LOCAL_MACHINE, "Software\\JavacrafterDevelopment\\Replayo");
        delete_reg_tree(
            HKEY_LOCAL_MACHINE,
            "SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\Replayo",
        );
    }

    fn uninstall_msi_products() {
        for code in find_installed_product_codes() {
            let _ = Command::new("msiexec.exe")
                .args(["/x", &code, "/qn", "/norestart", "REPLAYO_SKIP_CA=1"])
                .creation_flags(CREATE_NO_WINDOW)
                .status();
        }
    }

    fn run_full_uninstall(targets: &UninstallTargets, delete_clips: bool) -> CleanupReport {
        stop_running_replayo(targets.install_dir.as_deref());
        uninstall_msi_products();
        let report = perform_filesystem_cleanup(targets, true, delete_clips);
        cleanup_all_registry();
        report
    }

    fn show_message_box(
        owner: HWND,
        title: &str,
        body: &str,
        flags: windows::Win32::UI::WindowsAndMessaging::MESSAGEBOX_STYLE,
    ) -> windows::Win32::UI::WindowsAndMessaging::MESSAGEBOX_RESULT {
        let title_w = to_wide(title);
        let body_w = to_wide(body);
        // SAFETY: Wide strings are valid and NUL-terminated for duration of `MessageBoxW`.
        unsafe { MessageBoxW(Some(owner), PCWSTR(body_w.as_ptr()), PCWSTR(title_w.as_ptr()), flags) }
    }

    fn create_ui_font(height: i32, bold: bool) -> HFONT {
        let face = to_wide("Segoe UI");
        let mut face_buf = [0u16; 32];
        for (dst, &src) in face_buf.iter_mut().zip(face.iter()) {
            *dst = src;
        }
        // SAFETY: Standard Win32 GDI font creation.
        unsafe {
            CreateFontW(
                height,
                0,
                0,
                0,
                if bold { FW_BOLD.0 as i32 } else { FW_NORMAL.0 as i32 },
                0,
                0,
                0,
                FONT_CHARSET(0),
                FONT_OUTPUT_PRECISION(0),
                FONT_CLIP_PRECISION(0),
                FONT_QUALITY(0),
                0,
                PCWSTR(face_buf.as_ptr()),
            )
        }
    }

    fn set_control_font(hwnd: HWND, font: HFONT) {
        // SAFETY: Sending standard `WM_SETFONT` to created child control.
        unsafe {
            let _ = SendMessageW(hwnd, WM_SETFONT, Some(WPARAM(font.0 as usize)), Some(LPARAM(1)));
        }
    }

    struct ChildSpec<'a> {
        class: &'a str,
        text: &'a str,
        style: u32,
        rect: [i32; 4],
        id: isize,
        font: HFONT,
    }

    fn create_child(parent: HWND, inst: HINSTANCE, spec: &ChildSpec<'_>) -> HWND {
        let cls_w = to_wide(spec.class);
        let txt_w = to_wide(spec.text);
        let [x, y, w, h] = spec.rect;
        // SAFETY: Creating standard Win32 child control inside valid parent window.
        let hwnd = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                PCWSTR(cls_w.as_ptr()),
                PCWSTR(txt_w.as_ptr()),
                WINDOW_STYLE(spec.style),
                x,
                y,
                w,
                h,
                Some(parent),
                Some(HMENU(spec.id as *mut c_void)),
                Some(inst),
                None,
            )
        }
        .unwrap_or_default();
        set_control_font(hwnd, spec.font);
        hwnd
    }

    fn populate_controls(
        hwnd: HWND,
        hinst: HINSTANCE,
        targets: UninstallTargets,
        fonts: [HFONT; 3],
    ) {
        let [title_font, body_font, small_font] = fonts;
        let _ = create_child(
            hwnd,
            hinst,
            &ChildSpec {
                class: "STATIC",
                text: "Uninstall Replayo",
                style: (WS_CHILD | WS_VISIBLE).0,
                rect: [24, 18, 480, 30],
                id: 0,
                font: title_font,
            },
        );

        let install_str = targets
            .install_dir
            .as_deref()
            .map(Path::display)
            .map(|d| d.to_string())
            .unwrap_or_else(|| "%LOCALAPPDATA%\\Programs\\Replayo".to_owned());
        let data_str = targets
            .local_app_data
            .as_deref()
            .map(Path::display)
            .map(|d| d.to_string())
            .unwrap_or_else(|| "%LOCALAPPDATA%\\Replayo".to_owned());
        let summary = format!(
            "This will completely remove Replayo and all associated app files:\r\n\
             • Application files ({install_str})\r\n\
             • Settings, logs, caches, and autosave data ({data_str})\r\n\
             • Desktop & Start Menu shortcuts and Windows registry entries"
        );
        let _ = create_child(
            hwnd,
            hinst,
            &ChildSpec {
                class: "STATIC",
                text: &summary,
                style: (WS_CHILD | WS_VISIBLE).0,
                rect: [24, 58, 484, 96],
                id: 0,
                font: body_font,
            },
        );

        let checkbox = create_child(
            hwnd,
            hinst,
            &ChildSpec {
                class: "BUTTON",
                text: "Also delete saved clips, recordings, and Video Editor projects",
                style: (WS_CHILD | WS_VISIBLE | WS_TABSTOP).0 | BS_AUTOCHECKBOX as u32,
                rect: [24, 168, 484, 24],
                id: IDC_CHECK_CLIPS,
                font: body_font,
            },
        );

        let clips_str = targets
            .clips_dir
            .as_deref()
            .map(Path::display)
            .map(|d| d.to_string())
            .unwrap_or_else(|| "Documents\\Replayo".to_owned());
        let clips_note = format!(
            "Clips folder: {clips_str}\r\nLeave unchecked to keep your clips and projects safe."
        );
        let _ = create_child(
            hwnd,
            hinst,
            &ChildSpec {
                class: "STATIC",
                text: &clips_note,
                style: (WS_CHILD | WS_VISIBLE).0,
                rect: [44, 196, 464, 44],
                id: 0,
                font: small_font,
            },
        );

        let status_label = create_child(
            hwnd,
            hinst,
            &ChildSpec {
                class: "STATIC",
                text: "Click Uninstall to remove Replayo from this PC.",
                style: (WS_CHILD | WS_VISIBLE).0,
                rect: [24, 262, 484, 24],
                id: 0,
                font: small_font,
            },
        );

        let uninstall_btn = create_child(
            hwnd,
            hinst,
            &ChildSpec {
                class: "BUTTON",
                text: "Uninstall",
                style: (WS_CHILD | WS_VISIBLE | WS_TABSTOP).0 | BS_DEFPUSHBUTTON as u32,
                rect: [286, 302, 106, 34],
                id: IDC_BTN_UNINSTALL,
                font: body_font,
            },
        );

        let cancel_btn = create_child(
            hwnd,
            hinst,
            &ChildSpec {
                class: "BUTTON",
                text: "Cancel",
                style: (WS_CHILD | WS_VISIBLE | WS_TABSTOP).0 | BS_PUSHBUTTON as u32,
                rect: [402, 302, 106, 34],
                id: IDC_BTN_CANCEL,
                font: body_font,
            },
        );

        let _ = UI_STATE.set(UiHandles {
            targets,
            checkbox: checkbox.0 as isize,
            uninstall_btn: uninstall_btn.0 as isize,
            cancel_btn: cancel_btn.0 as isize,
            status_label: status_label.0 as isize,
        });
    }

    fn show_uninstall_window(targets: UninstallTargets) {
        let icc = INITCOMMONCONTROLSEX {
            dwSize: size_of::<INITCOMMONCONTROLSEX>() as u32,
            dwICC: ICC_STANDARD_CLASSES,
        };
        // SAFETY: Initializing standard Win32 common controls.
        let _ = unsafe { InitCommonControlsEx(&icc) };

        // SAFETY: Querying current module instance handle.
        let hmod = unsafe { GetModuleHandleW(None) }.unwrap_or_default();
        let hinst: HINSTANCE = hmod.into();
        let class_name = to_wide("ReplayoUninstallerWindow");

        // SAFETY: Loading standard arrow cursor and embedded application icon (ordinal 1).
        let cursor = unsafe { LoadCursorW(None, IDC_ARROW) }.unwrap_or_default();
        // SAFETY: Loading embedded icon resource ordinal 1 (MAKEINTRESOURCEW(1)) from this module if present.
        let icon = unsafe { LoadIconW(Some(hinst), PCWSTR(std::ptr::without_provenance(1))) }
            .unwrap_or_default();

        let wc = WNDCLASSW {
            lpfnWndProc: Some(wnd_proc),
            hInstance: hinst,
            hCursor: cursor,
            hIcon: icon,
            hbrBackground: HBRUSH((COLOR_WINDOW.0 + 1) as *mut c_void),
            lpszClassName: PCWSTR(class_name.as_ptr()),
            ..Default::default()
        };
        // SAFETY: Registering window class for the uninstaller dialog.
        let _ = unsafe { RegisterClassW(&wc) };

        let win_w = 540;
        let win_h = 390;
        // SAFETY: Standard Win32 screen metrics lookup.
        let scr_w = unsafe { GetSystemMetrics(SM_CXSCREEN) };
        // SAFETY: Standard Win32 screen metrics lookup.
        let scr_h = unsafe { GetSystemMetrics(SM_CYSCREEN) };
        let pos_x = if scr_w > win_w { (scr_w - win_w) / 2 } else { CW_USEDEFAULT };
        let pos_y = if scr_h > win_h { (scr_h - win_h) / 2 } else { CW_USEDEFAULT };

        let title_w = to_wide("Uninstall Replayo");
        // SAFETY: Creating top-level uninstaller window.
        let Ok(hwnd) = (unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                PCWSTR(class_name.as_ptr()),
                PCWSTR(title_w.as_ptr()),
                WS_CAPTION | WS_SYSMENU | WS_VISIBLE,
                pos_x,
                pos_y,
                win_w,
                win_h,
                None,
                None,
                Some(hinst),
                None,
            )
        }) else {
            return;
        };

        let title_font = create_ui_font(-22, true);
        let body_font = create_ui_font(-14, false);
        let small_font = create_ui_font(-13, false);
        populate_controls(hwnd, hinst, targets, [title_font, body_font, small_font]);

        // SAFETY: Showing the newly created window.
        let _ = unsafe { ShowWindow(hwnd, SW_SHOW) };

        let mut msg = MSG::default();
        // SAFETY: Standard Win32 message loop until `WM_QUIT`.
        while unsafe { GetMessageW(&mut msg, None, 0, 0) }.into() {
            // SAFETY: Standard message translation and dispatch.
            unsafe {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }

        // SAFETY: Cleaning up GDI font handles after the window closes.
        unsafe {
            let _ = DeleteObject(title_font.into());
            let _ = DeleteObject(body_font.into());
            let _ = DeleteObject(small_font.into());
        }
    }

    fn handle_uninstall_click(hwnd: HWND) {
        let Some(ui) = UI_STATE.get() else {
            return;
        };
        let chk = HWND(ui.checkbox as *mut c_void);
        // SAFETY: Querying standard checkbox control check state.
        let checked = unsafe { SendMessageW(chk, BM_GETCHECK, None, None) }.0 as usize == BST_CHECKED;

        if checked {
            let clips_str = ui
                .targets
                .clips_dir
                .as_deref()
                .map(Path::display)
                .map(|d| d.to_string())
                .unwrap_or_else(|| "Documents\\Replayo".to_owned());
            let confirm = show_message_box(
                hwnd,
                "Confirm Delete Clips & Projects",
                &format!(
                    "Permanently delete all saved clips, recordings, and Video Editor projects in:\n\n{clips_str}\n\nThis cannot be undone. Are you sure?"
                ),
                MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2,
            );
            if confirm != IDYES {
                return;
            }
        }

        let btn_u = HWND(ui.uninstall_btn as *mut c_void);
        let btn_c = HWND(ui.cancel_btn as *mut c_void);
        let lbl = HWND(ui.status_label as *mut c_void);
        let working = to_wide("Uninstalling Replayo and removing app files...");
        // SAFETY: Updating child controls on the UI thread before running uninstall.
        unsafe {
            let _ = EnableWindow(btn_u, false);
            let _ = EnableWindow(btn_c, false);
            let _ = EnableWindow(chk, false);
            let _ = SetWindowTextW(lbl, PCWSTR(working.as_ptr()));
        }

        let report = run_full_uninstall(&ui.targets, checked);
        let done_msg = if report.clips_deleted {
            "Replayo and your saved clips/projects folder have been removed.".to_owned()
        } else {
            let clips_note = ui
                .targets
                .clips_dir
                .as_deref()
                .map(Path::display)
                .map(|d| format!("\n\nYour clips and projects were preserved at:\n{d}"))
                .unwrap_or_default();
            format!("Replayo and all associated app files have been completely uninstalled.{clips_note}")
        };
        show_message_box(hwnd, "Replayo Uninstalled", &done_msg, MB_OK | MB_ICONINFORMATION);

        // SAFETY: Closing the uninstaller window once uninstall completes.
        unsafe {
            let _ = DestroyWindow(hwnd);
        }
    }

    unsafe extern "system" fn wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        match msg {
            WM_COMMAND => {
                let control_id = (wparam.0 & 0xFFFF) as isize;
                if control_id == IDC_BTN_CANCEL {
                    // SAFETY: User clicked Cancel; close window cleanly.
                    unsafe {
                        let _ = DestroyWindow(hwnd);
                    }
                    return LRESULT(0);
                }
                if control_id == IDC_BTN_UNINSTALL {
                    handle_uninstall_click(hwnd);
                    return LRESULT(0);
                }
                // SAFETY: Forwarding unhandled command messages to default window proc.
                unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
            }
            WM_CLOSE => {
                // SAFETY: Closing window cleanly on titlebar X button.
                unsafe {
                    let _ = DestroyWindow(hwnd);
                }
                LRESULT(0)
            }
            WM_DESTROY => {
                // SAFETY: Terminating the UI message loop when window is destroyed.
                unsafe { PostQuitMessage(0) };
                LRESULT(0)
            }
            _ => {
                // SAFETY: Forwarding all other messages to default window proc.
                unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
            }
        }
    }
}
