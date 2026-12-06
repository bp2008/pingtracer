# Notes for Claude

## Git

- `master` is PingTracer 3 (Rust/Tauri). Work and commit directly on it unless the user says otherwise. Do not create feature branches or worktrees for routine changes.
- Never push unless asked.

## Layout

- `src-tauri/`: the Rust backend (a Tauri 2 application).
- `ui/`: the Vue user interface, embedded in the executable.
- `build_win_release.cmd`: builds `Releases\windows-x64\PingTracer.exe` and zips it as `Releases\<version>\PingTracer-<version>-windows-x64.zip` (the version is in `src-tauri/Cargo.toml`).
- `build_win_debug.cmd`: builds an unoptimized `Releases\windows-x64-debug\PingTracer.exe` in seconds, for testing.
- `build_linux_release.sh`: builds `Releases/linux-x86_64/PingTracer` on a Linux machine, and zips it as `Releases/<version>/PingTracer-<version>-linux-x64-desktop.zip`.
