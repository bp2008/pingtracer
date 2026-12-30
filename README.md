# Ping Tracer

Ping Tracer watches your internet connection and shows you where problems come from.  Give it a destination, such as a website or a game server, and it finds every network hop between you and it, then pings all of them continuously and graphs the results.  When you lag, you can see whether the trouble is your own Wi-Fi or router, your internet provider, or somewhere farther away.

![Overview of several destinations being monitored](docs/screenshots/overview.png)

![Graphs of each hop on the way to www.google.com](docs/screenshots/graphs.png)

## Download and run

Download the latest version from the [Releases page](https://github.com/bp2008/pingtracer/releases).  For Windows there is an installer (`windows-x64-setup.exe`), and a portable version that needs no installation.  Each zip file holds a single program file for one system, such as `windows-x64-portable` for 64-bit Windows: extract the program to a folder of your own and run it.  Create a configuration with the website or server you want to watch, start it, and leave PingTracer running in the background.

PingTracer runs on Windows 10 and 11, and on Linux.  If you used PingTracer 2, version 3 brings in your saved hosts the first time it runs.

To update an installed PingTracer, run the new installer.  It closes open PingTracer windows and the Windows service, and brings them back when it is done; it can also go back to an older version.  Settings, graph data and logs are in `C:\ProgramData\PingTracer`, shared by everyone who uses the computer.  (Graph data and event logs are not saved until you turn them on in Settings; until then, graphs are kept in memory and lost when PingTracer closes.)  Uninstalling asks whether to delete them too.

The portable Windows version, `PingTracer-Portable.exe`, keeps its settings, graph data and logs in a `pt3` folder beside the program, so you can move the two together, and deleting them removes everything (first remove any startup shortcuts, if you added them in PingTracer).  It brings in PingTracer 2's hosts only if you put it in the folder with PingTracer 2's `settings.cfg`.  The word "portable" in the program's name is what makes it portable, so keep it if you rename the file.

### Silent installation

- Install or update: `PingTracer-<version>-windows-x64-setup.exe /VERYSILENT /SUPPRESSMSGBOXES /NORESTART`
- Uninstall: `"C:\Program Files\PingTracer\unins000.exe" /VERYSILENT /SUPPRESSMSGBOXES /NORESTART`.  This keeps settings, graph data and logs; add `/DELETEDATA` to delete them.

## Reading the graphs

Each row is one hop on the way to the destination, starting with your own router, and red marks lost pings.  A problem at one hop usually shows up at every hop after it too, so look for the first row where things go wrong.  The **?** button explains the colors and controls.

Some routers deliberately ignore part of the pings sent to them, so a hop in the middle can show loss that is not real.  If later hops and the destination look fine, that loss doesn't matter.

Loss at only the first hop or two (usually your own router and modem) while every later hop looks fine is the same thing: your router limits how fast it answers the pings that find the route, and some routers drop a second one that arrives right after the first.  Every host being traced pings your router once per interval, so it adds up with many configurations or short intervals.  If the loss moves between configurations, or goes away when you stop all but one, ping less often or trace fewer hosts at once.  PingTracer already spreads the pings of different hosts apart in time.

## Linux

If every ping shows as lost on Linux (for example on Ubuntu 24.04 or Linux Mint 22), allow PingTracer to send pings with `sudo setcap cap_net_raw=ep ./PingTracer`, and again after each update.  See [DEVELOPMENT.md](DEVELOPMENT.md#pinging-on-linux) for details and another fix.

## Command line arguments

These are optional, for opening PingTracer a particular way from a shortcut or script.  **Startup options** in PingTracer's main menu makes such a command line for you.

- `-h "name"` (or `--host`): show a configuration, found by display name or host.  Each `-h` is a pane.  If none matches, a configuration with that name as its host is created.
- `-4` or `-6`, `-t1` or `-t0`: after `-h`, prefer a configuration that uses IPv4 / IPv6, and that traces the route / does not (and create it so).
- `--panes "layout"`: arrange the `-h` panes.  `col(1,2,3)` stacks panes 1 to 3 (the `-h` arguments in order), `row(...)` puts them side by side, and they nest: `row(1:70,col(2,3):30)`, where the numbers after colons are shares of the space.  Pane 0 is an empty pane; `col` or `row` alone means every pane in order.  Without it, the panes are stacked.
- `-l x,y,w,h` (or `--location`): the window's position and size on the screen, in pixels.  Width and height are optional.
- `-s` (or `--start`): start monitoring the configurations shown.
- `-m` (or `--graphs-only`): show only the graphs: no title bar, menus or toolbars.
- `--data "folder"`: keep settings and graph data in this folder instead of the usual one (`C:\ProgramData\PingTracer` on Windows, or `pt3` beside a portable program).
- `--port N`: serve the web interface on this port, without saving it.
- `--service`: run without a window, monitoring in the background until stopped.
- `--install-service`, `--uninstall-service`, `--start-service`, `--stop-service`, `--migrate-service`: install or control the Windows service, then exit.  These need administrator rights.

PingTracer 2's shortcuts keep working.  For example:

```
PingTracer.exe -h "www.google.com" -4 -t1 -h "1.1.1.1" -t1 --panes col(1:60,2:40) -l 100,100,1000,650 -s
```

## For developers

Building PingTracer, how it works inside, and the branches of this repository are described in [DEVELOPMENT.md](DEVELOPMENT.md).
