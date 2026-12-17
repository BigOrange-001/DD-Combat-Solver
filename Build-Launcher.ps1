$ErrorActionPreference = 'Stop'
$root = $PSScriptRoot
$guard = Join-Path $root 'experiments/run_storage010.py'
$pack = Join-Path $root 'work/packaging'
$deps = Join-Path $pack 'python'
$licenses = Join-Path $pack 'licenses'
$runtime = Join-Path $root 'work/task012'
$worker = Join-Path $runtime 'steam-overlay/steam-route-worker.exe'
$hud = Join-Path $runtime 'steam-hud/dbghelp.dll'
foreach ($file in @($worker, $hud)) {
    if (-not (Test-Path -LiteralPath $file -PathType Leaf)) { throw 'Run Build-Steam.ps1 first.' }
}

$oldPythonPath = $env:PYTHONPATH
Push-Location $root
try {
    python -B $guard --expected-bytes 450000000 -- python -B -m pip install --disable-pip-version-check --target $deps --upgrade PyInstaller==6.22.3 -r requirements.txt
    if ($LASTEXITCODE -ne 0) { throw 'Launcher dependency installation failed.' }
    $env:PYTHONPATH = $deps
    New-Item -ItemType Directory -Path $licenses -Force | Out-Null
    $base = python -B -c 'import sys; print(sys.base_prefix)'
    # Third-party installers can replace the interpreter's top-level LICENSE.txt.
    # Only use the Windows distribution's notice for the exact runtime we ship.
    @'
from io import BytesIO
from pathlib import Path
import sys
from urllib.request import urlopen
from zipfile import ZipFile

base = Path(sys.base_prefix)
license_file = base / "LICENSE.txt"
notice = license_file.read_bytes() if license_file.is_file() else b""
marker = b"PYTHON SOFTWARE FOUNDATION LICENSE"
if marker not in notice:
    version = ".".join(map(str, sys.version_info[:3]))
    dll = f"python{sys.version_info.major}{sys.version_info.minor}.dll"
    url = f"https://www.python.org/ftp/python/{version}/python-{version}-embed-amd64.zip"
    with urlopen(url, timeout=60) as response, ZipFile(BytesIO(response.read())) as dist:
        if dist.read(dll) != (base / dll).read_bytes():
            raise SystemExit("Python distribution does not match the installed runtime.")
        notice = dist.read("LICENSE.txt")
if marker not in notice:
    raise SystemExit("Missing Python Software Foundation notice.")
(Path(sys.argv[1]) / "Python-LICENSE.txt").write_bytes(notice)
'@ | python -B - $licenses
    if ($LASTEXITCODE -ne 0) { throw 'Python license collection failed.' }
    Copy-Item -LiteralPath (Join-Path $deps 'pillow-12.1.1.dist-info/licenses/LICENSE') -Destination (Join-Path $licenses 'Pillow-LICENSE.txt')
    Copy-Item -LiteralPath (Join-Path $deps 'websocket_client-1.9.2.dist-info/licenses/LICENSE') -Destination (Join-Path $licenses 'websocket-client-LICENSE.txt')
    Copy-Item -LiteralPath (Join-Path $deps 'pyinstaller-6.22.3.dist-info/licenses/COPYING.txt') -Destination (Join-Path $licenses 'PyInstaller-COPYING.txt')
    Copy-Item -LiteralPath (Join-Path $root 'licenses/steam-search-MIT.txt') -Destination $licenses
    foreach ($name in @('tcl8.6', 'tk8.6')) {
        $license = Join-Path $base "tcl/$name/license.terms"
        if (Test-Path -LiteralPath $license) { Copy-Item -LiteralPath $license -Destination (Join-Path $licenses "$name-LICENSE.txt") }
    }

    $argsForPack = @(
        '--onefile', '--console', '--noconfirm', '--noupx', '--name', 'DD-Combat-Solver',
        '--exclude-module', 'numpy', '--exclude-module', 'psutil',
        '--paths', $deps, '--distpath', (Join-Path $root 'work/release'),
        '--workpath', (Join-Path $pack 'build'), '--specpath', $pack,
        '--add-data', "${root}/steam-observer.json:.",
        '--add-data', "${root}/experiments/route_overlay/index.html:experiments/route_overlay",
        '--add-data', "${worker}:work/task012/steam-overlay",
        '--add-data', "${hud}:work/task012/steam-hud",
        '--add-data', "${licenses}:licenses",
        (Join-Path $root 'experiments/steam_launcher.py')
    )
    python -B $guard --expected-bytes 1200000000 -- python -B -m PyInstaller @argsForPack
    if ($LASTEXITCODE -ne 0) { throw 'Launcher packaging failed.' }

    # Refresh both release attachments with every successful launcher build.
    $release = Join-Path $root 'work/release'
    $notices = Join-Path $release 'THIRD-PARTY-LICENSES.txt'
    $sections = @('Third-party notices for DD Combat Solver for Windows',
                  'Source: https://github.com/pyinstaller/pyinstaller/tree/v6.22.3 (PyInstaller and its bootloader)')
    foreach ($file in (Get-ChildItem -LiteralPath $licenses -File -Filter '*.txt' | Sort-Object Name)) {
        $sections += "===== $($file.Name) =====`r`n`r`n" + [IO.File]::ReadAllText($file.FullName).TrimEnd()
    }
    [IO.File]::WriteAllText($notices, ($sections -join "`r`n`r`n") + "`r`n", [Text.UTF8Encoding]::new($false))
    Get-FileHash -Algorithm SHA256 -LiteralPath (Join-Path $release 'DD-Combat-Solver.exe'), $notices |
        ForEach-Object { $_.Hash.ToLowerInvariant() + '  ' + [IO.Path]::GetFileName($_.Path) } |
        Set-Content -LiteralPath (Join-Path $release 'SHA256SUMS.txt') -Encoding ascii
} finally {
    $env:PYTHONPATH = $oldPythonPath
    Pop-Location
}
