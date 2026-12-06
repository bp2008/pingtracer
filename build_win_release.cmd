@echo off
rem Builds PingTracer for Windows x64: Releases\windows-x64\PingTracer.exe, one file with the user interface inside,
rem and the zip to publish, Releases\<version>\PingTracer-<version>-windows-x64.zip.
rem
rem Needs Rust (https://rustup.rs, with the Visual Studio C++ build tools it asks for) and Node.js (https://nodejs.org).
rem The finished program needs only the WebView2 runtime, which Windows 10 and 11 already have.

setlocal
cd /d "%~dp0"
set TARGET=x86_64-pc-windows-msvc
set OUT=Releases\windows-x64
rem The platform's part of the zip's name.  Each platform's build script names its zip PingTracer-<version>-<platform>.zip,
rem so that one release's folder holds every platform's zip, ready to upload.
set PLATFORM=windows-x64

rem The version is the one in src-tauri\Cargo.toml (the first line that begins with "version", in [package]).
set VERSION=
for /f tokens^=2^ delims^=^" %%v in ('findstr /b /c:"version" src-tauri\Cargo.toml') do if not defined VERSION set "VERSION=%%v"
if not defined VERSION (echo Could not read the version from src-tauri\Cargo.toml. & goto :fail)
set ZIP=Releases\%VERSION%\PingTracer-%VERSION%-%PLATFORM%.zip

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
rem (This is "npm run build" without npm's own startup, which takes over 2 seconds.)
call node_modules\.bin\vite build || (popd & goto :fail)
popd

echo.
echo === Building PingTracer.exe for %TARGET% ===
rustup target list --installed | find "%TARGET%" >nul || rustup target add %TARGET% || goto :fail
pushd src-tauri
rem tauri/custom-protocol embeds ui\dist in the executable (without it, the program loads the UI from the Vite dev server).
cargo build --release --target %TARGET% --features tauri/custom-protocol || (popd & goto :fail)
popd

if not exist "%OUT%" mkdir "%OUT%"
copy /y "src-tauri\target\%TARGET%\release\PingTracer.exe" "%OUT%\PingTracer.exe" >nul || (echo Could not replace %OUT%\PingTracer.exe; close it if it is running. & goto :fail)

rem Windows' own tar (in Windows 10 and 11) writes zip files.  The full path, so that another tar on the PATH (such as
rem Git's) is not used instead.
if not exist "Releases\%VERSION%" mkdir "Releases\%VERSION%"
if exist "%ZIP%" del "%ZIP%"
"%SystemRoot%\System32\tar.exe" -a -c -f "%ZIP%" -C "%OUT%" PingTracer.exe || goto :fail

echo.
echo Built %CD%\%OUT%\PingTracer.exe
echo   and %CD%\%ZIP%
if defined PAUSE_AT_END pause
exit /b 0

:fail
echo.
echo The build failed.
if defined PAUSE_AT_END pause
exit /b 1
