@echo off
chcp 65001 >nul
cd /d "%~dp0"
echo ============================================================
echo   Kamen Modpack — Автоматическая публикация релиза на GitHub
echo ============================================================
set /p VER="Версия релиза для загрузки (например 1.0.0 или 1.0.1): "
set /p WITH_EXE="Приложить KamenModpackLauncher.exe? (y/n) [n]: "
if "%VER%"=="" exit /b 1
if /i "%WITH_EXE%"=="y" (
  python publish_github.py --version "%VER%" --with-launcher
) else (
  python publish_github.py --version "%VER%"
)
echo.
pause
