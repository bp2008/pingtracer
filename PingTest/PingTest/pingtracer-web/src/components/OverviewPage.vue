<template>
	<div class="overview">
		<div class="bar">
			<template v-if="!reordering">
				<label class="cell" title="How much time the columns of every waterfall cover">
					<span class="lbl">Time scale</span>
					<select :value="scale.id" @change="setScale($event.target.value)">
						<optgroup label="Each column">
							<option v-for="s in linearScales" :key="s.id" :value="s.id">{{ scaleLabel(s) }}</option>
						</optgroup>
						<optgroup label="Stepped: older columns cover more time">
							<option v-for="s in steppedScales" :key="s.id" :value="s.id">{{ scaleLabel(s) }}</option>
						</optgroup>
					</select>
				</label>
				<span v-if="shownSpan" class="span">{{ shownSpan }}</span>
				<span class="spacer"></span>
				<button class="btn" :disabled="store.configurations.length < 2" title="Change the order of the configurations" @click="startReorder">⇅<span class="lbl"> Reorder</span></button>
				<button class="btn" @click="newConfig" title="Create a configuration">＋<span class="lbl"> New configuration</span></button>
			</template>
			<template v-else>
				<span class="bar-title">Reorder configurations</span>
				<span class="spacer"></span>
				<button class="btn done" @click="reordering = false">Done</button>
			</template>
		</div>

		<div ref="scroll" class="scroll" @scroll.passive="tip = null">
			<div v-if="!store.connected && store.configurations.length === 0" class="empty">
				<div class="empty-title">Connecting to PingTracer…</div>
				<div class="empty-text">The PingTracer application must be running on this computer.</div>
			</div>
			<div v-else-if="store.configurationsLoaded && store.configurations.length === 0" class="empty">
				<div class="empty-title">Welcome to PingTracer</div>
				<div class="empty-text">Create a configuration to choose which host to monitor.</div>
				<button class="btn primary" @click="newConfig">New configuration</button>
			</div>

			<ReorderList v-else-if="reordering" :configurations="store.configurations" :statusOf="store.statusOf" :scroller="scroller"
				@reorder="store.setConfigurationOrder($event)" />

			<template v-else>
				<div v-if="running.length === 0 && store.configurationsLoaded" class="note">Nothing is running. Start a configuration below.</div>
				<div class="grid">
					<WaterfallCard v-for="c in running" :key="c.guid" :config="c" :status="store.statusOf(c.guid)" @open="open(c.guid)"
						@menu="openMenu(c.guid, $event)" @nameEnter="showTip(c.guid, $event)" @nameLeave="tip = null" />
				</div>

				<template v-if="stopped.length > 0">
					<h4 class="section">Not running</h4>
					<div class="stopped">
						<div v-for="c in stopped" :key="c.guid" class="idle" role="link" tabindex="0"
							@click="onIdleClick(c.guid)" @keydown.enter="open(c.guid)" v-on="gestureFor(c.guid).handlers">
							<span class="idle-name" @pointerenter="onIdleNameEnter(c.guid, $event)" @pointerleave="tip = null">{{ c.displayName }}</span>
							<span v-if="store.statusOf(c.guid).starting" class="idle-status">Starting…</span>
							<button v-else class="btn start" :disabled="!store.connected" title="Start monitoring" @click.stop="store.start(c.guid)">▶ Start</button>
						</div>
					</div>
				</template>
			</template>
		</div>

		<ConfigTip v-if="tipConfig" :config="tipConfig" :anchor="tip.rect" />
		<ConfigMenu v-if="menuConfig" :config="menuConfig" :status="store.statusOf(menu.guid)" :connected="store.connected" :x="menu.x" :y="menu.y"
			@open="open(menu.guid)" @start="store.start(menu.guid)" @stop="store.stop(menu.guid)" @edit="editConfig(menu.guid)"
			@reorder="startReorder" @close="menu = null" />
		<ConfigEditor v-if="showEditor" :config="editing" @save="onSave" @delete="onDelete" @close="showEditor = false" />
	</div>
</template>

<script>
import WaterfallCard from '@/components/WaterfallCard.vue';
import ConfigEditor from '@/components/ConfigEditor.vue';
import ConfigMenu from '@/components/ConfigMenu.vue';
import ConfigTip from '@/components/ConfigTip.vue';
import ReorderList from '@/components/ReorderList.vue';
import { usePingStore } from '@/stores/ping';
import { waterfalls, SCALES, scaleById, scaleSpanMs, CELL_CSS } from '@/library/Waterfall';
import { formatSpan } from '@/library/format';
import { menuGesture } from '@/library/menuGesture';

/** The chosen time scale's id (for a single column duration, its milliseconds, as stored before stepped scales). */
const STORAGE_KEY = 'pingtracer.overview.msPerCell';

function storedScale()
{
	try { return scaleById(localStorage.getItem(STORAGE_KEY)); }
	catch { return scaleById(null); }
}

/**
 * The homepage: every running configuration as a waterfall card, all on one time scale, and the configurations that
 * are not running below them.  Clicking a card opens that configuration's full graph; right-click or a long press opens
 * its menu.  "Reorder" lists every configuration in one list to put them in order.
 */
export default {
	name: 'OverviewPage',
	components: { WaterfallCard, ConfigEditor, ConfigMenu, ConfigTip, ReorderList },
	emits: ['open'],
	setup()
	{
		return { store: usePingStore() };
	},
	data()
	{
		return {
			scale: storedScale(),
			showEditor: false,
			/** The configuration being edited (a copy), or null for a new one. */
			editing: null,
			columns: 0,
			reordering: false,
			/** The open context menu: { guid, x, y }. */
			menu: null,
			/** The configuration summary shown: { guid, rect }. */
			tip: null,
		};
	},
	computed: {
		linearScales() { return SCALES.filter(s => s.levels.length === 1); },
		steppedScales() { return SCALES.filter(s => s.levels.length > 1); },
		running() { return this.store.configurations.filter(c => this.store.statusOf(c.guid).isRunning); },
		stopped() { return this.store.configurations.filter(c => !this.store.statusOf(c.guid).isRunning); },
		shownSpan()
		{
			if (this.columns <= 0) return '';
			const lv = this.scale.levels;
			const span = formatSpan(scaleSpanMs(lv, this.columns));
			if (lv.length === 1) return `Waterfalls show the last ${span}; newest at the right`;
			return `Waterfalls show about the last ${span}: columns of ${formatSpan(lv[0])} at the right, up to ${formatSpan(lv[lv.length - 1])} at the left`;
		},
		menuConfig() { return this.menu ? this.store.configOf(this.menu.guid) : null; },
		tipConfig() { return this.tip && !this.menu ? this.store.configOf(this.tip.guid) : null; },
	},
	watch: {
		running() { this.$nextTick(() => this.measureGrid()); },
		reordering(on)
		{
			this.menu = null;
			this.tip = null;
			if (!on) this.$nextTick(() => this.measureGrid());
		},
	},
	created()
	{
		this.gestures = new Map();
	},
	mounted()
	{
		waterfalls.setScale(this.scale.levels);
		this.resizeObserver = new ResizeObserver(() => this.measureGrid());
		this.resizeObserver.observe(this.$el);
		this.measureGrid();
	},
	beforeUnmount()
	{
		this.resizeObserver?.disconnect();
	},
	methods: {
		scaleLabel(s)
		{
			const lv = s.levels;
			return lv.length === 1 ? formatSpan(lv[0]) : `${formatSpan(lv[0])} → ${formatSpan(lv[lv.length - 1])}`;
		},
		setScale(id)
		{
			this.scale = scaleById(id);
			waterfalls.setScale(this.scale.levels);
			try { localStorage.setItem(STORAGE_KEY, this.scale.id); } catch { /* storage unavailable */ }
		},
		/** Counts the columns of a waterfall (the cards of the grid are all the same width). */
		measureGrid()
		{
			const el = this.$el?.querySelector('.wf');
			const dpr = window.devicePixelRatio || 1;
			this.columns = el ? Math.floor(Math.round(el.clientWidth * dpr) / Math.max(1, Math.round(CELL_CSS * dpr))) : 0;
		},
		scroller() { return this.$refs.scroll; },
		open(guid) { this.$emit('open', guid); },

		// ----- Menu and summary -----

		openMenu(guid, { x, y })
		{
			this.tip = null;
			this.menu = { guid, x, y };
		},
		/** The context-menu gesture of a configuration that is not running. */
		gestureFor(guid)
		{
			let g = this.gestures.get(guid);
			if (!g) this.gestures.set(guid, g = menuGesture((x, y) => this.openMenu(guid, { x, y })));
			return g;
		},
		onIdleClick(guid)
		{
			if (!this.gestureFor(guid).recentlyOpened()) this.open(guid);
		},
		showTip(guid, rect) { this.tip = { guid, rect }; },
		onIdleNameEnter(guid, e)
		{
			if (e.pointerType === 'mouse') this.showTip(guid, e.currentTarget.getBoundingClientRect());
		},
		startReorder()
		{
			this.reordering = true;
			this.$nextTick(() => { if (this.$refs.scroll) this.$refs.scroll.scrollTop = 0; });
		},

		// ----- Editing -----

		newConfig()
		{
			this.editing = null;
			this.showEditor = true;
		},
		editConfig(guid)
		{
			const c = this.store.configOf(guid);
			if (!c) return;
			this.editing = { ...c };
			this.showEditor = true;
		},
		async onSave(config)
		{
			this.showEditor = false;
			await this.store.saveConfig(config);
		},
		onDelete(guid)
		{
			this.showEditor = false;
			this.store.deleteConfig(guid);
		},
	},
};
</script>

<style scoped>
.overview {
	flex: 1;
	min-height: 0;
	display: flex;
	flex-direction: column;
	background: #0b0b10;
}

.bar {
	display: flex;
	align-items: center;
	gap: 14px;
	padding: 4px 10px;
	border-bottom: 1px solid #23232f;
	font-size: 12px;
	color: #a8acc0;
	flex-shrink: 0;
	min-height: 30px;
	white-space: nowrap;
	overflow: hidden;
}
.bar .spacer { flex: 1; }
.bar-title { color: #d4d6e4; font-weight: 600; }
.cell select {
	margin-left: 4px;
	background: #1e1e2a;
	color: #e0e0e8;
	border: 1px solid #3c3c50;
	border-radius: 3px;
	padding: 1px 4px;
	font-size: 12px;
}
.span { overflow: hidden; text-overflow: ellipsis; color: #80849a; }
@media (max-width: 640px) {
	.span { display: none; }
}
@media (max-width: 480px) {
	.bar { gap: 8px; }
	.bar .lbl { display: none; }
	.cell select { margin-left: 0; }
	.bar .btn { padding: 1px 10px; font-size: 14px; }
}

.btn {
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
.btn:hover:not(:disabled) { background: #33334a; }
.btn:disabled { opacity: 0.5; cursor: default; }
.btn.primary { background: #24481c; border-color: #3a7030; color: #e8ffe8; padding: 4px 16px; font-size: 13px; }
.btn.start { color: #9fe89f; }
.btn.done { background: #24481c; border-color: #3a7030; color: #e8ffe8; padding: 1px 16px; }
.btn.done:hover { background: #2e5a24; }

.scroll {
	flex: 1;
	min-height: 0;
	overflow-y: auto;
	padding: 10px;
}

.grid {
	display: grid;
	grid-template-columns: repeat(auto-fill, minmax(300px, 1fr));
	gap: 8px;
}
@media (max-width: 340px) {
	.grid { grid-template-columns: 1fr; }
}

.note { color: #7c7c8c; margin: 4px 2px 10px; }

.section {
	margin: 18px 2px 8px;
	font-size: 12px;
	font-weight: 600;
	color: #8a8ea4;
	text-transform: uppercase;
	letter-spacing: 0.04em;
}
.stopped {
	display: grid;
	grid-template-columns: repeat(auto-fill, minmax(220px, 1fr));
	gap: 6px;
}
.idle {
	display: flex;
	align-items: center;
	gap: 8px;
	padding: 4px 6px 4px 9px;
	background: #121219;
	border: 1px solid #22222e;
	border-radius: 4px;
	cursor: pointer;
	min-width: 0;
	outline: none;
	-webkit-touch-callout: none;
	-webkit-user-select: none;
	user-select: none;
}
.idle:hover { border-color: #3d4a6a; }
.idle:focus-visible { border-color: #5a7ac0; }
.idle-name { flex: 0 1 auto; margin-right: auto; min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; color: #b4b6c6; }
.idle-status { color: #7c7c8c; font-size: 12px; }

.empty { text-align: center; margin: 15vh auto 0; max-width: 420px; }
.empty-title { font-size: 18px; color: #c8c8d4; margin-bottom: 8px; }
.empty-text { color: #7c7c8c; margin-bottom: 14px; line-height: 1.5; }
</style>
