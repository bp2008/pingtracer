# TODO

Features planned for later. Each entry says what is wanted and what is known so far about how to build it.

## Native window polish (egui)

Found by the user in the first egui build (December 2026). Fixed since: the dark title bar, button alignment, buttons
and menus drawn like the web interface's (symbols as shapes, never from the emoji font), the hand pointer on
clickable things, hover contrast, the selection color, and dialogs (sized to their content, scrolling beyond 88% of the
window, with an always-visible close button). Still open:

- **The LIVE strip's color bars** sometimes render gray where green was expected. Gray means a hop's replies are
  overdue (none for 2.5 ping intervals although it was answering). The native code matches the web interface's line
  for line (the live result handling, `recentHealth`, the overdue rule, the clock offset and the colors). On the
  simulated network, 60 samples over 30 seconds showed one gray lamp, on a hop with 27% loss after two lost pings in
  a row, which the web interface shows too. Needs a case where the two differ: note the configuration and the hop
  when it happens again, and compare with a browser on the same data at the same time.
- The selection color and the configuration context menu have not been checked on screen yet.
- Dialog contents still use egui's own look in places: field labels (12 px #a8a8b8 in the web), text inputs
  (#252533 with a #44445a border), the editor's Hosts / program choice (a segmented control in the web) and the
  process picker's rows. Compare each dialog with the web interface's.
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
