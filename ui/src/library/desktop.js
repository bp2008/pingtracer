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
