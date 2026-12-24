param([string]$Old, [string]$New)
Add-Type -AssemblyName System.Windows.Forms, System.Drawing
Add-Type @'
using System; using System.Collections.Generic; using System.Diagnostics; using System.Linq; using System.Runtime.InteropServices; using System.Threading;
public static class Drag {
  [StructLayout(LayoutKind.Sequential)] public struct RECT { public int L, T, R, B; }
  [StructLayout(LayoutKind.Sequential)] public struct POINT { public int X, Y; }
  [DllImport("user32.dll")] static extern bool GetWindowRect(IntPtr h, out RECT r);
  [DllImport("user32.dll")] static extern bool GetCursorPos(out POINT p);
  [DllImport("user32.dll")] static extern bool SetCursorPos(int x, int y);
  [DllImport("user32.dll")] static extern void mouse_event(uint f, int x, int y, uint d, UIntPtr e);
  [DllImport("user32.dll")] static extern bool SetWindowPos(IntPtr h, IntPtr a, int x, int y, int w, int t, uint f);
  [DllImport("user32.dll")] static extern bool ShowWindow(IntPtr h, int c);
  [DllImport("user32.dll")] static extern bool SetForegroundWindow(IntPtr h);
  [DllImport("user32.dll")] static extern bool SetProcessDPIAware();
  [DllImport("user32.dll")] static extern bool SystemParametersInfo(uint a, uint b, IntPtr c, uint d);
  [DllImport("user32.dll")] static extern IntPtr WindowFromPoint(POINT p);
  [DllImport("winmm.dll")] static extern uint timeBeginPeriod(uint p);
  static Drag() { SetProcessDPIAware(); timeBeginPeriod(1); SystemParametersInfo(0x25, 1, IntPtr.Zero, 0); }
  public static void Place(IntPtr h, int w, int t) { ShowWindow(h, 9); SetWindowPos(h, IntPtr.Zero, 10, 10, w, t, 0x40); SetForegroundWindow(h); Thread.Sleep(700); }
  public static void Click(IntPtr h, int x, int y) { RECT r; GetWindowRect(h, out r); SetCursorPos(r.L + x, r.T + y); Thread.Sleep(80); mouse_event(2,0,0,0,UIntPtr.Zero); Thread.Sleep(60); mouse_event(4,0,0,0,UIntPtr.Zero); Thread.Sleep(150); }
  // Drags by the title bar for `ms`, one mouse step every 4 ms, and samples how far the window is behind the pointer.
  public static string Run(IntPtr h, int ms) {
    RECT r; GetWindowRect(h, out r);
    int gx = r.L + 260, gy = r.T + 14; int offX = 260;
    SetCursorPos(gx, gy); Thread.Sleep(150);
    mouse_event(2,0,0,0,UIntPtr.Zero); Thread.Sleep(30);
    var clock = Stopwatch.StartNew(); var lag = new List<double>(); var gaps = new List<double>();
    int lastL = r.L; double lastMove = 0; int moves = 0, n = 0; double next = 0;
    while (clock.ElapsedMilliseconds < ms) {
      n++; next += 4;
      // to and fro over 300 px, 1.25 px a millisecond
      double phase = (n * 5) % 600; int x = gx + (int)(phase < 300 ? phase : 600 - phase); int y = gy + (n % 2);
      SetCursorPos(x, y); mouse_event(1, 0, 0, 0, UIntPtr.Zero);
      while (clock.Elapsed.TotalMilliseconds < next) {
        GetWindowRect(h, out r); double now = clock.Elapsed.TotalMilliseconds;
        if (r.L != lastL) { if (moves > 0) gaps.Add(now - lastMove); lastMove = now; lastL = r.L; moves++; }
        Thread.SpinWait(400);
      }
      POINT p; GetCursorPos(out p); GetWindowRect(h, out r);
      if (clock.ElapsedMilliseconds > 300) lag.Add(Math.Abs((p.X - offX) - r.L));
    }
    mouse_event(4,0,0,0,UIntPtr.Zero); Thread.Sleep(300);
    lag.Sort(); gaps.Sort();
    if (gaps.Count == 0) { GetWindowRect(h, out r); return "the window did not move; now at " + r.L + "," + r.T + "; dragged from " + gx + "," + gy; }
    double secs = clock.Elapsed.TotalSeconds;
    return String.Format("steps/s {0,4:0}   behind pointer px: mean {1,5:0.0} p95 {2,4:0} max {3,4:0}   time between steps ms: median {4,5:0.0} p95 {5,5:0.0} max {6,5:0}",
      moves / secs, lag.Average(), lag[(int)(lag.Count * .95)], lag.Last(), gaps[gaps.Count / 2], gaps[(int)(gaps.Count * .95)], gaps.Last());
  }
}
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
function Measure-Drag($what, $h) { 1..2 | % { "RESULT {0,-34} {1}" -f $what, [Drag]::Run($h, 3000) } }
function Try-Copy($name, $dir, $buffer) {
  $exe = (Get-ChildItem $dir -Recurse -Filter Replayo.exe | Select-Object -First 1).FullName
  $data = Join-Path (Split-Path $exe) "data"
  New-Item -ItemType Directory -Force $data | Out-Null
  "{`"onboardingCompleted`":true,`"capture`":{`"autoStartReplayBuffer`":$($buffer.ToString().ToLower())}}" | Set-Content "$data\settings.json"
  $label = "$name$(if ($buffer) { ', replay on' })"
  $p = Start-Process $exe -PassThru
  $h = [IntPtr]::Zero
  for ($i = 0; $i -lt 60; $i++) {
    Start-Sleep 1
    $w = Get-Process Replayo -EA 0 | ? { $_.MainWindowTitle -eq "Replayo" } | Select-Object -First 1
    if ($w -and $i -gt 14) { $h = $w.MainWindowHandle; break }
  }
  if ($h -eq [IntPtr]::Zero) { "no window for $label"; Get-Content "$data\logs\replayo.log" -EA 0 | Select-Object -Last 40; return }
  [Drag]::Place($h, 1000, 640)
  Shot "$name-$buffer-library"
  Measure-Drag "$label, library" $h
  if (-not $buffer) {
    [Drag]::Place($h, 1000, 640)
    [Drag]::Click($h, 100, 190)
    Start-Sleep 25
    Shot "$name-$buffer-editor"
    Measure-Drag "$label, third tab" $h
  }
  Get-Process Replayo -EA 0 | % { $_.CloseMainWindow() | Out-Null }; Start-Sleep 5
  Get-Process Replayo -EA 0 | Stop-Process -Force
  Get-Content "$data\logs\replayo.log" -EA 0 | Select-String "Window drawn by|did not react|graphics mode|Showing|closed" | Select-Object -Last 14
}
Remove-Item Env:REPLAYO_NO_GATE -EA 0
Try-Copy "gate" $New $false
$log = (Get-ChildItem $New -Recurse -Filter replayo.log | Select-Object -First 1).FullName
Copy-Item $log gate.log
$env:REPLAYO_NO_GATE = "1"
Try-Copy "nogate" $New $false
Copy-Item $log nogate.log
Remove-Item Env:REPLAYO_NO_GATE
Try-Copy "gate" $New $true
foreach ($f in "gate.log", "nogate.log") {
  "=== $f"
  $l = Get-Content $f | Select-String "PASS|Showing"
  "passes: $($l.Count)"
  $e = ($l | Select-String "Showing Editor" | Select-Object -Last 1).LineNumber
  $at = [Array]::FindIndex([string[]]$l, [Predicate[string]]{ param($x) $x -match "Showing Editor" })
  "--- before the editor"; $l[[Math]::Max(0, $at - 90)..($at)] | % { $_.Line.Substring(0, [Math]::Min(420, $_.Line.Length)) }
  "--- end"; $l | Select-Object -Last 70 | % { $_.Line.Substring(0, [Math]::Min(420, $_.Line.Length)) }
}
exit 0
