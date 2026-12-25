//! Windows per-user startup (`HKCU\...\Run`) registration for MSI installations of Replayo.

use std::path::Path;

use replayo_core::settings::is_msi_install;

/// Returns `true` when Replayo is running as a Windows MSI install and supports startup launch.
pub fn is_supported() -> bool {
    cfg!(windows) && is_msi_install()
}

/// Formats an executable path as a quoted Run registry command, stripping any Windows verbatim
/// prefix (`\\?\`) so paths with spaces in `%LOCALAPPDATA%` launch reliably.
pub fn format_run_command(exe: &Path) -> String {
    let raw = exe.to_string_lossy();
    let clean = raw.strip_prefix(r"\\?\").unwrap_or(&raw);
    format!("\"{clean}\"")
}

/// Enables or disables launching Replayo automatically when Windows starts.
pub fn set_enabled(enabled: bool) -> Result<(), String> {
    if !is_msi_install() {
        if enabled {
            return Err(
                "Open on PC startup is only available in the MSI installed version.".to_owned(),
            );
        }
        return Ok(());
    }
    #[cfg(windows)]
    {
        win::set_enabled(enabled)
    }
    #[cfg(not(windows))]
    {
        Ok(())
    }
}

/// Returns `true` when Replayo is currently registered to launch at Windows startup.
pub fn is_enabled() -> bool {
    if !is_msi_install() {
        return false;
    }
    #[cfg(windows)]
    {
        win::is_enabled()
    }
    #[cfg(not(windows))]
    {
        false
    }
}

/// Updates the Run registry entry to the current executable path when enabled, without clearing
/// `StartupApproved\Run` so user preferences in Windows Task Manager are respected.
pub fn refresh_if_enabled(launch_at_startup: bool) -> Result<(), String> {
    if !is_msi_install() || !launch_at_startup {
        return Ok(());
    }
    #[cfg(windows)]
    {
        win::refresh_entry()
    }
    #[cfg(not(windows))]
    {
        Ok(())
    }
}

#[cfg(windows)]
#[allow(unsafe_code)]
mod win {
    use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS};
    use windows::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, KEY_SET_VALUE, REG_SZ, RRF_RT_REG_SZ, RegCloseKey,
        RegDeleteValueW, RegGetValueW, RegOpenKeyExW, RegSetKeyValueW,
    };
    use windows::core::{HSTRING, PCWSTR, w};

    use super::format_run_command;

    pub(super) const RUN_KEY: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
    const STARTUP_APPROVED_KEY: PCWSTR =
        w!("Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\StartupApproved\\Run");
    const VALUE_NAME: PCWSTR = w!("Replayo");

    pub(super) fn write_run_value(name: PCWSTR, command: &str) -> Result<(), String> {
        let value = HSTRING::from(command);
        let byte_len = u32::try_from((value.len() + 1) * size_of::<u16>())
            .map_err(|_| "Startup command is too long for the Windows Registry.".to_owned())?;
        // SAFETY: `value` is a live NUL-terminated UTF-16 `HSTRING`, `byte_len` is its exact byte
        // size including the trailing NUL, and `RUN_KEY` and `name` are valid NUL-terminated
        // UTF-16 strings for the duration of the call.
        let status = unsafe {
            RegSetKeyValueW(
                HKEY_CURRENT_USER,
                RUN_KEY,
                name,
                REG_SZ.0,
                Some(value.as_ptr().cast()),
                byte_len,
            )
        };
        if status == ERROR_SUCCESS {
            Ok(())
        } else {
            Err(format!("Failed to write Windows startup entry: {status:?}"))
        }
    }

    pub(super) fn read_run_value(name: PCWSTR) -> Option<String> {
        let mut size = 0u32;
        // SAFETY: Querying the required byte size with a null data buffer; `RUN_KEY` and `name`
        // are valid NUL-terminated UTF-16 strings for the duration of the call.
        let status = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                RUN_KEY,
                name,
                RRF_RT_REG_SZ,
                None,
                None,
                Some(&mut size),
            )
        };
        if status != ERROR_SUCCESS || size < 2 {
            return None;
        }
        let mut buf = vec![0u16; (size as usize).div_ceil(size_of::<u16>())];
        let mut actual_size = u32::try_from(buf.len() * size_of::<u16>()).ok()?;
        // SAFETY: `buf` is aligned for `u16` and holds `actual_size` writable bytes; `RUN_KEY` and
        // `name` remain valid NUL-terminated UTF-16 strings for the duration of the call.
        let status = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                RUN_KEY,
                name,
                RRF_RT_REG_SZ,
                None,
                Some(buf.as_mut_ptr().cast()),
                Some(&mut actual_size),
            )
        };
        if status != ERROR_SUCCESS {
            return None;
        }
        let len = (actual_size as usize / size_of::<u16>()).min(buf.len());
        let text_len = buf[..len].iter().position(|&c| c == 0).unwrap_or(len);
        (text_len > 0).then(|| String::from_utf16_lossy(&buf[..text_len]))
    }

    pub(super) fn delete_reg_value(subkey: PCWSTR, name: PCWSTR) -> Result<(), String> {
        let mut hkey = HKEY::default();
        // SAFETY: Opening a per-user registry key with `KEY_SET_VALUE`; `subkey` is a valid
        // NUL-terminated UTF-16 string and `hkey` receives a valid handle only on `ERROR_SUCCESS`.
        let open_status = unsafe {
            RegOpenKeyExW(HKEY_CURRENT_USER, subkey, Some(0), KEY_SET_VALUE, &mut hkey)
        };
        if open_status == ERROR_FILE_NOT_FOUND {
            return Ok(());
        }
        if open_status != ERROR_SUCCESS {
            return Err(format!("Failed to open Windows startup registry key: {open_status:?}"));
        }
        // SAFETY: `hkey` was opened successfully above, `name` is a valid NUL-terminated UTF-16
        // string, and `hkey` is closed unconditionally before returning.
        let delete_status = unsafe {
            let status = RegDeleteValueW(hkey, name);
            let _ = RegCloseKey(hkey);
            status
        };
        if delete_status == ERROR_SUCCESS || delete_status == ERROR_FILE_NOT_FOUND {
            Ok(())
        } else {
            Err(format!("Failed to remove Windows startup entry: {delete_status:?}"))
        }
    }

    pub fn set_enabled(enabled: bool) -> Result<(), String> {
        if enabled {
            refresh_entry()?;
            let _ = delete_reg_value(STARTUP_APPROVED_KEY, VALUE_NAME);
            Ok(())
        } else {
            delete_reg_value(RUN_KEY, VALUE_NAME)?;
            let _ = delete_reg_value(STARTUP_APPROVED_KEY, VALUE_NAME);
            Ok(())
        }
    }

    pub fn refresh_entry() -> Result<(), String> {
        let exe = std::env::current_exe()
            .map_err(|err| format!("Failed to locate Replayo executable: {err}"))?;
        let cmd = format_run_command(&exe);
        write_run_value(VALUE_NAME, &cmd)
    }

    pub fn is_enabled() -> bool {
        read_run_value(VALUE_NAME).is_some()
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;

    use replayo_core::settings::{MSI_INSTALL_MARKER, is_msi_install_in_dir};

    use super::format_run_command;

    #[test]
    fn format_run_command_quotes_spaces_and_strips_verbatim_prefix() {
        let normal = Path::new(r"C:\Users\Alex Doe\AppData\Local\Programs\Replayo\Replayo.exe");
        assert_eq!(
            format_run_command(normal),
            r#""C:\Users\Alex Doe\AppData\Local\Programs\Replayo\Replayo.exe""#
        );

        let verbatim = Path::new(r"\\?\C:\Users\Alex Doe\AppData\Local\Replayo\Replayo.exe");
        assert_eq!(
            format_run_command(verbatim),
            r#""C:\Users\Alex Doe\AppData\Local\Replayo\Replayo.exe""#
        );

        let unix = Path::new("/opt/replayo/Replayo");
        assert_eq!(format_run_command(unix), "\"/opt/replayo/Replayo\"");
    }

    #[test]
    fn msi_marker_controls_autostart_eligibility() {
        let dir =
            std::env::temp_dir().join(format!("replayo_autostart_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        assert!(!is_msi_install_in_dir(&dir), "writable portable dir must not be eligible");
        fs::write(dir.join(MSI_INSTALL_MARKER), "mode=msi\n").unwrap();
        assert!(is_msi_install_in_dir(&dir), "MSI marker dir must be eligible");

        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(windows)]
    #[test]
    fn registry_run_value_round_trips_with_temp_name() {
        use windows::core::{HSTRING, PCWSTR};

        use super::win::{RUN_KEY, delete_reg_value, read_run_value, write_run_value};

        let name = HSTRING::from(format!("ReplayoTestStartup_{}", std::process::id()));
        let value_name = PCWSTR(name.as_ptr());
        let command = r#""C:\Program Files\Replayo\Replayo.exe""#;

        let _ = delete_reg_value(RUN_KEY, value_name);
        assert_eq!(read_run_value(value_name), None);

        write_run_value(value_name, command).unwrap();
        let read_back = read_run_value(value_name);
        let del_result = delete_reg_value(RUN_KEY, value_name);
        assert_eq!(read_back.as_deref(), Some(command));
        del_result.unwrap();
        assert_eq!(read_run_value(value_name), None);
        delete_reg_value(RUN_KEY, value_name).unwrap();
    }
}
