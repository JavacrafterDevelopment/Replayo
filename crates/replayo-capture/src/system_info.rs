//! Describes the computer and its load, for the log.

/// Logs what the computer is: Windows, processor, memory, graphics cards with their drivers, and
/// displays. Drivers can be slow to answer, so call it on a thread of its own.
pub fn log_computer() {
    #[cfg(windows)]
    win::log_computer();
    #[cfg(not(windows))]
    log::info!("Computer: {} {}", std::env::consts::OS, std::env::consts::ARCH);
}

/// How busy the computer is, from one call to the next.
#[derive(Debug, Default)]
pub struct Load {
    #[cfg(windows)]
    before: Option<win::Times>,
}

impl Load {
    /// The load since the last call, or `None` if it is not known yet.
    pub fn since_last(&mut self) -> Option<String> {
        #[cfg(windows)]
        {
            win::load(&mut self.before)
        }
        #[cfg(not(windows))]
        None
    }
}

/// NVIDIA's own number for a driver, which is the end of Windows' number: 32.0.15.6094 is 560.94.
#[cfg_attr(not(windows), allow(dead_code))]
fn nvidia_version(version: [u16; 4]) -> String {
    let digits = u32::from(version[2]) % 10 * 10_000 + u32::from(version[3]);
    format!("{}.{:02}", digits / 100, digits % 100)
}

#[cfg(windows)]
#[allow(unsafe_code)]
mod win {
    use windows::Win32::Foundation::{ERROR_SUCCESS, FILETIME};
    use windows::Win32::Graphics::Dxgi::Common::DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020;
    use windows::Win32::Graphics::Dxgi::{
        CreateDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE, IDXGIAdapter1, IDXGIDevice, IDXGIFactory1,
        IDXGIOutput, IDXGIOutput6,
    };
    use windows::Win32::Graphics::Gdi::{DEVMODEW, ENUM_CURRENT_SETTINGS, EnumDisplaySettingsW};
    use windows::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
    use windows::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, RRF_RT_REG_DWORD, RRF_RT_REG_SZ, RegGetValueW,
    };
    use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes, GetSystemTimes};
    use windows::core::{HSTRING, Interface, PCWSTR, w};

    use super::nvidia_version;

    const GIB: f64 = (1u64 << 30) as f64;
    const WINDOWS_KEY: PCWSTR = w!("SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion");
    const PROCESSOR_KEY: PCWSTR = w!("HARDWARE\\DESCRIPTION\\System\\CentralProcessor\\0");
    const GRAPHICS_KEY: PCWSTR = w!("SYSTEM\\CurrentControlSet\\Control\\GraphicsDrivers");
    const GAME_BAR_KEY: PCWSTR = w!("Software\\Microsoft\\GameBar");
    const GAME_DVR_KEY: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\GameDVR");

    pub fn log_computer() {
        log_windows();
        log_graphics_settings();
        if let Err(err) = log_graphics_cards() {
            log::warn!("Graphics cards could not be listed: {err}");
        }
    }

    fn log_windows() {
        let text = |name| read_text(HKEY_LOCAL_MACHINE, WINDOWS_KEY, name).unwrap_or_default();
        let build = text(w!("CurrentBuildNumber"));
        // Windows 11 still calls itself Windows 10 here.
        let mut product = text(w!("ProductName"));
        if build.parse::<u32>().is_ok_and(|b| b >= 22_000) {
            product = product.replace("Windows 10", "Windows 11");
        }
        log::info!(
            "Windows: {product} {}, build {build}.{}",
            text(w!("DisplayVersion")),
            read_number(HKEY_LOCAL_MACHINE, WINDOWS_KEY, w!("UBR")).unwrap_or(0)
        );
        log::info!(
            "Processor: {}, {} threads",
            read_text(HKEY_LOCAL_MACHINE, PROCESSOR_KEY, w!("ProcessorNameString"))
                .map_or_else(|| "unknown".to_owned(), |name| name.trim().to_owned()),
            std::thread::available_parallelism().map_or(0, usize::from)
        );
        if let Some(memory) = memory() {
            log::info!(
                "Memory: {:.1} GB, {:.1} GB free",
                memory.ullTotalPhys as f64 / GIB,
                memory.ullAvailPhys as f64 / GIB
            );
        }
    }

    /// Settings of Windows that change how games and capture share the graphics card.
    fn log_graphics_settings() {
        let on_off = |value: Option<u32>, on: u32| match value {
            Some(value) if value == on => "on",
            Some(_) => "off",
            None => "not set",
        };
        let user = |key, name| read_number(HKEY_CURRENT_USER, key, name);
        log::info!(
            "Hardware-accelerated GPU scheduling: {}; Game Mode: {}; Xbox background recording: {}",
            on_off(read_number(HKEY_LOCAL_MACHINE, GRAPHICS_KEY, w!("HwSchMode")), 2),
            on_off(user(GAME_BAR_KEY, w!("AutoGameModeEnabled")), 1),
            on_off(user(GAME_DVR_KEY, w!("HistoricalCaptureEnabled")), 1),
        );
    }

    fn log_graphics_cards() -> windows::core::Result<()> {
        // SAFETY: Creates a COM object that Rust releases.
        let factory: IDXGIFactory1 = unsafe { CreateDXGIFactory1() }?;
        for index in 0.. {
            // SAFETY: Valid factory. Fails after the last card.
            let Ok(card) = (unsafe { factory.EnumAdapters1(index) }) else {
                break;
            };
            log_graphics_card(index, &card)?;
        }
        Ok(())
    }

    fn log_graphics_card(index: u32, card: &IDXGIAdapter1) -> windows::core::Result<()> {
        // SAFETY: Valid adapter.
        let desc = unsafe { card.GetDesc1() }?;
        let software = desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0;
        log::info!(
            "Graphics card {index}: {} ({}{}), {:.1} GB video memory, driver {}, device {:04x}:{:04x}",
            wide(&desc.Description),
            vendor(desc.VendorId),
            if software { ", software" } else { "" },
            desc.DedicatedVideoMemory as f64 / GIB,
            driver_version(card, desc.VendorId),
            desc.VendorId,
            desc.DeviceId
        );
        for number in 0.. {
            // SAFETY: Valid adapter. Fails after the last display.
            let Ok(output) = (unsafe { card.EnumOutputs(number) }) else {
                break;
            };
            log_display(index, &output);
        }
        Ok(())
    }

    fn log_display(card: u32, output: &IDXGIOutput) {
        // SAFETY: Valid output.
        let Ok(desc) = (unsafe { output.GetDesc() }) else {
            return;
        };
        let name = HSTRING::from(wide(&desc.DeviceName));
        let mut mode = DEVMODEW { dmSize: size_of::<DEVMODEW>() as u16, ..Default::default() };
        // SAFETY: `name` is NUL-terminated and `mode` says how large it is.
        let known = unsafe { EnumDisplaySettingsW(&name, ENUM_CURRENT_SETTINGS, &mut mode) };
        let mode = if known.as_bool() {
            format!("{}x{} at {} Hz", mode.dmPelsWidth, mode.dmPelsHeight, mode.dmDisplayFrequency)
        } else {
            "unknown mode".to_owned()
        };
        // SAFETY: Valid output, if this version of Windows has the interface.
        let color = output.cast::<IDXGIOutput6>().and_then(|o| unsafe { o.GetDesc1() });
        let color = color.map_or_else(
            |_| "unknown color".to_owned(),
            |d| {
                let hdr = d.ColorSpace == DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020;
                format!("HDR {}, {} bits per color", if hdr { "on" } else { "off" }, d.BitsPerColor)
            },
        );
        let place = desc.DesktopCoordinates;
        log::info!(
            "Display {name} on graphics card {card}: {mode}, {color}, at {},{}, rotation {}",
            place.left,
            place.top,
            desc.Rotation.0
        );
    }

    fn vendor(id: u32) -> &'static str {
        match id {
            0x10DE => "NVIDIA",
            0x1002 | 0x1022 => "AMD",
            0x8086 => "Intel",
            0x1414 => "Microsoft",
            0x5143 | 0x4D4F_4351 => "Qualcomm",
            _ => "another maker",
        }
    }

    fn driver_version(card: &IDXGIAdapter1, vendor: u32) -> String {
        // SAFETY: Valid adapter. Asking for this interface is how Windows tells the version.
        let Ok(version) = (unsafe { card.CheckInterfaceSupport(&IDXGIDevice::IID) }) else {
            return "of unknown version".to_owned();
        };
        let parts: [u16; 4] = std::array::from_fn(|i| (version >> (48 - 16 * i)) as u16);
        let text = parts.map(|p| p.to_string()).join(".");
        if vendor == 0x10DE {
            format!("{text} (NVIDIA {})", nvidia_version(parts))
        } else {
            text
        }
    }

    fn wide(text: &[u16]) -> String {
        let len = text.iter().position(|&c| c == 0).unwrap_or(text.len());
        String::from_utf16_lossy(&text[..len])
    }

    fn read_text(root: HKEY, key: PCWSTR, name: PCWSTR) -> Option<String> {
        let mut text = [0u16; 256];
        let mut size = size_of_val(&text) as u32;
        let data = text.as_mut_ptr().cast();
        // SAFETY: `text` has room for `size` bytes, and the names are constant strings.
        let result =
            unsafe { RegGetValueW(root, key, name, RRF_RT_REG_SZ, None, Some(data), Some(&mut size)) };
        (result == ERROR_SUCCESS).then(|| wide(&text))
    }

    fn read_number(root: HKEY, key: PCWSTR, name: PCWSTR) -> Option<u32> {
        let mut number = 0u32;
        let mut size = size_of::<u32>() as u32;
        let data = (&raw mut number).cast();
        // SAFETY: `number` has room for `size` bytes, and the names are constant strings.
        let result =
            unsafe { RegGetValueW(root, key, name, RRF_RT_REG_DWORD, None, Some(data), Some(&mut size)) };
        (result == ERROR_SUCCESS).then_some(number)
    }

    fn memory() -> Option<MEMORYSTATUSEX> {
        let mut memory =
            MEMORYSTATUSEX { dwLength: size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
        // SAFETY: `memory` says how large it is.
        unsafe { GlobalMemoryStatusEx(&mut memory) }.ok().map(|()| memory)
    }

    /// Processor time in units of 100 ns, added up over all threads of the processor.
    #[derive(Clone, Copy, Debug)]
    pub struct Times {
        all: u64,
        idle: u64,
        replayo: u64,
    }

    fn times() -> Option<Times> {
        let time = |t: FILETIME| u64::from(t.dwHighDateTime) << 32 | u64::from(t.dwLowDateTime);
        let [mut idle, mut kernel, mut user] = [FILETIME::default(); 3];
        // SAFETY: All pointers are to live locals.
        unsafe { GetSystemTimes(Some(&mut idle), Some(&mut kernel), Some(&mut user)) }.ok()?;
        // The time of the kernel contains the idle time.
        let (all, idle) = (time(kernel) + time(user), time(idle));
        let [mut created, mut ended] = [FILETIME::default(); 2];
        // SAFETY: The handle of the own process is always valid, and all pointers are to locals.
        unsafe {
            GetProcessTimes(GetCurrentProcess(), &mut created, &mut ended, &mut kernel, &mut user)
        }
        .ok()?;
        Some(Times { all, idle, replayo: time(kernel) + time(user) })
    }

    pub fn load(before: &mut Option<Times>) -> Option<String> {
        let now = times()?;
        let last = before.replace(now)?;
        let all = now.all.saturating_sub(last.all).max(1) as f64;
        let share = |now: u64, last: u64| now.saturating_sub(last) as f64 * 100.0 / all;
        let mut own = PROCESS_MEMORY_COUNTERS::default();
        let size = size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
        // SAFETY: `own` has room for `size` bytes.
        let _ = unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut own, size) };
        Some(format!(
            "processor {:.0}% busy, Replayo's part {:.1}%, Replayo's memory {:.0} MB, {:.1} GB free",
            100.0 - share(now.idle, last.idle),
            share(now.replayo, last.replayo),
            own.WorkingSetSize as f64 / f64::from(1 << 20),
            memory().map_or(0.0, |m| m.ullAvailPhys as f64 / GIB)
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nvidia_drivers_are_named_as_nvidia_names_them() {
        assert_eq!(nvidia_version([32, 0, 15, 6094]), "560.94");
        assert_eq!(nvidia_version([31, 0, 15, 3623]), "536.23");
        assert_eq!(nvidia_version([32, 0, 16, 1005]), "610.05");
    }

    #[cfg(windows)]
    #[test]
    fn the_load_is_known_from_the_second_time() {
        log_computer();
        let mut load = Load::default();
        assert!(load.since_last().is_none());
        assert!(load.since_last().is_some_and(|text| text.contains("processor")));
    }
}
