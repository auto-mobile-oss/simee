# Scratch (#5227): which of the pipelines a render draws with crashes WARP, one at a time, with page heap on.
param([string]$Bin)
$ErrorActionPreference = 'Stop'
$exe = (Resolve-Path $Bin).Path
$tmp = Join-Path $env:RUNNER_TEMP 'draws'; $dx = Join-Path (Get-Location) 'crash'
New-Item -ItemType Directory -Force $tmp, $dx | Out-Null
function Render($n, $view, $scene, $only) {
  if ($view -eq '3d') { $env:SIMEE_VIEW = '3d' } else { Remove-Item Env:SIMEE_VIEW -ErrorAction SilentlyContinue }
  $env:RUNE_ONLY = $only
  $p = Start-Process $exe -ArgumentList '--snap', "$tmp\$n.png", '--scene', $scene -PassThru -NoNewWindow -RedirectStandardError "$tmp\$n.err" -RedirectStandardOutput "$tmp\$n.out"
  $null = $p.Handle
  if (-not $p.WaitForExit(90000)) { $p.Kill(); return 'timeout' }
  '{0:x8}' -f $p.ExitCode
}
$n = 0
foreach ($case in @(@('flat', 'demo'), @('3d', 'environment'))) {
  $view, $scene = $case
  $env:RUNE_DBG_DIR = $dx
  $code = Render $n $view $scene ''
  Remove-Item Env:RUNE_DBG_DIR
  $drawn = @(Get-Content "$tmp\$n.err" | Where-Object { $_ -match '^DRAWN ' } | ForEach-Object { $_.Substring(6) } | Sort-Object -Unique)
  Write-Host "ALL $code $view $scene, $($drawn.Count) pipelines drawn"
  $n++
  $good = @()
  foreach ($d in $drawn) {
    $code = Render $n $view $scene $d.Substring(0, 8)
    Write-Host "ONLY $code $view $scene | $d"
    if ($code -eq '00000000') { $good += $d.Substring(0, 8) }
    $n++
  }
  $code = Render $n $view $scene ($good -join ',')
  Write-Host "GOOD-ONES-TOGETHER $code $view $scene picture=$(Test-Path "$tmp\$n.png")"
  Get-Content "$tmp\$n.err" -Tail 5
  $n++
}
exit 0
