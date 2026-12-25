# Scratch (#5227): with page heap on, renders once per variant and says which shader functions, replaced by
# a zero value, stop the crash.
param([string]$Bin, [int]$AtOnce)
$ErrorActionPreference = 'Stop'
$exe = (Resolve-Path $Bin).Path
$tmp = Join-Path $env:RUNNER_TEMP 'stubs'
New-Item -ItemType Directory -Force $tmp | Out-Null
$v = @()
foreach ($s in 'demo', 'android', 'environment', 'environment-rain') { $v += , @('flat', $s, ''); $v += , @('3d', $s, '') }
foreach ($s in 'fs', 'fs_backdrop', 'blit_fs', 'fs,fs_backdrop', 'fs,fs_backdrop,blit_fs') { $v += , @('3d', 'environment', $s) }
$names = Get-ChildItem src/scene/*.wgsl | ForEach-Object { Select-String -Path $_ -Pattern 'fn ([a-z_0-9]+)\(.*->' } | ForEach-Object { $_.Matches[0].Groups[1].Value } |
  Where-Object { $_ -notmatch '^(vs|blit_vs|vs_backdrop|fs|fs_backdrop|blit_fs)$' }
foreach ($s in $names) { $v += , @('3d', 'environment', $s) }
$running = @(); $n = 0
while ($n -lt $v.Count -or $running.Count) {
  while ($running.Count -lt $AtOnce -and $n -lt $v.Count) {
    $view, $scene, $stub = $v[$n]
    if ($view -eq '3d') { $env:SIMEE_VIEW = '3d' } else { Remove-Item Env:SIMEE_VIEW -ErrorAction SilentlyContinue }
    $env:SIMEE_STUB = $stub
    $p = Start-Process $exe -ArgumentList '--snap', "$tmp\$n.png", '--scene', $scene -PassThru -NoNewWindow -RedirectStandardError "$tmp\$n.err" -RedirectStandardOutput "$tmp\$n.out"
    $null = $p.Handle
    $running += [pscustomobject]@{ p = $p; n = $n; what = "$view $scene stub=[$stub]"; start = Get-Date }
    $n++
  }
  Start-Sleep -Milliseconds 100
  $still = @()
  foreach ($r in $running) {
    if (-not $r.p.HasExited -and ((Get-Date) - $r.start).TotalSeconds -lt 90) { $still += $r; continue }
    if (-not $r.p.HasExited) { $r.p.Kill(); $code = 'timeout' } else { $code = '{0:x8}' -f $r.p.ExitCode }
    $did = @(Select-String -Path "$tmp\$($r.n).err" -Pattern '^STUBBED').Count
    Write-Host "VARIANT $code picture=$(Test-Path "$tmp\$($r.n).png") stubbed=$did $($r.what)"
    if ($code -ne 'c0000005' -and $code -ne '00000000') { Get-Content "$tmp\$($r.n).err" -Tail 6 | ForEach-Object { Write-Host "    $_" } }
  }
  $running = $still
}
exit 0
