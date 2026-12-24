Add-Type -AssemblyName System.Windows.Forms, System.Drawing
Add-Type @'
using System; using System.Runtime.InteropServices;
public static class K { [DllImport("user32.dll")] public static extern void keybd_event(byte k, byte s, uint f, UIntPtr e);
 public static void Press(params byte[] ks){ foreach(var k in ks){keybd_event(k,0,0,UIntPtr.Zero); System.Threading.Thread.Sleep(40);} Array.Reverse(ks); foreach(var k in ks){keybd_event(k,0,2,UIntPtr.Zero); System.Threading.Thread.Sleep(40);} } }
'@
function Shot($name) {
  $b = [System.Windows.Forms.SystemInformation]::VirtualScreen
  $img = New-Object System.Drawing.Bitmap $b.Width, $b.Height
  try { [System.Drawing.Graphics]::FromImage($img).CopyFromScreen($b.X, $b.Y, 0, 0, $img.Size) } catch { "shot failed: $_"; return }
  $img.Save("$pwd/$name.jpg", [System.Drawing.Imaging.ImageFormat]::Jpeg)
  $s = [Convert]::ToBase64String([IO.File]::ReadAllBytes("$pwd/$name.jpg"))
  "SHOT-BEGIN $name"
  for ($i = 0; $i -lt $s.Length; $i += 4000) { "B64 " + $s.Substring($i, [Math]::Min(4000, $s.Length - $i)) }
  "SHOT-END $name"
}
function State($t) {
  "=== $t"
  Get-Process Replayo* -EA 0 | % { "  running: $($_.Id) $($_.Path)" }
  "  HKLM: " + (Get-ItemProperty HKLM:\Software\JavacrafterDevelopment\Replayo -EA 0).ProductCode
  "  HKCU: " + ((Get-ItemProperty HKCU:\Software\JavacrafterDevelopment\Replayo -EA 0) | Out-String).Trim()
  "  Program Files: " + (Test-Path "$env:ProgramFiles\Replayo\Replayo.exe") + "  Programs: " + (Test-Path "$env:LOCALAPPDATA\Programs\Replayo\Replayo.exe")
  "  uninstall entry: " + (Get-ItemProperty HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\Replayo -EA 0).DisplayVersion
}
function Logs($n) { Get-Content "$env:LOCALAPPDATA\Replayo\logs\replayo.log" -EA 0 | Select-Object -Last $n }
$ver = (Select-String Cargo.toml -Pattern '^version = "([^"]+)"').Matches[0].Groups[1].Value
"--- 1. move from 0.3.2"
Invoke-WebRequest "https://github.com/JavacrafterDevelopment/Replayo/releases/download/v0.3.2/Replayo-0.3.2-x64.msi" -OutFile old.msi
Start-Process msiexec -ArgumentList "/i old.msi /qn" -Wait
New-Item -ItemType Directory -Force "$env:LOCALAPPDATA\Replayo" | Out-Null
'{"onboardingCompleted":true,"capture":{"clipHotkey":"F8"}}' | Set-Content "$env:LOCALAPPDATA\Replayo\settings.json"
$old = Start-Process "$env:ProgramFiles\Replayo\Replayo.exe" -PassThru
Start-Sleep 15
State "0.3.2 installed"
$p = Start-Process msiexec -ArgumentList "/i dist\Replayo-$ver-x64.msi /passive /norestart /l*v new.log" -Wait -PassThru
"new installer: $($p.ExitCode)"
if ($p.ExitCode) { Get-Content new.log | Select-String "error|return value 3" | Select-Object -First 30 }
# as the old updater does
if (Test-Path "$env:ProgramFiles\Replayo\Replayo.exe") { Start-Process "$env:ProgramFiles\Replayo\Replayo.exe" -ArgumentList "--updated" }
for ($i = 0; $i -lt 6; $i++) { Shot "splash$i"; Start-Sleep -Milliseconds 900 }
Start-Sleep 25
State "0.3.3 installed"
Get-ChildItem "$env:LOCALAPPDATA\Replayo\logs" | % { "== $($_.Name)"; Get-Content $_.FullName | Select-Object -First 120 }
Shot "main"
"--- 2. hotkeys and clip"
Get-Content "$env:LOCALAPPDATA\Replayo\settings.json"
[K]::Press(0x77); Start-Sleep -Milliseconds 700; Shot "pill"; Start-Sleep 12
$docs = [Environment]::GetFolderPath("MyDocuments")
Get-ChildItem "$docs\Replayo" -Recurse -File -EA 0 | % { "$($_.FullName) $($_.Length)" }
foreach ($f in Get-ChildItem "$docs\Replayo" -Recurse -Filter clip.mp4) {
  $s = [Convert]::ToBase64String([IO.File]::ReadAllBytes($f.FullName)); "SHOT-BEGIN clip"
  for ($i = 0; $i -lt $s.Length; $i += 60000) { "B64 " + $s.Substring($i, [Math]::Min(60000, $s.Length - $i)) }
  "SHOT-END clip"
}
Get-Process Replayo -EA 0 | % { $_.CloseMainWindow() | Out-Null }; Start-Sleep 6
State "closed"
"log:"; Logs 120
$s = Get-Content "$env:LOCALAPPDATA\Replayo\settings.json" -Raw | ConvertFrom-Json
if ($s.capture) { $s.capture.clipHotkey = "Ctrl+F+Z"; $s | ConvertTo-Json -Depth 20 | Set-Content "$env:LOCALAPPDATA\Replayo\settings.json" }
Start-Process "$env:LOCALAPPDATA\Programs\Replayo\Replayo.exe"; Start-Sleep 25
[K]::Press(0x11, 0x46, 0x5A); Start-Sleep -Milliseconds 700; Shot "pill3"; Start-Sleep 8
Get-Process Replayo -EA 0 | % { $_.CloseMainWindow() | Out-Null }; Start-Sleep 6
"log:"; Logs 40
"--- 3. a real update"
Copy-Item dist\old.exe "$env:LOCALAPPDATA\Programs\Replayo\Replayo.exe" -Force
Start-Process "$env:LOCALAPPDATA\Programs\Replayo\Replayo.exe"
for ($i = 0; $i -lt 8; $i++) { Shot "update$i"; Start-Sleep -Milliseconds 500 }
for ($i = 0; $i -lt 60; $i++) {
  $l = Get-Content "$env:LOCALAPPDATA\Replayo\logs\*.log" | Select-String "Replayo 0.3.2$" | Select-Object -Last 1
  if ($l) { "restarted after $i s more: $l"; break }; Start-Sleep 1
}
Start-Sleep 12
Shot "updated"
State "updated"
"log:"; Logs 40
Get-ChildItem "$env:LOCALAPPDATA\Programs\Replayo" -Recurse | % { "$($_.FullName) $($_.Length)" }
Get-Process Replayo -EA 0 | % { $_.CloseMainWindow() | Out-Null }; Start-Sleep 5
Get-Process Replayo -EA 0 | Stop-Process -Force
"--- 4. remove"
Start-Process "$env:LOCALAPPDATA\Programs\Replayo\Replayo-Uninstaller.exe" -ArgumentList "--silent"
Start-Sleep 15
State "removed"
"settings left: " + (Test-Path "$env:LOCALAPPDATA\Replayo\settings.json")
"clips left: " + (Get-ChildItem "$docs\Replayo" -Recurse -File -EA 0).Count
exit 0
