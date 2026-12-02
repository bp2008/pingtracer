@echo off
rem Builds PingTracer for Windows x64: Releases\windows-x64\PingTracer.exe, one file with the user interface inside.
rem
rem Needs Rust (https://rustup.rs, with the Visual Studio C++ build tools it asks for) and Node.js (https://nodejs.org).
rem The finished program needs only the WebView2 runtime, which Windows 10 and 11 already have.

setlocal
cd /d "%~dp0"
set TARGET=x86_64-pc-windows-msvc
set OUT=Releases\windows-x64

rem A console opened before Rust was installed does not have it on its PATH yet.
where cargo >nul 2>nul || set "PATH=%USERPROFILE%\.cargo\bin;%PATH%"
where cargo >nul 2>nul || (echo Rust is not installed. Get it from https://rustup.rs & goto :fail)
where npm >nul 2>nul || (echo Node.js is not installed. Get it from https://nodejs.org & goto :fail)

echo.
echo === Building the user interface (ui\dist) ===
pushd ui
call npm ci --no-audit --no-fund || (popd & goto :fail)
call npm run build || (popd & goto :fail)
popd

echo.
echo === Building PingTracer.exe for %TARGET% ===
rustup target add %TARGET% >nul || goto :fail
pushd src-tauri
rem tauri/custom-protocol embeds ui\dist in the executable (without it, the program loads the UI from the Vite dev server).
cargo build --release --target %TARGET% --features tauri/custom-protocol || (popd & goto :fail)
popd

if not exist "%OUT%" mkdir "%OUT%"
copy /y "src-tauri\target\%TARGET%\release\PingTracer.exe" "%OUT%\PingTracer.exe" >nul || goto :fail

echo.
echo Built %CD%\%OUT%\PingTracer.exe
exit /b 0

:fail
echo.
echo The build failed.
exit /b 1
