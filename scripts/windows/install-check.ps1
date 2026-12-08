# Installs simee the way a Windows user does, checks what the install gives them, and uninstalls it
# (#2252). The `windows-install` workflow runs it on fresh windows-latest runners, once per method;
# it runs the same by hand on a Windows machine that has no simee installed:
#
#   scripts\windows\install-check.ps1 -Method msi -Package simee-v0.5.0-x86_64-pc-windows-msvc.msi -Version 0.5.0
#   scripts\windows\install-check.ps1 -Method scoop -Package simee-v0.5.0-x86_64-pc-windows-msvc.zip -Version 0.5.0
#
# msi:   msiexec /i per user, quietly (what double-clicking the MSI does, without the dialogs),
#        then msiexec /x (what Settings > Apps > Uninstall runs).
# scoop: installs Scoop when it is missing, adds the kaeawc/scoop-simee bucket, and installs simee
#        from the bucket's manifest with its url, hash and version pointed at the zip under test
#        (-Url, or the zip served from this machine), then `scoop uninstall simee`. A bucket
#        manifest without the Start menu entry docs/release-packages.md "Scoop shortcut" gives
#        fails the check when the zip carries simee-desktop.exe and the bucket's hash is the zip's (a
#        bucket describing a different zip, such as an older release or a build at the same version
#        number, is only reported); the entry is added to the copy installed here so the later
#        steps still run.
#
# In between, for both: the Start menu entry opens the installed simee-desktop.exe; a new
# terminal's PATH (the machine's and the user's, read from the registry) finds the installed
# `simee` and `emu`, and `simee --version` and `emu -version` print -Version; `simee ui --path`
# names the installed desktop; `simee desktop` opens it (a titled window, a screenshot, WM_CLOSE,
# exit code 0); and scripts/windows/desktop-smoke.ps1 -RequireMenuBar drives the installed copy.
# After the uninstall nothing of simee is left in Program Files, the Start menu, the user PATH or
# the install folder, and %LOCALAPPDATA%\simee, the state folder docs/install.md says stays,
# holds no program (a desktop that `simee ui` had to download would be there).
#
# Everything goes to -Out: each command's stdout and stderr, msiexec's logs, the manifest used,
# a screenshot of the window `simee desktop` opened, the smoke's own artifacts (smoke\),
# results.json and summary.md (also appended to the job summary). It exits 1 when a check fails.
param(
  [Parameter(Mandatory)][ValidateSet('msi', 'scoop')][string]$Method,
  # The .msi (msi) or the release zip (scoop).
  [Parameter(Mandatory)][string]$Package,
  # What `simee --version` must print, and the zip's folder name (simee-v<version>-<target>).
  [Parameter(Mandatory)][string]$Version,
  [string]$Out = 'install-check',
  # scoop: where the manifest downloads the zip from (a release's asset URL). Empty serves
  # -Package from this machine over http://127.0.0.1.
  [string]$Url = '',
  [string]$Bucket = 'https://github.com/kaeawc/scoop-simee',
  [double]$LaunchSeconds = 180
)
$ErrorActionPreference = 'Stop'
Import-Module (Join-Path $PSScriptRoot 'SimeeDesktop.psm1') -Force

$Out = [System.IO.Path]::GetFullPath($Out)
New-Item -ItemType Directory -Force -Path $Out | Out-Null
$Package = (Resolve-Path -LiteralPath $Package).Path
$pwsh = (Get-Process -Id $PID).Path
$zipRoot = "simee-v$Version-x86_64-pc-windows-msvc"

$results = [System.Collections.Generic.List[object]]::new()

function Add-Result {
  param([string]$Step, [string]$Check, [string]$Status, [string]$Detail)
  $results.Add([pscustomobject]@{ Step = $Step; Check = $Check; Status = $Status; Detail = $Detail })
  # A workflow command is one line, and '%' starts an escape in it.
  $line = ("${Check} - ${Detail}" -replace '%', '%25') -replace '\r?\n', ' '
  switch ($Status) {
    'fail' { Write-Host "::error title=install check ($Method) ${Step}::${line}" }
    'report' { Write-Host "::warning title=install check ($Method) ${Step}::${line}" }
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

function Get-FullPath([string]$Path) { [System.IO.Path]::GetFullPath($Path).TrimEnd('\') }

function Test-SamePath([string]$A, [string]$B) {
  [string]::Equals((Get-FullPath $A), (Get-FullPath $B), [System.StringComparison]::OrdinalIgnoreCase)
}

function Test-Under([string]$Path, [string]$Root) {
  (Get-FullPath $Path).StartsWith((Get-FullPath $Root) + '\', [System.StringComparison]::OrdinalIgnoreCase)
}

function Update-SessionPath {
  # A new terminal's PATH: the machine's, then the user's, as the registry holds them now.
  $machine = [Environment]::GetEnvironmentVariable('Path', 'Machine')
  $user = [Environment]::GetEnvironmentVariable('Path', 'User')
  $env:Path = (@($machine, $user) | Where-Object { $_ }) -join ';'
}

function Test-UserPathHas([string]$Dir) {
  $user = [Environment]::GetEnvironmentVariable('Path', 'User')
  foreach ($entry in @(($user -split ';') | Where-Object { $_ })) {
    if (Test-SamePath ([Environment]::ExpandEnvironmentVariables($entry)) $Dir) { return $true }
  }
  return $false
}

function Find-Program([string]$Name) {
  $c = Get-Command $Name -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1
  if ($c) { return $c.Source }
}

function Invoke-Program {
  # Runs a program with its stdout and stderr in files under -Out (<Name>.out.txt, .err.txt).
  # Files, not pipes: a program that starts another (simee desktop) would hand it the pipe, and
  # reading to the end would wait for the window to close. Arguments with spaces come quoted.
  param([Parameter(Mandatory)][string]$FilePath, [string[]]$ArgumentList = @(), [Parameter(Mandatory)][string]$Name, [double]$Seconds = 120)
  $o = Join-Path $Out "$Name.out.txt"
  $e = Join-Path $Out "$Name.err.txt"
  $sp = @{ FilePath = $FilePath; RedirectStandardOutput = $o; RedirectStandardError = $e; NoNewWindow = $true; PassThru = $true }
  if ($ArgumentList.Count -gt 0) { $sp.ArgumentList = $ArgumentList }
  Write-Host "> $FilePath $($ArgumentList -join ' ')"
  $p = Start-Process @sp
  # Reading Handle now keeps the process handle open, so ExitCode is still readable after exit.
  $null = $p.Handle
  $timedOut = -not $p.WaitForExit([int]($Seconds * 1000))
  if ($timedOut) { Stop-Process -Id $p.Id -Force -ErrorAction SilentlyContinue }
  else { $p.WaitForExit() }
  $r = [pscustomobject]@{
    Code     = if ($timedOut) { $null } else { $p.ExitCode }
    Out      = if (Test-Path $o) { [string](Get-Content -Raw -LiteralPath $o) } else { '' }
    Err      = if (Test-Path $e) { [string](Get-Content -Raw -LiteralPath $e) } else { '' }
    TimedOut = $timedOut
  }
  foreach ($l in @(($r.Out + $r.Err) -split '\r?\n' | Where-Object { $_ } | Select-Object -Last 40)) { Write-Host "  $l" }
  if ($timedOut) { Write-Host "  (stopped after $Seconds s)" }
  return $r
}

function Quote([string]$S) { '"' + $S + '"' }

function Set-Property($Object, [string]$Name, $Value) {
  $Object | Add-Member -NotePropertyName $Name -NotePropertyValue $Value -Force
}

function Get-ShortcutTarget([string]$Lnk) {
  $shell = New-Object -ComObject WScript.Shell
  return $shell.CreateShortcut($Lnk).TargetPath
}

function Get-StartMenuEntries {
  # Every Start menu item, the user's and all users', whose name has simee in it.
  $roots = @([Environment]::GetFolderPath('Programs'), [Environment]::GetFolderPath('CommonPrograms')) | Where-Object { $_ -and (Test-Path $_) }
  @(Get-ChildItem -LiteralPath $roots -Recurse -Force -Filter '*simee*' -ErrorAction SilentlyContinue | ForEach-Object FullName)
}

function Get-ProgramFilesEntries {
  $roots = @($env:ProgramFiles, ${env:ProgramFiles(x86)}, $env:ProgramW6432) | Where-Object { $_ -and (Test-Path $_) } | Select-Object -Unique
  @(Get-ChildItem -LiteralPath $roots -Force -Filter '*simee*' -ErrorAction SilentlyContinue | ForEach-Object FullName)
}

function Get-InstalledProcesses([string]$Root) {
  @(Get-Process -ErrorAction SilentlyContinue | Where-Object { $_.Path -and (Test-Under $_.Path $Root) })
}

$stateDir = Join-Path $env:LOCALAPPDATA 'simee'
$userPrograms = [Environment]::GetFolderPath('Programs')
if ($Method -eq 'msi') {
  $installRoot = Join-Path $env:LOCALAPPDATA 'Programs\simee'
  $shortcut = Join-Path $userPrograms 'simee.lnk'
} else {
  $scoopRoot = if ($env:SCOOP) { $env:SCOOP } else { Join-Path $env:USERPROFILE 'scoop' }
  $installRoot = Join-Path $scoopRoot 'apps\simee'
  $shortcut = Join-Path $userPrograms 'Scoop Apps\simee.lnk'
}
# Where the programs are once installed: the MSI's folder, or Scoop's `current` link to the version.
$appDir = if ($Method -eq 'msi') { $installRoot } else { Join-Path $installRoot 'current' }
$desktopExe = Join-Path $appDir 'simee-desktop.exe'

$server = $null
$started = [System.Collections.Generic.List[System.Diagnostics.Process]]::new()
$installed = $false

try {
  # --- 1. A fresh profile ---------------------------------------------------------------------
  Write-Section '1 fresh profile'
  Update-SessionPath
  $found = Find-Program 'simee'
  [void](Assert-That -Step '1 fresh' -Check 'no simee on PATH' -Ok (-not $found) -Detail $(if ($found) { "found $found" } else { 'none' }))
  [void](Assert-That -Step '1 fresh' -Check 'no install folder' -Ok (-not (Test-Path $installRoot)) -Detail $installRoot)
  [void](Assert-That -Step '1 fresh' -Check 'no state folder' -Ok (-not (Test-Path $stateDir)) -Detail $stateDir)
  $menu = Get-StartMenuEntries
  [void](Assert-That -Step '1 fresh' -Check 'no Start menu entry' -Ok ($menu.Count -eq 0) -Detail $(if ($menu.Count) { $menu -join ', ' } else { 'none' }))
  $pf = Get-ProgramFilesEntries
  [void](Assert-That -Step '1 fresh' -Check 'nothing in Program Files' -Ok ($pf.Count -eq 0) -Detail $(if ($pf.Count) { $pf -join ', ' } else { 'none' }))

  # --- 2. Install -----------------------------------------------------------------------------
  Write-Section "2 install ($Method)"
  if ($Method -eq 'msi') {
    $log = Join-Path $Out 'msi-install.log'
    $r = Invoke-Program -FilePath 'msiexec.exe' -ArgumentList @('/i', (Quote $Package), '/qn', '/norestart', '/l*v', (Quote $log)) -Name 'msiexec-install' -Seconds 300
    $installed = Assert-That -Step '2 install' -Check 'msiexec /i exits 0' -Ok ($r.Code -eq 0) -Detail "exit code $($r.Code) (log msi-install.log)"
    $arp = @(Get-ItemProperty -Path 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\*', 'HKLM:\Software\Microsoft\Windows\CurrentVersion\Uninstall\*' -ErrorAction SilentlyContinue |
        Where-Object { $_.PSObject.Properties['DisplayName'] -and $_.DisplayName -eq 'simee' })
    [void](Assert-That -Step '2 install' -Check 'listed in Installed apps' -Ok ($arp.Count -gt 0) -ReportOnly `
        -Detail $(if ($arp.Count) { "$($arp[0].DisplayName) $($arp[0].DisplayVersion) ($($arp[0].PSPath -replace '^.*::', ''))" } else { 'no Uninstall entry named simee' }))
  } else {
    if (-not (Test-Path (Join-Path $scoopRoot 'shims\scoop.ps1'))) {
      $installer = Join-Path $Out 'scoop-install.ps1'
      Invoke-RestMethod -Uri 'https://get.scoop.sh' -OutFile $installer
      # -RunAsAdmin: the runner's user is an administrator, which Scoop's installer refuses without it.
      $r = Invoke-Program -FilePath $pwsh -ArgumentList @('-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', (Quote $installer), '-RunAsAdmin') -Name 'scoop-setup' -Seconds 300
      [void](Assert-That -Step '2 install' -Check 'Scoop installs' -Ok ($r.Code -eq 0 -and (Test-Path (Join-Path $scoopRoot 'shims\scoop.ps1'))) -Detail "exit code $($r.Code)")
    }
    $scoop = Join-Path $scoopRoot 'shims\scoop.ps1'
    $scoopArgs = @('-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', (Quote $scoop))
    $r = Invoke-Program -FilePath $pwsh -ArgumentList ($scoopArgs + @('bucket', 'add', 'simee', $Bucket)) -Name 'scoop-bucket-add' -Seconds 180
    $manifestPath = Join-Path $scoopRoot 'buckets\simee\bucket\simee.json'
    if (Assert-That -Step '2 install' -Check 'bucket added' -Ok (Test-Path $manifestPath) -Detail "$Bucket (exit code $($r.Code))") {
      Copy-Item -LiteralPath $manifestPath -Destination (Join-Path $Out 'bucket-simee.json')
      $m = Get-Content -Raw -LiteralPath $manifestPath | ConvertFrom-Json
      if (-not $Url) {
        # The zip from this machine: python's http.server, stopped in `finally`.
        $port = 8765
        $server = Start-Process -FilePath 'python' -ArgumentList @('-m', 'http.server', "$port", '--bind', '127.0.0.1', '--directory', (Quote (Split-Path -Parent $Package))) `
          -PassThru -NoNewWindow -RedirectStandardError (Join-Path $Out 'http-server.err.txt') -RedirectStandardOutput (Join-Path $Out 'http-server.out.txt')
        $Url = "http://127.0.0.1:$port/$([System.IO.Path]::GetFileName($Package))"
        $up = Wait-Until -Seconds 30 -Condition {
          try { (Invoke-WebRequest -Uri $Url -Method Head -TimeoutSec 2).StatusCode -eq 200 } catch { $false }
        }
        [void](Assert-That -Step '2 install' -Check 'zip served locally' -Ok ([bool]$up) -Detail $Url)
      }
      # The manifest's download, pointed at the zip under test; everything else is the bucket's.
      $target = if ($m.PSObject.Properties['architecture']) { $m.architecture.'64bit' } else { $m }
      $bucketHash = "$($target.hash)".ToLowerInvariant()
      $packageHash = (Get-FileHash -LiteralPath $Package -Algorithm SHA256).Hash.ToLowerInvariant()
      Set-Property $target 'url' $Url
      Set-Property $target 'hash' $packageHash
      if ($target.PSObject.Properties['extract_dir']) { Set-Property $target 'extract_dir' $zipRoot }
      $bucketVersion = "$($m.version)"
      Set-Property $m 'version' $Version
      foreach ($p in 'checkver', 'autoupdate') { $m.PSObject.Properties.Remove($p) }
      # The bucket's update workflow writes "shortcuts" when the release zip carries the desktop
      # (kaeawc/scoop-simee#1), so a published manifest without it fails once the zip under test has one.
      Add-Type -AssemblyName System.IO.Compression.FileSystem
      $zip = [System.IO.Compression.ZipFile]::OpenRead((Get-FullPath $Package))
      try { $zipHasDesktop = @($zip.Entries | Where-Object { $_.FullName -eq "$zipRoot/simee-desktop.exe" }).Count -gt 0 } finally { $zip.Dispose() }
      $want = 'simee-desktop.exe'
      $hasShortcut = $false
      if ($m.PSObject.Properties['shortcuts']) {
        $hasShortcut = @($m.shortcuts | Where-Object { $_ -and $_[0] -like "*$want" -and $_[1] -eq 'simee' }).Count -gt 0
      }
      if ($zipHasDesktop) {
        # The bucket describes a published release zip. Only a manifest whose hash is the zip under
        # test's was written for this zip; a PR or main build at the same version number is a
        # different zip (the published one may predate the desktop), so only report then.
        if ($bucketHash -eq $packageHash) {
          [void](Assert-That -Step '2 install' -Check 'bucket has the Start menu entry' -Ok $hasShortcut `
            -Detail 'bucket/simee.json must have "shortcuts": [["simee-desktop.exe","simee"]] (docs/release-packages.md "Scoop shortcut")')
        } elseif (-not $hasShortcut) {
          Add-Result -Step '2 install' -Check 'bucket has the Start menu entry' -Status 'report' `
            -Detail "the bucket (version $bucketVersion) describes a different zip than the one under test (hash $bucketHash, not $packageHash); the entry is added to the copy"
        }
      }
      if (-not $hasShortcut) {
        # Keep going: the install and Start menu checks below run with the entry added to this copy.
        $m | Add-Member -NotePropertyName 'shortcuts' -NotePropertyValue @(, @($want, 'simee')) -Force
      }
      $manifest = Join-Path $Out 'simee.json'
      $m | ConvertTo-Json -Depth 10 | Set-Content -LiteralPath $manifest -Encoding utf8
      $r = Invoke-Program -FilePath $pwsh -ArgumentList ($scoopArgs + @('install', (Quote $manifest))) -Name 'scoop-install' -Seconds 300
      $installed = Assert-That -Step '2 install' -Check 'scoop install' -Ok ($r.Code -eq 0 -and (Test-Path (Join-Path $appDir 'simee.exe'))) -Detail "exit code $($r.Code), $appDir"
    }
  }

  if ($installed) {
    # --- 3. What the install gives ------------------------------------------------------------
    Write-Section '3 installed'
    foreach ($f in 'simee.exe', 'emu.exe', 'emulator\emu.exe', 'simee-desktop.exe') {
      $p = Join-Path $appDir $f
      [void](Assert-That -Step '3 files' -Check $f -Ok (Test-Path -LiteralPath $p) -Detail $p)
    }
    if (Assert-That -Step '3 Start menu' -Check 'entry exists' -Ok (Test-Path -LiteralPath $shortcut) -Detail $shortcut) {
      $t = Get-ShortcutTarget $shortcut
      [void](Assert-That -Step '3 Start menu' -Check 'opens the installed desktop' -Ok ($t -and (Test-Path -LiteralPath $t) -and (Test-Under $t $installRoot) -and ((Split-Path -Leaf $t) -eq 'simee-desktop.exe')) -Detail "target $t")
    }
    Update-SessionPath
    $pathDir = if ($Method -eq 'msi') { $installRoot } else { Join-Path $scoopRoot 'shims' }
    [void](Assert-That -Step '3 PATH' -Check 'user PATH has the folder' -Ok (Test-UserPathHas $pathDir) -Detail $pathDir)
    $simee = Find-Program 'simee'
    $simeeOk = Assert-That -Step '3 PATH' -Check 'a new terminal finds simee' -Ok ($simee -and (Test-SamePath (Split-Path -Parent $simee) $pathDir)) -Detail "$simee"
    $emu = Find-Program 'emu'
    [void](Assert-That -Step '3 PATH' -Check 'a new terminal finds emu' -Ok ($emu -and (Test-SamePath (Split-Path -Parent $emu) $pathDir)) -Detail "$emu")

    if ($simeeOk) {
      $r = Invoke-Program -FilePath $simee -ArgumentList @('--version') -Name 'simee-version'
      [void](Assert-That -Step '3 run' -Check 'simee --version' -Ok ($r.Code -eq 0 -and $r.Out -match "\b$([regex]::Escape($Version))\b") -Detail "exit code $($r.Code): $($r.Out.Trim())")
      if ($emu) {
        $r = Invoke-Program -FilePath $emu -ArgumentList @('-version') -Name 'emu-version'
        [void](Assert-That -Step '3 run' -Check 'emu -version' -Ok ($r.Code -eq 0 -and $r.Out -match "\b$([regex]::Escape($Version))\b") -Detail "exit code $($r.Code): $($r.Out.Trim())")
      }
      $r = Invoke-Program -FilePath $simee -ArgumentList @('ui', '--path') -Name 'simee-ui-path'
      $named = $r.Out.Trim()
      [void](Assert-That -Step '3 run' -Check 'simee ui --path names the installed desktop' -Ok ($r.Code -eq 0 -and $named -and (Test-Under $named $installRoot) -and ((Split-Path -Leaf $named) -eq 'simee-desktop.exe')) -Detail "exit code $($r.Code): $named $($r.Err.Trim())")

      # --- 4. simee desktop opens the installed window ----------------------------------------
      Write-Section '4 simee desktop'
      $before = @(Get-Process -Name 'simee-desktop' -ErrorAction SilentlyContinue | ForEach-Object Id)
      $r = Invoke-Program -FilePath $simee -ArgumentList @('desktop') -Name 'simee-desktop' -Seconds 60
      [void](Assert-That -Step '4 desktop' -Check 'simee desktop exits 0' -Ok ($r.Code -eq 0) -Detail "exit code $($r.Code): $($r.Err.Trim())")
      $proc = Wait-Until -Seconds 30 -Condition {
        Get-Process -Name 'simee-desktop' -ErrorAction SilentlyContinue | Where-Object { $before -notcontains $_.Id } | Select-Object -First 1
      }
      if (Assert-That -Step '4 desktop' -Check 'a desktop process starts' -Ok ([bool]$proc) -Detail $(if ($proc) { "pid $($proc.Id)" } else { 'no new simee-desktop process in 30 s' })) {
        $null = $proc.Handle
        $started.Add($proc)
        [void](Assert-That -Step '4 desktop' -Check 'it is the installed copy' -Ok ($proc.Path -and (Test-Under $proc.Path $installRoot)) -Detail "$($proc.Path)")
        $w = Wait-AppWindow -ProcessId $proc.Id -Seconds $LaunchSeconds -Process $proc
        if (Assert-That -Step '4 desktop' -Check 'a titled window opens' -Ok ([bool]$w) -Detail $(if ($w) { "`"$($w.Title)`" $($w.Bounds)" } else { "none in $LaunchSeconds s" })) {
          Start-Sleep -Seconds 2
          Write-Host "shot: $(Save-WindowShot -Hwnd $w.Hwnd -Path (Join-Path $Out 'simee-desktop.png'))"
          Close-AppWindow -Hwnd $w.Hwnd
          $exited = $proc.WaitForExit(20000)
          [void](Assert-That -Step '4 desktop' -Check 'WM_CLOSE exits 0' -Ok ($exited -and $proc.ExitCode -eq 0) -Detail $(if ($exited) { "exit code $($proc.ExitCode)" } else { 'still running 20 s after WM_CLOSE' }))
        }
      }
    }

    # --- 5. The smoke, against the installed copy -------------------------------------------
    Write-Section '5 desktop smoke'
    & $pwsh -NoProfile -ExecutionPolicy Bypass -File (Join-Path $PSScriptRoot 'desktop-smoke.ps1') -Bin $desktopExe -Out (Join-Path $Out 'smoke') -RequireMenuBar
    $code = $LASTEXITCODE
    [void](Assert-That -Step '5 smoke' -Check 'desktop-smoke.ps1 -RequireMenuBar' -Ok ($code -eq 0) -Detail "exit code $code against $desktopExe (smoke\summary.md)")

    # Nothing of the install may still run, or the uninstall would leave files for a reboot.
    $left = Get-InstalledProcesses $installRoot
    [void](Assert-That -Step '5 smoke' -Check 'no installed program still running' -Ok ($left.Count -eq 0) -ReportOnly -Detail $(if ($left.Count) { ($left | ForEach-Object { "$($_.Id) $($_.Path)" }) -join ', ' } else { 'none' }))
    foreach ($p in $left) { Stop-Process -Id $p.Id -Force -ErrorAction SilentlyContinue }

    # --- 6. Uninstall -------------------------------------------------------------------------
    Write-Section "6 uninstall ($Method)"
    if ($Method -eq 'msi') {
      $log = Join-Path $Out 'msi-uninstall.log'
      $r = Invoke-Program -FilePath 'msiexec.exe' -ArgumentList @('/x', (Quote $Package), '/qn', '/norestart', '/l*v', (Quote $log)) -Name 'msiexec-uninstall' -Seconds 300
      [void](Assert-That -Step '6 uninstall' -Check 'msiexec /x exits 0' -Ok ($r.Code -eq 0) -Detail "exit code $($r.Code) (log msi-uninstall.log)")
      $values = @()
      if (Test-Path 'HKCU:\Software\simee') {
        $values = @(Get-ChildItem -Path 'HKCU:\Software\simee' -Recurse -ErrorAction SilentlyContinue | ForEach-Object { $_.Property })
      }
      [void](Assert-That -Step '6 uninstall' -Check 'no HKCU\Software\simee values' -Ok ($values.Count -eq 0) -Detail $(if ($values.Count) { $values -join ', ' } else { 'none' }))
    } else {
      $r = Invoke-Program -FilePath $pwsh -ArgumentList ($scoopArgs + @('uninstall', 'simee')) -Name 'scoop-uninstall' -Seconds 300
      [void](Assert-That -Step '6 uninstall' -Check 'scoop uninstall exits 0' -Ok ($r.Code -eq 0) -Detail "exit code $($r.Code)")
      $shims = @(Get-ChildItem -LiteralPath (Join-Path $scoopRoot 'shims') -Force -ErrorAction SilentlyContinue | Where-Object { $_.BaseName -in 'simee', 'emu' } | ForEach-Object FullName)
      [void](Assert-That -Step '6 uninstall' -Check 'no simee or emu shims' -Ok ($shims.Count -eq 0) -Detail $(if ($shims.Count) { $shims -join ', ' } else { 'none' }))
    }

    # --- 7. What is left --------------------------------------------------------------------
    Write-Section '7 left behind'
    [void](Assert-That -Step '7 left' -Check 'install folder gone' -Ok (-not (Test-Path $installRoot)) -Detail $installRoot)
    if ($Method -eq 'msi') {
      $programs = Join-Path $env:LOCALAPPDATA 'Programs'
      $parent = @(Get-ChildItem -LiteralPath $programs -Force -ErrorAction SilentlyContinue | Where-Object Name -Like '*simee*' | ForEach-Object FullName)
      [void](Assert-That -Step '7 left' -Check "nothing named simee in $programs" -Ok ($parent.Count -eq 0) -Detail $(if ($parent.Count) { $parent -join ', ' } else { 'none' }))
    }
    $menu = Get-StartMenuEntries
    [void](Assert-That -Step '7 left' -Check 'no Start menu entry' -Ok ($menu.Count -eq 0) -Detail $(if ($menu.Count) { $menu -join ', ' } else { 'none' }))
    $pf = Get-ProgramFilesEntries
    [void](Assert-That -Step '7 left' -Check 'nothing in Program Files' -Ok ($pf.Count -eq 0) -Detail $(if ($pf.Count) { $pf -join ', ' } else { 'none' }))
    # Scoop's shims folder stays on PATH: it is Scoop's, not simee's.
    if ($Method -eq 'msi') {
      [void](Assert-That -Step '7 left' -Check 'user PATH no longer has the folder' -Ok (-not (Test-UserPathHas $installRoot)) -Detail $installRoot)
    }
    Update-SessionPath
    $still = Find-Program 'simee'
    [void](Assert-That -Step '7 left' -Check 'a new terminal finds no simee' -Ok (-not $still) -Detail $(if ($still) { $still } else { 'none' }))
    # The state folder stays (docs/install.md); it never holds a program. A desktop that `simee ui`
    # downloaded would be in desktop\<version>\: the installed one was not found.
    if (Test-Path $stateDir) {
      $files = @(Get-ChildItem -LiteralPath $stateDir -Recurse -Force -ErrorAction SilentlyContinue)
      $files | ForEach-Object { $_.FullName.Substring($stateDir.Length + 1) } | Set-Content -LiteralPath (Join-Path $Out 'state-left.txt') -Encoding utf8
      $programsLeft = @($files | Where-Object { $_.Extension -in '.exe', '.dll' } | ForEach-Object FullName)
      [void](Assert-That -Step '7 left' -Check "no program in $stateDir" -Ok ($programsLeft.Count -eq 0) -Detail $(if ($programsLeft.Count) { $programsLeft -join ', ' } else { "$($files.Count) entries, none a program (state-left.txt)" }))
      [void](Assert-That -Step '7 left' -Check 'no downloaded desktop' -Ok (-not (Test-Path (Join-Path $stateDir 'desktop'))) -Detail (Join-Path $stateDir 'desktop'))
    } else {
      Add-Result -Step '7 left' -Check "no program in $stateDir" -Status 'pass' -Detail 'no state folder'
    }
  }
} catch {
  Add-Result -Step 'script' -Check 'ran to the end' -Status 'fail' -Detail "$($_.Exception.Message) at $($_.InvocationInfo.PositionMessage)"
} finally {
  foreach ($p in $started) {
    if (-not $p.HasExited) { Stop-Process -Id $p.Id -Force -ErrorAction SilentlyContinue }
  }
  if ($server -and -not $server.HasExited) { Stop-Process -Id $server.Id -Force -ErrorAction SilentlyContinue }
}

# --- Results --------------------------------------------------------------------------------------
$failed = @($results | Where-Object Status -EQ 'fail')
$results | ConvertTo-Json -Depth 4 | Set-Content -LiteralPath (Join-Path $Out 'results.json') -Encoding utf8
$md = [System.Collections.Generic.List[string]]::new()
$md.Add("### Install check: $Method, simee $Version")
$md.Add('')
$md.Add('| Step | Check | Status | Detail |')
$md.Add('| --- | --- | --- | --- |')
foreach ($r in $results) {
  $detail = ($r.Detail -replace '\|', '\|') -replace '\r?\n', ' '
  $md.Add("| $($r.Step) | $($r.Check) | $($r.Status) | $detail |")
}
$md | Set-Content -LiteralPath (Join-Path $Out 'summary.md') -Encoding utf8
if ($env:GITHUB_STEP_SUMMARY) { $md | Add-Content -LiteralPath $env:GITHUB_STEP_SUMMARY -Encoding utf8 }
Write-Host ''
Write-Host "$($results.Count) checks, $($failed.Count) failed; $Out"
if ($failed.Count -gt 0 -or -not $installed) { exit 1 }
exit 0
