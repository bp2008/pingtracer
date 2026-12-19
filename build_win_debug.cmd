@echo off
rem Builds an unoptimized PingTracer for local testing: Releases\windows-x64-debug\PingTracer.exe.
rem
rem It rebuilds in a few seconds, but runs slower and is about 17 MB.  It opens a console window that shows the log as
rem it is written, and its debugging symbols (PingTracer.pdb) stay in app\target\debug.  Use build_win_release.cmd
rem for a program to hand out.
rem
rem The program is built in Releases\intermediate\windows-x64-debug\PingTracer-intermediate.exe (not meant to be run),
rem then build_win_finish.ps1 copies it to Releases\windows-x64-debug\PingTracer.exe.  If that file is in use, it offers
rem to close what runs it, replace it and start it again; declined, the copy is skipped with a warning, and building
rem again with no changes only tries the copy again.  A colored banner at the end says how it went.
rem
rem Needs Rust (https://rustup.rs, with the Visual Studio C++ build tools it asks for) and Node.js (https://nodejs.org).

setlocal
cd /d "%~dp0"
set OUT=Releases\windows-x64-debug
set INTER=Releases\intermediate\windows-x64-debug
set STEP=Finding Rust and Node.js

rem Started by double-clicking (or from PowerShell), this script has its own window, which would close as soon as it
rem ends; so it waits for a key first.  Run from a cmd console, it does not.
set PAUSE_AT_END=
echo %cmdcmdline% | find /i "%~f0" >nul && set PAUSE_AT_END=1

rem A console opened before Rust was installed does not have it on its PATH yet.
where cargo >nul 2>nul || set "PATH=%USERPROFILE%\.cargo\bin;%PATH%"
where cargo >nul 2>nul || (echo Rust is not installed. Get it from https://rustup.rs & goto :fail)
where npm >nul 2>nul || (echo Node.js is not installed. Get it from https://nodejs.org & goto :fail)

set STEP=Building the user interface
echo.
echo === Building the user interface (ui\dist) ===
pushd ui
rem npm ci reinstalls every package (about 10 seconds), so it runs only when package-lock.json is newer than the last install.
node -e "const fs=require('fs');process.exit(fs.statSync('package-lock.json').mtimeMs>fs.statSync('node_modules/.package-lock.json').mtimeMs?1:0)" 2>nul || call npm ci --no-audit --no-fund || (popd & goto :fail)
rem vite.config.js keeps the timestamps of unchanged files, so an unchanged user interface does not make cargo recompile.
call node_modules\.bin\vite build || (popd & goto :fail)
popd

set STEP=Building PingTracer.exe
echo.
echo === Building PingTracer.exe (debug) ===
pushd app
cargo build || (popd & goto :fail)
popd

set STEP=Copying the build to %INTER%
if not exist "%INTER%" mkdir "%INTER%"
copy /y "app\target\debug\PingTracer.exe" "%INTER%\PingTracer-intermediate.exe" >nul || goto :fail

rem Copies the program to %OUT% and shows how it went: exit code 0 done, 2 built but not copied (in use), 1 failed.
echo.
echo === Finishing ===
powershell -NoProfile -ExecutionPolicy Bypass -File build_win_finish.ps1 -Built "%INTER%\PingTracer-intermediate.exe" -Out "%OUT%\PingTracer.exe" -Title "PingTracer (debug build)"
set RESULT=%ERRORLEVEL%
if defined PAUSE_AT_END pause
exit /b %RESULT%

:fail
powershell -NoProfile -ExecutionPolicy Bypass -File build_win_finish.ps1 -Failed "Failed while: %STEP%."
if defined PAUSE_AT_END pause
exit /b 1
