@echo off
rem Builds an unoptimized PingTracer for local testing: Releases\windows-x64-debug\PingTracer.exe.
rem
rem It rebuilds in seconds (about half a minute when the window's code changed, since the browser interface is the same
rem code), but runs slower and is about 50 MB.  It opens a console window that shows the log as it is written, and its
rem debugging symbols (PingTracer.pdb) stay in app\target\debug.  Use build_win_release.cmd for a program to hand out.
rem
rem The program is built in Releases\intermediate\windows-x64-debug\PingTracer-intermediate.exe (not meant to be run),
rem then build_win_finish.ps1 copies it to Releases\windows-x64-debug\PingTracer.exe.  If that file is in use, it offers
rem to close what runs it, replace it and start it again; declined, the copy is skipped with a warning, and building
rem again with no changes only tries the copy again.  A colored banner at the end says how it went.
rem
rem Needs Rust (https://rustup.rs, with the Visual Studio C++ build tools it asks for).

setlocal
cd /d "%~dp0"
set OUT=Releases\windows-x64-debug
set INTER=Releases\intermediate\windows-x64-debug
set STEP=Finding Rust

rem Started by double-clicking (or from PowerShell), this script has its own window, which would close as soon as it
rem ends; so it waits for a key first.  Run from a cmd console, it does not.
set PAUSE_AT_END=
echo %cmdcmdline% | find /i "%~f0" >nul && set PAUSE_AT_END=1

rem A console opened before Rust was installed does not have it on its PATH yet.
where cargo >nul 2>nul || set "PATH=%USERPROFILE%\.cargo\bin;%PATH%"
where cargo >nul 2>nul || (echo Rust is not installed. Get it from https://rustup.rs & goto :fail)

set STEP=Building the browser interface
echo.
echo === Building the browser interface (app\web-dist) ===
rustup target list --installed | find "wasm32-unknown-unknown" >nul || rustup target add wasm32-unknown-unknown || goto :fail
pushd app
rem It leaves app\web-dist alone when nothing changed, so that cargo does not compile PingTracer again either.
cargo run -p web-build --profile tool -- --quick || (popd & goto :fail)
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
