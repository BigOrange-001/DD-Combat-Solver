$ErrorActionPreference = 'Stop'
$root = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
$output = Join-Path $root 'work/task012/steam-hud'
$vswhere = 'C:\Program Files (x86)\Microsoft Visual Studio\Installer\vswhere.exe'
$vs = & $vswhere -latest -products '*' -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath
if (-not $vs) { throw 'MSVC x64 tools required' }
$vc = Join-Path $vs 'VC/Auxiliary/Build/vcvars64.bat'
New-Item -ItemType Directory -Path $output -Force | Out-Null
$cmd = Join-Path $output 'compile.cmd'
@(
    '@echo off'
    ('call "' + $vc + '" >nul')
    'if errorlevel 1 exit /b 1'
    ('cd /d "' + $output + '"')
    ('cl /nologo /std:c++20 /W4 /WX /EHsc /MT /O2 /LD "' + $PSScriptRoot + '\steam_route_hud.cpp" user32.lib gdi32.lib opengl32.lib advapi32.lib /link /OUT:dbghelp.dll')
    'exit /b %errorlevel%'
) | Set-Content -LiteralPath $cmd -Encoding ascii
python -B (Join-Path $PSScriptRoot 'run_storage010.py') --expected-bytes 15000000 -- $env:ComSpec /d /c $cmd
if ($LASTEXITCODE -ne 0) { throw 'Steam route HUD build failed' }
