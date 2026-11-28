@echo off
setlocal
powershell.exe -NoProfile -ExecutionPolicy Bypass -File "%~dp0dll\build.ps1" %*
exit /b %ERRORLEVEL%
