# PingTracer (Tauri)

A port of PingTracer to [Tauri](https://tauri.app/) 2: a Rust backend and the same Vue user interface
(`PingTest/PingTest/pingtracer-web`), shown in the operating system's webview (WebView2 on Windows) and connected to the
backend through Tauri IPC instead of a WebSocket.  The messages are the same ones the .NET build sends over its WebSocket.

It shares the data folder format with the .NET build: `settings.cfg`, `hosts.cfg`, `.ptrc` graph data, `Logs/`, and the
`PingTracer.lock` / `running.lock` files, so either build can open the other's data (but not at the same time).

Not ported yet: the embedded web server (and with it browser access from other computers), the Windows service, and ICMP
on Linux and macOS (pings there are reported as lost).

## Building

Needs Rust (`rustup`, stable) and Node.js.

```
cd PingTest/PingTest/pingtracer-web
npm ci
npm run build
cd ../../../tauri
cargo build --release --features tauri/custom-protocol
```

The program is `target/release/PingTracer.exe`, one file with the user interface inside.  `--features tauri/custom-protocol`
embeds the built web interface; without it (as in a plain `cargo build`), the program loads the interface from the Vite
development server at http://localhost:5173 instead (`npm run dev` in pingtracer-web), which reloads as you edit.

The Tauri CLI does the same steps: `npm install` here, then `npx tauri build` (or `npx tauri dev`).

## Arguments

- `--data "folder"`: use this data folder instead of the usual one.
- `--wait-for-lock`: wait up to 30 seconds (instead of 1) for another PingTracer using the same data folder to exit.

## Source layout

| File | Port of (.NET) | |
|---|---|---|
| `main.rs` | Program.cs | Startup, instance lock, the window, IPC commands |
| `hub.rs` | PingWebSocketHandler.cs | Configuration runtimes, channels, every client action |
| `client.rs`, `frames.rs` | ClientConnection.cs, BinaryFrameWriter.cs | Per-client send queue and binary frames |
| `ping_session.rs` | PingSession.cs | One run of a configuration |
| `route_monitor.rs` | RouteMonitor.cs | Ping cycles and route tracking for one host |
| `ping/windows.rs` | SmartPing | IcmpSendEcho2 / Icmp6SendEcho2 |
| `ping/simulated.rs` | SimulatedNetwork.cs | `sim:` hosts |
| `storage/*` | Storage/*.cs | Sessions, hop series, `.ptrc` reading and writing, retention |
| `settings.rs`, `configs.rs`, `xml.rs` | Settings.cs, PingConfigurations.cs | XML settings files |
| `logger.rs`, `clock.rs`, `dns.rs` | BPUtil Logger, ServerClock, WindowsDns.cs | |
