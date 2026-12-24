Add-Type @'
using System; using System.Runtime.InteropServices;
public static class K {
 [DllImport("user32.dll")] public static extern void keybd_event(byte k, byte s, uint f, UIntPtr e);
 [DllImport("user32.dll")] public static extern bool SetWindowPos(IntPtr h, IntPtr a, int x, int y, int w, int t, uint f);
 [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr h);
 [DllImport("user32.dll")] public static extern bool SetCursorPos(int x, int y);
 [DllImport("user32.dll")] public static extern void mouse_event(uint f, int x, int y, uint d, UIntPtr e);
 public static void Press(byte k){ keybd_event(k,0,0,UIntPtr.Zero); System.Threading.Thread.Sleep(60); keybd_event(k,0,2,UIntPtr.Zero); }
 public static void Click(int x, int y){ SetCursorPos(x,y); System.Threading.Thread.Sleep(150); mouse_event(2,0,0,0,UIntPtr.Zero); System.Threading.Thread.Sleep(80); mouse_event(4,0,0,0,UIntPtr.Zero); }
}
'@
New-Item -ItemType Directory -Force run | Out-Null
Copy-Item target\release\Replayo.exe run\
"x" | Set-Content run\portable.txt
$logs = "run\data\logs"
function Show($n) { "##### $n"; Get-Content "$logs\$n" -EA 0 }
function Close { Get-Process Replayo -EA 0 | % { $_.CloseMainWindow() | Out-Null }; Start-Sleep 6; "still running: $((Get-Process Replayo -EA 0).Count)" }
"--- first run"
$p = Start-Process run\Replayo.exe -PassThru; Start-Sleep 40
[K]::Press(0x77); Start-Sleep 5
[K]::Press(0x78); Start-Sleep 8; [K]::Press(0x78); Start-Sleep 5
$p.Refresh(); [K]::SetWindowPos($p.MainWindowHandle, [IntPtr]::Zero, 0, 0, 1000, 700, 0x40) | Out-Null; [K]::SetForegroundWindow($p.MainWindowHandle) | Out-Null
for ($y = 100; $y -lt 300; $y += 18) {
  [K]::Click(110, $y); Start-Sleep 1
  if (Select-String "$logs\replayo.log" -Pattern "Showing Editor" -Quiet) { "editor at $y"; break }
}
Start-Sleep 30
Close
Show replayo.log
"--- second run, with a driver that crashes, ended by force"
@'
#![crate_type = "cdylib"]
#[unsafe(no_mangle)] pub extern "C" fn NvEncodeAPIGetMaxSupportedVersion(_: *mut u32) -> i32 { unsafe { std::ptr::null_mut::<i32>().write_volatile(1) }; 0 }
#[unsafe(no_mangle)] pub extern "C" fn NvEncodeAPICreateInstance(_: *mut u8) -> i32 { 0 }
'@ | Set-Content fake.rs
rustc --edition 2024 -o nvEncodeAPI64.dll fake.rs
Copy-Item nvEncodeAPI64.dll $env:SystemRoot\System32\
Start-Process run\Replayo.exe; Start-Sleep 25
Get-Process Replayo | Stop-Process -Force; Start-Sleep 2
Show replayo.log
"--- third run"
Remove-Item $env:SystemRoot\System32\nvEncodeAPI64.dll
Start-Process run\Replayo.exe; Start-Sleep 10; Close
Get-Content "$logs\replayo.log" | Select-Object -First 6
Get-ChildItem $logs | % { "$($_.Name) $($_.Length)" }
exit 0
