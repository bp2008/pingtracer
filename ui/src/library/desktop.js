/**
 * Commands of the PingTracer application itself (Tauri), for what a browser cannot do: open the data folder or a web
 * address on this computer, and install or control the background service (which may ask for administrator rights).
 */

/** True inside the PingTracer application (not in a browser). */
export const isDesktop = typeof window !== 'undefined' && !!window.__TAURI_INTERNALS__;

async function invoke(cmd, args)
{
	const { invoke } = await import('@tauri-apps/api/core');
	return invoke(cmd, args);
}

/**
 * The window's situation: { mode: 'standalone' | 'client', dataFolder, exe, service: { supported, state, ours,
 * dataFolder, exe, exeMatches, canControl } }.  `state` is notInstalled, stopped, starting, running or stopping.
 */
export const desktopStatus = () => invoke('desktop_status');

/**
 * Installs, uninstalls, starts, stops or migrates ('install', 'uninstall', 'start', 'stop', 'migrate') the background
 * service.  Resolves with 'done', 'cancelled' (the administrator prompt was declined) or 'failed' (PingTracer showed why).
 */
export const serviceCommand = (command) => invoke('service_command', { command });

export const openDataFolder = () => invoke('open_data_folder');

export const openUrl = (url) => invoke('open_url', { url });

/**
 * What this window's command line asked it to show: { hosts: [{ name, preferIPv4, doTraceRoute }], layout, start,
 * graphsOnly, restore } (see src-tauri/src/window_args.rs).  `layout`: { pane: n } (the nth host, from 1; 0 for an empty
 * pane) or { dir: 'row' | 'column', sizes, children }.  `graphsOnly` is the window's current state.  `restore`: what the
 * last window showed ({ view, guid, layout }, see setWindowState), for a window opened without arguments, or null.
 */
export const windowOptions = () => invoke('window_options');

/**
 * Tells the application what this window shows: { view, guid, layout (JSON), graphsOnly, hostIsService }.  The PingTracer
 * that monitors saves it, with the window's position, when its window closes; the next window opened without arguments
 * shows the same (windowOptions().restore).
 */
export const setWindowState = (state) => invoke('set_window_state', { state });

/** Shows only the graphs (no title bar) or the whole window, keeping the graphs where they are on the screen. */
export const setGraphsOnly = (on) => invoke('set_graphs_only', { on });

/**
 * The command line that opens a window like this one: { args, exe, workingDir }.  `spec`: { hosts, layout (as in
 * windowOptions), start, graphsOnly, location (true to include the window's position and size) }.
 */
export const windowCommandLine = (spec) => invoke('window_command_line', { spec });

/** The shortcuts that open PingTracer at sign-in: { folder, entries: [{ file, name, exe, args, workingDir, thisExe }] }. */
export const startupList = () => invoke('startup_list');
/** Adds a shortcut that opens this PingTracer with `args` at sign-in; resolves with its file name. */
export const startupAdd = (name, args) => invoke('startup_add', { name, args });
/** Points a shortcut at this PingTracer, with new arguments if `args` is given. */
export const startupUpdate = (file, args) => invoke('startup_update', { file, args: args ?? null });
export const startupRemove = (file) => invoke('startup_remove', { file });
/** Opens a shortcut now, as signing in will. */
export const startupLaunch = (file) => invoke('startup_launch', { file });
export const openStartupFolder = () => invoke('open_startup_folder');
