@echo off
rem Builds PingTracer for Windows x64: Releases\windows-x64\PingTracer.exe, one file with the user interface inside,
rem and the zip to publish, Releases\<version>\PingTracer-<version>-windows-x64-portable.zip.  The program in the zip is the
rem same file named PingTracer-Portable.exe: "portable" in its name makes it keep its data beside itself.
rem If Inno Setup 6 (https://jrsoftware.org/isinfo.php) is installed, also makes the installer,
rem Releases\<version>\PingTracer-<version>-windows-x64-setup.exe, from installer\PingTracer.iss.
rem
rem Needs Rust (https://rustup.rs, with the Visual Studio C++ build tools it asks for) and Node.js (https://nodejs.org).
rem The finished program needs only OpenGL 2 or newer, which every Windows 10 and 11 graphics driver has.
rem (ui\dist, the web interface for browsers, is built first and embedded in the program.)
rem
rem The program is built in Releases\intermediate\windows-x64\PingTracer-intermediate.exe (not meant to be run), then
rem build_win_finish.ps1 copies it to Releases\windows-x64\PingTracer.exe.  If that file is in use (PingTracer windows or the
rem background service run it), it offers to close them, replace it and start them again; declined, the copy is skipped
rem with a warning, and building again with no changes only tries the copy again.  A colored banner at the end says
rem how it went.

setlocal
cd /d "%~dp0"
set TARGET=x86_64-pc-windows-msvc
set OUT=Releases\windows-x64
rem The platform's part of the zip's name.  Each platform's build script names its zip PingTracer-<version>-<platform>.zip,
rem so that one release's folder holds every platform's zip, ready to upload.
set PLATFORM=windows-x64-portable
set INTER=Releases\intermediate\windows-x64
set STEP=Reading the version

rem The version is the one in app\Cargo.toml (the first line that begins with "version", in [package]).
set VERSION=
for /f tokens^=2^ delims^=^" %%v in ('findstr /b /c:"version" app\Cargo.toml') do if not defined VERSION set "VERSION=%%v"
if not defined VERSION (echo Could not read the version from app\Cargo.toml. & goto :fail)
set ZIP=Releases\%VERSION%\PingTracer-%VERSION%-%PLATFORM%.zip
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
rem (This is "npm run build" without npm's own startup, which takes over 2 seconds.)
call node_modules\.bin\vite build || (popd & goto :fail)
popd

set STEP=Building PingTracer.exe
echo.
echo === Building PingTracer.exe for %TARGET% ===
rustup target list --installed | find "%TARGET%" >nul || rustup target add %TARGET% || goto :fail
rem Function names and line numbers go to app\target\%TARGET%\release\PingTracer.pdb, not into the program (which stays
rem the same size).  While that file is there, a crash of this build logs its stack with names (see logger.rs).
set CARGO_PROFILE_RELEASE_STRIP=none
set CARGO_PROFILE_RELEASE_DEBUG=line-tables-only
pushd app
cargo build --release --target %TARGET% || (popd & goto :fail)
popd

set STEP=Copying the build to %INTER%
if not exist "%INTER%" mkdir "%INTER%"
copy /y "app\target\%TARGET%\release\PingTracer.exe" "%INTER%\PingTracer-intermediate.exe" >nul || goto :fail

set STEP=Building the installer
rem (In variables, since "(x86)" in a path would end a parenthesized block.)
set ISCC=
for %%d in ("%ProgramFiles(x86)%" "%ProgramFiles%" "%LOCALAPPDATA%\Programs") do if exist "%%~d\Inno Setup 6\ISCC.exe" set "ISCC=%%~d\Inno Setup 6\ISCC.exe"
set SETUP=PingTracer-%VERSION%-windows-x64-setup
echo.
if not defined ISCC echo === No installer: Inno Setup 6 is not installed (https://jrsoftware.org/isinfo.php) ===
if not defined ISCC goto :finish
echo === Building the installer ===
"%ISCC%" /Qp "/DAppVersion=%VERSION%" "/DSourceExe=%CD%\%INTER%\PingTracer-intermediate.exe" "/DOutputDir=%CD%\Releases\%VERSION%" "/DOutputName=%SETUP%" installer\PingTracer.iss || goto :fail
echo Releases\%VERSION%\%SETUP%.exe

:finish
rem Makes the zip (from the intermediate file), copies the program to %OUT% and shows how it went: exit code 0 done,
rem 2 built but not copied (in use), 1 failed.
echo.
echo === Finishing ===
powershell -NoProfile -ExecutionPolicy Bypass -File build_win_finish.ps1 -Built "%INTER%\PingTracer-intermediate.exe" -Out "%OUT%\PingTracer.exe" -Zip "%ZIP%" -ZipExe PingTracer-Portable.exe -Title "PingTracer %VERSION% for Windows x64"
set RESULT=%ERRORLEVEL%
if defined PAUSE_AT_END pause
exit /b %RESULT%

:fail
powershell -NoProfile -ExecutionPolicy Bypass -File build_win_finish.ps1 -Failed "Failed while: %STEP%."
if defined PAUSE_AT_END pause
exit /b 1
