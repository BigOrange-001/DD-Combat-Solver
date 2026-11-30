param([string]$TargetDir)

$ErrorActionPreference = 'Stop'
$root = $PSScriptRoot
if (-not $TargetDir) { $TargetDir = Join-Path $root 'work/rust-target' }
$TargetDir = [System.IO.Path]::GetFullPath($TargetDir)
$guard = Join-Path $root 'experiments/run_storage010.py'
$output = Join-Path $root 'work/task012/steam-overlay'
$intermediate = Join-Path $root 'work/task012/overlay-obj'
$manifest = Join-Path $root 'sim/Cargo.toml'
$project = Join-Path $root 'experiments/route_overlay/DDRouteOverlay.csproj'

Push-Location $root
try {
    python -B $guard --expected-bytes 2000000000 -- cargo build --locked --release --manifest-path $manifest --target-dir $TargetDir -p dd-shadow --bin steam-route-worker
    if ($LASTEXITCODE -ne 0) { throw 'Steam route worker build failed' }
    & (Join-Path $root 'experiments/build_steam_route_hud.ps1')
    python -B $guard --expected-bytes 700000000 -- dotnet build $project --configuration Release --output $output "-p:BaseIntermediateOutputPath=$intermediate/"
    if ($LASTEXITCODE -ne 0) { throw 'Steam external overlay build failed' }
    Copy-Item -LiteralPath (Join-Path $TargetDir 'release/steam-route-worker.exe') -Destination $output
} finally {
    Pop-Location
}
