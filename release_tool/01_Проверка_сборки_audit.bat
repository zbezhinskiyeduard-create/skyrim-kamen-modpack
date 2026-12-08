@echo off
chcp 65001 >nul
cd /d "%~dp0"
python kamen_release.py audit
echo.
pause
