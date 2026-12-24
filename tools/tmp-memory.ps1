Add-Type -AssemblyName System.Windows.Forms, System.Drawing
Add-Type -TypeDefinition @'
using System; using System.Collections.Generic; using System.Linq; using System.Runtime.InteropServices; using System.Text;
public static class W {
  [DllImport("user32.dll")] public static extern void keybd_event(byte k, byte s, uint f, UIntPtr e);
  [DllImport("user32.dll")] public static extern bool SetCursorPos(int x, int y);
  [DllImport("user32.dll")] public static extern void mouse_event(uint f, int x, int y, int d, UIntPtr e);
  [DllImport("user32.dll")] public static extern bool MoveWindow(IntPtr h, int x, int y, int w, int t, bool r);
  [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr h);
  [DllImport("user32.dll")] public static extern bool ShowWindow(IntPtr h, int c);
  [DllImport("user32.dll")] public static extern bool SetProcessDPIAware();
  public static void Key(byte k){ keybd_event(k,0,0,UIntPtr.Zero); System.Threading.Thread.Sleep(40); keybd_event(k,0,2,UIntPtr.Zero); }
  public static void Click(int x,int y){ SetCursorPos(x,y); System.Threading.Thread.Sleep(250); mouse_event(2,0,0,0,UIntPtr.Zero); System.Threading.Thread.Sleep(80); mouse_event(4,0,0,0,UIntPtr.Zero); System.Threading.Thread.Sleep(250);}
  public static void Wheel(int x,int y,int n){ SetCursorPos(x,y); for(int i=0;i<Math.Abs(n);i++){ mouse_event(0x800,0,0,n>0?120:-120,UIntPtr.Zero); System.Threading.Thread.Sleep(120);} }
}
public static class Mem {
  [StructLayout(LayoutKind.Sequential)] struct MBI { public IntPtr Base; public IntPtr AllocBase; public uint AllocProtect; public ushort Part; public ushort pad; public UIntPtr Size; public uint State; public uint Protect; public uint Type; public uint pad2; }
  [StructLayout(LayoutKind.Sequential)] struct WSX { public IntPtr Addr; public UIntPtr Attr; }
  [DllImport("kernel32.dll")] static extern IntPtr OpenProcess(uint a, bool i, int pid);
  [DllImport("kernel32.dll")] static extern UIntPtr VirtualQueryEx(IntPtr p, IntPtr a, out MBI m, UIntPtr l);
  [DllImport("psapi.dll")] static extern bool QueryWorkingSetEx(IntPtr p, [In,Out] WSX[] b, int cb);
  [DllImport("psapi.dll", CharSet=CharSet.Unicode)] static extern uint GetMappedFileNameW(IntPtr p, IntPtr a, StringBuilder s, uint n);
  class Alloc { public long Commit; public long Res; public uint Type; public string Name; }
  public static string Report(int pid, int top) {
    IntPtr h = OpenProcess(0x0410, false, pid); var all = new Dictionary<long, Alloc>(); long a = 0; MBI m;
    while (VirtualQueryEx(h, (IntPtr)a, out m, (UIntPtr)(ulong)Marshal.SizeOf(typeof(MBI))) != UIntPtr.Zero) {
      long size = (long)(ulong)m.Size;
      if (m.State == 0x1000) {
        Alloc e; if (!all.TryGetValue((long)m.AllocBase, out e)) { e = new Alloc{Type=m.Type}; all[(long)m.AllocBase]=e; if (m.Type!=0x20000){ var s=new StringBuilder(600); GetMappedFileNameW(h,m.Base,s,600); e.Name=s.ToString(); } }
        e.Commit += size; int n=(int)(size/4096);
        for (int o=0;o<n;o+=65536){ int c=Math.Min(65536,n-o); var b=new WSX[c]; for(int i=0;i<c;i++) b[i].Addr=(IntPtr)((long)m.Base+(long)(o+i)*4096); if(QueryWorkingSetEx(h,b,c*Marshal.SizeOf(typeof(WSX)))) for(int i=0;i<c;i++) if(((ulong)b[i].Attr&1)==1) e.Res+=4096; }
      }
      a = (long)m.Base + size; if (a <= 0) break;
    }
    var o2 = new StringBuilder(); Func<long,string> mb = v => (v/1048576.0).ToString("0.0");
    foreach (var t in new uint[]{0x20000,0x40000,0x1000000}) { var l=all.Values.Where(v=>v.Type==t).ToList(); o2.AppendLine("  "+(t==0x20000?"private":t==0x40000?"mapped ":"image  ")+" commit "+mb(l.Sum(v=>v.Commit))+" MB, resident "+mb(l.Sum(v=>v.Res))+" MB, "+l.Count+" allocations"); }
    var pr=all.Values.Where(v=>v.Type==0x20000).OrderByDescending(v=>v.Commit).ToList();
    o2.AppendLine("  largest private (commit/resident): " + string.Join(", ", pr.Take(top).Select(v=>mb(v.Commit)+"/"+mb(v.Res))));
    foreach (var lim in new[]{ new long[]{32<<20,1L<<40}, new long[]{8<<20,32<<20}, new long[]{4<<20,8<<20}, new long[]{1<<20,4<<20}, new long[]{0,1<<20} }) { var l=pr.Where(v=>v.Commit>=lim[0]&&v.Commit<lim[1]).ToList(); o2.AppendLine("  private "+mb(lim[0])+"+ MB each: "+l.Count+" with "+mb(l.Sum(v=>v.Commit))+" MB, resident "+mb(l.Sum(v=>v.Res))); }
    o2.AppendLine("  largest files: " + string.Join(", ", all.Values.Where(v=>v.Type!=0x20000).OrderByDescending(v=>v.Res).Take(12).Select(v=>System.IO.Path.GetFileName(v.Name)+" "+mb(v.Res))));
    return o2.ToString();
  }
}
'@
[W]::SetProcessDPIAware() | Out-Null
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
function Measure-It($what, [switch]$Detail) {
  $p = Get-Process Replayo -EA 0 | Sort-Object WorkingSet64 -Descending | Select-Object -First 1
  if (-not $p) { "RAM | $what | not running"; return }
  $priv = (Get-CimInstance Win32_PerfRawData_PerfProc_Process -Filter "IDProcess=$($p.Id)").WorkingSetPrivate
  "RAM | $what | task manager {0:0} MB | working set {1:0} MB | committed {2:0} MB | threads {3}" -f ($priv/1MB), ($p.WorkingSet64/1MB), ($p.PrivateMemorySize64/1MB), $p.Threads.Count
  if ($Detail) { [Mem]::Report($p.Id, 40) }
}
$data = "C:\r\data"
function Start-App($settings) {
  New-Item -ItemType Directory -Force $data | Out-Null
  $settings | Set-Content "$data\settings.json"
  Start-Process C:\r\Replayo.exe
  Start-Sleep 9
  $script:h = (Get-Process Replayo | ? MainWindowHandle -ne 0 | Select-Object -First 1).MainWindowHandle
  [W]::MoveWindow($h, 0, 0, 1010, 720, $true) | Out-Null; [W]::SetForegroundWindow($h) | Out-Null
  Start-Sleep 2
}
function Stop-App { Get-Process Replayo -EA 0 | % { $_.CloseMainWindow() | Out-Null }; Start-Sleep 5; Get-Process Replayo -EA 0 | Stop-Process -Force; Start-Sleep 1 }
$off = '{"theme":"dark","updates":{"autoUpdate":false},"capture":{"autoStartReplayBuffer":false}}'
$on = '{"theme":"dark","updates":{"autoUpdate":false}}'
"screen: " + [System.Windows.Forms.SystemInformation]::VirtualScreen
"--- buffer off, no clips"
Start-App $off; Start-Sleep 10
Measure-It "window only" -Detail
Shot "empty"
Stop-App
"--- buffer on"
Start-App $on; Start-Sleep 5
Measure-It "buffering, 15 s"
Start-Sleep 35
Measure-It "buffering, full" -Detail
[W]::Key(0x77); Start-Sleep 10
Measure-It "after a clip" -Detail
Shot "clip"
Stop-App
"--- 4K"
$4k = '{"theme":"dark","updates":{"autoUpdate":false},"capture":{"resolution":"uhd4k","videoBitrateMbps":60}}'
Start-App $4k; Start-Sleep 5
Measure-It "4K buffering, 15 s"
Start-Sleep 40
Measure-It "4K buffering, full" -Detail
[W]::Key(0x77); Start-Sleep 3
Measure-It "4K, 3 s after a clip"
Start-Sleep 12
Measure-It "4K, 15 s after a clip" -Detail
Stop-App
Get-Content "$data\logs\replayo.log" -EA 0 | Select-Object -Last 60
"--- 30 clips"
$clips = "$data\clips"
$one = Get-ChildItem $clips -Directory | Sort-Object CreationTime | Select-Object -First 1
"clip: " + ((Get-ChildItem $one.FullName | % { "$($_.Name) $($_.Length)" }) -join ", ")
1..29 | % {
  $to = "$clips\copy$_"; Copy-Item $one.FullName $to -Recurse
  $j = (Get-Content "$to\clip.json" -Raw).Replace($one.Name, "copy$_") | ConvertFrom-Json
  $j.id = "copy$_"; $j | ConvertTo-Json -Depth 20 | Set-Content "$to\clip.json"
}
Start-App $off; Start-Sleep 10
Measure-It "library of 30 clips" -Detail
[W]::Wheel(600, 450, -40); Start-Sleep 6
Measure-It "library scrolled through" -Detail
Shot "library"
"--- editor"
[W]::Click(110, 202); Start-Sleep 25
Measure-It "editor, empty"
Shot "editor0"
[W]::Click(110, 124); Start-Sleep 2; [W]::Wheel(600, 450, 60); Start-Sleep 2
[W]::SetCursorPos(400, 300) | Out-Null; Start-Sleep 1
Shot "hover"
Stop-App
"--- log"
Get-Content "$data\logs\replayo.1.log" -EA 0 | Select-Object -Last 60
Get-Content "$data\logs\replayo.log" -EA 0 | Select-Object -Last 120
exit 0
