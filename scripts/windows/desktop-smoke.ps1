# Launches the real simee desktop window on Windows and checks what it does there (#2071): it finds
# the window by process id, screenshots it, dumps its UI Automation tree and asserts a title, the
# caption buttons and named elements, sends Alt, F10, Alt+V and Escape with SendInput and checks the
# menu bar through UI Automation, maximizes, restores and resizes it with a screenshot each, then
# sends WM_CLOSE and expects exit code 0. CI's `windows-desktop-smoke` workflow runs it on
# windows-latest; it runs the same by hand on any Windows machine:
#
#   cd desktop; cargo build --profile ci
#   ..\scripts\windows\desktop-smoke.ps1 -Bin target\ci\simee-desktop.exe -Out smoke
#
# Everything goes to -Out: screenshots (*.png), UI Automation trees (uia-*.txt), the app's stdout
# and stderr, this script's transcript (driver.log), results.json and summary.md. It exits 1 when an
# assertion fails, never over what a screenshot shows: screenshots are evidence, not references.
#
# The app runs with a private state folder, settings file and AVD home under -Out, so it shows no
# devices and never reads the user's own state.
#
# The menu bar (#2018, #2068) is part of the window. -RequireMenuBar (the workflow passes it) makes
# a window without the bar a failure; without the switch, a tree with no bar only reports, so a
# local run against an older build still sends the keys and records the trees.
param(
  # The desktop binary to launch (desktop\target\ci\simee-desktop.exe).
  [string]$Bin,
  # Where the artifacts go; created if missing.
  [string]$Out = 'desktop-smoke',
  # Drive an already-running window instead of launching one. It is never killed, and the close
  # step is skipped unless -CloseAttached.
  [int]$AttachProcessId = 0,
  [switch]$CloseAttached,
  # Extra arguments for the app (for example '--scene', 'demo').
  [string[]]$AppArgs = @(),
  [double]$LaunchSeconds = 180,
  [double]$TreeSeconds = 60,
  [double]$CloseSeconds = 20,
  [switch]$RequireMenuBar
)
$ErrorActionPreference = 'Stop'
Import-Module (Join-Path $PSScriptRoot 'SimeeDesktop.psm1') -Force

$Out = [System.IO.Path]::GetFullPath($Out)
New-Item -ItemType Directory -Force -Path $Out | Out-Null
$transcribing = $false
try { Start-Transcript -Path (Join-Path $Out 'driver.log') -Force | Out-Null; $transcribing = $true } catch { Write-Host "no transcript: $_" }

$results = [System.Collections.Generic.List[object]]::new()
$MenuTitles = @('File', 'View', 'Device', 'Help', 'Menu')

function Add-Result {
  param([string]$Step, [string]$Check, [string]$Status, [string]$Detail)
  $results.Add([pscustomobject]@{ Step = $Step; Check = $Check; Status = $Status; Detail = $Detail })
  # A workflow command is one line, and '%' starts an escape in it.
  $line = ("${Check} - ${Detail}" -replace '%', '%25') -replace '\r?\n', ' '
  switch ($Status) {
    'fail' { Write-Host "::error title=desktop smoke ${Step}::${line}" }
    'report' { Write-Host "::warning title=desktop smoke ${Step}::${line}" }
    default { Write-Host "[pass] ${Step} / ${Check}: ${Detail}" }
  }
}

function Assert-That {
  # Records a check: pass when $Ok, else fail, or only a report with -ReportOnly.
  param([string]$Step, [string]$Check, [bool]$Ok, [string]$Detail, [switch]$ReportOnly)
  $status = if ($Ok) { 'pass' } elseif ($ReportOnly) { 'report' } else { 'fail' }
  Add-Result -Step $Step -Check $Check -Status $status -Detail $Detail
  return $Ok
}

function Write-Section([string]$Title) { Write-Host ''; Write-Host "=== $Title ===" }

function Save-Shot([string]$Name, [switch]$PrintWindow) {
  $d = Save-WindowShot -Hwnd $script:hwnd -Path (Join-Path $Out "$Name.png") -PrintWindow:$PrintWindow
  Write-Host "shot: $d"
}

function Save-Tree([string]$Name) {
  # Dumps the tree to uia-<name>.txt and returns its nodes.
  $nodes = @()
  try { $nodes = @(Get-UiaTree -Hwnd $script:hwnd) } catch { Write-Host "UIA tree failed: $($_.Exception.Message)" }
  $path = Join-Path $Out "uia-$Name.txt"
  @($nodes | Format-UiaTree) | Set-Content -Path $path -Encoding utf8
  Write-Host "tree: uia-$Name.txt ($($nodes.Count) elements)"
  return $nodes
}

function Test-IsMenuBar($Node) { $Node.Type -eq 'MenuBar' -or $Node.Name -eq 'Menu bar' }

function Get-FocusState {
  # Where keyboard focus is: InBar when it is on a menu bar title or inside the bar.
  $chain = @(Get-UiaFocus)
  if ($chain.Count -eq 0) { return [pscustomobject]@{ InBar = $false; Text = 'no focused element' } }
  $inBar = (@($chain | Where-Object { Test-IsMenuBar $_ }).Count -gt 0) -or
  ($chain[0].Type -eq 'MenuItem' -and $MenuTitles -contains $chain[0].Name)
  $text = (@($chain | Select-Object -First 6 | ForEach-Object { '{0} "{1}"' -f $_.Type, $_.Name }) -join ' < ')
  [pscustomobject]@{ InBar = $inBar; Text = $text }
}

function Get-OpenMenu($Nodes) {
  # The open dropdown: a Menu element, or the View menu's Full Screen item.
  @($Nodes | Where-Object { $_.Type -eq 'Menu' -or ($_.Type -eq 'MenuItem' -and $_.Name -like 'Full Screen*') })
}

function Write-Diagnostics([string]$Why) {
  Write-Host "--- diagnostics ($Why) ---"
  Write-Host "foreground: $(Get-ForegroundDescription)"
  Write-Host "focus: $((Get-FocusState).Text)"
  if ($script:procId) {
    foreach ($w in @(Get-AppWindows -ProcessId $script:procId)) {
      Write-Host ("window {0} [{1}] `"{2}`" bounds {3} zoomed={4}" -f $w.Handle, $w.Class, $w.Title, $w.Bounds, $w.Zoomed)
    }
  }
}

function Test-Alive([string]$Step) {
  if ($script:proc -and $script:proc.HasExited) {
    Add-Result -Step $Step -Check 'process alive' -Status 'fail' -Detail "the app exited early with code $($script:proc.ExitCode)"
    return $false
  }
  if ($script:hwnd -and -not [SimeeSmoke.Native]::IsWindow($script:hwnd)) {
    Add-Result -Step $Step -Check 'window alive' -Status 'fail' -Detail "window $('0x{0:X}' -f $script:hwnd.ToInt64()) is gone"
    return $false
  }
  return $true
}

function Write-StderrExcerpt([string]$Path) {
  # A panic's message is above its backtrace, so a plain tail can miss it: when the file has
  # `panicked at`, print from 2 lines before the first such line through 40 lines after it.
  if (-not (Test-Path $Path)) { return }
  $lines = @(Get-Content -Path $Path)
  $at = -1
  for ($i = 0; $i -lt $lines.Count; $i++) { if ($lines[$i] -match 'panicked at') { $at = $i; break } }
  if ($at -lt 0) { Write-Tail $Path; return }
  $from = [Math]::Max(0, $at - 2)
  $to = [Math]::Min($lines.Count - 1, $at + 40)
  Write-Host "--- $([System.IO.Path]::GetFileName($Path)) around the panic (lines $($from + 1)-$($to + 1) of $($lines.Count)) ---"
  $lines[$from..$to] | ForEach-Object { Write-Host $_ }
}

function Write-Tail([string]$Path, [int]$Lines = 60) {
  if (Test-Path $Path) {
    Write-Host "--- last $Lines lines of $([System.IO.Path]::GetFileName($Path)) ---"
    Get-Content -Path $Path -Tail $Lines | ForEach-Object { Write-Host $_ }
  }
}

$script:proc = $null
$script:procId = 0
$script:hwnd = [IntPtr]::Zero
$launched = $false
$stdout = Join-Path $Out 'app-stdout.log'
$stderr = Join-Path $Out 'app-stderr.log'

try {
  Write-Section 'host'
  $os = [System.Environment]::OSVersion.VersionString
  Write-Host "os: $os; pwsh $($PSVersionTable.PSVersion); screen: $(Get-ScreenInfo)"
  @("os: $os", "powershell: $($PSVersionTable.PSVersion)", "screen: $(Get-ScreenInfo)") | Set-Content -Path (Join-Path $Out 'host.txt') -Encoding utf8

  # --- 1. launch and find the window by process id ---------------------------------------------
  Write-Section '1. launch and find the window'
  if ($AttachProcessId) {
    $script:procId = $AttachProcessId
    $script:proc = Get-Process -Id $AttachProcessId
  } else {
    if (-not $Bin) { throw 'pass -Bin <path to simee-desktop.exe> (or -AttachProcessId)' }
    $binPath = (Resolve-Path -Path $Bin).Path
    foreach ($d in 'state', 'avd') { New-Item -ItemType Directory -Force -Path (Join-Path $Out $d) | Out-Null }
    $env:SIMEE_STATE_DIR = Join-Path $Out 'state'
    $env:SIMEE_DESKTOP_SETTINGS = Join-Path $Out 'settings.json'
    $env:ANDROID_AVD_HOME = Join-Path $Out 'avd'
    $env:RUST_BACKTRACE = '1'
    $start = @{
      FilePath               = $binPath
      PassThru               = $true
      WorkingDirectory       = $Out
      RedirectStandardOutput = $stdout
      RedirectStandardError  = $stderr
    }
    if ($AppArgs.Count -gt 0) { $start.ArgumentList = $AppArgs }
    Write-Host "launching $binPath $($AppArgs -join ' ')"
    $script:proc = Start-Process @start
    # Reading Handle now keeps the process handle open, so ExitCode is still readable after exit.
    $null = $script:proc.Handle
    $script:procId = $script:proc.Id
    $launched = $true
  }
  $started = [DateTime]::UtcNow
  $win = Wait-AppWindow -ProcessId $script:procId -Seconds $LaunchSeconds -Process $script:proc
  $took = [Math]::Round(([DateTime]::UtcNow - $started).TotalSeconds, 1)
  if (-not $win) {
    $why = if ($script:proc.HasExited) { "the app exited with code $($script:proc.ExitCode) before showing a window" } else { "no visible, titled top-level window after $LaunchSeconds s" }
    Add-Result -Step '1 launch' -Check 'window found by process id' -Status 'fail' -Detail $why
    Write-Diagnostics 'no window'
    throw 'stop'
  }
  $script:hwnd = $win.Hwnd
  Add-Result -Step '1 launch' -Check 'window found by process id' -Status 'pass' -Detail ("pid {0}: window {1} [{2}] `"{3}`" {4} at {5} dpi, after {6} s" -f $script:procId, $win.Handle, $win.Class, $win.Title, $win.Bounds, $win.Dpi, $took)
  ($win | Select-Object Handle, Title, Class, Bounds, Outer, Dpi, Zoomed, Iconic, Visible | Format-List | Out-String) | Set-Content -Path (Join-Path $Out 'window.txt') -Encoding utf8
  # The first frames are drawn by WARP on a runner (no GPU): give the window time to paint.
  Start-Sleep -Seconds 5
  if (-not (Test-Alive '1 launch')) { throw 'stop' }

  # --- 2. screenshot ----------------------------------------------------------------------------
  Write-Section '2. screenshot'
  $front = Show-AppWindow -Hwnd $script:hwnd
  [void](Assert-That -Step '2 screenshot' -Check 'window in front' -Ok $front -Detail "foreground: $(Get-ForegroundDescription)" -ReportOnly)
  Start-Sleep -Milliseconds 500
  Save-Shot '01-launch' -PrintWindow

  # --- 3. the UI Automation tree ----------------------------------------------------------------
  Write-Section '3. UI Automation tree'
  # AccessKit builds the app's tree the first time a client asks, so the first answers can be just
  # the window: ask again until the named elements show.
  $nodes = @()
  # The three caption buttons are named too; they must not count toward the app's own elements.
  $captionNames = @('Minimize', 'Maximize', 'Restore', 'Close')
  $deadline = [DateTime]::UtcNow.AddSeconds($TreeSeconds)
  do {
    try { $nodes = @(Get-UiaTree -Hwnd $script:hwnd) } catch { Write-Host "UIA: $($_.Exception.Message)" }
    $namedCount = @($nodes | Select-Object -Skip 1 | Where-Object { $_.Name.Trim() -and $captionNames -notcontains $_.Name }).Count
    if ($namedCount -ge 5) { break }
    Start-Sleep -Seconds 1
  } while ([DateTime]::UtcNow -lt $deadline)
  @($nodes | Format-UiaTree) | Set-Content -Path (Join-Path $Out 'uia-01-launch.txt') -Encoding utf8
  Write-Host "tree: uia-01-launch.txt ($($nodes.Count) elements)"

  $rootName = if ($nodes.Count) { $nodes[0].Name } else { '' }
  [void](Assert-That -Step '3 UIA' -Check 'window title' -Ok ($rootName -match 'simee') -Detail "window element `"$rootName`" ($(if ($nodes.Count) { $nodes[0].Type }))")
  foreach ($caption in @(@('Minimize'), @('Maximize', 'Restore'), @('Close'))) {
    $hits = @($nodes | Where-Object { $caption -contains $_.Name })
    $detail = if ($hits.Count) { (@($hits | ForEach-Object { '{0} "{1}" {{{2}}}' -f $_.Type, $_.Name, $_.Rect }) -join '; ') } else { 'none in the tree' }
    [void](Assert-That -Step '3 UIA' -Check "caption button $($caption -join '/')" -Ok ($hits.Count -gt 0) -Detail $detail)
  }
  $named = @($nodes | Select-Object -Skip 1 | Where-Object { $_.Name.Trim() -and $captionNames -notcontains $_.Name } | ForEach-Object { $_.Name } | Sort-Object -Unique)
  [void](Assert-That -Step '3 UIA' -Check 'named elements beyond the caption buttons' -Ok ($named.Count -ge 5) -Detail ("{0} distinct names: {1}" -f $named.Count, ((@($named | Select-Object -First 20) | ForEach-Object { "`"$_`"" }) -join ', ')))
  $typed = @($nodes | Group-Object Type | Sort-Object Count -Descending | ForEach-Object { "$($_.Name) $($_.Count)" })
  Write-Host "element types: $($typed -join ', ')"
  if ($named.Count -lt 5) { Write-Diagnostics 'few named elements' }

  # --- 4. keys: Alt, F10, Alt+V, Escape -----------------------------------------------------------
  Write-Section '4. keys'
  if (-not (Test-Alive '4 keys')) { throw 'stop' }
  $hasBar = @($nodes | Where-Object { Test-IsMenuBar $_ }).Count -gt 0
  # With no bar in the tree (a build without it, and no -RequireMenuBar), every key check below is
  # recorded as a report, not a failure.
  $reportOnly = -not $hasBar
  [void](Assert-That -Step '4 keys' -Check 'menu bar in the tree' -Ok $hasBar -Detail $(if ($hasBar) { 'a MenuBar element is present' } else { 'no MenuBar element: the key checks below only report' }) -ReportOnly:(-not $RequireMenuBar))

  $keySteps = @(
    @{ Name = 'alt'; Chord = @('Alt'); Expect = 'bar' },
    @{ Name = 'escape-1'; Chord = @('Escape'); Expect = 'left' },
    @{ Name = 'f10'; Chord = @('F10'); Expect = 'bar' },
    @{ Name = 'escape-2'; Chord = @('Escape'); Expect = 'left' },
    @{ Name = 'alt-v'; Chord = @('Alt', 'V'); Expect = 'menu' },
    @{ Name = 'escape-3'; Chord = @('Escape'); Expect = 'closed' }
  )
  $n = 0
  foreach ($k in $keySteps) {
    $n++
    if (-not (Test-Alive '4 keys')) { break }
    $label = $k.Chord -join '+'
    $front = Show-AppWindow -Hwnd $script:hwnd
    if (-not $front) {
      Add-Result -Step '4 keys' -Check "$label`: window in front" -Status 'report' -Detail "keys go to the foreground window: $(Get-ForegroundDescription)"
    }
    if ($k.Name -eq 'f10') {
      # F10 must start from focus outside the bar, or a bar that kept focus would pass it.
      $pre = Get-FocusState
      if (-not (Assert-That -Step '4 keys' -Check 'focus is outside the menu bar before F10' -Ok (-not $pre.InBar) -Detail "focus: $($pre.Text)")) {
        Write-Diagnostics 'focus still in the menu bar before F10'
        continue
      }
    }
    try { Send-KeyChord -Keys $k.Chord } catch {
      Add-Result -Step '4 keys' -Check "$label`: SendInput" -Status 'fail' -Detail $_.Exception.Message
      continue
    }
    $ok = $false; $detail = ''
    switch ($k.Expect) {
      'bar' {
        $f = Wait-Until -Seconds 3 -Condition { $s = Get-FocusState; if ($s.InBar) { $s } }
        if (-not $f) { $f = Get-FocusState }
        $ok = [bool]$f.InBar; $detail = "focus: $($f.Text)"
      }
      'left' {
        Start-Sleep -Milliseconds 700
        $f = Get-FocusState
        $ok = -not $f.InBar; $detail = "focus: $($f.Text)"
      }
      'menu' {
        $hit = Wait-Until -Seconds 3 -Condition { $m = Get-OpenMenu @(Get-UiaTree -Hwnd $script:hwnd); if ($m.Count) { $m } }
        $ok = @($hit).Count -gt 0
        $detail = if ($ok) { (@($hit | Select-Object -First 3 | ForEach-Object { '{0} "{1}"' -f $_.Type, $_.Name }) -join '; ') } else { "no Menu element; focus: $((Get-FocusState).Text)" }
      }
      'closed' {
        $gone = Wait-Until -Seconds 3 -Condition { if ((Get-OpenMenu @(Get-UiaTree -Hwnd $script:hwnd)).Count -eq 0) { $true } }
        $m = if ($gone) { @() } else { Get-OpenMenu @(Get-UiaTree -Hwnd $script:hwnd) }
        $ok = $m.Count -eq 0
        $detail = if ($ok) { "no Menu element; focus: $((Get-FocusState).Text)" } else { "still open: $((@($m | ForEach-Object { $_.Type + ' ' + $_.Name })) -join '; ')" }
      }
    }
    $what = @{ bar = 'focuses the menu bar'; left = 'leaves the menu bar'; menu = 'opens View'; closed = 'closes the menu' }[$k.Expect]
    # Escape leaving the bar is reported, never asserted: whether a bare Escape also leaves the
    # bar's focus is the design's call (#2018), not this job's.
    # The menu closes on screen, but with Rune a047e57 UI Automation keeps it in the tree until a
    # later window event (#2201, anomalyco/rune#4114): reported, not asserted, until that lands.
    $soft = $reportOnly -or $k.Expect -eq 'left' -or $k.Expect -eq 'closed'
    if (-not (Assert-That -Step '4 keys' -Check "$label $what" -Ok $ok -Detail $detail -ReportOnly:$soft)) { Write-Diagnostics "$label $what" }
    [void](Save-Tree ('04-{0}-{1}' -f $n, $k.Name))
    Save-Shot ('04-{0}-{1}' -f $n, $k.Name)
  }
  # Leave no menu or bar focus behind for the window steps.
  if (Test-Alive '4 keys') { try { Send-KeyChord -Keys 'Escape' } catch { Write-Host "Escape: $_" } }

  # --- 5. resize, maximize, restore -------------------------------------------------------------
  Write-Section '5. resize, maximize, restore'
  if (-not (Test-Alive '5 window')) { throw 'stop' }
  [void](Show-AppWindow -Hwnd $script:hwnd)
  $want = @{ X = 16; Y = 16; W = 1000; H = 700 }
  try {
    Set-WindowBounds -Hwnd $script:hwnd -X $want.X -Y $want.Y -Width $want.W -Height $want.H
    $o = Wait-Until -Seconds 3 -Condition { $r = [SimeeSmoke.Native]::Outer($script:hwnd); if ([Math]::Abs($r.Width - $want.W) -le 8 -and [Math]::Abs($r.Height - $want.H) -le 8) { $r } }
    if (-not $o) { $o = [SimeeSmoke.Native]::Outer($script:hwnd) }
    $ok = [Math]::Abs($o.Width - $want.W) -le 8 -and [Math]::Abs($o.Height - $want.H) -le 8
    [void](Assert-That -Step '5 window' -Check 'resize' -Ok $ok -Detail "asked $($want.W)x$($want.H) at $($want.X),$($want.Y); outer $o, visible $([SimeeSmoke.Native]::Bounds($script:hwnd))")
  } catch { Add-Result -Step '5 window' -Check 'resize' -Status 'fail' -Detail $_.Exception.Message }
  Start-Sleep -Seconds 1
  Save-Shot '05-1-resized' -PrintWindow
  $resized = [SimeeSmoke.Native]::Outer($script:hwnd)

  Set-WindowState -Hwnd $script:hwnd -State Maximize
  $zoomed = [bool](Wait-Until -Seconds 5 -Condition { [SimeeSmoke.Native]::IsZoomed($script:hwnd) })
  [void](Assert-That -Step '5 window' -Check 'maximize' -Ok $zoomed -Detail "IsZoomed=$zoomed, visible $([SimeeSmoke.Native]::Bounds($script:hwnd)); screen $(Get-ScreenInfo)")
  Start-Sleep -Seconds 1
  Save-Shot '05-2-maximized' -PrintWindow
  $maxNodes = @(Save-Tree '05-2-maximized')
  $restoreButton = @($maxNodes | Where-Object { $_.Name -eq 'Restore' }).Count -gt 0
  [void](Assert-That -Step '5 window' -Check 'maximize button reads Restore' -Ok $restoreButton -Detail "caption names: $((@($maxNodes | Where-Object { @('Minimize', 'Maximize', 'Restore', 'Close') -contains $_.Name } | ForEach-Object { $_.Name })) -join ', ')" -ReportOnly)

  if (-not (Test-Alive '5 window')) { throw 'stop' }
  Set-WindowState -Hwnd $script:hwnd -State Restore
  $restored = [bool](Wait-Until -Seconds 5 -Condition { -not [SimeeSmoke.Native]::IsZoomed($script:hwnd) })
  $back = [SimeeSmoke.Native]::Outer($script:hwnd)
  [void](Assert-That -Step '5 window' -Check 'restore' -Ok $restored -Detail "IsZoomed=$(-not $restored), outer $back")
  [void](Assert-That -Step '5 window' -Check 'restore returns to the resized frame' -Ok ([Math]::Abs($back.Width - $resized.Width) -le 8 -and [Math]::Abs($back.Height - $resized.Height) -le 8) -Detail "before maximize $resized, after restore $back" -ReportOnly)
  Start-Sleep -Seconds 1
  Save-Shot '05-3-restored' -PrintWindow
  [void](Save-Tree '05-3-restored')

  # --- 6. WM_CLOSE and exit code 0 --------------------------------------------------------------
  Write-Section '6. close'
  if (-not (Test-Alive '6 close')) { throw 'stop' }
  if ($launched -or $CloseAttached) {
    Close-AppWindow -Hwnd $script:hwnd
    $exited = $script:proc.WaitForExit([int]($CloseSeconds * 1000))
    if ($exited) {
      $script:proc.WaitForExit() # flushes the redirected output
      $code = $script:proc.ExitCode
      [void](Assert-That -Step '6 close' -Check 'WM_CLOSE exits 0' -Ok ($code -eq 0) -Detail "exit code $code")
    } else {
      Add-Result -Step '6 close' -Check 'WM_CLOSE exits 0' -Status 'fail' -Detail "still running $CloseSeconds s after WM_CLOSE"
      Write-Diagnostics 'no exit after WM_CLOSE'
      Save-Shot '06-not-closed' -PrintWindow
    }
  } else {
    Add-Result -Step '6 close' -Check 'WM_CLOSE exits 0' -Status 'report' -Detail 'skipped: attached to a window this run did not start (pass -CloseAttached)'
  }
} catch {
  if ("$_" -ne 'stop') {
    Add-Result -Step 'driver' -Check 'no error' -Status 'fail' -Detail ("{0} at {1}" -f $_.Exception.Message, $_.InvocationInfo.PositionMessage)
    Write-Host $_.ScriptStackTrace
    try { Write-Diagnostics 'driver error' } catch { Write-Host "diagnostics failed: $_" }
  }
} finally {
  # Never leave the window this run started behind; never touch one it didn't start.
  if ($launched -and $script:proc -and -not $script:proc.HasExited) {
    Write-Host "stopping the app (pid $($script:procId)) left running by a failed step"
    try { if ($script:hwnd -ne [IntPtr]::Zero) { Close-AppWindow -Hwnd $script:hwnd } } catch { Write-Host "WM_CLOSE: $_" }
    if (-not $script:proc.WaitForExit(5000)) { Stop-Process -Id $script:procId -Force -ErrorAction SilentlyContinue }
  }
  Write-StderrExcerpt $stderr
  Write-Tail $stdout 20

  $fails = @($results | Where-Object { $_.Status -eq 'fail' })
  $reports = @($results | Where-Object { $_.Status -eq 'report' })
  $results | ConvertTo-Json -Depth 3 | Set-Content -Path (Join-Path $Out 'results.json') -Encoding utf8
  $md = @(
    '## Windows desktop smoke',
    '',
    "$($results.Count) checks: $($results.Count - $fails.Count - $reports.Count) passed, $($fails.Count) failed, $($reports.Count) reported only.",
    '',
    '| Step | Check | Result | Detail |',
    '| --- | --- | --- | --- |'
  )
  foreach ($r in $results) { $md += "| $($r.Step) | $($r.Check) | $($r.Status) | $(($r.Detail -replace '\|', '\|') -replace '\r?\n', ' ') |" }
  $md | Set-Content -Path (Join-Path $Out 'summary.md') -Encoding utf8
  if ($env:GITHUB_STEP_SUMMARY) { $md | Add-Content -Path $env:GITHUB_STEP_SUMMARY -Encoding utf8 }
  Write-Section 'summary'
  $md | ForEach-Object { Write-Host $_ }
  if ($transcribing) { try { Stop-Transcript | Out-Null } catch { Write-Host "transcript: $_" } }
}
if ($fails.Count -gt 0) { exit 1 }
exit 0
