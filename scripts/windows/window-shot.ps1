# Screenshots a running process's top-level window (#2071): the screen under the window's bounds,
# and with -PrintWindow a PrintWindow copy beside it.
#
#   scripts\windows\window-shot.ps1 -ProcessId (Get-Process simee-desktop).Id -Path shot.png -PrintWindow
param(
  [Parameter(Mandatory)][int]$ProcessId,
  [Parameter(Mandatory)][string]$Path,
  [switch]$PrintWindow,
  [double]$WaitSeconds = 10
)
$ErrorActionPreference = 'Stop'
Import-Module (Join-Path $PSScriptRoot 'SimeeDesktop.psm1') -Force

$w = Wait-AppWindow -ProcessId $ProcessId -Seconds $WaitSeconds
if (-not $w) { Write-Error "process $ProcessId has no visible, titled top-level window after $WaitSeconds s"; exit 1 }
$full = [System.IO.Path]::GetFullPath($Path)
[void](Show-AppWindow -Hwnd $w.Hwnd)
Start-Sleep -Milliseconds 300
Save-WindowShot -Hwnd $w.Hwnd -Path $full -PrintWindow:$PrintWindow
