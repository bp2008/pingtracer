# TODO

Features planned for later. Each entry says what is wanted and what is known so far about how to build it.

## Native window polish (egui)

Found by the user in the first egui build (December 2026), not a complete list. The graphs, input handling, animations
and basic functions were fine, and the window worked with the existing background service. Fix these before making the
egui interface run in a browser.

- **Button content alignment** is noticeably imperfect: icons and text sit off-center in many buttons.
- **Hover states**: many have poor contrast, and hovering a clickable thing does not change the mouse pointer (it
  should become the hand pointer on buttons, links and clickable cards, as in the web interface).
- **Buttons that differ from the web interface**: the overview's "▶ Start" buttons show ▶ as a blue color emoji (the
  system's emoji font) on a solid green button, where the web interface has a green-outlined dark button with a green
  ▶. Check every button against the web interface; draw symbols like ▶ as shapes or from a font that has them as plain
  glyphs, so the system's emoji font never supplies them.
- **Window title bar is light** instead of dark. Windows needs the window to ask for the dark title bar
  (`DWMWA_USE_IMMERSIVE_DARK_MODE`); check what eframe/winit's theme setting does and set it explicitly.
- **Dialogs are not sized for their content** (History, Edit configuration, others): the configuration editor cuts
  off its own description text at the top. Size each dialog to its content, up to the window's size, and scroll
  inside it beyond that.
- **The help dialog's close button (✕, upper right) is invisible until hovered**, probably a light/dark theme
  oversight in its colors. Check every dialog's close button.
- **Selected text has very poor contrast** (the text selection color). Choose a selection background that keeps the
  text readable, as the web interface does.
- **The LIVE strip's color bars** sometimes render gray where green was expected (the narrow strip right of the
  graph). Compare its colors with the web interface's for the same data.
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
