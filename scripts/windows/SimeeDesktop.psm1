# Win32 and UI Automation helpers for driving the live simee desktop window on Windows (#2071):
# find a process's top-level window, bring it forward, screenshot it, dump its UI Automation tree,
# send keys with SendInput, maximize, restore, resize and close it. desktop-smoke.ps1 uses them;
# window-shot.ps1 and uia-tree.ps1 are the same pieces on their own, for a window started by hand.
#
#   Import-Module scripts\windows\SimeeDesktop.psm1
#   $w = Wait-AppWindow -ProcessId 1234 -Seconds 30
#   Save-WindowShot -Hwnd $w.Hwnd -Path shot.png
#   Get-UiaTree -Hwnd $w.Hwnd | Format-UiaTree
#
# Windows only. PowerShell 7 (pwsh) or Windows PowerShell 5.1: both load UIAutomationClient.
$ErrorActionPreference = 'Stop'

Add-Type -AssemblyName UIAutomationClient
Add-Type -AssemblyName UIAutomationTypes
Add-Type -AssemblyName System.Drawing

if (-not ('SimeeSmoke.Native' -as [type])) {
  Add-Type -TypeDefinition @'
using System;
using System.Collections.Generic;
using System.Runtime.InteropServices;
using System.Text;

namespace SimeeSmoke {
  [StructLayout(LayoutKind.Sequential)]
  public struct RECT {
    public int Left, Top, Right, Bottom;
    public int Width { get { return Right - Left; } }
    public int Height { get { return Bottom - Top; } }
    public override string ToString() { return string.Format("{0},{1} {2}x{3}", Left, Top, Width, Height); }
  }

  [StructLayout(LayoutKind.Sequential)]
  public struct KEYBDINPUT { public ushort wVk; public ushort wScan; public uint dwFlags; public uint time; public IntPtr dwExtraInfo; }
  [StructLayout(LayoutKind.Sequential)]
  public struct MOUSEINPUT { public int dx; public int dy; public uint mouseData; public uint dwFlags; public uint time; public IntPtr dwExtraInfo; }
  // The union is as large as its largest member, MOUSEINPUT, so INPUT is 40 bytes on x64.
  [StructLayout(LayoutKind.Explicit)]
  public struct InputUnion { [FieldOffset(0)] public MOUSEINPUT mi; [FieldOffset(0)] public KEYBDINPUT ki; }
  [StructLayout(LayoutKind.Sequential)]
  public struct INPUT { public uint type; public InputUnion u; }

  public static class Native {
    public delegate bool EnumWindowsProc(IntPtr hWnd, IntPtr lParam);
    [DllImport("user32.dll")] public static extern bool EnumWindows(EnumWindowsProc cb, IntPtr lParam);
    [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr hWnd, out uint processId);
    [DllImport("user32.dll")] public static extern bool IsWindow(IntPtr hWnd);
    [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr hWnd);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern int GetWindowText(IntPtr hWnd, StringBuilder s, int n);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern int GetClassName(IntPtr hWnd, StringBuilder s, int n);
    [DllImport("user32.dll")] public static extern IntPtr GetWindow(IntPtr hWnd, uint cmd);
    [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr hWnd, out RECT r);
    [DllImport("dwmapi.dll")] public static extern int DwmGetWindowAttribute(IntPtr hWnd, int attr, out RECT r, int size);
    [DllImport("user32.dll")] public static extern bool ShowWindow(IntPtr hWnd, int cmd);
    [DllImport("user32.dll")] public static extern bool IsZoomed(IntPtr hWnd);
    [DllImport("user32.dll")] public static extern bool IsIconic(IntPtr hWnd);
    [DllImport("user32.dll", SetLastError = true)] public static extern bool SetWindowPos(IntPtr hWnd, IntPtr after, int x, int y, int cx, int cy, uint flags);
    [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr hWnd);
    [DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow();
    [DllImport("user32.dll")] public static extern bool BringWindowToTop(IntPtr hWnd);
    [DllImport("user32.dll")] public static extern bool AttachThreadInput(uint idAttach, uint idAttachTo, bool attach);
    [DllImport("kernel32.dll")] public static extern uint GetCurrentThreadId();
    [DllImport("user32.dll", SetLastError = true)] public static extern bool PostMessage(IntPtr hWnd, uint msg, IntPtr w, IntPtr l);
    [DllImport("user32.dll")] public static extern bool PrintWindow(IntPtr hWnd, IntPtr hdc, uint flags);
    [DllImport("user32.dll", SetLastError = true)] public static extern uint SendInput(uint n, INPUT[] inputs, int size);
    [DllImport("user32.dll")] public static extern uint MapVirtualKey(uint code, uint mapType);
    [DllImport("user32.dll")] public static extern bool SetProcessDpiAwarenessContext(IntPtr value);
    [DllImport("user32.dll")] public static extern uint GetDpiForWindow(IntPtr hWnd);
    [DllImport("user32.dll")] public static extern int GetSystemMetrics(int index);

    public static string Text(IntPtr hWnd) { var s = new StringBuilder(512); GetWindowText(hWnd, s, s.Capacity); return s.ToString(); }
    public static string Class(IntPtr hWnd) { var s = new StringBuilder(256); GetClassName(hWnd, s, s.Capacity); return s.ToString(); }

    // Visible, unowned top-level windows of a process (GW_OWNER = 4).
    public static IntPtr[] TopLevel(uint processId) {
      var found = new List<IntPtr>();
      EnumWindows((h, l) => {
        uint p; GetWindowThreadProcessId(h, out p);
        if (p == processId && IsWindowVisible(h) && GetWindow(h, 4) == IntPtr.Zero) found.Add(h);
        return true;
      }, IntPtr.Zero);
      return found.ToArray();
    }

    // The window's visible bounds (DWMWA_EXTENDED_FRAME_BOUNDS = 9, without the invisible resize
    // borders), else GetWindowRect's.
    public static RECT Bounds(IntPtr hWnd) {
      RECT r;
      if (DwmGetWindowAttribute(hWnd, 9, out r, Marshal.SizeOf(typeof(RECT))) == 0 && r.Width > 0) return r;
      GetWindowRect(hWnd, out r);
      return r;
    }

    public static RECT Outer(IntPtr hWnd) { RECT r; GetWindowRect(hWnd, out r); return r; }

    // Brings a window forward. SetForegroundWindow is refused to a process that isn't in front,
    // so the call is made with this thread's input attached to the foreground window's thread.
    public static bool Front(IntPtr hWnd) {
      if (GetForegroundWindow() == hWnd) return true;
      uint ignored;
      IntPtr fg = GetForegroundWindow();
      uint fgThread = fg == IntPtr.Zero ? 0 : GetWindowThreadProcessId(fg, out ignored);
      uint me = GetCurrentThreadId();
      bool attached = fgThread != 0 && fgThread != me && AttachThreadInput(me, fgThread, true);
      try {
        if (IsIconic(hWnd)) ShowWindow(hWnd, 9);
        BringWindowToTop(hWnd);
        SetForegroundWindow(hWnd);
      } finally {
        if (attached) AttachThreadInput(me, fgThread, false);
      }
      return GetForegroundWindow() == hWnd;
    }

    static INPUT Key(ushort vk, bool up) {
      var i = new INPUT();
      i.type = 1; // INPUT_KEYBOARD
      i.u.ki.wVk = vk;
      i.u.ki.wScan = (ushort)MapVirtualKey(vk, 0);
      i.u.ki.dwFlags = up ? 2u : 0u; // KEYEVENTF_KEYUP
      return i;
    }

    // Presses the keys in order and releases them in reverse: { 0x12 } is Alt alone,
    // { 0x12, 0x56 } is Alt+V. Returns an error string, or null when every event was queued.
    public static string Chord(ushort[] vks) {
      var events = new List<INPUT>();
      foreach (var vk in vks) events.Add(Key(vk, false));
      for (int i = vks.Length - 1; i >= 0; i--) events.Add(Key(vks[i], true));
      var arr = events.ToArray();
      uint sent = SendInput((uint)arr.Length, arr, Marshal.SizeOf(typeof(INPUT)));
      if (sent != arr.Length) {
        return string.Format("SendInput queued {0} of {1} events (error {2}; INPUT is {3} bytes)",
          sent, arr.Length, Marshal.GetLastWin32Error(), Marshal.SizeOf(typeof(INPUT)));
      }
      return null;
    }
  }
}
'@
}

# Physical pixels everywhere: window rects, screen copies and UIA rectangles then agree whatever the
# display scale. -4 is DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2; it fails harmlessly when the
# process already chose (a second import).
[void][SimeeSmoke.Native]::SetProcessDpiAwarenessContext([IntPtr]::new(-4))

$script:VK = @{ Alt = 0x12; F10 = 0x79; Escape = 0x1B; V = 0x56 }

function Wait-Until {
  # Calls $Condition every $StepMs until it returns something truthy or $Seconds pass; returns the
  # last result ($null or falsy on a timeout).
  param([Parameter(Mandatory)][scriptblock]$Condition, [double]$Seconds = 5, [int]$StepMs = 250)
  $deadline = [DateTime]::UtcNow.AddSeconds($Seconds)
  do {
    $r = & $Condition
    if ($r) { return $r }
    Start-Sleep -Milliseconds $StepMs
  } while ([DateTime]::UtcNow -lt $deadline)
  return $r
}

function Get-WindowInfo {
  param([Parameter(Mandatory)][IntPtr]$Hwnd)
  $b = [SimeeSmoke.Native]::Bounds($Hwnd)
  [pscustomobject]@{
    Hwnd    = $Hwnd
    Handle  = ('0x{0:X}' -f $Hwnd.ToInt64())
    Title   = [SimeeSmoke.Native]::Text($Hwnd)
    Class   = [SimeeSmoke.Native]::Class($Hwnd)
    Bounds  = $b
    Outer   = [SimeeSmoke.Native]::Outer($Hwnd)
    Dpi     = [SimeeSmoke.Native]::GetDpiForWindow($Hwnd)
    Zoomed  = [SimeeSmoke.Native]::IsZoomed($Hwnd)
    Iconic  = [SimeeSmoke.Native]::IsIconic($Hwnd)
    Visible = [SimeeSmoke.Native]::IsWindowVisible($Hwnd)
  }
}

function Find-AppWindow {
  # The process's largest visible top-level window with a title; nothing when it has none. The
  # window code's 16x16 event-target helper exists before the app's own window does, and a launch
  # that took it smoke-tested the helper: winit's had no title, Rune's has one, so its class says it.
  param([Parameter(Mandatory)][int]$ProcessId)
  $best = $null
  foreach ($info in @(Get-AppWindows -ProcessId $ProcessId)) {
    if ($info.Bounds.Width -le 0 -or $info.Bounds.Height -le 0 -or [string]::IsNullOrEmpty($info.Title)) { continue }
    if ($info.Class -like '*Thread Event Target') { continue }
    if (-not $best -or ($info.Bounds.Width * $info.Bounds.Height) -gt ($best.Bounds.Width * $best.Bounds.Height)) { $best = $info }
  }
  if ($best) { return $best }
}

function Get-AppWindows {
  # Every visible, unowned top-level window of the process (popup menus included), for diagnostics.
  param([Parameter(Mandatory)][int]$ProcessId)
  foreach ($h in [SimeeSmoke.Native]::TopLevel([uint32]$ProcessId)) { Get-WindowInfo -Hwnd $h }
}

function Wait-AppWindow {
  param([Parameter(Mandatory)][int]$ProcessId, [double]$Seconds = 60, [System.Diagnostics.Process]$Process)
  # Stops waiting at once when $Process has exited: no window will come, so the caller gets $null
  # now, with the exit code written to the host, not after $Seconds.
  $deadline = [DateTime]::UtcNow.AddSeconds($Seconds)
  do {
    if ($Process -and $Process.HasExited) {
      Write-Host "the app (pid $ProcessId) exited with code $($Process.ExitCode) before showing a window"
      return $null
    }
    $w = Find-AppWindow -ProcessId $ProcessId
    if ($w) { return $w }
    Start-Sleep -Milliseconds 500
  } while ([DateTime]::UtcNow -lt $deadline)
  return $null
}

function Get-ScreenInfo {
  # SM_CXSCREEN, SM_CYSCREEN, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN.
  $n = [SimeeSmoke.Native]
  "primary $($n::GetSystemMetrics(0))x$($n::GetSystemMetrics(1)), virtual $($n::GetSystemMetrics(78))x$($n::GetSystemMetrics(79))"
}

function Show-AppWindow {
  # Brings the window forward; returns whether it is the foreground window afterwards.
  param([Parameter(Mandatory)][IntPtr]$Hwnd)
  if ([SimeeSmoke.Native]::Front($Hwnd)) { return $true }
  # UI Automation's SetFocus goes through another path that a runner's session sometimes allows.
  try { [System.Windows.Automation.AutomationElement]::FromHandle($Hwnd).SetFocus() } catch { Write-Verbose "SetFocus: $_" }
  Start-Sleep -Milliseconds 200
  return ([SimeeSmoke.Native]::GetForegroundWindow() -eq $Hwnd)
}

function Get-ForegroundDescription {
  $fg = [SimeeSmoke.Native]::GetForegroundWindow()
  if ($fg -eq [IntPtr]::Zero) { return 'none' }
  $owner = [uint32]0
  [void][SimeeSmoke.Native]::GetWindowThreadProcessId($fg, [ref]$owner)
  $name = '?'
  try { $name = (Get-Process -Id $owner -ErrorAction Stop).ProcessName } catch { Write-Verbose "no process $owner" }
  ('0x{0:X} "{1}" (pid {2}, {3})' -f $fg.ToInt64(), [SimeeSmoke.Native]::Text($fg), $owner, $name)
}

function Save-WindowShot {
  # Writes the window's on-screen pixels to $Path (a copy of the screen under its bounds, which is
  # what a person sees, GPU-drawn content included), and with -PrintWindow a second copy through
  # PrintWindow(PW_RENDERFULLCONTENT) beside it, which also works for a window partly off screen.
  # Returns a short description; never throws (a missing screenshot is not a failure).
  param([Parameter(Mandatory)][IntPtr]$Hwnd, [Parameter(Mandatory)][string]$Path, [switch]$PrintWindow)
  $notes = @()
  try {
    $b = [SimeeSmoke.Native]::Bounds($Hwnd)
    if ($b.Width -le 0 -or $b.Height -le 0) { return "no shot: window bounds $b" }
    $bmp = [System.Drawing.Bitmap]::new($b.Width, $b.Height)
    try {
      $g = [System.Drawing.Graphics]::FromImage($bmp)
      try { $g.CopyFromScreen($b.Left, $b.Top, 0, 0, $bmp.Size) } finally { $g.Dispose() }
      $bmp.Save($Path, [System.Drawing.Imaging.ImageFormat]::Png)
    } finally { $bmp.Dispose() }
    $notes += "$([System.IO.Path]::GetFileName($Path)) $($b.Width)x$($b.Height) at $($b.Left),$($b.Top)"
  } catch { $notes += "screen copy failed: $($_.Exception.Message)" }
  if ($PrintWindow) {
    $pw = [System.IO.Path]::ChangeExtension($Path, $null).TrimEnd('.') + '-printwindow.png'
    try {
      $o = [SimeeSmoke.Native]::Outer($Hwnd)
      $bmp = [System.Drawing.Bitmap]::new([Math]::Max(1, $o.Width), [Math]::Max(1, $o.Height))
      try {
        $g = [System.Drawing.Graphics]::FromImage($bmp)
        $ok = $false
        try {
          $hdc = $g.GetHdc()
          try { $ok = [SimeeSmoke.Native]::PrintWindow($Hwnd, $hdc, 2) } finally { $g.ReleaseHdc($hdc) }
        } finally { $g.Dispose() }
        $bmp.Save($pw, [System.Drawing.Imaging.ImageFormat]::Png)
        $notes += "$([System.IO.Path]::GetFileName($pw)) (PrintWindow returned $ok)"
      } finally { $bmp.Dispose() }
    } catch { $notes += "PrintWindow failed: $($_.Exception.Message)" }
  }
  return ($notes -join '; ')
}

function Get-UiaNodeInfo {
  param($Element, [int]$Depth)
  $get = { param($f) try { & $f } catch { $null } }
  $c = $Element.Current
  $type = & $get { $c.ControlType.ProgrammaticName }
  if ($type) { $type = $type -replace '^ControlType\.', '' }
  $rect = & $get { $c.BoundingRectangle }
  [pscustomobject]@{
    Depth        = $Depth
    Type         = [string]$type
    Name         = [string](& $get { $c.Name })
    AutomationId = [string](& $get { $c.AutomationId })
    Class        = [string](& $get { $c.ClassName })
    Framework    = [string](& $get { $c.FrameworkId })
    Focus        = [bool](& $get { $c.HasKeyboardFocus })
    Enabled      = [bool](& $get { $c.IsEnabled })
    Offscreen    = [bool](& $get { $c.IsOffscreen })
    Rect         = if ($rect -and -not $rect.IsEmpty) { '{0:0},{1:0} {2:0}x{3:0}' -f $rect.X, $rect.Y, $rect.Width, $rect.Height } else { '' }
    Element      = $Element
  }
}

function Get-UiaTree {
  # The window's UI Automation tree in the raw view (every element, the app's own AccessKit
  # nodes included), depth first, as objects: Depth, Type, Name, AutomationId, Class, Focus, Rect.
  param([Parameter(Mandatory)][IntPtr]$Hwnd, [int]$MaxDepth = 30, [int]$MaxNodes = 5000)
  $root = [System.Windows.Automation.AutomationElement]::FromHandle($Hwnd)
  $walker = [System.Windows.Automation.TreeWalker]::RawViewWalker
  $out = [System.Collections.Generic.List[object]]::new()
  $stack = [System.Collections.Generic.Stack[object]]::new()
  $stack.Push([pscustomobject]@{ E = $root; D = 0 })
  while ($stack.Count -gt 0 -and $out.Count -lt $MaxNodes) {
    $top = $stack.Pop()
    try { $out.Add((Get-UiaNodeInfo -Element $top.E -Depth $top.D)) } catch { continue }
    if ($top.D -ge $MaxDepth) { continue }
    $kids = [System.Collections.Generic.List[object]]::new()
    try {
      $child = $walker.GetFirstChild($top.E)
      while ($null -ne $child -and $kids.Count -lt $MaxNodes) {
        $kids.Add($child)
        $child = $walker.GetNextSibling($child)
      }
    } catch { Write-Verbose "walking children at depth $($top.D): $_" }
    for ($i = $kids.Count - 1; $i -ge 0; $i--) { $stack.Push([pscustomobject]@{ E = $kids[$i]; D = $top.D + 1 }) }
  }
  return $out.ToArray()
}

function Format-UiaTree {
  # One line a node: indent, type, "name", #automation id, [class], {rect}, *focused*.
  param([Parameter(ValueFromPipeline)]$Node)
  process {
    if ($null -eq $Node) { return }
    $line = ('  ' * $Node.Depth) + $Node.Type
    if ($Node.Name) { $line += ' "' + ($Node.Name -replace '\r?\n', ' ') + '"' }
    if ($Node.AutomationId) { $line += ' #' + $Node.AutomationId }
    if ($Node.Class) { $line += ' [' + $Node.Class + ']' }
    if ($Node.Rect) { $line += ' {' + $Node.Rect + '}' }
    if ($Node.Focus) { $line += ' *focused*' }
    if (-not $Node.Enabled) { $line += ' (disabled)' }
    $line
  }
}

function Get-UiaFocus {
  # The element with keyboard focus, then its ancestors, as node objects (Get-UiaNodeInfo); nothing
  # when UI Automation has no focused element. (A bare `return`: `return $null` would make
  # `@(Get-UiaFocus)` an array of one $null.)
  try { $f = [System.Windows.Automation.AutomationElement]::FocusedElement } catch { return }
  if ($null -eq $f) { return }
  $walker = [System.Windows.Automation.TreeWalker]::RawViewWalker
  $chain = @()
  $e = $f
  for ($i = 0; $i -lt 12 -and $null -ne $e; $i++) {
    try { $chain += (Get-UiaNodeInfo -Element $e -Depth $i) } catch { break }
    try { $e = $walker.GetParent($e) } catch { break }
  }
  return $chain
}

function Send-KeyChord {
  # SendInput: -Keys Alt | F10 | Escape | Alt,V. Throws with the reason when Windows refused it.
  param([Parameter(Mandatory)][string[]]$Keys)
  $vks = [uint16[]]@($Keys | ForEach-Object {
      if (-not $script:VK.ContainsKey($_)) { throw "unknown key '$_' (known: $($script:VK.Keys -join ', '))" }
      [uint16]$script:VK[$_]
    })
  $err = [SimeeSmoke.Native]::Chord($vks)
  if ($err) { throw $err }
}

function Set-WindowState {
  # ShowWindow: Maximize (SW_MAXIMIZE 3), Restore (SW_RESTORE 9), Minimize (SW_MINIMIZE 6).
  param([Parameter(Mandatory)][IntPtr]$Hwnd, [Parameter(Mandatory)][ValidateSet('Maximize', 'Restore', 'Minimize')][string]$State)
  $cmd = @{ Maximize = 3; Restore = 9; Minimize = 6 }[$State]
  [void][SimeeSmoke.Native]::ShowWindow($Hwnd, $cmd)
}

function Set-WindowBounds {
  # SetWindowPos with the outer rect (invisible borders included), no z-order change, not activated.
  param([Parameter(Mandatory)][IntPtr]$Hwnd, [int]$X, [int]$Y, [int]$Width, [int]$Height)
  if (-not [SimeeSmoke.Native]::SetWindowPos($Hwnd, [IntPtr]::Zero, $X, $Y, $Width, $Height, 0x0014)) {
    throw "SetWindowPos failed (error $([System.Runtime.InteropServices.Marshal]::GetLastWin32Error()))"
  }
}

function Close-AppWindow {
  # Posts WM_CLOSE (0x0010), what the caption's close button and Alt+F4 lead to.
  param([Parameter(Mandatory)][IntPtr]$Hwnd)
  if (-not [SimeeSmoke.Native]::PostMessage($Hwnd, 0x0010, [IntPtr]::Zero, [IntPtr]::Zero)) {
    throw "PostMessage(WM_CLOSE) failed (error $([System.Runtime.InteropServices.Marshal]::GetLastWin32Error()))"
  }
}
