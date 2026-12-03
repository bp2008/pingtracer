# Ping Tracer

Ping Tracer continuously pings each network host between your computer and a given destination, helping identify the source of connectivity problems.  The latency over time is shown on graphs, and each instance of packet loss is marked in red.

<img width="732" height="490" alt="image" src="https://github.com/user-attachments/assets/20b113da-c1c6-45e2-854a-f51284398560" />

A common use for such a tool is to monitor your connection to a multiplayer game server so you know who to blame when you experience lag.  For example, if you experience a terrible moment of lag and you see that every node beyond your router is showing elevated latency or packet loss, then the lag was on your end.  Typically, a poorly performing node will affect your connection to every node after it.

Some routers implement [ICMP rate limiting](https://docs.paloaltonetworks.com/pan-os/10-0/pan-os-admin/networking/session-settings-and-timeouts/icmp/icmpv6-rate-limiting.html) in a way that penalizes rapid pinging, so a hop may show packet loss that is not representative of actual network performance.  Loss that continues through to the destination is the loss that matters.

## This branch: PingTracer 3 on Tauri

The `tauri` branch is a port of PingTracer 3 (the `master` branch, C# on .NET 10) to [Tauri](https://tauri.app/) 2: a Rust backend with the same Vue user interface, shown in the operating system's webview (WebView2 on Windows).  The program is a single executable with no runtime to install.

It shares its data folder format with the .NET build (`settings.cfg`, `hosts.cfg`, `.ptrc` graph data, `Logs/`, and the lock files), so either build can open the other's data, though not both at once.

Not ported yet: the embedded web server (viewing PingTracer from a browser or another computer), the Windows service, and pinging on macOS (pings there are reported as lost until it is written).

### Pinging on Linux

PingTracer needs no root.  It sends pings with the unprivileged "ping sockets" Linux offers to the groups in the kernel setting `net.ipv4.ping_group_range`, which most distributions open to everyone.  Ubuntu 24.04 and the distributions based on it (such as Linux Mint 22) leave it closed, and then PingTracer uses raw ICMP sockets instead, which need the `CAP_NET_RAW` capability.  If neither works, every ping is reported as lost and the log says why.  Either fix works:

- Give PingTracer the capability, as `ping` itself has it (again after replacing the file): `sudo setcap cap_net_raw=ep ./PingTracer`
- Or allow ping sockets for every user: `sudo sysctl -w net.ipv4.ping_group_range="0 2147483647"`, and to keep it after a restart, put `net.ipv4.ping_group_range = 0 2147483647` in a file in `/etc/sysctl.d/`.

## Building

Windows x64: run `build_win_release.cmd`.  It needs [Rust](https://rustup.rs) (with the Visual Studio C++ build tools its installer asks for) and [Node.js](https://nodejs.org), and produces `Releases\windows-x64\PingTracer.exe`.

For testing, `build_win_debug.cmd` makes an unoptimized build in `Releases\windows-x64-debug\PingTracer.exe`.  It rebuilds in seconds instead of most of a minute, and it opens a console window that shows the log.

Linux: run `build_linux_release.sh`.  It needs Rust, Node.js and Tauri's build packages (the script lists the Debian and Ubuntu ones), and produces `Releases/linux-x86_64/PingTracer`.  That needs WebKitGTK 4.1 and glibc 2.34 or newer to run, as on Ubuntu 22.04, Debian 12 and later; build releases on Ubuntu 22.04 so they run on as many distributions as possible.

Each platform needs its own executable, built on that platform.  macOS has no build script yet.

### Working on the user interface

Run `npm run dev` in `ui/` (the Vite development server, which reloads as you edit), then `cargo run` in `src-tauri/`.  A build without the `tauri/custom-protocol` feature, as `cargo run` makes, loads the user interface from the development server instead of embedding it.

## Command line arguments

- `--data "folder"`: use this data folder instead of the usual one.  Without it, PingTracer uses the current directory if it holds a `settings.cfg` (portable mode), or else `%APPDATA%\PingTracer`.
- `--wait-for-lock`: wait up to 30 seconds (instead of 1) for another PingTracer using the same data folder to exit.

## Repository layout

| Path | What it is |
|---|---|
| `src-tauri/` | The Rust backend: a Tauri application (`Cargo.toml`, `tauri.conf.json`, `src/`) |
| `ui/` | The Vue user interface (Vite) |
| `docs/` | Design notes from PingTracer 3's development |
| `build_win_release.cmd` | Builds the Windows x64 executable |
| `build_win_debug.cmd` | Builds an unoptimized Windows executable for testing |
| `build_linux_release.sh` | Builds the Linux executable, on Linux |

In `src-tauri/src/`:

| File | What it does |
|---|---|
| `main.rs` | Startup, the instance lock, the window, and the IPC commands the user interface calls |
| `hub.rs` | Runs configurations and serves the user interface: channels, session feeds, every client action |
| `client.rs`, `frames.rs` | Each client's send queue, and the binary frames of ping data |
| `ping_session.rs` | One run of a configuration |
| `route_monitor.rs` | Ping cycles and route tracking for one host |
| `ping/windows.rs` | ICMP with IcmpSendEcho2 / Icmp6SendEcho2 (real round trip times for "TTL expired" replies) |
| `ping/simulated.rs` | The simulated network used for `sim:` hosts |
| `storage/` | Sessions, hop series, the `.ptrc` file format, retention |
| `settings.rs`, `configs.rs`, `xml.rs` | The XML settings and configuration files |
| `logger.rs`, `clock.rs`, `dns.rs` | Monthly log files, time, host name resolution |

## Branches

- `tauri`: this port.
- `master`: PingTracer 3 in C# (.NET 10), an experimental redesign that may change without notice.
- `net462`: PingTracer 2.x, which must keep targeting .NET Framework 4.6.2 for older Windows installations.  Contributions based on 2.x go there.
