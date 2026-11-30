<template>
	<div class="toolbar">
		<div class="group">
			<select :value="selectedConfigGuid || ''" @change="$emit('selectConfig', $event.target.value)"
				:disabled="!connected" class="config-select" title="Configuration shown in this pane">
				<option value="" disabled>Select a configuration…</option>
				<option v-for="cfg in configurations" :key="cfg.guid" :value="cfg.guid">{{ isConfigRunning(cfg.guid) ? '● ' : '' }}{{ cfg.displayName }}</option>
			</select>
			<button class="btn icon" @click="$emit('editConfig')" :disabled="!selectedConfigGuid" title="Edit configuration">✎</button>
			<button class="btn icon" @click="$emit('newConfig')" title="New configuration">＋</button>
		</div>

		<div class="group">
			<button v-if="!isRunning" @click="$emit('start')" :disabled="!selectedConfigGuid || !connected || viewingHistory || starting"
				class="btn start" :title="viewingHistory ? 'Close the saved session first' : 'Start monitoring'">▶ Start</button>
			<button v-else @click="$emit('stop')" class="btn stop" title="Stop monitoring">■ Stop</button>
		</div>

		<div class="group status">
			<span class="status-text" :class="{ active: isRunning, paused: isRunning && status === 'Paused' }"
				:title="isRunning && status === 'Paused' ? 'Running, but sending no pings: the ping rate is 0. Edit the configuration to raise it.' : null">{{ status }}</span>
			<span v-if="sentCount > 0" class="counts" :title="`${sentCount} pings sent, ${lostCount} lost`">
				{{ sentCount.toLocaleString() }} sent ·
				<span :class="{ lost: lostCount > 0 }">{{ lostCount.toLocaleString() }} lost</span>
			</span>
		</div>

		<div class="group view-controls">
			<button class="btn icon" @click="$emit('zoomOut')" :disabled="view.msPerCol >= maxZoomMs" title="Zoom out (−, mouse wheel)">−</button>
			<span class="zoom-label" :title="zoomTitle">{{ spanLabel }}</span>
			<button class="btn icon" @click="$emit('zoomIn')" :disabled="view.msPerCol <= minZoomMs" title="Zoom in (+, mouse wheel)">+</button>
			<button class="btn" @click="$emit('fitAll')" title="Show everything (F)">Fit</button>
			<button v-if="isRunning && !viewingHistory" class="btn live-btn" :class="{ on: view.live, flash: !view.live && view.blink }" @click="$emit('goLive')"
				:title="view.live ? 'Showing the latest data' : 'Jump to the latest data (End)'">
				<span class="live-dot"></span>{{ view.live ? 'Live' : 'Go live' }}
			</button>
			<button v-else class="btn" @click="$emit('goLive')" title="Jump to the end of the data (End)">End ⇥</button>
		</div>

		<div class="group right">
			<button class="btn" @click="$emit('showHistory')" title="Open a saved session in this pane">History</button>
			<button class="btn icon" @click="$emit('splitRight')" title="Split: add a pane to the right">◫</button>
			<button class="btn icon" @click="$emit('splitDown')" title="Split: add a pane below">⊟</button>
			<button v-if="canClose" class="btn icon" @click="$emit('close')" title="Close this pane">✕</button>
		</div>
	</div>
</template>

<script>
import { formatSpan } from '@/library/format';
import { ZOOM_LEVELS } from '@/library/GraphRenderer';

/** The controls of one pane: which configuration it shows, run control, zoom, and the pane's own layout buttons. */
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
		view: { type: Object, default: () => ({ live: true, msPerCol: 500, widthPx: 1000, dpr: 1, startMs: 0, endMs: 0 }) },
	},
	emits: ['selectConfig', 'editConfig', 'newConfig', 'start', 'stop', 'zoomIn', 'zoomOut', 'fitAll', 'goLive', 'showHistory', 'splitRight', 'splitDown', 'close'],
	computed: {
		minZoomMs() { return ZOOM_LEVELS[0]; },
		maxZoomMs() { return ZOOM_LEVELS[ZOOM_LEVELS.length - 1]; },
		spanLabel()
		{
			return formatSpan(this.view.endMs - this.view.startMs);
		},
		zoomTitle()
		{
			const perCssPx = this.view.msPerCol * (this.view.dpr || 1);
			return `Visible span. Each pixel is ${formatSpan(perCssPx)}.`;
		},
	},
	methods: {
		isConfigRunning(guid) { const s = this.statuses[guid]; return !!(s && s.isRunning); },
	},
};
</script>

<style scoped>
.toolbar {
	display: flex;
	align-items: baseline;
	gap: 6px 10px;
	padding: 4px 8px;
	background: #17171f;
	border-bottom: 1px solid #2c2c3a;
	flex-shrink: 0;
	flex-wrap: wrap;
	font-size: 13px;
}
.group { display: flex; align-items: baseline; gap: 4px; }
.right { margin-left: auto; }
.config-select {
	background: #23232f;
	color: #e6e6e6;
	border: 1px solid #3c3c4c;
	border-radius: 3px;
	padding: 4px 6px;
	font-size: 13px;
	min-width: 140px;
	max-width: 320px;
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
.start { background: #24481c; border-color: #3a7030; }
.start:hover:not(:disabled) { background: #2f5e25; }
.stop { background: #5e1d1d; border-color: #8a2e2e; }
.stop:hover:not(:disabled) { background: #742626; }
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
</style>
