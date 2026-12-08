@echo off
chcp 65001 >nul
cd /d "%~dp0"
echo ============================================================
echo   Kamen Modpack — Сборка дельта-патча для автообновления
echo ============================================================
set /p PREV="Прошлая версия (например 1.0.0): "
set /p VER="Новая версия (например 1.0.1): "
set /p NOTES="Что изменилось (кратко): "
if "%PREV%"=="" (
  echo Ошибка: укажите прошлую версию!
  pause
  exit /b 1
)
if "%VER%"=="" (
  echo Ошибка: укажите новую версию!
  pause
  exit /b 1
)
echo.
python kamen_release.py build-patch --prev "%PREV%" --version "%VER%" --notes "%NOTES%"
echo.
pause
