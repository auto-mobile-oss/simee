# Renders a fixed set of the desktop's headless scenes on Windows through WARP (D3D12's software
# rasterizer, what a windows-latest runner has: no GPU) and fails on a scene that doesn't render or
# renders blank, black or the wrong size (#2010). The PNGs stay in -Out for the CI artifact.
#
#   scripts/ci/windows-scenes.ps1 -Bin desktop\target\ci\simee-desktop.exe -Out scenes
#
# Rune picks the DX12 backend on Windows and falls back to the CPU adapter when no GPU is found,
# so nothing needs setting to get WARP; a run that finds no adapter exits non-zero
# (`no GPU adapter`) and the scene fails.
param(
  [Parameter(Mandatory)][string]$Bin,
  [Parameter(Mandatory)][string]$Out
)
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Drawing

# --size is in points; a headless snapshot is drawn at 2x (the 800x870 window came out 1600x1740 on
# windows-latest, as on a Retina Mac), whatever the runner's display scale.
$scale = 2
$width = 800 * $scale
$height = 870 * $scale
# name, view ('' is the window's own, '3d' is the 3D view's wgpu pipeline: WGSL through naga to HLSL)
$scenes = @(
  @('demo', ''), @('android', ''), @('foldable', ''), @('watch', ''), @('tv', ''), @('empty', ''),
  @('settings', ''), @('settings-light', ''), @('pane-database-query', ''),
  @('placed-camera-sources', ''), @('playback-events', ''),
  @('foldable-half', '3d'), @('environment', '3d'), @('environment-glare', '3d'), @('environment-rain', '3d')
)

New-Item -ItemType Directory -Force -Path $Out | Out-Null
$failed = @()
foreach ($s in $scenes) {
  $name, $view = $s
  $label = if ($view) { "$name-$view" } else { $name }
  $png = Join-Path (Resolve-Path $Out) "$label.png"
  if ($view) { $env:SIMEE_VIEW = $view } else { Remove-Item Env:SIMEE_VIEW -ErrorAction SilentlyContinue }
  & $Bin --snap $png --scene $name --size "800x870" --settle 2>&1 | Out-Host
  if ($LASTEXITCODE -ne 0 -or -not (Test-Path $png)) { $failed += "${label}: --snap exited $LASTEXITCODE"; continue }

  $bmp = [System.Drawing.Bitmap]::new($png)
  try {
    if ($bmp.Width -ne $width -or $bmp.Height -ne $height) {
      $failed += "${label}: $($bmp.Width)x$($bmp.Height), expected ${width}x${height}"; continue
    }
    # Count the distinct colors and the pixels that aren't near black, on an 8-pixel grid.
    $seen = [System.Collections.Generic.HashSet[int]]::new()
    $lit = 0; $n = 0
    for ($y = 0; $y -lt $height; $y += 8) {
      for ($x = 0; $x -lt $width; $x += 8) {
        $c = $bmp.GetPixel($x, $y)
        [void]$seen.Add($c.ToArgb())
        if ($c.R + $c.G + $c.B -gt 24) { $lit++ }
        $n++
      }
    }
  } finally { $bmp.Dispose() }
  $litPct = [math]::Round(100 * $lit / $n, 1)
  Write-Host "${label}: $($seen.Count) colors, $litPct% not black"
  if ($seen.Count -lt 8) { $failed += "${label}: blank ($($seen.Count) distinct colors)" }
  elseif ($litPct -lt 5) { $failed += "${label}: black ($litPct% of pixels lit)" }
}
if ($failed.Count) {
  $failed | ForEach-Object { Write-Host "::error::$_" }
  exit 1
}
