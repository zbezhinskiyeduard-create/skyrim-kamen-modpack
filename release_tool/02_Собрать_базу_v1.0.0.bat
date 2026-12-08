@echo off
chcp 65001 >nul
cd /d "%~dp0"
echo ============================================================
echo   Kamen Modpack — Сборка чистой автономной базы (All-in-One)
echo ============================================================
set /p VER="Введите версию базы [по умолчанию 1.0.0]: "
if "%VER%"=="" set VER=1.0.0
set /p NOTES="Краткое описание релиза: "
if "%NOTES%"=="" set NOTES=Первый релиз Kamen Modpack (Skyrim SE 1.7.104 + 341 мод).
echo.
python kamen_release.py build-base --version "%VER%" --notes "%NOTES%"
echo.
pause
