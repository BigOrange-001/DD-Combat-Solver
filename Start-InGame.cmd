@echo off
cd /d "%~dp0"
set PYTHONUTF8=1
python -B experiments\steam_route_overlay.py --in-game %*
if errorlevel 1 pause
