# Notes for Claude

## Git

- `master` is PingTracer 3 (Rust, with a native egui window; see `docs/native-ui.md`). Work and commit directly on it unless the user says otherwise. Do not create feature branches or worktrees for routine changes.
- `tauri` keeps the Tauri version (up to 3.0.0-a1) for reference; it is not developed.
- Never push unless asked.

## Layout

- `app/`: the program. `app/src/gui/` is the window, and also the browser interface: `app/src/web/` compiles it to WebAssembly.
- `app/web-build/`: builds the browser interface into `app/web-dist/`, which `app/build.rs` embeds in the executable. The build scripts run it; by hand, in `app/`: `cargo run -p web-build --profile tool -- --quick` (without `-- --quick` for a release).
- `build_win_release.cmd`: builds `Releases\windows-x64\PingTracer.exe` and zips it as `Releases\<version>\PingTracer-<version>-windows-x64-portable.zip`, named `PingTracer-Portable.exe` inside (the version is in `app/Cargo.toml`). An executable with "portable" in its name keeps its data in a `pt3` folder beside itself.
- `installer/PingTracer.iss`: the Windows installer, compiled by `build_win_release.cmd` when Inno Setup 6 is installed. Never run the exe's `--prepare-update`, `--finish-update` or `--remove-installation` on the user's machine (they close the user's windows and change the service): use Windows Sandbox.
- `build_win_debug.cmd`: builds an unoptimized `Releases\windows-x64-debug\PingTracer.exe` in seconds, for testing.
- Both Windows scripts build into `Releases\intermediate\` and finish with `build_win_finish.ps1`, which copies the exe into place (offering to close and restart the PingTracer windows and the service that run it) and prints a colored banner; exit code 2 means built but not copied. When you run them, stdin has no answer, so a locked exe is skipped with a warning: never let it close the user's instances.
- `build_linux_release.sh`: builds `Releases/linux-x86_64/PingTracer` on a Linux machine, and zips it as `Releases/<version>/PingTracer-<version>-linux-x64-desktop.zip`.
