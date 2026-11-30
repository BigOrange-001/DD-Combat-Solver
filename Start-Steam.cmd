@echo off
setlocal
python -B -X utf8 "%~dp0experiments\steam_route_overlay.py" %*
if errorlevel 1 pause
