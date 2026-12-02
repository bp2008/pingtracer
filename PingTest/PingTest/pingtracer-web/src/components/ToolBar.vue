<template>
	<div ref="bar" class="toolbar">
		<select :value="selectedConfigGuid || ''" @change="$emit('selectConfig', $event.target.value)"
			:disabled="!connected" class="config-select" :style="{ width: selectWidth + 'px' }" title="Configuration shown in this pane">
			<option value="" disabled>Select a configuration…</option>
			<option v-for="cfg in configurations" :key="cfg.guid" :value="cfg.guid">{{ isConfigRunning(cfg.guid) ? '● ' : '' }}{{ cfg.displayName }}</option>
		</select>
		<!-- The select's text alone, to measure how wide the select would like to be. -->
		<span ref="selectText" class="measure" aria-hidden="true">{{ selectedLabel }}</span>

		<span ref="edit" class="item" :class="{ gone: hidden.edit }">
			<button class="btn icon" @click="$emit('editConfig')" :disabled="!selectedConfigGuid" title="Edit configuration">✎</button>
			<button class="btn icon" @click="$emit('newConfig')" title="New configuration">＋</button>
		</span>

		<span ref="run" class="item">
			<button v-if="!isRunning" @click="$emit('start')" :disabled="!selectedConfigGuid || !connected || viewingHistory || starting"
				class="btn start" :title="viewingHistory ? 'Close the saved session first' : 'Start monitoring'">▶<span ref="runLabel" class="run-label" :class="{ gone: compactRun }">Start</span></button>
			<button v-else @click="$emit('stop')" class="btn stop" title="Stop monitoring">■<span ref="runLabel" class="run-label" :class="{ gone: compactRun }">Stop</span></button>
		</span>

		<span ref="status" class="item" :class="{ gone: hidden.status }">
			<span class="status-text" :class="statusClass" :title="statusTitle">{{ status }}</span>
		</span>

		<span ref="counts" class="item" :class="{ gone: hidden.counts }">
			<span v-if="sentCount > 0" class="counts" :title="countsTitle">
				{{ sentCount.toLocaleString() }} sent ·
				<span :class="{ lost: lostCount > 0 }">{{ lostCount.toLocaleString() }} lost</span>
			</span>
		</span>

		<span ref="zoom" class="item" :class="{ gone: hidden.zoom }">
			<button class="btn icon" @click="$emit('zoomOut')" :disabled="!canZoomOut" title="Zoom out (−, mouse wheel)">−</button>
			<span class="zoom-label" :title="zoomTitle">{{ spanLabel }}</span>
			<button class="btn icon" @click="$emit('zoomIn')" :disabled="!canZoomIn" title="Zoom in (+, mouse wheel)">+</button>
			<button class="btn" @click="$emit('fitAll')" title="Show everything (F)">Fit</button>
		</span>

		<span ref="live" class="item" :class="{ gone: hidden.live }">
			<button v-if="showLive" class="btn live-btn" :class="liveClass" @click="$emit('goLive')" :title="liveTitle">
				<span class="live-dot"></span>{{ view.live ? 'Live' : 'Go live' }}
			</button>
			<button v-else class="btn" @click="$emit('goLive')" title="Jump to the end of the data (End)">End ⇥</button>
		</span>

		<span class="spacer"></span>

		<span ref="layout" class="item" :class="{ gone: hidden.layout }">
			<button class="btn" @click="$emit('showHistory')" title="Open a saved session in this pane">History</button>
			<template v-if="canSplit">
				<button class="btn icon" @click="$emit('splitRight')" title="Split: add a pane to the right">◫</button>
				<button class="btn icon" @click="$emit('splitDown')" title="Split: add a pane below">⊟</button>
			</template>
			<button v-if="canClose" class="btn icon" @click="$emit('close')" title="Close this pane">✕</button>
		</span>

		<button v-if="anyHidden" ref="menuBtn" class="btn icon menu-btn" :class="{ open: menuOpen, flash: hidden.live && showLive && !view.live && view.blink }"
			@click="toggleMenu" :title="menuOpen ? 'Close the menu' : 'More: ' + hiddenSummary" aria-haspopup="menu" :aria-expanded="menuOpen">☰</button>

		<Teleport to="body">
			<div v-if="menuOpen" ref="menu" class="tb-menu" role="menu" :style="menuStyle">
				<div v-if="hidden.status || hidden.counts" class="m-info">
					<span v-if="hidden.status" class="status-text" :class="statusClass" :title="statusTitle">{{ status }}</span>
					<span v-if="hidden.counts && sentCount > 0" class="counts" :title="countsTitle">
						{{ sentCount.toLocaleString() }} sent ·
						<span :class="{ lost: lostCount > 0 }">{{ lostCount.toLocaleString() }} lost</span>
					</span>
				</div>
				<div v-if="hidden.live || hidden.zoom" class="m-row">
					<template v-if="hidden.live">
						<button v-if="showLive" class="btn live-btn" :class="liveClass" @click="act('goLive')" :title="liveTitle">
							<span class="live-dot"></span>{{ view.live ? 'Live' : 'Go live' }}
						</button>
						<button v-else class="btn" @click="act('goLive')" title="Jump to the end of the data (End)">End ⇥</button>
					</template>
					<template v-if="hidden.zoom">
						<span class="m-zoom">
							<button class="btn icon" @click="$emit('zoomOut')" :disabled="!canZoomOut" title="Zoom out (−, mouse wheel)">−</button>
							<span class="zoom-label" :title="zoomTitle">{{ spanLabel }}</span>
							<button class="btn icon" @click="$emit('zoomIn')" :disabled="!canZoomIn" title="Zoom in (+, mouse wheel)">+</button>
						</span>
						<button class="btn" @click="$emit('fitAll')" title="Show everything (F)">Fit</button>
					</template>
				</div>
				<template v-if="hidden.edit">
					<div class="m-sep"></div>
					<button class="m-item" role="menuitem" @click="act('editConfig')" :disabled="!selectedConfigGuid"><span class="m-ico">✎</span>Edit configuration</button>
					<button class="m-item" role="menuitem" @click="act('newConfig')"><span class="m-ico">＋</span>New configuration</button>
				</template>
				<template v-if="hidden.layout">
					<div class="m-sep"></div>
					<button class="m-item" role="menuitem" @click="act('showHistory')"><span class="m-ico">⟲</span>History…</button>
					<template v-if="canSplit">
						<button class="m-item" role="menuitem" @click="act('splitRight')"><span class="m-ico">◫</span>Split: add a pane to the right</button>
						<button class="m-item" role="menuitem" @click="act('splitDown')"><span class="m-ico">⊟</span>Split: add a pane below</button>
					</template>
					<button v-if="canClose" class="m-item" role="menuitem" @click="act('close')"><span class="m-ico">✕</span>Close this pane</button>
				</template>
			</div>
		</Teleport>
	</div>
</template>

<script>
import { formatSpan } from '@/library/format';
import { ZOOM_LEVELS } from '@/library/GraphRenderer';

/** Horizontal padding (CSS px) of the toolbar, each side. */
const PAD = 8;
/** Space (CSS px) between the toolbar's items. */
const GAP = 6;
/** Width (CSS px) of the menu button. */
const MENU_W = 30;
/** The select keeps at least this width (CSS px) before anything else gives way, and never shrinks below SELECT_MIN. */
const SELECT_COMFORT = 120;
const SELECT_MIN = 48;
/** The select's arrow, padding and border (CSS px), beside its text (an empty select is 34 px wide in Chrome). */
const SELECT_CHROME = 36;
const SELECT_MAX = 320;
/**
 * What gives way, in order, when the toolbar is too narrow: each item moves into the menu (the run button instead
 * drops its label).  Narrowest, the toolbar is the select, the run button and the menu button (LayoutView's MIN_PANE_W).
 */
const SHED_ORDER = ['counts', 'layout', 'edit', 'status', 'zoom', 'runLabel', 'live'];
const MENU_ITEMS = ['counts', 'layout', 'edit', 'status', 'zoom', 'live'];

/**
 * The controls of one pane: which configuration it shows, run control, zoom, and the pane's own layout buttons, on one
 * line of any width.  What does not fit moves into a menu.
 */
export default {
	name: 'ToolBar',
	props: {
		configurations: { type: Array, default: () => [] },
		/** guid -> run status of every configuration (to mark the running ones in the list). */
		statuses: { type: Object, default: () => ({}) },
		selectedConfigGuid: { type: String, default: null },
		isRunning: Boolean,
		starting: Boolean,
		status: { type: String, default: 'Idle' },
		sentCount: { type: Number, default: 0 },
		lostCount: { type: Number, default: 0 },
		connected: Boolean,
		viewingHistory: Boolean,
		canClose: Boolean,
		/** False on a page that shows one graph (no layout of panes to split). */
		canSplit: { type: Boolean, default: true },
		view: { type: Object, default: () => ({ live: true, msPerCol: 500, widthPx: 1000, dpr: 1, startMs: 0, endMs: 0 }) },
	},
	emits: ['selectConfig', 'editConfig', 'newConfig', 'start', 'stop', 'zoomIn', 'zoomOut', 'fitAll', 'goLive', 'showHistory', 'splitRight', 'splitDown', 'close'],
	data()
	{
		return {
			hidden: { counts: false, layout: false, edit: false, status: false, zoom: false, live: false },
			compactRun: false,
			selectWidth: SELECT_COMFORT,
			menuOpen: false,
			menuStyle: {},
		};
	},
	computed: {
		canZoomIn() { return this.view.msPerCol > ZOOM_LEVELS[0]; },
		canZoomOut() { return this.view.msPerCol < ZOOM_LEVELS[ZOOM_LEVELS.length - 1]; },
		spanLabel()
		{
			return formatSpan(this.view.endMs - this.view.startMs);
		},
		zoomTitle()
		{
			const perCssPx = this.view.msPerCol * (this.view.dpr || 1);
			return `Visible span. Each pixel is ${formatSpan(perCssPx)}.`;
		},
		paused() { return this.isRunning && this.status === 'Paused'; },
		statusClass() { return { active: this.isRunning, paused: this.paused }; },
		statusTitle() { return this.paused ? 'Running, but sending no pings: the ping rate is 0. Edit the configuration to raise it.' : null; },
		countsTitle() { return `${this.sentCount} pings sent, ${this.lostCount} lost`; },
		showLive() { return this.isRunning && !this.viewingHistory; },
		liveClass() { return { on: this.view.live, flash: !this.view.live && this.view.blink }; },
		liveTitle() { return this.view.live ? 'Showing the latest data' : 'Jump to the latest data (End)'; },
		selectedLabel()
		{
			const cfg = this.configurations.find(c => c.guid === this.selectedConfigGuid);
			if (!cfg) return 'Select a configuration…';
			return (this.isConfigRunning(cfg.guid) ? '● ' : '') + cfg.displayName;
		},
		anyHidden() { return MENU_ITEMS.some(k => this.hidden[k]); },
		hiddenSummary()
		{
			const names = { status: 'status', counts: 'ping counts', zoom: 'zoom', live: 'live', edit: 'edit configuration', layout: 'history, split, close' };
			return MENU_ITEMS.filter(k => this.hidden[k] && (k !== 'counts' || this.sentCount > 0)).map(k => names[k]).join(', ');
		},
	},
	watch: {
		anyHidden(v) { if (!v) this.closeMenu(); },
	},
	mounted()
	{
		this.resizeObserver = new ResizeObserver(() => this.fit());
		for (const r of ['bar', 'selectText', 'edit', 'status', 'counts', 'zoom', 'live', 'layout'])
			this.resizeObserver.observe(this.$refs[r]);
		this.observeRunLabel();
		this.fit();
	},
	updated()
	{
		// The run button is re-created when it switches between Start and Stop.
		this.observeRunLabel();
	},
	beforeUnmount()
	{
		this.resizeObserver?.disconnect();
		this.closeMenu();
	},
	methods: {
		isConfigRunning(guid) { const s = this.statuses[guid]; return !!(s && s.isRunning); },

		observeRunLabel()
		{
			const el = this.$refs.runLabel;
			if (el && el !== this.observedRunLabel)
			{
				if (this.observedRunLabel) this.resizeObserver.unobserve(this.observedRunLabel);
				this.resizeObserver.observe(el);
				this.observedRunLabel = el;
			}
		},

		/**
		 * Chooses what stays on the toolbar.  Items that went into the menu stay in the toolbar too, laid out out of the
		 * flow and invisible, so that their widths can still be measured.
		 */
		fit()
		{
			const r = this.$refs;
			if (!r.bar) return;
			// Exact (fractional) widths: offsetWidth rounds, and the rounding adds up.
			const wid = (el) => (el ? el.getBoundingClientRect().width : 0);
			const avail = wid(r.bar) - 2 * PAD;
			const runW = wid(r.run), labelW = wid(r.runLabel);
			const runFull = runW + (this.compactRun ? labelW : 0);
			const runCompact = runW - (this.compactRun ? 0 : labelW);
			const widths = {
				edit: wid(r.edit),
				status: wid(r.status),
				counts: wid(r.counts),
				zoom: wid(r.zoom),
				live: wid(r.live),
				layout: wid(r.layout),
			};
			const selectWant = Math.min(SELECT_MAX, Math.ceil(wid(r.selectText)) + SELECT_CHROME);
			const selectComfort = Math.min(selectWant, SELECT_COMFORT);

			let shed = 0, used = 0;
			for (; shed <= SHED_ORDER.length; shed++)
			{
				const gone = SHED_ORDER.slice(0, shed);
				const parts = [selectComfort, gone.includes('runLabel') ? runCompact : runFull];
				for (const k of MENU_ITEMS)
					if (!gone.includes(k) && widths[k] > 0) parts.push(widths[k]);
				if (MENU_ITEMS.some(k => gone.includes(k))) parts.push(MENU_W);
				used = parts.reduce((a, b) => a + b, 0) + GAP * (parts.length - 1);
				if (used <= avail) break;
			}
			shed = Math.min(shed, SHED_ORDER.length);
			const gone = SHED_ORDER.slice(0, shed);
			for (const k of MENU_ITEMS)
				if (this.hidden[k] !== gone.includes(k)) this.hidden[k] = gone.includes(k);
			this.compactRun = gone.includes('runLabel');
			this.selectWidth = Math.max(SELECT_MIN, Math.floor(Math.min(selectWant, selectComfort + avail - used)));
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
			// Placed once it has a width, then focused once that has rendered (an invisible element cannot take focus).
			this.$nextTick(() =>
			{
				this.placeMenu();
				this.$nextTick(() => this.$refs.menu?.querySelector('button:not(:disabled)')?.focus({ preventScroll: true }));
			});
			document.addEventListener('pointerdown', this.onOutsidePointer, true);
			document.addEventListener('keydown', this.onMenuKey, true);
			window.addEventListener('resize', this.onWindowResize);
		},
		closeMenu(refocus = false)
		{
			if (!this.menuOpen) return;
			this.menuOpen = false;
			document.removeEventListener('pointerdown', this.onOutsidePointer, true);
			document.removeEventListener('keydown', this.onMenuKey, true);
			window.removeEventListener('resize', this.onWindowResize);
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
		onOutsidePointer(e)
		{
			const t = e.target;
			if (this.$refs.menu?.contains(t) || this.$refs.menuBtn?.contains(t)) return;
			this.closeMenu();
		},
		onMenuKey(e)
		{
			if (e.key !== 'Escape') return;
			e.stopPropagation();
			e.preventDefault();
			this.closeMenu(true);
		},
		onWindowResize() { this.closeMenu(); },
		/** A menu command: does it and closes the menu. */
		act(event)
		{
			this.closeMenu();
			this.$emit(event);
		},
	},
};
</script>

<style scoped>
.toolbar {
	position: relative;
	display: flex;
	align-items: center;
	gap: 6px; /* GAP */
	height: 32px; /* LayoutView's MIN_PANE_H */
	padding: 0 8px; /* PAD */
	background: #17171f;
	border-bottom: 1px solid #2c2c3a;
	flex-shrink: 0;
	flex-wrap: nowrap;
	overflow: hidden;
	font-size: 13px;
	white-space: nowrap;
}
.item { display: flex; align-items: center; gap: 4px; flex-shrink: 0; }
.item:empty { display: none; }
/* Moved into the menu: kept out of the flow and invisible, but still measured. */
.gone {
	position: absolute;
	left: 0;
	top: 0;
	width: max-content;
	visibility: hidden;
	pointer-events: none;
}
.measure {
	position: absolute;
	left: 0;
	top: 0;
	visibility: hidden;
	pointer-events: none;
	font-size: 13px;
	white-space: pre;
}
.spacer { flex: 1; min-width: 0; margin-right: -6px; /* takes up no gap of its own */ }
.config-select {
	flex-shrink: 0;
	min-width: 0;
	background: #23232f;
	color: #e6e6e6;
	border: 1px solid #3c3c4c;
	border-radius: 3px;
	padding: 4px 6px;
	font-family: inherit; /* the same as .measure */
	font-size: 13px;
	text-overflow: ellipsis;
}
.btn {
	background: #2a2a38;
	color: #e0e0e0;
	border: 1px solid #44445a;
	border-radius: 3px;
	padding: 4px 10px;
	cursor: pointer;
	font-size: 13px;
	line-height: 16px;
	white-space: nowrap;
	position: relative;
}
.btn:hover:not(:disabled) { background: #383850; }
.btn:disabled { opacity: 0.45; cursor: default; }
.btn.icon { padding: 4px 7px; min-width: 28px; }
.start, .stop { min-width: 30px; padding: 4px 8px; }
.run-label { padding-left: 5px; }
.start { background: #24481c; border-color: #3a7030; }
.start:hover:not(:disabled) { background: #2f5e25; }
.stop { background: #5e1d1d; border-color: #8a2e2e; }
.stop:hover:not(:disabled) { background: #742626; }
.menu-btn { flex-shrink: 0; width: 30px; /* MENU_W */ padding: 4px 0; }
.menu-btn.open { background: #383850; border-color: #5a5a78; }
.menu-btn.flash { background: #d07a10; border-color: #ffc36b; color: #fff; }
.status-text { color: #8a8a96; }
.status-text.active { color: #8fe38f; }
.status-text.paused { color: #e3c46f; }
.counts { color: #9a9aa6; font-size: 12px; }
.counts .lost { color: #ff8a8a; }
.zoom-label {
	min-width: 64px;
	text-align: center;
	color: #cfd2ff;
	font-variant-numeric: tabular-nums;
}
.live-dot { display: inline-block; width: 8px; height: 8px; margin-right: 6px; border-radius: 50%; background: #666; vertical-align: 0; }
.live-btn.on { border-color: #4a7cc4; color: #cfe4ff; }
.live-btn.on .live-dot { background: #e8f3ff; box-shadow: 0 0 6px #9ccaff; }
/* Paused: flashes once a second (GraphView toggles view.blink). */
.live-btn:not(.on) { border-color: #a86410; color: #ffd9a0; }
.live-btn:not(.on) .live-dot { background: #ffc36b; }
.live-btn.flash { background: #d07a10; border-color: #ffc36b; color: #fff; }
.live-btn.flash .live-dot { background: #fff; }

/* ----- The menu of what did not fit (teleported to the body, so a short pane cannot clip it) ----- */
.tb-menu {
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
.m-info {
	display: flex;
	flex-wrap: wrap;
	align-items: baseline;
	gap: 4px 10px;
	padding: 6px 12px;
}
.m-row {
	display: flex;
	flex-wrap: wrap;
	align-items: center;
	gap: 6px;
	padding: 5px 10px;
}
.m-zoom { display: flex; align-items: center; gap: 4px; }
.m-sep { height: 1px; margin: 4px 0; background: #2e2e3e; }
.m-item {
	display: flex;
	align-items: center;
	width: 100%;
	padding: 6px 14px 6px 10px;
	background: none;
	border: none;
	color: #e0e0e0;
	font-size: 13px;
	text-align: left;
	cursor: pointer;
	white-space: nowrap;
}
.m-item:hover:not(:disabled), .m-item:focus-visible { background: #2c2c40; outline: none; }
.m-item:disabled { opacity: 0.45; cursor: default; }
.m-ico { display: inline-block; width: 22px; text-align: center; margin-right: 6px; color: #b8bcd8; }
</style>
