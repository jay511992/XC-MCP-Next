@echo off
setlocal
powershell.exe -NoProfile -ExecutionPolicy Bypass -File "%~dp0dll\build.ps1" -OutputDirectory "%~dp0out" %*
exit /b %ERRORLEVEL%
