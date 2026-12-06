<template>
	<div class="app">
		<!--
			Graphs only: a strip at the top edge of the window shows a bar, to move the window or bring the controls back.  The
			bar stays until the mouse is well below it, or has been outside the window for a moment (see onGoPointerMove).
		-->
		<div v-if="layout.graphsOnly" class="go-zone" @mouseenter="showGoBar"></div>
		<div v-if="layout.graphsOnly && goBarShown" ref="goBar" class="go-bar" :data-tauri-drag-region="isDesktop ? '' : null" title="Drag to move the window">
			<span class="go-title" :data-tauri-drag-region="isDesktop ? '' : null">PingTracer</span>
			<button class="hbtn" @click="toggleGraphsOnly" title="Show the title bar, menus and toolbars again (G or Esc)">Show controls</button>
		</div>
		<!--
			The header fits any width: as it narrows, the app's name goes, then the word "Settings", then the count of what is
			running, then the buttons and finally the page links move into the ☰ menu (see fitHeader).  What moved is kept out of
			the flow and invisible, so that it can still be measured.
		-->
		<div v-if="!layout.graphsOnly" ref="header" class="header">
			<span ref="appName" class="app-name" :class="{ gone: hide.appName }">PingTracer</span>
			<nav ref="nav" class="nav" :class="{ gone: hide.nav }">
				<a href="#/" :class="{ on: route.view === 'overview' }" title="Every running configuration at a glance">{{ route.view === 'config' ? '‹ Overview' : 'Overview' }}</a>
				<a href="#/panes" :class="{ on: route.view === 'panes' }" title="Full graphs side by side, in panes you can split">Panes</a>
			</nav>
			<span class="running" :class="{ none: store.runningCount === 0, gone: hide.running }" :title="runningTitle">{{ runningText }}</span>
			<span ref="runningMeasure" class="measure" aria-hidden="true">{{ runningText }}</span>
			<span class="spacer"></span>
			<span ref="tools" class="tools" :class="{ gone: hide.tools }">
				<button class="hbtn" @click="toggleGraphsOnly" title="Show only the graphs: no title bar, menus or toolbars (G)">⛶</button>
				<button class="hbtn" @click="toggleLog" title="Show or hide the event log (L)">Log<span v-if="unreadLog" class="badge">{{ unreadLog }}</span></button>
				<button class="hbtn" @click="showSettings = true" :title="settingsTitle">⚙<span ref="settingsLabel" class="hlabel" :class="{ gone: hide.settingsLabel }"> Settings</span></button>
				<button class="hbtn" @click="showHelp = true" title="Graph controls and legend (?)">?</button>
			</span>
			<button v-if="hide.tools || hide.nav" ref="menuBtn" class="hbtn menu-btn" :class="{ open: menuOpen }" @click="toggleMenu"
				:title="menuOpen ? 'Close the menu' : 'Menu'" aria-haspopup="menu" :aria-expanded="menuOpen">☰<span v-if="hide.tools && unreadLog" class="badge-dot" aria-hidden="true"></span></button>
			<!-- The dot is small; a larger area around it (that takes no room) shows its tooltip. -->
			<span class="conn-hit" :title="connTitle"><span class="conn" :class="{ ok: store.connected }"></span></span>

			<Teleport to="body">
				<div v-if="menuOpen" ref="menu" class="hdr-menu" role="menu" :style="menuStyle">
					<template v-if="hide.nav">
						<a class="m-item" :class="{ on: route.view === 'overview' }" role="menuitem" href="#/" @click="closeMenu()"><span class="m-ico">▦</span>Overview</a>
						<a class="m-item" :class="{ on: route.view === 'panes' }" role="menuitem" href="#/panes" @click="closeMenu()"><span class="m-ico">◫</span>Panes</a>
					</template>
					<div v-if="hide.running" class="m-info running" :class="{ none: store.runningCount === 0 }" :title="runningTitle">{{ runningText }}</div>
					<template v-if="hide.tools">
						<div v-if="hide.nav || hide.running" class="m-sep"></div>
						<button class="m-item" role="menuitem" @click="menuAct(toggleGraphsOnly)"><span class="m-ico">⛶</span>Graphs only<span class="m-key">G</span></button>
						<button class="m-item" role="menuitem" @click="menuAct(toggleLog)"><span class="m-ico">≡</span>Event log<span v-if="unreadLog" class="badge">{{ unreadLog }}</span><span class="m-key">L</span></button>
						<button class="m-item" role="menuitem" @click="menuAct(() => { showSettings = true; })"><span class="m-ico">⚙</span>Settings…</button>
						<button class="m-item" role="menuitem" @click="menuAct(() => { showHelp = true; })"><span class="m-ico">?</span>Graph controls and legend<span class="m-key">?</span></button>
					</template>
				</div>
			</Teleport>
		</div>

		<div v-if="offerMigration && !layout.graphsOnly" class="banner">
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
						<tr><td><kbd>G</kbd>, ⛶</td><td>Graphs only: hide the title bar, menus and toolbars. Point at the top edge of the window to move it or bring them back, or press <kbd>G</kbd> or <kbd>Esc</kbd>.</td></tr>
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

		<SettingsDialog v-if="showSettings" :settings="store.settings" :canServer="isDesktop" :canStartup="isDesktop && !!store.desktop?.startupSupported"
			@close="showSettings = false" @save="onSaveSettings"
			@openServer="showSettings = false; showServer = true" @openStartup="showSettings = false; showStartup = true" />
		<ServerDialog v-if="showServer" @close="showServer = false" />
		<StartupDialog v-if="showStartup" :view="route.view" :singleGuid="route.view === 'config' ? route.guid : null" @close="showStartup = false" />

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
import StartupDialog from '@/components/StartupDialog.vue';
import { isDesktop, windowOptions, setGraphsOnly, setWindowState } from '@/library/desktop';
import { usePingStore } from '@/stores/ping';
import { useLayoutStore } from '@/stores/layout';

/** The header's horizontal padding (CSS px, each side), the space between its items, and the menu button's width. */
const HDR_PAD = 8;
const HDR_GAP = 10;
const HDR_MENU_W = 30;
/** The connection dot's width (CSS px). */
const HDR_CONN_W = 9;
/** The count of what is running can shrink (ending in "…") to this width before it goes. */
const RUNNING_MIN = 110;
/** What gives way, in order, as the header narrows (see fitHeader). */
const HDR_SHED_ORDER = ['appName', 'settingsLabel', 'running', 'tools', 'nav'];

/** Graphs only: the strip at the top of the window that shows the bar (CSS px), and how far below the bar the mouse may go before it hides. */
const GO_ZONE_H = 10;
const GO_KEEP_BELOW = 90;
/** Graphs only: the bar hides this long after the mouse left the window (ms). */
const GO_LEAVE_MS = 1500;

/** Set once this browser tab has shown what the last window showed (so reloading the page does not do it again). */
const RESTORED_KEY = 'pingtracer.restored';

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
	components: { LayoutView, OverviewPage, PingPane, LogViewer, SettingsDialog, ServerDialog, StartupDialog },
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
			showStartup: false,
			showHelp: false,
			isDesktop,
			/** What this window's command line asked it to show (see desktop.js windowOptions), until it is shown. */
			pendingOptions: null,
			/** The user said "Not now" to moving the service to this copy of PingTracer. */
			migrationDismissed: false,
			logSeen: 0,
			route: parseRoute(),
			/** The pane of the one-graph page (not part of the layout of panes). */
			singlePane: { id: 'single', guid: null, file: null },
			/** What the header moved into its menu, or dropped (see fitHeader). */
			hide: { appName: false, settingsLabel: false, running: false, tools: false, nav: false },
			menuOpen: false,
			menuStyle: {},
			/** Graphs only: the bar at the top is shown. */
			goBarShown: false,
		};
	},
	computed: {
		runningText()
		{
			const n = this.store.runningCount;
			return n === 0 ? 'Nothing running' : n === 1 ? '1 configuration running' : `${n} configurations running`;
		},
		settingsTitle()
		{
			return isDesktop ? 'Settings, the web interface and service, and opening PingTracer when you sign in' : 'Settings';
		},
		/** The connection dot's tooltip: whether this window is connected, and which PingTracer does the monitoring. */
		connTitle()
		{
			if (!this.store.connected) return 'Not connected to PingTracer. Trying again…';
			const mode = this.store.desktop?.mode;
			if (!isDesktop || !mode) return 'Connected to PingTracer';
			if (mode === 'standalone')
				return 'Connected. This window does the monitoring: it sends the pings and saves the graphs. Any other PingTracer windows show its graphs, and one of them takes over when this one closes.';
			if (this.store.headless)
				return 'Connected. The PingTracer background service does the monitoring; this window shows its graphs.';
			return 'Connected. Another PingTracer window does the monitoring; this window shows its graphs. If that window closes, this one takes over.';
		},
		/** What this window shows, for the next window to show the same (see reportWindowState). */
		windowState()
		{
			return {
				view: this.route.view,
				guid: this.route.view === 'config' ? this.route.guid : null,
				layout: JSON.stringify(this.layout.root),
				graphsOnly: this.layout.graphsOnly,
				// The service owns the settings, so this window saves what it shows when it closes (see main.rs).
				hostIsService: !!this.store.headless,
			};
		},
		unreadLog() { return this.showLog ? 0 : Math.max(0, Math.min(99, this.store.logMessages.length - this.logSeen)); },
		svc() { return this.store.desktop?.service || null; },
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
		'store.configurationsLoaded'() { this.applyOptions(); },
		windowState: {
			immediate: true,
			handler()
			{
				if (!isDesktop) return;
				// Moving the borders between panes changes the layout many times a second.
				clearTimeout(this.stateTimer);
				this.stateTimer = setTimeout(() => this.reportWindowState(), 300);
			},
		},
		'layout.graphsOnly'(on)
		{
			if (on) this.watchGoBar();
			else this.unwatchGoBar();
			if (!on) this.$nextTick(() => this.observeHeader());
			else this.closeMenu();
		},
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
		if (isDesktop)
		{
			windowOptions().then((o) =>
			{
				if (o.graphsOnly) this.layout.graphsOnly = true;
				if (o.hosts && o.hosts.length)
				{
					// Panes, not the overview, until the configurations are known.
					this.layout.useTemporary({ pane: 0 }, []);
					location.hash = '#/panes';
					this.pendingOptions = o;
					this.applyOptions();
				}
				else if (o.restore) this.restoreWindowState(o.restore);
			}).catch(err => console.error('window_options', err));
		}
		this.store.connect();
		window.addEventListener('beforeunload', this.onUnload);
		window.addEventListener('keydown', this.onGlobalKey);
		window.addEventListener('hashchange', this.onHashChange);
		this.headerObserver = new ResizeObserver(() => this.fitHeader());
		this.observeHeader();
		if (this.layout.graphsOnly) this.watchGoBar();
	},
	beforeUnmount()
	{
		window.removeEventListener('beforeunload', this.onUnload);
		window.removeEventListener('keydown', this.onGlobalKey);
		window.removeEventListener('hashchange', this.onHashChange);
		this.headerObserver?.disconnect();
		this.closeMenu();
		this.unwatchGoBar();
		clearTimeout(this.stateTimer);
		this.store.disconnect();
	},
	methods: {
		/**
		 * Shows what the window of the PingTracer that monitored showed when it last closed (graphs only was already set
		 * when the window was made): its page and layout of panes.  Once per browser tab, so that reloading the page keeps
		 * what it shows.
		 */
		restoreWindowState(r)
		{
			try
			{
				if (sessionStorage.getItem(RESTORED_KEY)) return;
				sessionStorage.setItem(RESTORED_KEY, '1');
			}
			catch { /* storage unavailable: restore anyway */ }
			if (r.layout)
			{
				try { this.layout.load(JSON.parse(r.layout)); }
				catch (err) { console.error('restoring the layout', err); }
			}
			if (r.view === 'panes') location.hash = '#/panes';
			else if (r.view === 'config' && r.guid) location.hash = '#/config/' + encodeURIComponent(r.guid);
		},
		reportWindowState()
		{
			setWindowState(this.windowState).catch(err => console.error('set_window_state', err));
		},

		// ----- The header -----

		/** Watches the sizes of the header and its items (re-created when graphs only ends). */
		observeHeader()
		{
			const o = this.headerObserver;
			if (!o) return;
			o.disconnect();
			const r = this.$refs;
			for (const el of [r.header, r.appName, r.nav, r.runningMeasure, r.tools, r.settingsLabel])
				if (el) o.observe(el);
			this.fitHeader();
		},
		/** Chooses what the header shows, so that it never overflows (see HDR_SHED_ORDER). */
		fitHeader()
		{
			const r = this.$refs;
			if (!r.header) return;
			const wid = (el) => (el ? el.getBoundingClientRect().width : 0);
			const avail = wid(r.header) - 2 * HDR_PAD;
			const labelW = wid(r.settingsLabel);
			// The tools with the word "Settings" (which is out of their flow while it is hidden, even inside the menu's tools).
			const toolsW = wid(r.tools) + (this.hide.settingsLabel ? labelW : 0);
			const runningW = Math.min(wid(r.runningMeasure), RUNNING_MIN);
			let gone = [];
			for (let shed = 0; shed <= HDR_SHED_ORDER.length; shed++)
			{
				gone = HDR_SHED_ORDER.slice(0, shed);
				const parts = [];
				if (!gone.includes('appName')) parts.push(wid(r.appName));
				if (!gone.includes('nav')) parts.push(wid(r.nav));
				if (!gone.includes('running')) parts.push(runningW);
				if (!gone.includes('tools')) parts.push(toolsW - (gone.includes('settingsLabel') ? labelW : 0));
				if (gone.includes('tools') || gone.includes('nav')) parts.push(HDR_MENU_W);
				parts.push(HDR_CONN_W);
				const used = parts.reduce((a, b) => a + b, 0) + HDR_GAP * (parts.length - 1);
				if (used <= avail) break;
			}
			for (const k of HDR_SHED_ORDER)
				if (this.hide[k] !== gone.includes(k)) this.hide[k] = gone.includes(k);
			if (!this.hide.tools && !this.hide.nav) this.closeMenu();
			else if (this.menuOpen) this.$nextTick(() => this.placeMenu());
		},
		toggleMenu()
		{
			if (this.menuOpen) this.closeMenu(true);
			else this.openMenu();
		},
		openMenu()
		{
			this.menuOpen = true;
			this.placeMenu();
			this.$nextTick(() =>
			{
				this.placeMenu();
				this.$nextTick(() => this.$refs.menu?.querySelector('.m-item')?.focus({ preventScroll: true }));
			});
			document.addEventListener('pointerdown', this.onMenuOutside, true);
			document.addEventListener('keydown', this.onMenuKey, true);
			window.addEventListener('resize', this.onMenuResize);
		},
		closeMenu(refocus = false)
		{
			if (!this.menuOpen) return;
			this.menuOpen = false;
			document.removeEventListener('pointerdown', this.onMenuOutside, true);
			document.removeEventListener('keydown', this.onMenuKey, true);
			window.removeEventListener('resize', this.onMenuResize);
			if (refocus) this.$refs.menuBtn?.focus({ preventScroll: true });
		},
		/** Below the menu button, right-aligned with it, kept on screen. */
		placeMenu()
		{
			const btn = this.$refs.menuBtn;
			if (!btn) return;
			const b = btn.getBoundingClientRect();
			const vw = document.documentElement.clientWidth, vh = document.documentElement.clientHeight;
			const w = this.$refs.menu?.offsetWidth || 0;
			const left = Math.max(4, Math.min(vw - w - 4, b.right - w));
			const top = b.bottom + 3;
			this.menuStyle = { left: left + 'px', top: top + 'px', maxHeight: Math.max(80, vh - top - 6) + 'px', visibility: w ? null : 'hidden' };
		},
		onMenuOutside(e)
		{
			if (this.$refs.menu?.contains(e.target) || this.$refs.menuBtn?.contains(e.target)) return;
			this.closeMenu();
		},
		onMenuKey(e)
		{
			const items = [...(this.$refs.menu?.querySelectorAll('.m-item') || [])];
			const i = items.indexOf(document.activeElement);
			if (e.key === 'Escape') this.closeMenu(true);
			else if (e.key === 'ArrowDown') items[(i + 1) % items.length]?.focus();
			else if (e.key === 'ArrowUp') items[(i - 1 + items.length) % items.length]?.focus();
			else if (e.key === 'Tab') this.closeMenu();
			else return;
			e.preventDefault();
			e.stopPropagation();
		},
		onMenuResize() { this.closeMenu(); },
		/** A menu command: closes the menu and does it. */
		menuAct(fn)
		{
			this.closeMenu();
			fn();
		},

		// ----- Graphs only: the bar at the top -----

		watchGoBar()
		{
			window.addEventListener('pointermove', this.onGoPointerMove);
			document.documentElement.addEventListener('mouseleave', this.onGoLeave);
			document.documentElement.addEventListener('mouseenter', this.onGoEnter);
		},
		unwatchGoBar()
		{
			window.removeEventListener('pointermove', this.onGoPointerMove);
			document.documentElement.removeEventListener('mouseleave', this.onGoLeave);
			document.documentElement.removeEventListener('mouseenter', this.onGoEnter);
			clearTimeout(this.goLeaveTimer);
			this.goBarShown = false;
		},
		showGoBar()
		{
			clearTimeout(this.goLeaveTimer);
			this.goBarShown = true;
		},
		/** Shows the bar when the mouse reaches the top edge; hides it only once the mouse is well below it. */
		onGoPointerMove(e)
		{
			clearTimeout(this.goLeaveTimer);
			if (e.clientY <= GO_ZONE_H) { this.goBarShown = true; return; }
			if (!this.goBarShown) return;
			const bottom = this.$refs.goBar ? this.$refs.goBar.getBoundingClientRect().bottom : GO_ZONE_H;
			if (e.clientY > bottom + GO_KEEP_BELOW) this.goBarShown = false;
		},
		/** The mouse overshot the edge of the window: the bar stays a moment, so that coming back finds it. */
		onGoLeave()
		{
			clearTimeout(this.goLeaveTimer);
			if (this.goBarShown) this.goLeaveTimer = setTimeout(() => { this.goBarShown = false; }, GO_LEAVE_MS);
		},
		onGoEnter() { clearTimeout(this.goLeaveTimer); },

		onUnload() { this.store.disconnect(); },
		/**
		 * Shows what the window's command line asked for, once the configurations are known: each `-h` is found by display
		 * name or host (preferring one whose IPv4 / trace route settings match), or created, as PingTracer 2 did.  The layout
		 * is not saved, so windows opened without arguments keep theirs.
		 */
		async applyOptions()
		{
			const o = this.pendingOptions;
			if (!o || !this.store.configurationsLoaded) return;
			this.pendingOptions = null;
			const list = this.store.configurations;
			const same = (a, b) => (a || '').trim().toLowerCase() === (b || '').trim().toLowerCase();
			const hostString = (c) => (c.hosts || []).join(', ');
			const guids = [];
			for (const h of o.hosts)
			{
				const fits = (c) => (h.preferIPv4 == null || c.preferIPv4 === h.preferIPv4) && (h.doTraceRoute == null || c.doTraceRoute === h.doTraceRoute);
				const byName = (c) => same(c.displayName, h.name);
				const byHost = (c) => same(hostString(c), h.name) || same((c.hosts || []).join(' '), h.name);
				let c = list.find(c => byName(c) && fits(c)) || list.find(c => byHost(c) && fits(c)) || list.find(byName) || list.find(byHost);
				let guid = c ? c.guid : null;
				if (!guid && h.name.trim())
				{
					const config = { guid: '', displayName: h.name.trim(), hosts: [h.name.trim()] };
					if (h.preferIPv4 != null) config.preferIPv4 = h.preferIPv4;
					if (h.doTraceRoute != null) config.doTraceRoute = h.doTraceRoute;
					guid = await this.store.saveConfig(config);
				}
				guids.push(guid);
			}
			this.layout.useTemporary(o.layout, guids);
			location.hash = '#/panes';
			if (o.start)
				for (const g of new Set(guids.filter(Boolean)))
					if (!this.store.statusOf(g).isRunning) this.store.start(g);
		},
		toggleGraphsOnly()
		{
			const on = !this.layout.graphsOnly;
			this.layout.graphsOnly = on;
			if (isDesktop) setGraphsOnly(on).catch(err => this.store.showError(String(err)));
		},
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
			if (this.showSettings || this.showServer || this.showStartup) return;
			const pane = this.route.view === 'overview' ? null : this.activePane();
			if (pane && pane.dialogOpen()) return;
			if (e.key === 'Escape' && this.showHelp) { this.showHelp = false; return; }
			const t = e.target;
			if (t && (t.tagName === 'INPUT' || t.tagName === 'TEXTAREA' || t.tagName === 'SELECT')) return;
			if (e.ctrlKey || e.altKey || e.metaKey) return;
			if (e.key === '?') { this.showHelp = !this.showHelp; return; }
			if (e.key === 'l' || e.key === 'L') { this.toggleLog(); return; }
			if (e.key === 'g' || e.key === 'G') { this.toggleGraphsOnly(); return; }
			// A focused graph handles its own keys (and has, by now: this listener is the window's).
			if (!(t && t.closest && t.closest('.graph-view')) && pane) pane.onKeyDown(e);
			// Esc ends graphs only, unless it did something else (such as removing a graph's marker).
			if (e.key === 'Escape' && this.layout.graphsOnly && !e.defaultPrevented)
			{
				e.preventDefault();
				this.toggleGraphsOnly();
			}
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
	position: relative;
	display: flex;
	align-items: center;
	gap: 10px; /* HDR_GAP */
	padding: 2px 8px; /* HDR_PAD */
	background: #111118;
	border-bottom: 1px solid #2c2c3a;
	flex-shrink: 0;
	font-size: 12px;
	min-height: 26px;
	overflow: hidden;
	white-space: nowrap;
}
/* Moved into the menu or dropped: kept out of the flow and invisible, but still measured. */
.header .gone {
	position: absolute;
	left: 0;
	top: 0;
	width: max-content;
	visibility: hidden;
	pointer-events: none;
}
.header .measure {
	position: absolute;
	left: 0;
	top: 0;
	visibility: hidden;
	pointer-events: none;
	white-space: pre;
}
.tools { display: flex; align-items: center; gap: 6px; flex-shrink: 0; }
.menu-btn { position: relative; width: 30px; /* HDR_MENU_W */ padding: 1px 0; }
/* Unread log messages, while the Log button is in the menu. */
.badge-dot { position: absolute; top: 2px; right: 2px; width: 6px; height: 6px; border-radius: 50%; background: #e04848; }
.menu-btn.open { background: #33334a; border-color: #5a5a78; }
/* The connection dot's tooltip area: larger than the dot, with margins that take back its padding, so it takes no room. */
.conn-hit {
	display: inline-flex;
	align-items: center;
	justify-content: center;
	flex-shrink: 0;
	padding: 8px 9px;
	margin: -8px -9px;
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
.header .spacer { flex: 1; min-width: 0; margin-right: -10px; /* takes up no gap of its own */ }
.header .hbtn, .header .conn { flex-shrink: 0; }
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

/* ----- The header's menu (teleported to the body, like a pane toolbar's) ----- */
.hdr-menu {
	position: fixed;
	z-index: 900;
	min-width: 220px;
	max-width: calc(100vw - 8px);
	overflow-y: auto;
	padding: 4px 0;
	background: #1b1b26;
	border: 1px solid #3a3a4c;
	border-radius: 5px;
	box-shadow: 0 8px 28px rgba(0, 0, 0, 0.6);
	font-size: 13px;
	color: #e0e0e0;
}
.hdr-menu .m-info { padding: 6px 12px; white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
.hdr-menu .m-sep { height: 1px; margin: 4px 0; background: #2e2e3e; }
.hdr-menu .m-item {
	display: flex;
	align-items: center;
	width: 100%;
	padding: 6px 14px 6px 10px;
	background: none;
	border: none;
	color: #e0e0e0;
	font-size: 13px;
	text-align: left;
	text-decoration: none;
	cursor: pointer;
	white-space: nowrap;
	box-sizing: border-box;
}
/* In a very narrow window, long items wrap rather than being cut off. */
@media (max-width: 240px) {
	.hdr-menu { min-width: 0; }
	.hdr-menu .m-item { white-space: normal; }
	.hdr-menu .m-key { display: none; }
}
.hdr-menu .m-item:hover, .hdr-menu .m-item:focus-visible { background: #2c2c40; outline: none; }
.hdr-menu .m-item.on { color: #e6ecff; background: #26304a; }
.hdr-menu .m-ico { display: inline-block; width: 22px; text-align: center; margin-right: 6px; color: #b8bcd8; }
.hdr-menu .m-key { margin-left: auto; padding-left: 18px; color: #7c7c8c; font-size: 11px; }

/*
	Graphs only: a strip at the top edge of the window shows a bar.  The strip is taller than it looks, and the bar stays
	until the mouse is well below it (see onGoPointerMove).
*/
.go-zone {
	position: fixed;
	top: 0;
	left: 0;
	right: 0;
	height: 10px; /* GO_ZONE_H */
	z-index: 1500;
}
.go-bar {
	position: fixed;
	top: 0;
	left: 0;
	right: 0;
	z-index: 1501;
	display: flex;
	align-items: center;
	gap: 8px;
	padding: 5px 8px;
	background: rgba(17, 17, 24, 0.94);
	border-bottom: 1px solid #2c2c3a;
	font-size: 12px;
	cursor: move;
}
.go-bar .hbtn { padding: 3px 12px; }
.go-title { flex: 1; color: #b8bcd8; font-weight: 600; }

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
