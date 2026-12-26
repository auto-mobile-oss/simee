# Scratch (#5227): with page heap on, the same renders with the system's WARP and with newer ones from
# Microsoft's NuGet package, whose d3d10warp.dll a program loads from its own folder.
param([string]$Bin)
$ErrorActionPreference = 'Stop'
$exe = (Resolve-Path $Bin).Path; $dir = Split-Path $exe
$tmp = Join-Path $env:RUNNER_TEMP 'warp'; New-Item -ItemType Directory -Force $tmp, crash | Out-Null
Write-Host "WARP system $((Get-Item C:\Windows\System32\d3d10warp.dll).VersionInfo.FileVersion)"
$n = 0
foreach ($v in 'system', '1.0.13', '1.0.16.1', '1.0.19', '1.0.21', '1.0.23') {
  $local = Join-Path $dir 'd3d10warp.dll'
  if (Test-Path $local) { Remove-Item $local }
  if ($v -ne 'system') {
    $pkg = Join-Path $tmp "$v.zip"
    try { Invoke-WebRequest "https://api.nuget.org/v3-flatcontainer/microsoft.direct3d.warp/$v/microsoft.direct3d.warp.$v.nupkg" -OutFile $pkg } catch { Write-Host "WARP $v no package"; continue }
    Expand-Archive $pkg (Join-Path $tmp $v) -Force
    $dll = Get-ChildItem (Join-Path $tmp $v) -Recurse -Filter d3d10warp.dll | Where-Object { $_.FullName -match 'x64' } | Select-Object -First 1
    Copy-Item $dll.FullName $local
    Write-Host "WARP $v file $($dll.VersionInfo.FileVersion) $($dll.Length) bytes sha256 $((Get-FileHash $pkg).Hash)"
  }
  foreach ($case in @(@('flat', 'demo'), @('flat', 'foldable'), @('3d', 'environment'), @('3d', 'environment-rain'))) {
    $view, $scene = $case
    if ($view -eq '3d') { $env:SIMEE_VIEW = '3d' } else { Remove-Item Env:SIMEE_VIEW -ErrorAction SilentlyContinue }
    foreach ($i in 1..3) {
      $t = Get-Date
      $p = Start-Process $exe -ArgumentList '--snap', "$tmp\$n.png", '--scene', $scene -PassThru -NoNewWindow -RedirectStandardError "$tmp\$n.err" -RedirectStandardOutput "$tmp\$n.out"
      $null = $p.Handle; $from = ''
      while (-not $p.HasExited -and ((Get-Date) - $t).TotalSeconds -lt 120) {
        if (-not $from) { try { $p.Refresh(); $from = ($p.Modules | Where-Object ModuleName -eq 'd3d10warp.dll').FileName } catch {} }
        Start-Sleep -Milliseconds 100
      }
      $code = if ($p.HasExited) { '{0:x8}' -f $p.ExitCode } else { $p.Kill(); 'timeout' }
      Write-Host "RENDER $v $code $view $scene $([int]((Get-Date) - $t).TotalSeconds)s picture=$(Test-Path "$tmp\$n.png") from=$from"
      if ($i -eq 1 -and (Test-Path "$tmp\$n.png")) { Copy-Item "$tmp\$n.png" "crash\$v-$view-$scene.png" }
      $n++
    }
  }
}
exit 0
