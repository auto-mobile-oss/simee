# Prints a running process's window as its UI Automation tree (#2071), one element a line:
# type, "name", #automation id, [class], {rect}, and *focused* on the element with keyboard focus.
# What Accessibility Insights shows, as text a CI job can keep and grep.
#
#   scripts\windows\uia-tree.ps1 -ProcessId (Get-Process simee-desktop).Id
#   scripts\windows\uia-tree.ps1 -ProcessId 1234 -Path tree.txt -MaxDepth 12
param(
  [Parameter(Mandatory)][int]$ProcessId,
  [string]$Path,
  [int]$MaxDepth = 30,
  [double]$WaitSeconds = 10
)
$ErrorActionPreference = 'Stop'
Import-Module (Join-Path $PSScriptRoot 'SimeeDesktop.psm1') -Force

$w = Wait-AppWindow -ProcessId $ProcessId -Seconds $WaitSeconds
if (-not $w) { Write-Error "process $ProcessId has no visible, titled top-level window after $WaitSeconds s"; exit 1 }
$lines = @(Get-UiaTree -Hwnd $w.Hwnd -MaxDepth $MaxDepth | Format-UiaTree)
if ($Path) {
  $lines | Set-Content -Path $Path -Encoding utf8
  Write-Host "$($lines.Count) elements -> $Path"
} else {
  $lines
}
