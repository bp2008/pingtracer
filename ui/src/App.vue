<template>
	<div class="app">
		<div class="header">
			<span class="app-name">PingTracer</span>
			<nav class="nav">
				<a href="#/" :class="{ on: route.view === 'overview' }" title="Every running configuration at a glance">{{ route.view === 'config' ? '‹ Overview' : 'Overview' }}</a>
				<a href="#/panes" :class="{ on: route.view === 'panes' }" title="Full graphs side by side, in panes you can split">Panes</a>
			</nav>
			<span class="running" :class="{ none: store.runningCount === 0 }" :title="runningTitle">
				{{ store.runningCount === 0 ? 'Nothing running' : store.runningCount === 1 ? '1 configuration running' : `${store.runningCount} configurations running` }}
			</span>
			<span class="spacer"></span>
			<button class="hbtn" @click="toggleLog" title="Show or hide the event log (L)">Log<span v-if="unreadLog" class="badge">{{ unreadLog }}</span></button>
			<button v-if="isDesktop" class="hbtn" @click="showServer = true" title="The web interface's address and network access, the background service, and the data folder">Web &amp; service</button>
			<button class="hbtn" @click="showSettings = true" title="Settings">⚙<span class="hlabel"> Settings</span></button>
			<button class="hbtn" @click="showHelp = true" title="Graph controls and legend (?)">?</button>
			<span class="conn" :class="{ ok: store.connected }" :title="store.connected ? 'Connected to PingTracer' : 'Not connected — retrying…'"></span>
		</div>

		<div v-if="serviceStopped" class="banner">
			The PingTracer service is {{ svc.state === 'stopping' ? 'stopping' : 'stopped' }}, so nothing is being monitored.
			<button class="hbtn" :disabled="startingService || svc.state === 'stopping'" @click="startService">{{ startingService ? 'Starting…' : 'Start the service' }}</button>
		</div>
		<div v-else-if="offerMigration" class="banner">
			The PingTracer service runs a different copy of PingTracer: <span class="banner-path">{{ svc.exe }}</span>
			<button class="hbtn" @click="showServer = true">Use this copy…</button>
			<button class="hbtn" @click="migrationDismissed = true">Not now</button>
		</div>

		<OverviewPage v-if="route.view === 'overview'" @open="openConfig" />
		<div v-else-if="route.view === 'config'" class="single">
			<PingPane :pane="singlePane" standalone @selectConfig="openConfig" @patch="p => Object.assign(singlePane, p)" />
		</div>
		<LayoutView v-else />

		<LogViewer v-if="showLog" :messages="store.logMessages" @close="closeLog" />

		<div v-if="showHelp" class="dlg-overlay" @mousedown.self="showHelp = false">
			<div class="dlg help">
				<div class="dlg-header"><h3>Graph controls</h3><button class="dlg-close" @click="showHelp = false">&times;</button></div>
				<div class="dlg-body">
					<table class="keys">
						<tr><td>Mouse wheel, pinch, <kbd>+</kbd> <kbd>−</kbd></td><td>Zoom in / out in time. While live, the latest data stays in view.</td></tr>
						<tr><td>Click, tap</td><td>Pause and mark a spot; zooming keeps the marked spot in place. Click the marker or press <kbd>Esc</kbd> to remove it.</td></tr>
						<tr><td>Double-click, double-tap</td><td>Mark a spot and zoom in on it</td></tr>
						<tr><td>Drag, <kbd>Shift</kbd>+wheel, <kbd>←</kbd> <kbd>→</kbd></td><td>Scroll through time (dragging back pauses)</td></tr>
						<tr><td><kbd>PgUp</kbd> <kbd>PgDn</kbd></td><td>Scroll one screen</td></tr>
						<tr><td><kbd>End</kbd>, the strip at the right edge</td><td>Go live: follow the latest data. Or drag on past the latest data until the badge reads "Release to go live", and let go.</td></tr>
						<tr><td><kbd>Home</kbd></td><td>Jump to the start</td></tr>
						<tr><td><kbd>F</kbd></td><td>Fit everything on screen</td></tr>
						<tr><td><kbd>L</kbd></td><td>Show / hide the event log</td></tr>
						<tr><td>◫ ⊟ ✕ in a pane's toolbar</td><td>Split the pane (a new pane to the right or below) or close it. Drag the borders between panes to resize them. Keys go to the pane last clicked.</td></tr>
						<tr><td>☰ in a pane's toolbar</td><td>The controls that do not fit in a narrow pane.</td></tr>
					</table>
					<h4>The overview</h4>
					<ul class="legend">
						<li>Each running configuration is a waterfall: a row per host (each hop of a traced route, the destination twice as tall), a column per slice of time, the newest at the right. All waterfalls share one time scale, so the same column is the same moment in every one. With a stepped time scale, older columns cover more time. Click a waterfall to open its full graph.</li>
						<li>Right-click a configuration (or press and hold it on a touchscreen) to start, stop or edit it. Point at its name to see its hosts. ⇅ Reorder changes the order of the configurations.</li>
						<li><span class="sw" style="background:#185418"></span><span class="sw" style="background:#409640"></span><span class="sw" style="background:#969600"></span><span class="sw" style="background:#f0e600"></span><span class="sw" style="background:#ff7800"></span>Average latency, from fast to the "bad" threshold, the "worse" threshold and beyond.</li>
						<li><span class="sw" style="background:#ff0000"></span>Lost pings; partial loss blends the cell toward red. <span class="sw" style="background:#3e3e48"></span>A hop that does not answer pings while the destination does. <span class="sw" style="background:#1e1e26"></span>No results.</li>
					</ul>
					<h4>Reading the graph</h4>
					<ul class="legend">
						<li><span class="sw" style="background:#409640"></span><span class="sw" style="background:#969600"></span><span class="sw" style="background:#f0e600"></span>Latency below the "bad" threshold, above it, and above the "worse" threshold. When several pings share a pixel, the solid bar is the average and the dimmer extension reaches the maximum.</li>
						<li><span class="sw" style="background:#ff0000"></span>Lost pings. When several pings share a pixel, red hangs from the top of the row in proportion to the fraction lost.</li>
						<li><span class="sw" style="background:#1a1a20"></span>Pings still waiting for a reply.</li>
						<li><span class="sw strip"></span>A colored strip at the top of a row appears when a hop has answered from more than one address; each address has its own color. Alternating colors mean load balancing.</li>
						<li><span class="sw" style="background:#00c8ff"></span><span class="sw" style="background:#e600e6"></span>Dashed lines mark a new address at a hop and a change in the number of hops to the destination.</li>
						<li>Thin gray rows are hops that do not answer pings; that is normal for many routers.</li>
						<li>Stars fill the time before the first and after the newest ping. While paused, a bright line marks the present.</li>
						<li>The strip at the right edge is blue while live and flashes orange while paused. Beside each row it shows recent health: loss among pings whose outcome is final hangs in red from the top, over the color of the recent average; gray means replies are overdue.</li>
						<li>Click a spot to mark it: the marker's tooltip lists every row at that time, and zooming keeps the marker in place.</li>
					</ul>
				</div>
			</div>
		</div>

		<SettingsDialog v-if="showSettings" :settings="store.settings" @close="showSettings = false" @save="onSaveSettings" />
		<ServerDialog v-if="showServer" @close="showServer = false" />

		<div class="toasts">
			<div v-for="e in store.errors" :key="e.id" class="toast" role="alert" title="Click to dismiss" @click="store.dismissError(e.id)">
				{{ e.message }}<span class="toast-close" aria-hidden="true">&times;</span>
			</div>
		</div>
	</div>
</template>

<script>
import LayoutView from '@/components/LayoutView.vue';
import OverviewPage from '@/components/OverviewPage.vue';
import PingPane from '@/components/PingPane.vue';
import LogViewer from '@/components/LogViewer.vue';
import SettingsDialog from '@/components/SettingsDialog.vue';
import ServerDialog from '@/components/ServerDialog.vue';
import { isDesktop, serviceCommand } from '@/library/desktop';
import { usePingStore } from '@/stores/ping';
import { useLayoutStore } from '@/stores/layout';

/** Reads the page shown from the address's hash: #/ (the overview), #/config/<guid> (one graph) or #/panes. */
function parseRoute()
{
	const h = location.hash.replace(/^#\/?/, '');
	const m = /^config\/([^/?#]+)/.exec(h);
	if (m) return { view: 'config', guid: decodeURIComponent(m[1]) };
	if (h === 'panes') return { view: 'panes', guid: null };
	return { view: 'overview', guid: null };
}

/**
 * The page: a header with what is global (event log, settings, help, connection) and one of three views: the overview
 * of every running configuration (the homepage, see OverviewPage), one configuration's full graph (opened from the
 * overview), or the layout of panes, each showing a configuration (see LayoutView and PingPane).
 */
export default {
	name: 'App',
	components: { LayoutView, OverviewPage, PingPane, LogViewer, SettingsDialog, ServerDialog },
	setup()
	{
		return { store: usePingStore(), layout: useLayoutStore() };
	},
	data()
	{
		return {
			showLog: false,
			showSettings: false,
			showServer: false,
			showHelp: false,
			isDesktop,
			startingService: false,
			/** The user said "Not now" to moving the service to this copy of PingTracer. */
			migrationDismissed: false,
			logSeen: 0,
			route: parseRoute(),
			/** The pane of the one-graph page (not part of the layout of panes). */
			singlePane: { id: 'single', guid: null, file: null },
		};
	},
	computed: {
		unreadLog() { return this.showLog ? 0 : Math.max(0, Math.min(99, this.store.logMessages.length - this.logSeen)); },
		svc() { return this.store.desktop?.service || null; },
		/** This window is a client of the background service, which is not running. */
		serviceStopped()
		{
			const s = this.svc;
			return this.store.desktop?.mode === 'client' && s?.ours && (s.state === 'stopped' || s.state === 'stopping');
		},
		/** The service runs another copy of PingTracer (an older version, say): offer to move it to this one. */
		offerMigration()
		{
			const s = this.svc;
			return !this.migrationDismissed && !this.showServer && s?.ours && s.exe && !s.exeMatches;
		},
		runningTitle()
		{
			const names = this.store.configurations.filter(c => this.store.statusOf(c.guid).isRunning).map(c => c.displayName);
			return names.length ? 'Running: ' + names.join(', ') : 'No configuration is running';
		},
	},
	watch: {
		route: {
			immediate: true,
			handler(r)
			{
				if (r.view === 'config' && r.guid !== this.singlePane.guid)
				{
					this.singlePane.guid = r.guid;
					this.singlePane.file = null;
				}
			},
		},
		'store.configurations'(list)
		{
			const known = new Set(list.map(c => c.guid));
			// The configuration on the one-graph page was deleted: back to the overview.
			if (this.route.view === 'config' && !known.has(this.route.guid)) this.openOverview();
			for (const p of this.layout.panes())
				if (p.guid && !known.has(p.guid)) this.layout.setPane(p.id, { guid: null });
			// A browser with no saved layout starts with the configuration the server suggests (the last one started).
			if (this.layout.isNew)
			{
				this.layout.isNew = false;
				const root = this.layout.root;
				if (root.type === 'pane' && !root.guid)
				{
					const pick = (this.store.defaultGuid && known.has(this.store.defaultGuid) && this.store.defaultGuid)
						|| (list.find(c => this.store.statusOf(c.guid).isRunning) || list[0] || {}).guid || null;
					this.layout.setPane(root.id, { guid: pick });
				}
			}
		},
	},
	mounted()
	{
		this.store.connect();
		window.addEventListener('beforeunload', this.onUnload);
		window.addEventListener('keydown', this.onGlobalKey);
		window.addEventListener('hashchange', this.onHashChange);
	},
	beforeUnmount()
	{
		window.removeEventListener('beforeunload', this.onUnload);
		window.removeEventListener('keydown', this.onGlobalKey);
		window.removeEventListener('hashchange', this.onHashChange);
		this.store.disconnect();
	},
	methods: {
		onUnload() { this.store.disconnect(); },
		onHashChange() { this.route = parseRoute(); },
		openConfig(guid)
		{
			if (guid) location.hash = '#/config/' + encodeURIComponent(guid);
			else this.openOverview();
		},
		openOverview() { location.hash = '#/'; },
		/** The pane that keys go to: the last one clicked, or the first. */
		activePane()
		{
			const h = this.layout.handlers;
			return h.get(this.layout.activePaneId) || h.values().next().value || null;
		},
		onGlobalKey(e)
		{
			// Route graph navigation keys to the active pane's graph even when it does not have focus (unless typing in a field or a dialog is open).
			if (this.showSettings || this.showServer) return;
			const pane = this.route.view === 'overview' ? null : this.activePane();
			if (pane && pane.dialogOpen()) return;
			if (e.key === 'Escape' && this.showHelp) { this.showHelp = false; return; }
			const t = e.target;
			if (t && (t.tagName === 'INPUT' || t.tagName === 'TEXTAREA' || t.tagName === 'SELECT')) return;
			if (e.ctrlKey || e.altKey || e.metaKey) return;
			if (e.key === '?') { this.showHelp = !this.showHelp; return; }
			if (e.key === 'l' || e.key === 'L') { this.toggleLog(); return; }
			// A focused graph handles its own keys.
			if (t && t.closest && t.closest('.graph-view')) return;
			if (pane) pane.onKeyDown(e);
		},

		toggleLog()
		{
			if (this.showLog) this.closeLog();
			else this.showLog = true;
		},
		closeLog()
		{
			this.showLog = false;
			this.logSeen = this.store.logMessages.length;
		},
		async startService()
		{
			this.startingService = true;
			try { await serviceCommand('start'); }
			catch (err) { this.store.showError(String(err)); }
			this.startingService = false;
			this.store.refreshDesktop();
		},
		onSaveSettings(s)
		{
			this.store.saveSettings(s);
			this.showSettings = false;
		},
	},
};
</script>

<style scoped>
.app {
	display: flex;
	flex-direction: column;
	height: 100%;
}

.header {
	display: flex;
	align-items: center;
	gap: 10px;
	padding: 2px 8px;
	background: #111118;
	border-bottom: 1px solid #2c2c3a;
	flex-shrink: 0;
	font-size: 12px;
	min-height: 26px;
}
.app-name { flex-shrink: 0; font-weight: 600; color: #b8bcd8; letter-spacing: 0.02em; }
.nav { display: flex; gap: 2px; flex-shrink: 0; }
.nav a {
	color: #9a9eb4;
	text-decoration: none;
	padding: 1px 8px;
	border-radius: 3px;
	line-height: 18px;
}
.nav a:hover { background: #22222e; color: #dcdce8; }
.nav a.on { background: #26304a; color: #e6ecff; }
.single { flex: 1; min-height: 0; display: flex; }
.running { min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; color: #8fe38f; }
.running.none { color: #7c7c8c; }
.header .spacer { flex: 1; }
.header .hbtn, .header .conn { flex-shrink: 0; }
@media (max-width: 480px) {
	.hlabel { display: none; }
}
.hbtn {
	background: #22222e;
	color: #d8d8e0;
	border: 1px solid #3c3c50;
	border-radius: 3px;
	padding: 1px 9px;
	cursor: pointer;
	font-size: 12px;
	line-height: 18px;
	white-space: nowrap;
}
.hbtn:hover { background: #33334a; }
.badge {
	display: inline-block;
	margin-left: 5px;
	background: #b03030;
	color: #fff;
	border-radius: 8px;
	padding: 0 5px;
	font-size: 10px;
	line-height: 14px;
}
.conn { width: 9px; height: 9px; border-radius: 50%; background: #a33; }
.banner {
	display: flex;
	align-items: center;
	flex-wrap: wrap;
	gap: 8px;
	padding: 4px 10px;
	background: #2a2414;
	border-bottom: 1px solid #6a5420;
	color: #f0d8a0;
	font-size: 12px;
	flex-shrink: 0;
}
.banner-path { font-family: ui-monospace, Consolas, monospace; font-size: 11.5px; word-break: break-all; }
.conn.ok { background: #4c4; }

.help { width: 600px; }
.keys { border-collapse: collapse; margin-bottom: 14px; }
.keys td { padding: 3px 14px 3px 0; vertical-align: top; }
.keys td:first-child { white-space: nowrap; color: #c8c8d8; }
kbd {
	display: inline-block;
	background: #2a2a38;
	border: 1px solid #4a4a60;
	border-bottom-width: 2px;
	border-radius: 3px;
	padding: 0 5px;
	font-family: inherit;
	font-size: 11px;
}
.help h4 { margin: 4px 0 8px; font-size: 13px; color: #b0b0c0; }
.legend { list-style: none; line-height: 1.5; color: #b8b8c4; }
.legend li { margin-bottom: 7px; }
.sw { display: inline-block; width: 12px; height: 12px; margin-right: 4px; vertical-align: -1px; border-radius: 2px; }
.sw.strip { background: linear-gradient(90deg, #00afaf 50%, #ff9600 50%); height: 5px; vertical-align: 2px; }

.toasts {
	position: fixed;
	right: 16px;
	bottom: 34px;
	display: flex;
	flex-direction: column;
	gap: 6px;
	z-index: 2000;
}

.toast {
	background: #5e1c1c;
	border: 1px solid #8a2e2e;
	color: #ffdede;
	padding: 8px 14px;
	border-radius: 4px;
	cursor: pointer;
	max-width: 420px;
	box-shadow: 0 4px 14px rgba(0, 0, 0, 0.5);
}

.toast-close {
	margin-left: 12px;
	opacity: 0.7;
}

.toast:hover .toast-close {
	opacity: 1;
}
</style>
