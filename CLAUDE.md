# Notes for Claude

## Git

- `master` is PingTracer 3 (Rust, with a native egui window; see `docs/native-ui.md`). Work and commit directly on it unless the user says otherwise. Do not create feature branches or worktrees for routine changes.
- `tauri` keeps the Tauri version (up to 3.0.0-a1) for reference; it is not developed.
- Never push unless asked.

## Layout

- `app/`: the program. `app/src/gui/` is the native window.
- `ui/`: the Vue web interface for browsers, embedded in the executable.
- `build_win_release.cmd`: builds `Releases\windows-x64\PingTracer.exe` and zips it as `Releases\<version>\PingTracer-<version>-windows-x64.zip` (the version is in `app/Cargo.toml`).
- `build_win_debug.cmd`: builds an unoptimized `Releases\windows-x64-debug\PingTracer.exe` in seconds, for testing.
- `build_linux_release.sh`: builds `Releases/linux-x86_64/PingTracer` on a Linux machine, and zips it as `Releases/<version>/PingTracer-<version>-linux-x64-desktop.zip`.
