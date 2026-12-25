# Scratch (#5227): with page heap on, renders with Rune's precompiled shaders and with ones compiled here (RUNE_DISABLE_DXBC).
param([string]$Bin)
$ErrorActionPreference = 'Stop'
$exe = (Resolve-Path $Bin).Path
$tmp = Join-Path $env:RUNNER_TEMP 'env'; $dx = Join-Path (Get-Location) 'crash'
New-Item -ItemType Directory -Force $tmp, $dx | Out-Null
$n = 0
foreach ($round in 1..3) {
  foreach ($off in '1', '') {
    foreach ($case in @(@('flat', 'demo'), @('flat', 'android'), @('flat', 'foldable'), @('3d', 'demo'), @('3d', 'environment'), @('3d', 'environment-rain'))) {
      $view, $scene = $case
      if ($off -eq '' -and $round -gt 1) { continue }
      if ($view -eq '3d') { $env:SIMEE_VIEW = '3d' } else { Remove-Item Env:SIMEE_VIEW -ErrorAction SilentlyContinue }
      if ($off) { $env:RUNE_DISABLE_DXBC = $off } else { Remove-Item Env:RUNE_DISABLE_DXBC -ErrorAction SilentlyContinue }
      $env:RUNE_DBG_DIR = $dx
      $t = Get-Date
      $p = Start-Process $exe -ArgumentList '--snap', "$tmp\$n.png", '--scene', $scene -PassThru -NoNewWindow -RedirectStandardError "$tmp\$n.err" -RedirectStandardOutput "$tmp\$n.out"
      $null = $p.Handle
      $code = if ($p.WaitForExit(120000)) { '{0:x8}' -f $p.ExitCode } else { $p.Kill(); 'timeout' }
      $drawn = (Get-Content "$tmp\$n.err" | Where-Object { $_ -match '^DRAWN ' } | ForEach-Object { $_.Substring(6) } | Sort-Object -Unique) -join ' ; '
      Write-Host "ENV $code disable_dxbc=[$off] $view $scene $([int]((Get-Date) - $t).TotalSeconds)s picture=$(Test-Path "$tmp\$n.png") | $drawn"
      if ($code -ne '00000000' -and $code -ne 'c0000005') { Get-Content "$tmp\$n.err" -Tail 5 }
      if ($round -eq 1 -and (Test-Path "$tmp\$n.png")) { Copy-Item "$tmp\$n.png" "$dx\$view-$scene.png" }
      $n++
    }
  }
}
exit 0
