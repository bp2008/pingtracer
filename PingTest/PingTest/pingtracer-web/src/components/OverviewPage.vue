<template>
	<div class="overview">
		<div class="bar">
			<label class="cell" title="How much time each column of every waterfall covers">
				Each column
				<select :value="msPerCell" @change="setCell(+$event.target.value)">
					<option v-for="ms in cellChoices" :key="ms" :value="ms">{{ spanText(ms) }}</option>
				</select>
			</label>
			<span v-if="shownSpan" class="span">Waterfalls show the last {{ shownSpan }}; newest at the right</span>
			<span class="spacer"></span>
			<button class="btn" @click="newConfig" title="Create a configuration">＋ New configuration</button>
		</div>

		<div class="scroll">
			<div v-if="!store.connected && store.configurations.length === 0" class="empty">
				<div class="empty-title">Connecting to PingTracer…</div>
				<div class="empty-text">The PingTracer application must be running on this computer.</div>
			</div>
			<div v-else-if="store.configurationsLoaded && store.configurations.length === 0" class="empty">
				<div class="empty-title">Welcome to PingTracer</div>
				<div class="empty-text">Create a configuration to choose which host to monitor.</div>
				<button class="btn primary" @click="newConfig">New configuration</button>
			</div>

			<template v-else>
				<div v-if="running.length === 0 && store.configurationsLoaded" class="note">Nothing is running. Start a configuration below.</div>
				<div class="grid">
					<WaterfallCard v-for="c in running" :key="c.guid" :config="c" :status="store.statusOf(c.guid)" @open="open(c.guid)" />
				</div>

				<template v-if="stopped.length > 0">
					<h4 class="section">Not running</h4>
					<div class="stopped">
						<div v-for="c in stopped" :key="c.guid" class="idle" role="link" tabindex="0" title="Open the graph"
							@click="open(c.guid)" @keydown.enter="open(c.guid)">
							<span class="idle-name">{{ c.displayName }}</span>
							<span v-if="store.statusOf(c.guid).starting" class="idle-status">Starting…</span>
							<button v-else class="btn start" :disabled="!store.connected" title="Start monitoring" @click.stop="store.start(c.guid)">▶ Start</button>
						</div>
					</div>
				</template>
			</template>
		</div>

		<ConfigEditor v-if="showEditor" :config="null" @save="onSave" @close="showEditor = false" />
	</div>
</template>

<script>
import WaterfallCard from '@/components/WaterfallCard.vue';
import ConfigEditor from '@/components/ConfigEditor.vue';
import { usePingStore } from '@/stores/ping';
import { waterfalls, CELL_DURATIONS, DEFAULT_CELL_MS, CELL_CSS } from '@/library/Waterfall';
import { formatSpan } from '@/library/format';

const STORAGE_KEY = 'pingtracer.overview.msPerCell';

function storedCell()
{
	try
	{
		const v = Number(localStorage.getItem(STORAGE_KEY));
		return CELL_DURATIONS.includes(v) ? v : DEFAULT_CELL_MS;
	}
	catch { return DEFAULT_CELL_MS; }
}

/**
 * The homepage: every running configuration as a waterfall card, all on one time scale, and the configurations that
 * are not running below them.  Clicking a card opens that configuration's full graph.
 */
export default {
	name: 'OverviewPage',
	components: { WaterfallCard, ConfigEditor },
	emits: ['open'],
	setup()
	{
		return { store: usePingStore() };
	},
	data()
	{
		return { msPerCell: storedCell(), showEditor: false, columns: 0 };
	},
	computed: {
		cellChoices() { return CELL_DURATIONS; },
		running() { return this.store.configurations.filter(c => this.store.statusOf(c.guid).isRunning); },
		stopped() { return this.store.configurations.filter(c => !this.store.statusOf(c.guid).isRunning); },
		shownSpan() { return this.columns > 0 ? formatSpan(this.columns * this.msPerCell) : ''; },
	},
	watch: {
		running() { this.$nextTick(() => this.measureGrid()); },
	},
	mounted()
	{
		waterfalls.setMsPerCol(this.msPerCell);
		this.resizeObserver = new ResizeObserver(() => this.measureGrid());
		this.resizeObserver.observe(this.$el);
		this.measureGrid();
	},
	beforeUnmount()
	{
		this.resizeObserver?.disconnect();
	},
	methods: {
		spanText(ms) { return formatSpan(ms); },
		setCell(ms)
		{
			this.msPerCell = ms;
			waterfalls.setMsPerCol(ms);
			try { localStorage.setItem(STORAGE_KEY, String(ms)); } catch { /* storage unavailable */ }
		},
		/** Counts the columns of a waterfall (the cards of the grid are all the same width). */
		measureGrid()
		{
			const el = this.$el?.querySelector('.wf');
			const dpr = window.devicePixelRatio || 1;
			this.columns = el ? Math.floor(Math.round(el.clientWidth * dpr) / Math.max(1, Math.round(CELL_CSS * dpr))) : 0;
		},
		open(guid) { this.$emit('open', guid); },
		newConfig() { this.showEditor = true; },
		async onSave(config)
		{
			this.showEditor = false;
			await this.store.saveConfig(config);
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
@media (max-width: 560px) {
	.span { display: none; }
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
}
.idle:hover { border-color: #3d4a6a; }
.idle:focus-visible { border-color: #5a7ac0; }
.idle-name { flex: 1; min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; color: #b4b6c6; }
.idle-status { color: #7c7c8c; font-size: 12px; }

.empty { text-align: center; margin: 15vh auto 0; max-width: 420px; }
.empty-title { font-size: 18px; color: #c8c8d4; margin-bottom: 8px; }
.empty-text { color: #7c7c8c; margin-bottom: 14px; line-height: 1.5; }
</style>
