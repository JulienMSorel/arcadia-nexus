@echo off
rem Builds Arcadia Nexus from the repo clone next to this file and drops the
rem binaries here (old versions go to Old). Keep this file in
rem D:\Development\Arcadia Nexus, next to repo\. Arguments go to the script:
rem   Build-Nexus.cmd                 build + test the current checkout, deploy
rem   Build-Nexus.cmd -Ref <branch>   fetch and check out a branch first
rem   Build-Nexus.cmd -NoDeploy       build + test only, copy nothing
rem   Build-Nexus.cmd -SkipTests      no clippy and no tests (faster, riskier)
rem Nothing is deployed if any step fails (exit code 1).
rem The script is copied out of the repo first, so it still runs after a
rem checkout of a branch that does not have it yet.
setlocal
set "HERE=%~dp0"
if exist "%HERE%repo\scripts\build-windows.ps1" (
  if not exist "%HERE%Build" mkdir "%HERE%Build"
  copy /y "%HERE%repo\scripts\build-windows.ps1" "%HERE%Build\build-windows.ps1" >nul
)
powershell -NoProfile -ExecutionPolicy Bypass -File "%HERE%Build\build-windows.ps1" -Root "%HERE%repo" -Out "%HERE%." %*
set "RC=%ERRORLEVEL%"
if "%~1"=="" pause
exit /b %RC%
