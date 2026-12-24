$exe = "$pwd\target\debug\Replayo.exe"
$data = "$pwd\target\debug\data"
Remove-Item "$pwd\target\debug\Replayo.pdb" -EA 0
New-Item -ItemType Directory -Force $data | Out-Null
$settings = "$data\settings.json"
$quiet = '{"updates":{"autoUpdate":false}}'
function Run($t) {
  "=== $t"
  $p = Start-Process $exe -PassThru
  Start-Sleep 30
  "  running after 30 s: $(-not $p.HasExited)"
  Get-Process Replayo -EA 0 | % { $_.CloseMainWindow() | Out-Null }
  Start-Sleep 8
  "  closed: $($p.HasExited)"
  Get-Process Replayo -EA 0 | Stop-Process -Force
  Get-Content "$data\logs\replayo.log" -EA 0 | Select-String "ncoder|graphics card|processor|ERROR|WARN" | % { "  $_" }
  "  graphicsEncoder: " + (Get-Content $settings -Raw | ConvertFrom-Json).capture.graphicsEncoder
  "  mark left: " + (Test-Path "$data\recording-graphics-start")
}
function Trial($t) { "=== $t"; & $exe --try-recording-encoder | Out-String; "  exit code: $LASTEXITCODE" }
$quiet | Set-Content $settings
Trial "trial, no driver"
Run "no driver"
@'
#[unsafe(no_mangle)] pub extern "system" fn NvEncodeAPIGetMaxSupportedVersion(v: *mut u32) -> i32 { unsafe { *v = 0xFFFF }; 0 }
#[unsafe(no_mangle)] pub extern "system" fn NvEncodeAPICreateInstance(_: *mut u8) -> i32 { unsafe { std::ptr::write_volatile(8 as *mut u32, 1) }; 0 }
'@ | Set-Content fake.rs
rustc --edition 2024 --crate-type cdylib -o nvEncodeAPI64.dll fake.rs
Copy-Item nvEncodeAPI64.dll "$env:SystemRoot\System32\nvEncodeAPI64.dll"
Trial "trial, driver that crashes"
Run "driver that crashes"
Remove-Item "$env:SystemRoot\System32\nvEncodeAPI64.dll"
"0.3.3" | Set-Content "$data\recording-graphics-start"
Run "Replayo died while the encoder was starting"
exit 0
