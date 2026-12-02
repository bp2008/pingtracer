@echo off
rem Builds an unoptimized PingTracer for local testing: Releases\windows-x64-debug\PingTracer.exe.
rem
rem It rebuilds in a few seconds, but runs slower and is about 17 MB.  It opens a console window that shows the log as
rem it is written, and its debugging symbols (PingTracer.pdb) stay in src-tauri\target\debug.  Use build_win_release.cmd
rem for a program to hand out.
rem
rem Needs Rust (https://rustup.rs, with the Visual Studio C++ build tools it asks for) and Node.js (https://nodejs.org).

setlocal
cd /d "%~dp0"
set OUT=Releases\windows-x64-debug

rem Started by double-clicking (or from PowerShell), this script has its own window, which would close as soon as it
rem ends; so it waits for a key first.  Run from a cmd console, it does not.
set PAUSE_AT_END=
echo %cmdcmdline% | find /i "%~f0" >nul && set PAUSE_AT_END=1

rem A console opened before Rust was installed does not have it on its PATH yet.
where cargo >nul 2>nul || set "PATH=%USERPROFILE%\.cargo\bin;%PATH%"
where cargo >nul 2>nul || (echo Rust is not installed. Get it from https://rustup.rs & goto :fail)
where npm >nul 2>nul || (echo Node.js is not installed. Get it from https://nodejs.org & goto :fail)

echo.
echo === Building the user interface (ui\dist) ===
pushd ui
rem npm ci reinstalls every package (about 10 seconds), so it runs only when package-lock.json is newer than the last install.
node -e "const fs=require('fs');process.exit(fs.statSync('package-lock.json').mtimeMs>fs.statSync('node_modules/.package-lock.json').mtimeMs?1:0)" 2>nul || call npm ci --no-audit --no-fund || (popd & goto :fail)
rem vite.config.js keeps the timestamps of unchanged files, so an unchanged user interface does not make cargo recompile.
call node_modules\.bin\vite build || (popd & goto :fail)
popd

echo.
echo === Building PingTracer.exe (debug) ===
pushd src-tauri
rem tauri/custom-protocol embeds ui\dist in the executable (without it, the program loads the UI from the Vite dev server).
cargo build --features tauri/custom-protocol || (popd & goto :fail)
popd

if not exist "%OUT%" mkdir "%OUT%"
copy /y "src-tauri\target\debug\PingTracer.exe" "%OUT%\PingTracer.exe" >nul || (echo Could not replace %OUT%\PingTracer.exe; close it if it is running. & goto :fail)

echo.
echo Built %CD%\%OUT%\PingTracer.exe
if defined PAUSE_AT_END pause
exit /b 0

:fail
echo.
echo The build failed.
if defined PAUSE_AT_END pause
exit /b 1
