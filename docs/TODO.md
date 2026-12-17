# TODO

Features planned for later. Each entry says what is wanted and what is known so far about how to build it.

## Native window polish (egui)

Found by the user in the first egui build (December 2026). Fixed since: the dark title bar, button alignment, buttons
and menus drawn like the web interface's (symbols as shapes, never from the emoji font), the hand pointer on
clickable things, hover contrast, the selection color, and dialogs (sized to their content, scrolling beyond 88% of the
window, with an always-visible close button), and the dialogs' fields (labels, help text, inputs, checkboxes, the
configuration editor's Hosts / program choice and program list). The second round (December 2026) is done too: a
"Main Menu" in the header and a ☰ menu on every pane's toolbar (so nothing is lost in a narrow window), Overview and
Panes as icons in narrow windows, the Go live button removed (the LIVE strip does that), an even plus sign, the
hovered value's label kept inside the graph, the hand pointer on the LIVE strip, the title bar dark from the start, and
stacked panes that zoom and scroll together (a setting). Then: menus only as wide as their items, the title bar dark
before the window first shows (winit creates it in the system's theme), the Overview's own menu (time scale, reorder,
new configuration; also at the bottom of the page), and the status dot opening the main menu. Then: Web interface &
service and Startup options in the main menu, stacked panes sharing the selected time, the stacking setting kept by
each computer's windows (an older server dropped it), a question before closing a dialog with unsaved changes, the
configuration list in a narrow pane's bar shrinking first, and the mouse's back and forward buttons. Still open:

- **The LIVE strip's color bars** sometimes render gray where green was expected. Gray means a hop's replies are
  overdue (none for 2.5 ping intervals although it was answering). The native code matches the web interface's line
  for line (the live result handling, `recentHealth`, the overdue rule, the clock offset and the colors). On the
  simulated network, 60 samples over 30 seconds showed one gray lamp, on a hop with 27% loss after two lost pings in
  a row, which the web interface shows too. Needs a case where the two differ: note the configuration and the hop
  when it happens again, and compare with a browser on the same data at the same time.
- The selection color and the configuration context menu have not been checked on screen yet.
- **The web interface has none of the second round** (its toolbars move items into a menu only when they do not fit,
  it has no "Main Menu", its stacked panes do not zoom, scroll and select together, and the mouse's back and forward
  buttons do nothing in it). Left as it is for 3.0.0-a2: the browser interface is to be ported to egui later.
- **A short pane's "Press Start" card** spills over the pane's own toolbar (seen with three panes stacked in a window
  700 pixels tall): it should shrink, or drop its line of text, to fit.
- **The web interface's waterfalls** still give a program's every host a row for the whole time shown, empty or not
  (Waterfall.js); the window's show only the hosts with pings in the last minute.  Its host list already animates.
- **Not yet tried by hand** (background testing cannot reach them): the mouse's back and forward buttons, the questions
  before closing a dialog with unsaved changes, and a time scale chosen from the Overview menu.
- **Popup menus and screen readers**: the accessibility rectangles of a popup menu's items are about 16 pixels off
  their drawn place, so assistive technology (and background clicks in testing) cannot reach them. egui keeps one popup
  open at a time, so a menu cannot hold a list box (the Overview menu lists its time scales inline instead). Probably egui's
  popup positioning on its first frame; check with Accessibility Insights or Narrator.
- Zooming and scrolling stacked panes together is covered by unit tests (grouping, which pane leads, the copied view);
  the user should confirm it in use, with the mouse wheel and dragging, on their own three stacked configurations.
- Go through every screen side by side with the web interface for other differences in spacing, colors, fonts and
  states (disabled, hovered, pressed, focused).

## Read-only web access for other computers

Add a setting to the **Web & service** dialog that gives non-local connections a read-only view of PingTracer.
Browsers on other computers could see everything (live graphs, history, the waterfall overview), but could not change
anything that affects the server, such as:

- starting or stopping configurations
- creating, editing, deleting or reordering configurations
- changing the app's settings

Starting points (December 2026):

- Each `ClientConnection` (`app/src/client.rs`) already has a `local` flag. It is true only for PingTracer's own
  window, and `hub.rs` uses it to keep `setWebServer`, `listNetInterfaces` and `setAppWindow` away from browsers. The
  read-only mode needs a second distinction: a browser on this computer (loopback peer) versus one on another
  computer. `web_server.rs` knows the peer address in `handle_connection`.
- Enforce it on the server, by rejecting every message that changes state from read-only clients in the hub's message
  dispatch. Hiding the buttons is not enough, though the UI should also hide or disable them. The hub already
  reports `local` to the client when it connects, so it could report a `readOnly` flag the same way.
- Decide which actions only affect the viewer and stay allowed: subscribing to channels, opening saved session
  files from History, zoom and pane layout (kept in the browser's `localStorage`).
