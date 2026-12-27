# Puts the x64 d3d10warp.dll of Microsoft's Direct3D WARP package (NuGet) in each folder of -Out, where the programs
# there load it in place of Windows' own (#5227). The version and the package's SHA-256 come from the workflow.
#
#   $env:WARP_VERSION = '1.0.16.1'; $env:WARP_SHA256 = '4c70...'
#   scripts/ci/windows-warp.ps1 -Out target/ci, target/ci/deps
param([Parameter(Mandatory)][string[]]$Out)
$ErrorActionPreference = 'Stop'
$dir = Join-Path $env:RUNNER_TEMP 'warp'
New-Item -ItemType Directory -Force -Path $dir | Out-Null
$zip = Join-Path $dir 'warp.zip'
$v = $env:WARP_VERSION
Invoke-WebRequest "https://api.nuget.org/v3-flatcontainer/microsoft.direct3d.warp/$v/microsoft.direct3d.warp.$v.nupkg" -OutFile $zip -MaximumRetryCount 4 -RetryIntervalSec 5
$got = (Get-FileHash $zip -Algorithm SHA256).Hash
if ($got -ne $env:WARP_SHA256) { throw "WARP ${v}: SHA-256 $got, expected $env:WARP_SHA256" }
Expand-Archive $zip (Join-Path $dir 'package') -Force
foreach ($o in $Out) {
  New-Item -ItemType Directory -Force -Path $o | Out-Null
  Copy-Item (Join-Path $dir 'package/build/native/bin/x64/d3d10warp.dll') $o
  Write-Host "WARP $v in $o"
}
