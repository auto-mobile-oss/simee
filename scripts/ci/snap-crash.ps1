# Scratch (#5227): renders the environment scenes headless for a while, counts how the processes end,
# and prints the stack of the first crashes.
param([string]$Bin, [int]$AtOnce, [int]$Minutes)
$ErrorActionPreference = 'Stop'
$exe = (Resolve-Path $Bin).Path
$crash = Join-Path (Get-Location) 'crash'
$tmp = Join-Path $env:RUNNER_TEMP 'snaps'
New-Item -ItemType Directory -Force $crash, $tmp | Out-Null
$key = 'HKLM:\SOFTWARE\Microsoft\Windows\Windows Error Reporting\LocalDumps\simee-desktop.exe'
New-Item -Path $key -Force | Out-Null
New-ItemProperty $key DumpFolder -Value $crash -PropertyType ExpandString -Force | Out-Null
New-ItemProperty $key DumpType -Value 1 -PropertyType DWord -Force | Out-Null
New-ItemProperty $key DumpCount -Value 20 -PropertyType DWord -Force | Out-Null
$env:SIMEE_VIEW = '3d'
$scenes = 'environment', 'environment-glare', 'environment-rain', 'environment-moving', 'environment-coated', 'environment-low', 'environment-medium'
$until = (Get-Date).AddMinutes($Minutes)
$n = 0; $ends = @{}; $running = @()
while ($running.Count -gt 0 -or (Get-Date) -lt $until) {
  while ($running.Count -lt $AtOnce -and (Get-Date) -lt $until) {
    $scene = $scenes[$n % $scenes.Count]
    $p = Start-Process $exe -ArgumentList '--snap', "$tmp\$n.png", '--scene', $scene -PassThru -NoNewWindow -RedirectStandardError "$tmp\$n.err" -RedirectStandardOutput "$tmp\$n.out"
    $null = $p.Handle # keeps ExitCode readable
    $running += [pscustomobject]@{ p = $p; n = $n; scene = $scene; start = Get-Date }
    $n++
  }
  Start-Sleep -Milliseconds 200
  $still = @()
  foreach ($r in $running) {
    if (-not $r.p.HasExited) { $still += $r; continue }
    $code = '0x{0:x8}' -f $r.p.ExitCode
    $ends[$code] = 1 + $ends[$code]
    if ($code -ne '0x00000000') {
      $took = [int]((Get-Date) - $r.start).TotalSeconds
      Write-Host "END $code pid $($r.p.Id) $($r.scene) after ${took}s, picture written: $(Test-Path "$tmp\$($r.n).png")"
      Get-Content "$tmp\$($r.n).err" -Tail 5 | ForEach-Object { Write-Host "  $_" }
    }
    Remove-Item "$tmp\$($r.n).png" -ErrorAction SilentlyContinue
  }
  $running = $still
}
Write-Host "RESULT at once $AtOnce, renders $n"
$ends.GetEnumerator() | ForEach-Object { Write-Host "RESULT $($_.Key): $($_.Value)" }
Start-Sleep 5
$dumps = @(Get-ChildItem $crash -Filter *.dmp)
Write-Host "RESULT dumps $($dumps.Count)"
Copy-Item $exe, ($exe -replace '\.exe$', '.pdb'), ($exe -replace 'simee-desktop\.exe$', 'simee_desktop.pdb') $crash -ErrorAction SilentlyContinue
$cdb = 'C:\Program Files (x86)\Windows Kits\10\Debuggers\x64\cdb.exe'
if (-not (Test-Path $cdb)) { Write-Host 'RESULT no cdb'; exit 0 }
foreach ($d in $dumps | Select-Object -First 4) {
  Write-Host "=== STACK $($d.Name)"
  & $cdb -z $d.FullName -y "srv*$env:RUNNER_TEMP\sym*https://msdl.microsoft.com/download/symbols;$(Split-Path $exe)" -c '.lines -d; .ecxr; r; kn 60; ~*kn 14; q' 2>&1 | Select-Object -Last 260
}
