import { defineStore } from 'pinia';
import { ref, computed, shallowRef } from 'vue';
import socket from '@/library/WebSocketService';
import dataStore from '@/library/DataStore';
import { isDesktop, desktopStatus } from '@/library/desktop';

/** How long an error notice stays on screen. */
const ERROR_TOAST_MS = 8000;

/** How long the traffic of each host of a monitored program is remembered, for the chart in the list of its hosts. */
const FLOW_HISTORY_MS = 60000;

/**
 * guid -> ip -> [{ t, sent, recv }] (bytes per second, oldest first): the traffic of each host of a monitored program
 * over the last minute, from the processFlows messages.  Not reactive: read it when a processFlows message changes.
 */
const flowHistory = new Map();

function recordFlowHistory(m)
{
	if (!m.active || !m.tracing) { flowHistory.delete(m.guid); return; }
	let byIp = flowHistory.get(m.guid);
	if (!byIp) flowHistory.set(m.guid, byIp = new Map());
	const t = Date.now();
	for (const f of m.flows)
	{
		let list = byIp.get(f.ip);
		if (!list) byIp.set(f.ip, list = []);
		list.push({ t, sent: f.sentBps, recv: f.recvBps });
	}
	for (const [ip, list] of byIp)
	{
		let i = 0;
		while (i < list.length && list[i].t < t - FLOW_HISTORY_MS) i++;
		if (i > 0) list.splice(0, i);
		if (list.length === 0) byIp.delete(ip);
	}
}

/** The traffic of one host of a monitored program over the last minute (see flowHistory), oldest first. */
export function flowHistoryOf(guid, ip)
{
	const byIp = flowHistory.get(guid);
	return (byIp && byIp.get(ip)) || [];
}

const IDLE_STATUS = Object.freeze({ status: 'Idle', isRunning: false, starting: false, loading: false, sent: 0, lost: 0 });

/**
 * Reactive control-plane state shared by every pane: connection, configurations, the run status of each configuration,
 * logs, and light session metadata per channel.  Ping data itself lives in the non-reactive DataStore.
 */
export const usePingStore = defineStore('ping', () =>
{
	const connected = ref(false);
	/** Every configuration, with all of its settings. */
	const configurations = ref([]);
	/** True once the configuration list has arrived (until then, a pane's configuration may simply not be known yet). */
	const configurationsLoaded = ref(false);
	/** The configuration the server suggests showing first (the last one started). */
	const defaultGuid = ref(null);
	/** guid -> { status, isRunning, starting, loading, sent, lost } */
	const statuses = ref({});
	const logMessages = shallowRef([]);
	const errors = ref([]);
	const settings = ref(null);
	const history = ref(null);
	/** channel -> light, reactive copies of its session metadata for the UI chrome (not used for rendering graphs). */
	const sessionsByChannel = ref({});
	/** channel -> message, for channels the server could not open. */
	const channelErrors = ref({});
	/** What the server can do: { processMonitoring } (monitoring a process is Windows only). */
	const features = ref({});
	/**
	 * guid -> the remote hosts of the process a running configuration monitors:
	 * { processName, running, instances, tracing, note, total, monitoredCount, flows: [{ ip, host, tcp, udp, ports,
	 * tcpConnections, sentBps, recvBps, idleMs, monitored, sessionId }] }.
	 */
	const processFlows = ref({});
	/** The processes that use the network, for the configuration editor: { supported, tracing, note, items }. */
	const processes = ref(null);
	/** True when this page is PingTracer's own window (which may change the web interface's settings), not a browser. */
	const local = ref(false);
	/** True when PingTracer runs as the background service (this window is its client). */
	const headless = ref(false);
	/**
	 * Where the web interface listens (sent only to PingTracer's own window): { port, interfaces, access, url,
	 * listeners: [{ endpoint, listening, error }] }.
	 */
	const webServer = ref(null);
	/** The choices for where the web interface listens: [{ entry, text, chosen }]. */
	const netInterfaces = ref(null);
	/** The window's situation and the background service's (see desktop.js), refreshed every few seconds. */
	const desktop = ref(null);

	const runningCount = computed(() => Object.values(statuses.value).filter(s => s.isRunning).length);

	/** Requests waiting for the server's configSaved: rid -> resolve(guid). */
	const pendingSaves = new Map();
	let nextRid = 1;

	let wired = false;
	function connect()
	{
		if (!wired)
		{
			wired = true;
			socket.on('connected', () => { connected.value = true; });
			socket.on('hello', (m) =>
			{
				features.value = m.features || {};
				local.value = !!m.local;
				headless.value = !!m.headless;
			});
			socket.on('webServer', (m) => { webServer.value = m; });
			socket.on('netInterfaces', (m) => { netInterfaces.value = m.items; });
			socket.on('processFlows', (m) =>
			{
				recordFlowHistory(m);
				const next = { ...processFlows.value };
				if (m.active) next[m.guid] = m; else delete next[m.guid];
				processFlows.value = next;
			});
			socket.on('processes', (m) => { processes.value = m; });
			socket.on('disconnected', () =>
			{
				connected.value = false;
				sessionsByChannel.value = {};
				// The server sends every status again; one that restarted knows nothing of runs it has not resumed.
				statuses.value = {};
				processFlows.value = {};
				flowHistory.clear();
				webServer.value = null;
			});
			socket.on('configurations', (m) =>
			{
				configurations.value = m.configurations;
				defaultGuid.value = m.defaultGuid || null;
				configurationsLoaded.value = true;
			});
			socket.on('configSaved', (m) =>
			{
				const resolve = m.rid && pendingSaves.get(m.rid);
				if (resolve)
				{
					pendingSaves.delete(m.rid);
					resolve(m.guid);
				}
			});
			socket.on('configDeleted', (m) =>
			{
				const next = { ...statuses.value };
				delete next[m.guid];
				statuses.value = next;
			});
			socket.on('status', (m) =>
			{
				statuses.value = {
					...statuses.value,
					[m.guid]: { status: m.status, isRunning: m.isRunning, starting: !!m.starting, loading: !!m.loading, sent: m.sent, lost: m.lost },
				};
			});
			socket.on('settings', (m) => { settings.value = m; });
			socket.on('history', (m) => { history.value = m; });
			socket.on('channelReset', (m) =>
			{
				sessionsByChannel.value = { ...sessionsByChannel.value, [m.channel]: [] };
			});
			socket.on('channelError', (m) =>
			{
				channelErrors.value = { ...channelErrors.value, [m.channel]: m.message };
			});
			socket.on('session', (m) =>
			{
				const ch = m.channel || '';
				const list = (sessionsByChannel.value[ch] || []).slice();
				const i = list.findIndex(s => s.id === m.id);
				if (i >= 0) list[i] = m; else list.push(m);
				sessionsByChannel.value = { ...sessionsByChannel.value, [ch]: list };
			});
			socket.on('logHistory', (m) => { logMessages.value = m.messages.slice(); });
			socket.on('log', (m) =>
			{
				const arr = logMessages.value.length >= 1000 ? logMessages.value.slice(-900) : logMessages.value.slice();
				arr.push(m.message);
				logMessages.value = arr;
			});
			socket.on('error', (m) => showError(m.message));
			// Make sure the data store is instantiated so it hears session messages.
			void dataStore;
			if (isDesktop)
			{
				refreshDesktop();
				setInterval(refreshDesktop, 3000);
			}
		}
		socket.connect();
	}

	async function refreshDesktop()
	{
		try { desktop.value = await desktopStatus(); }
		catch (err) { console.error('desktop_status', err); }
	}

	/** Changes where the web interface listens: a port (0 picks a free one) and/or interface entries. */
	function setWebServer(change)
	{
		if (!socket.send({ action: 'setWebServer', ...change }))
			showError('Not connected to PingTracer; the change was not made.');
	}
	function listNetInterfaces() { netInterfaces.value = null; socket.send({ action: 'listNetInterfaces' }); }

	function showError(message)
	{
		const id = Date.now() + Math.random();
		errors.value = [...errors.value.slice(-20), { id, message }];
		// Error notices go away on their own (or when clicked); the event log keeps a record of problems.
		setTimeout(() => dismissError(id), ERROR_TOAST_MS);
	}

	/** Subscribes to a channel's sessions; returns the function that ends the subscription. */
	function subscribe(channel)
	{
		if (channelErrors.value[channel])
		{
			const next = { ...channelErrors.value };
			delete next[channel];
			channelErrors.value = next;
		}
		return socket.subscribe(channel);
	}

	function statusOf(guid) { return (guid && statuses.value[guid]) || IDLE_STATUS; }
	function configOf(guid) { return configurations.value.find(c => c.guid === guid) || null; }
	function sessionsOf(channel) { return sessionsByChannel.value[channel] || []; }

	function disconnect() { socket.disconnect(); }
	function start(guid) { socket.send({ action: 'start', guid }); }
	function stop(guid)
	{
		if (statuses.value[guid]) statuses.value = { ...statuses.value, [guid]: { ...statuses.value[guid], status: 'Stopping...' } };
		socket.send({ action: 'stop', guid });
	}
	/** Saves a configuration; resolves with its guid once the server has saved it (a new one gets its guid then). */
	function saveConfig(config)
	{
		const rid = 'r' + nextRid++;
		return new Promise((resolve) =>
		{
			pendingSaves.set(rid, resolve);
			if (!socket.send({ action: 'saveConfig', config, rid }))
			{
				pendingSaves.delete(rid);
				showError('Not connected to PingTracer; the configuration was not saved.');
				resolve(null);
			}
		});
	}
	function deleteConfig(guid) { socket.send({ action: 'deleteConfig', guid }); }
	/** Saves the order of the configurations (a list of every guid); shown at once, confirmed by the server's new list. */
	function setConfigurationOrder(guids)
	{
		if (!socket.send({ action: 'setConfigurationOrder', guids }))
		{
			showError('Not connected to PingTracer; the order was not saved.');
			return false;
		}
		const rank = new Map(guids.map((g, i) => [g, i]));
		configurations.value = configurations.value.slice().sort((a, b) => (rank.get(a.guid) ?? Infinity) - (rank.get(b.guid) ?? Infinity));
		return true;
	}
	/** Changes the interval between pings (0: paused) of a running configuration without saving it, to preview an edit. */
	function setPingInterval(guid, intervalMs) { socket.send({ action: 'setPingInterval', guid, intervalMs }); }
	function saveSettings(s) { socket.send({ action: 'saveSettings', settings: s }); }
	function listHistory() { socket.send({ action: 'listHistory' }); }
	/** Asks for the processes that use the network (the answer arrives in `processes`). */
	function listProcesses() { socket.send({ action: 'listProcesses' }); }
	function dismissError(id) { errors.value = errors.value.filter(e => e.id !== id); }

	return {
		connected, configurations, configurationsLoaded, defaultGuid, statuses, logMessages, errors, settings, history,
		sessionsByChannel, channelErrors, runningCount, features, processFlows, processes, local, headless, webServer, netInterfaces,
		desktop, refreshDesktop, setWebServer, listNetInterfaces,
		connect, disconnect, subscribe, statusOf, configOf, sessionsOf, start, stop, saveConfig, deleteConfig, setConfigurationOrder, setPingInterval,
		saveSettings, listHistory, listProcesses, dismissError, showError,
	};
});
