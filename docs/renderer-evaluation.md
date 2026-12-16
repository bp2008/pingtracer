# Software rendering and Slint: measurements (December 2026)

Two questions, after the first egui build:

1. Would drawing the window on the CPU ([egui_software_backend](https://github.com/DGriffin91/egui_software_backend))
   save enough memory to be worth its size and CPU cost, and does it have other problems?
2. Would [Slint](https://slint.dev) be a better fit for PingTracer than egui?

Short answers: **no** to both. Details and numbers follow.

## How it was measured

On this PC: Windows 11, 125% display scaling, the primary monitor 5120×2160 ("5K2K") at 165 Hz, an NVIDIA GeForce RTX 5090.

**PingTracer itself.** The `egui-software` branch can draw the same window four ways, chosen with
`PINGTRACER_RENDERER`:
- OpenGL: the release build. Its graph bars are drawn by its own OpenGL shader.
- OpenGL with the bars painted on the CPU (`glow-cpu`): a control, see below.
- wgpu: eframe's other renderer (Direct3D 12 here).
- `egui_software_backend`, with one thread or with several (its `rayon` feature).

Only OpenGL can run the bar shader. The other renderers use the graphs' CPU painting path, so the control run shows
how much of their cost is that path rather than the renderer.

All windows were clients of a headless PingTracer monitoring `sim:demo` (13 hops) at 10 pings a second, with about
2 hours of history: the same arrangement as a window next to the background service.

**A matched test program in egui and in Slint** (`gbench`), because Slint cannot run PingTracer's code:
- The scene is 13 rows of latency bars, painted on the CPU into one image the size of the graph area, with a text
  label on each row.
- It scrolls 10 times a second ("live"), pans with a drag and zooms with the wheel.
- The painting code is shared, so only the framework differs.

**Each run** started the program, maximized it on the primary monitor (or left it at 1280×800 points, 1600×1000
pixels), waited 20 s, then measured three 30 s phases:
- **live**: no input.
- **pan**: a left-button drag back and forth, 62 moves a second.
- **zoom**: a wheel step every 150 ms.

Input was posted to the window as messages, so the real pointer was not used. CPU is per cent of one core (100% =
one core fully busy). Frames a second come from the programs' own counters.

## PingTracer: egui renderers

**Normal window** (1600×1000 pixels):

| Renderer | Live CPU | Pan CPU (frames/s) | Zoom CPU (frames/s) | Working set | Private |
|---|---|---|---|---|---|
| **OpenGL** | **1.6%** | **10.8% (118)** | **12.1% (164)** | **89–91 MB** | **99–100 MB** |
| OpenGL, bars on the CPU (control) | 21.6% | 90% (98) | 100% (109) | 95–102 MB | 116–121 MB |
| wgpu (bars on the CPU) | 21.8% | 92% (97) | 99% (106) | 228–247 MB | 435 MB |
| Software, one thread | 79.4% | 99% (27) | 98% (27) | 51–80 MB | 40–58 MB |
| Software, several threads | 92.8% | 174% (38) | 181% (37) | 79–85 MB | 64–70 MB |

**Maximized** (5120×2093 pixels):

| Renderer | Live CPU (frames/s) | Pan CPU (frames/s) | Zoom CPU (frames/s) | Working set | Private |
|---|---|---|---|---|---|
| **OpenGL** | **2.1% (22)** | **12.5% (118)** | **13.7% (164)** | **96–100 MB** | **176–181 MB** |
| OpenGL, bars on the CPU (control) | 67% (11) | 98% (17) | 99% (17) | 112–155 MB | 243–282 MB |
| wgpu (bars on the CPU) | 71% (11) | 99% (16) | 99% (16) | 214–340 MB | 499–538 MB |
| Software, one thread | 98% (3.6) | 99% (3.6) | 99% (3.7) | 314–388 MB | 332 MB |
| Software, several threads | 173% (5.2) | 163% (5–8) | 157% (4.8) | 338–400 MB | 340–386 MB |

For scale: the headless PingTracer alone (no window) used 20 MB and 0.2% of a core for the same monitoring. With
OpenGL, the window adds about 70 MB. The egui graph test, which holds almost no data, used 95 MB with OpenGL and 59 MB
drawing on the CPU, so most of the window's share is the OpenGL driver and egui, not PingTracer's data.

Executable sizes:

| Build | Size |
|---|---|
| OpenGL (release) | 9.35 MB |
| + software backend | 9.71 MB (+0.36 MB) |
| + software backend with threads | 9.75 MB (+0.40 MB) |
| + wgpu | 13.63 MB (+4.28 MB) |

## Verdict on egui_software_backend

Not worth it.

- **Memory.** It saves about 16 MB at the normal size (73 MB instead of 89 MB), because there is no OpenGL driver.
  Maximized it uses **more**: 314–400 MB instead of 96 MB. It keeps full-size CPU copies of the window and of every
  texture.
- **CPU.** It costs about 50 times as much CPU to stay live (79% of a core instead of 1.6%).
- **Panning and zooming.** They drop from 118–164 frames a second to 27.
- **Maximized on the 5K2K monitor it is unusable**: 3.6 frames a second with a core fully busy, and 5 frames a second
  using almost two cores with threads.
- The control run shows that about a quarter of the normal-size cost is PingTracer's CPU bar painting, which could be
  made faster. The rasterizer alone still costs about 28 ms a frame at 1600×1000. In the graph test, which paints its
  image cheaply, it still managed only 7 frames a second maximized while using 1.5 cores.

Problems found besides speed:

- **Repaint scheduling is broken** (the window that only redrew when touched).
  - When egui asks to be repainted "in 100 ms", the runner repaints at once. A window that asks every frame then
    redraws as fast as it can: the graph test drew about 700 frames a second.
  - It also drops some repaint requests by frame number and never wakes at the requested time, so a timed repaint
    can be lost until the next input.
  - It also resets the event loop's wake-up time on every event.
  - I fixed all three in my local copy for these measurements (`src/winit.rs`, about 30 lines). Without the fix the
    numbers above would be meaningless.
- **No frame pacing.** Nothing like vsync limits it, so any egui animation runs as fast as the CPU allows. During the
  graph test's zoom animation it drew 766 frames a second and used 4 cores.
- **No accessibility.** Screen reader support (AccessKit) is an unmerged pull request (#21). The software window
  exposed no buttons to Windows' accessibility tree; the OpenGL window did.
- **Maturity.**
  - The crate is version 0.0.3, maintained by one person.
  - egui 0.38 support is an unmerged pull request (#26, two days old).
  - A texture-update bug, which PingTracer hits constantly, has a fix in another unmerged pull request (#23).
  - The `-l` option and saving the window's position would need more work, because the runner doesn't expose the
    native window.

If we ever need a fallback for machines without OpenGL 2, a software OpenGL (Mesa's llvmpipe, which Linux
distributions already fall back to) is the better route: it would keep the bar shader and the rest of the code
unchanged. Not tested yet.

## Slint

[Slint](https://slint.dev) 1.19.1 (December 2026). The `gbench` results, with the egui version of the same program:

**Normal window** (1600×965 pixels of graph):

| | Live CPU (frames/s) | Pan CPU (frames/s) | Working set | Private |
|---|---|---|---|---|
| egui, OpenGL | 3.8% (10) | 9.9% (106)\* | 95 MB | 113 MB |
| egui, software backend (threads) | 28.3% (10) | 67.5% (104)\* | 59 MB | 45 MB |
| Slint, OpenGL (FemtoVG) | 5.9% (10) | 23.6% (41) | 109 MB | 150 MB |
| **Slint, software renderer** | **4.3% (10)** | **17–20% (40)** | **33 MB** | **16 MB** |

**Maximized** (5120×2058 pixels of graph):

| | Live CPU (frames/s) | Pan CPU (frames/s) | Working set | Private |
|---|---|---|---|---|
| egui, OpenGL | 22% (10) | 27% (105)\* | 138–141 MB | 266–269 MB |
| egui, software backend (threads) | 145% (7) | 151% (7)\* | 275–308 MB | 295 MB |
| Slint, OpenGL (FemtoVG) | 36–38% (10) | 108–111% (21) | 145–192 MB | 383–428 MB |
| Slint, software renderer | 29–34% (10) | 96–97% (15) | 102–143 MB | 85–126 MB |

These programs do much more CPU work than PingTracer itself, so these egui OpenGL numbers are far higher than
PingTracer's (2.1% live maximized). PingTracer's bars are worked out pixel by pixel on the GPU by its shader. The
test paints the whole graph image on the CPU instead, because Slint cannot run that shader. After every change it:

1. fills all 10.5 million pixels;
2. converts the image to egui's format (a second full copy);
3. uploads the whole 42 MB as a texture.

The image and its copies also explain the higher memory.

**The live column is the fair comparison.** In it both programs redraw the image 10 times a second, so CPU per
redraw is the live CPU divided by 10:

| Per redraw | Normal | Maximized |
|---|---|---|
| egui, OpenGL | 3.8 ms | 22 ms |
| Slint, software renderer | 4.3 ms | 29–34 ms |
| Slint, OpenGL (FemtoVG) | 5.9 ms | 36–38 ms |
| egui, software backend (threads) | 28 ms | about 210 ms |

These costs grow with the window's pixel count, as they should.

\* **The egui pan numbers don't measure redraws.** The pan sends 62 moves a second. If each had redrawn the image
at 22 ms, egui with OpenGL would have needed well over a core and dropped below 50 frames a second. It used 27% at
105 frames a second instead. At both sizes, panning added only 5–6% over live, a cost that did not grow with the
pixel count. So the egui test redrew its image rarely, if at all, while panning. Its extra frames were egui
repainting after each mouse move, with the cached image.

Why the drag didn't move the egui test's view is not known: it was not investigated. Most likely egui did not treat
the posted mouse messages as a drag. Slint's pan cost did grow with the pixel count (+18% normal, +74% maximized), so
its pan numbers are real redraws.

PingTracer's own pan rows, in the section above, are not affected. PingTracer draws its graphs every frame whether
or not the view moved, so its frames there are real redraws.

Zoom is left out of these tables. Each wheel step redrew the image once in both programs. egui then keeps repainting
for its smooth scrolling (up to the monitor's 165 frames a second), so its frame counts there don't measure redraws
either.

Sizes of the test programs, each with a GPU renderer, a software renderer and accessibility:

| Test program | Size |
|---|---|
| egui | 5.4 MB |
| Slint | 9.55 MB |

What this shows:

- **Slint's software renderer is very good.**
  - For a mostly static interface it would use far less memory than any OpenGL window: 33 MB at the normal size.
    It redraws only what changed.
  - On the same CPU-painted image it came close to egui with OpenGL: 29–34 ms a redraw maximized, against 22 ms.
  - It was about 6 to 7 times as efficient as egui_software_backend.
  - It is still a CPU renderer, and a PingTracer graph changes every frame while panning. Maximized, panning ran at
    15 frames a second with a core fully busy. PingTracer itself, drawing with its shader under egui, pans at 118
    frames a second on 12.5% of a core.
- **Slint's OpenGL renderer was the slowest of the three with this image.** It took 36–38 ms a redraw maximized,
  against egui's 22 ms. Panning maximized ran at 21 frames a second and needed more than a core.
- **The real difference is PingTracer's GPU drawing, not the frameworks' speed with images.**
  - egui runs PingTracer's bar shader as an ordinary part of the window, and on the web through WebGL too.
  - In Slint the graphs would need raw OpenGL drawing through its "rendering notifier". That works only with the
    FemtoVG renderer, and only as a layer under or over the whole window, not between Slint's elements.
  - Without that, Slint's graphs would be CPU-painted images like the test's: 14 to 18 times the CPU of PingTracer
    today when live, maximized.
- **Platforms.**
  - Slint supports Windows, macOS, Linux (X11 and Wayland), Android, iOS and embedded systems, and accessibility
    through AccessKit on desktops.
  - In the browser it draws into a WebGL canvas, as egui does. Slint's own documentation says this is "currently not
    recommended for building general-purpose web applications". It is meant for demos, and screen readers are not
    available there.
  - Its software renderer handles only Western scripts.
- **License.** Slint is not MIT or Apache like PingTracer and egui. The choice is:
  - GPLv3: the distributed program as a whole becomes GPL; or
  - Slint's royalty-free license, which requires showing its "About Slint" widget in an About dialog, or its badge
    on the download page.

  Not a burden, but anyone who builds on PingTracer inherits it.
- **What Slint does better.**
  - Its API is stable within 1.x, where egui breaks its API every few months.
  - Interfaces are written in a declarative markup language with a live preview.
  - Animations, transitions and states are built in (`animate width { duration: 200ms; }`), closer to how the Vue
    interface works.
  - Its widgets look native (Fluent on Windows).

  These would help maintenance, and would make it easier to match the web interface's polish (see the native window
  polish in TODO.md).
- **What it would cost.**
  - Rewriting the window: about 9,800 lines of egui code, into `.slint` files and Rust callbacks.
  - Finding another way to draw the graphs fast.
  - About 4 MB more in the executable, the license, and a web story that Slint itself does not recommend.

**Verdict:** Slint is a solid framework, and its software renderer is the lightest option measured. It doesn't fit
PingTracer better than egui, though.
- With the same CPU-painted image, egui with OpenGL was only modestly faster (22 ms a redraw maximized, against
  29–38 ms).
- egui's decisive advantage is that PingTracer's graphs are drawn by a shader inside the egui window, at 2.1% of a
  core live. Slint can host that only awkwardly.
- egui is also smaller, and both put the same kind of canvas in the browser. The polish problems in TODO.md are fixable in egui (styling, cursor icons, dialog sizes) and are not a
reason to switch.

## Compared with PingTracer 2.x (Windows Forms)

PingTracer 2.2 was run maximized on the same monitor (5120×2068 pixels of window), after 9 minutes of data so the
graphs were full. It pinged 13 loopback addresses 10 times a second, matching the 13 rows above.

2.x does its own pinging; the egui windows above leave that to the background service. 2.x used 10% of a core for
pinging alone (window minimized), so its drawing cost is roughly the total minus 10%. 2.x has no zoom and no frame
counter.

| Maximized | Live CPU | Pan CPU | Working set | Private |
|---|---|---|---|---|
| PingTracer 2.2 (WinForms, GDI+) | 65% (55% drawing) | 74% (64% drawing) | 96 MB | 79 MB |
| **egui, OpenGL** | **2.1%** (22 frames/s) | **12.5%** (118 frames/s) | 96–100 MB | 176–181 MB |
| egui_software_backend, one thread | 98% (3.6 frames/s) | 99% (3.6 frames/s) | 314–388 MB | 332 MB |
| Slint software (graph test, not PingTracer) | 29–34% (10 frames/s) | 96% (15 frames/s) | 102–143 MB | 85–126 MB |

- **egui with OpenGL beats 2.x by a wide margin.** Live drawing costs about 25 times less CPU, and panning is smooth
  at the monitor's rate for a fifth of 2.x's CPU. The working set is the same. Private memory is higher because the
  OpenGL driver keeps its own copies of the window's buffers.
- **egui_software_backend is worse than 2.x**: a full core for 3.6 frames a second.
- **Slint's software renderer** would roughly match 2.x: less CPU when live, more when panning. But that is the
  framework test's cheaper scene, not PingTracer.
- **Neither software option meets the goal of significantly beating 2.x.** A 5120×2068 window is 10.6 million
  pixels; redrawing it on one core leaves about 6 ns a pixel at 15 frames a second. 2.x stays usable because GDI+
  draws each bar as one filled rectangle rather than working out every pixel. A CPU renderer could go further:
  scroll the previous image and draw only the new columns. None of these frameworks does that for us; the GPU
  simply has the power to spare.

## What would reduce memory further

With OpenGL, about 70 MB of the window's ~90 MB is the graphics driver and egui's baseline, not PingTracer's data.
No renderer measured brings that down without a large CPU cost at high resolutions. Options that remain:

- Make PingTracer's own share smaller. A window in daily use (123 MB) holds more than this test's 90 MB; the
  difference should be PingTracer's caches of graph data and textures. Measure what it holds per configuration, and
  release the textures of panes and overview cards that are not visible.
- Make the CPU bar painting faster (compute each column once instead of calling the shader's logic for every
  pixel). That matters only if a renderer without the OpenGL shader is ever needed.

## Repeating the measurements

The branch `egui-software` keeps the experiment; `egui` does not have it.

- `cargo build --release --features soft` (or `soft-rayon`, or `wgpu`) in `app/`, then start with
  `PINGTRACER_RENDERER=software` (or `wgpu`, or `glow-cpu` for the control) and `PINGTRACER_FPS=1`.
- The `soft` features need a checkout of egui_software_backend at `..\egui_software_backend` (next to this
  repository), on its branch `pr26full`:
  - pull request 26 (egui 0.38);
  - pull request 23 cherry-picked (cached primitives after texture updates);
  - commit 77ef161, the repaint fix described above.
- `bench/` (also only on `egui-software`) has the measuring scripts and the `gbench` test programs (egui and Slint):
  - `run-all.ps1`: every variant, normal and maximized. Its comments say what to build and start first.
  - `stress.ps1`: one program's three phases.
  - `redraw-check.ps1`: whether windows redraw on their own.
