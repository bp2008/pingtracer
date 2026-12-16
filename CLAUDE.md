# Notes for Claude

## Git

- `master` is PingTracer 3 (Rust/Tauri). Work and commit directly on it unless the user says otherwise. Do not create feature branches or worktrees for routine changes.
- `egui` (worktree `pingtracer-egui`) replaces Tauri's webview with a native egui window; see `docs/native-ui.md`.
- Never push unless asked.

## Layout

- `app/`: the program (on the `egui` branch; `src-tauri/` on master). `app/src/gui/` is the native window.
- `ui/`: the Vue web interface for browsers, embedded in the executable.
- `build_win_release.cmd`: builds `Releases\windows-x64\PingTracer.exe` and zips it as `Releases\<version>\PingTracer-<version>-windows-x64.zip` (the version is in `app/Cargo.toml`).
- `build_win_debug.cmd`: builds an unoptimized `Releases\windows-x64-debug\PingTracer.exe` in seconds, for testing.
- `build_linux_release.sh`: builds `Releases/linux-x86_64/PingTracer` on a Linux machine, and zips it as `Releases/<version>/PingTracer-<version>-linux-x64-desktop.zip`.
