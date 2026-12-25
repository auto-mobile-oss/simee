# Scratch (#5227): renders the environment scenes headless under cdb for a while and prints the stack
# of every process that ends with an access violation.
param([string]$Bin, [int]$AtOnce, [int]$Minutes)
$ErrorActionPreference = 'Stop'
$exe = (Resolve-Path $Bin).Path
$crash = Join-Path (Get-Location) 'crash'
$tmp = Join-Path $env:RUNNER_TEMP 'snaps'
New-Item -ItemType Directory -Force $crash, $tmp | Out-Null
$cdb = 'C:\Program Files (x86)\Windows Kits\10\Debuggers\x64\cdb.exe'
$sym = "srv*$env:RUNNER_TEMP\sym*https://msdl.microsoft.com/download/symbols;$(Split-Path $exe)"
$env:SIMEE_VIEW = '3d'
$scenes = 'environment', 'environment-glare', 'environment-rain', 'environment-moving', 'environment-coated', 'environment-low', 'environment-medium'
$until = (Get-Date).AddMinutes($Minutes)
$n = 0; $crashes = 0; $pictures = 0; $running = @()
while ($running.Count -gt 0 -or (Get-Date) -lt $until) {
  while ($running.Count -lt $AtOnce -and (Get-Date) -lt $until) {
    $scene = $scenes[$n % $scenes.Count]
    # Only an exception nothing handled (second chance) stops the process.
    Set-Content "$tmp\$n.cmd" "sxd -c2 `".echo CRASHSTACK; .lastevent; r; kn 80; .echo ALLTHREADS; ~*kn 30; .echo MODULES; lm; .dump /mih $crash\$n.dmp; q`" av`ng`nq"
    $a = @('-G', '-hd', '-y', "`"$sym`"", '-cf', "$tmp\$n.cmd", '-logo', "$tmp\$n.log", $exe, '--snap', "$tmp\$n.png", '--scene', $scene)
    $p = Start-Process $cdb -ArgumentList $a -PassThru -NoNewWindow -RedirectStandardError "$tmp\$n.err" -RedirectStandardOutput "$tmp\$n.out"
    $running += [pscustomobject]@{ p = $p; n = $n; scene = $scene; start = Get-Date }
    $n++
  }
  Start-Sleep -Milliseconds 200
  $still = @()
  foreach ($r in $running) {
    if (-not $r.p.HasExited) { $still += $r; continue }
    if (Test-Path "$tmp\$($r.n).png") { $pictures++ }
    if (Select-String -Path "$tmp\$($r.n).log" -Pattern '^CRASHSTACK' -Quiet) {
      $crashes++
      Write-Host "=== CRASH $crashes render $($r.n) $($r.scene) after $([int]((Get-Date) - $r.start).TotalSeconds)s"
      Copy-Item "$tmp\$($r.n).log" "$crash\$($r.n).log"
      $all = Get-Content "$tmp\$($r.n).log"
      $from = [array]::IndexOf($all, 'CRASHSTACK')
      $all[$from..([Math]::Min($from + $(if ($crashes -le 2) { 60 } else { 24 }), $all.Count - 1))] | ForEach-Object { Write-Host $_ }
    } elseif ($n -le 2) { Get-Content "$tmp\$($r.n).log" -Tail 12 | ForEach-Object { Write-Host "  $_" } }
    Remove-Item "$tmp\$($r.n).png" -ErrorAction SilentlyContinue
  }
  $running = $still
}
Write-Host "RESULT at once $AtOnce, renders $n, pictures $pictures, crashes $crashes"
