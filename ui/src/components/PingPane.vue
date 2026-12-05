<template>
	<div class="pane" :class="{ active: isActive && multiple && !layout.graphsOnly }" @pointerdown.capture="activate" @focusin="activate">
		<ToolBar v-if="!layout.graphsOnly" :configurations="store.configurations" :statuses="store.statuses" :selectedConfigGuid="pane.guid"
			:isRunning="status.isRunning" :starting="status.starting" :status="status.status" :sentCount="status.sent" :lostCount="status.lost"
			:connected="store.connected" :viewingHistory="viewingHistory" :canClose="multiple" :canSplit="!standalone" :view="view"
			@selectConfig="selectConfig" @start="store.start(pane.guid)" @stop="store.stop(pane.guid)"
			@editConfig="editCurrentConfig" @newConfig="newConfig"
			@zoomIn="graph('zoomIn')" @zoomOut="graph('zoomOut')" @fitAll="graph('fitAll')" @goLive="graph('goLive')"
			@showHistory="showHistory = true" @splitRight="split('row')" @splitDown="split('column')" @close="layout.close(pane.id)" />

		<div v-if="viewingHistory" class="banner">
			Viewing saved session <strong>{{ historyTitle }}</strong>
			<button class="banner-btn" @click="closeHistory">Close</button>
		</div>

		<div class="main">
			<GraphView v-if="channel" :key="channel" ref="graph" :channel="channel" :config="configForGraphs" :historyMode="viewingHistory"
				:highlightSession="listHoverSession" @viewChanged="v => view = v" @hoverSession="id => graphHoverSession = id" />
			<div v-if="placeholder" class="placeholder">
				<div class="placeholder-box">
					<div class="placeholder-title">{{ placeholder.title }}</div>
					<div v-if="placeholder.text" class="placeholder-text">{{ placeholder.text }}</div>
					<button v-if="placeholder.action" class="placeholder-btn" @click="placeholder.action.fn">{{ placeholder.action.label }}</button>
				</div>
			</div>
		</div>
		<ProcessFlows v-if="config && config.processName && !viewingHistory" :config="config" :isRunning="status.isRunning"
			:graphHoverSession="graphHoverSession" @hoverSession="id => listHoverSession = id" />

		<ConfigEditor v-if="showConfigEditor" :config="editingConfig" @save="onConfigSave" @delete="onConfigDelete"
			@close="onConfigClose" @preview="onConfigPreview" />
		<HistoryDialog v-if="showHistory" :history="store.history" :isRunning="false"
			:openFileName="pane.file" @close="showHistory = false" @refresh="store.listHistory" @open="openHistory" />
	</div>
</template>

<script>
import ToolBar from '@/components/ToolBar.vue';
import GraphView from '@/components/GraphView.vue';
import ConfigEditor from '@/components/ConfigEditor.vue';
import HistoryDialog from '@/components/HistoryDialog.vue';
import ProcessFlows from '@/components/ProcessFlows.vue';
import { usePingStore } from '@/stores/ping';
import { useLayoutStore } from '@/stores/layout';
import { formatDateTime } from '@/library/format';

/**
 * One pane of the layout: a configuration's graphs (or a saved session's) with their own toolbar.  Several panes can
 * be on the page at once; they share the WebSocket and, when they show the same channel, its data cache.
 */
export default {
	name: 'PingPane',
	components: { ToolBar, GraphView, ConfigEditor, HistoryDialog, ProcessFlows },
	props: {
		/** The layout node: { id, guid, file } (see stores/layout.js), or the page's own when standalone. */
		pane: { type: Object, required: true },
		/**
		 * True when the pane is a page of its own (one configuration's graph, opened from the overview) rather than part of
		 * the layout of panes.  Then changes to what it shows are emitted for the page to make: `selectConfig` (guid) and
		 * `patch` ({ file }).
		 */
		standalone: Boolean,
	},
	emits: ['selectConfig', 'patch'],
	setup()
	{
		return { store: usePingStore(), layout: useLayoutStore() };
	},
	data()
	{
		return {
			showConfigEditor: false,
			showHistory: false,
			editingConfig: null,
			previewConfig: null,
			savedConfigBackup: null,
			/** The session whose rows the mouse is over in the graph, and the one whose host it is over in the list. */
			graphHoverSession: null,
			listHoverSession: null,
			view: { live: true, msPerCol: 500, widthPx: 1000, dpr: 1, startMs: 0, endMs: 60000 },
		};
	},
	computed: {
		channel()
		{
			if (this.pane.file) return 'file:' + this.pane.file;
			return this.pane.guid ? 'cfg:' + this.pane.guid : '';
		},
		viewingHistory() { return !!this.pane.file; },
		status() { return this.store.statusOf(this.pane.guid); },
		config() { return this.store.configOf(this.pane.guid); },
		sessions() { return this.store.sessionsOf(this.channel); },
		multiple() { return !this.standalone && this.layout.paneCount() > 1; },
		isActive() { return this.layout.activePaneId === this.pane.id; },
		historyTitle()
		{
			const s = this.sessions[0];
			if (!s) return this.pane.file || '';
			return `${s.displayName} — ${formatDateTime(s.startMs)}`;
		},
		configForGraphs() { return this.previewConfig || this.config; },
		placeholder()
		{
			const st = this.store;
			if (!st.connected)
				return { title: 'Connecting to PingTracer…', text: 'The PingTracer application must be running on this computer.' };
			if (this.sessions.length > 0)
				return null;
			const error = st.channelErrors[this.channel];
			if (error)
				return { title: 'Unable to show this', text: error, action: this.viewingHistory ? { label: 'Close', fn: this.closeHistory } : null };
			if (this.viewingHistory)
				return { title: 'Opening saved session…' };
			if (st.configurations.length === 0)
				return { title: 'Welcome to PingTracer', text: 'Create a configuration to choose which host to monitor.', action: { label: 'New configuration', fn: this.newConfig } };
			if (!this.pane.guid)
				return { title: 'Choose a configuration', text: 'Select a configuration from the list above.' };
			if (this.status.isRunning && this.config?.processName)
			{
				const f = st.processFlows[this.pane.guid];
				const name = this.config.processName;
				if (f && !f.running)
					return { title: `Waiting for ${name} to start`, text: 'Its connections are monitored as soon as it runs.' };
				return { title: `Waiting for ${name} to communicate`, text: 'Each remote host it uses is monitored as soon as it is found.' };
			}
			if (this.status.isRunning || this.status.starting)
				return { title: 'Starting…' };
			if (this.status.loading)
				return { title: 'Loading saved data…' };
			return { title: this.config ? this.config.displayName : 'Ready', text: 'Press Start to begin monitoring.', action: { label: '▶ Start', fn: () => st.start(this.pane.guid) } };
		},
	},
	watch: {
		channel: {
			immediate: true,
			handler(ch, old)
			{
				if (this.unsubscribe) this.unsubscribe();
				this.unsubscribe = ch ? this.store.subscribe(ch) : null;
				this.zoomDefaulted = false;
				// A saved session opens fitted to the screen.
				this.fitPending = ch.startsWith('file:');
				if (old !== undefined) this.closeEditors();
			},
		},
		sessions(list)
		{
			if (list.length === 0) return;
			if (this.fitPending)
			{
				this.fitPending = false;
				this.$nextTick(() => this.graph('fitAll'));
			}
			// Live view: the first sessions to appear (a run starting, or saved data loading) choose a zoom that suits their interval.
			else if (!this.viewingHistory && !this.zoomDefaulted)
			{
				const g = this.$refs.graph;
				if (g)
				{
					this.zoomDefaulted = true;
					g.setDefaultZoomForInterval(list[0].intervalMs);
				}
			}
		},
		'status.isRunning'(running)
		{
			if (running && !this.viewingHistory) this.graph('goLive');
		},
	},
	mounted()
	{
		this.layout.handlers.set(this.pane.id, { owner: this, onKeyDown: (e) => this.onKeyDown(e), dialogOpen: () => this.showConfigEditor || this.showHistory });
		if (this.standalone || !this.layout.activePaneId) this.activate();
	},
	beforeUnmount()
	{
		if (this.unsubscribe) this.unsubscribe();
		this.unsubscribe = null;
		if (this.layout.handlers.get(this.pane.id)?.owner === this) this.layout.handlers.delete(this.pane.id);
	},
	methods: {
		graph(method)
		{
			const g = this.$refs.graph;
			if (g && g[method]) g[method]();
		},
		activate()
		{
			if (this.layout.activePaneId !== this.pane.id) this.layout.activePaneId = this.pane.id;
			const g = this.$refs.graph;
			if (g) g.exposeDiagnostics();
		},
		onKeyDown(e)
		{
			if (this.showConfigEditor || this.showHistory) return;
			const g = this.$refs.graph;
			if (g) g.onKeyDown(e);
		},
		focusGraph() { this.$refs.graph?.focus(); },

		selectConfig(guid)
		{
			if (this.standalone) this.$emit('selectConfig', guid || null);
			else this.layout.setPane(this.pane.id, { file: null, guid: guid || null });
		},
		/** Changes what the pane shows: { file }. */
		patch(p)
		{
			if (this.standalone) this.$emit('patch', p);
			else this.layout.setPane(this.pane.id, p);
		},
		/** A new pane shows the first configuration no other pane shows, preferring running ones. */
		split(dir)
		{
			const shown = new Set(this.layout.panes().map(p => p.guid));
			const cfgs = this.store.configurations;
			const pick = cfgs.find(c => !shown.has(c.guid) && this.store.statusOf(c.guid).isRunning)
				|| cfgs.find(c => !shown.has(c.guid));
			this.layout.split(this.pane.id, dir, pick ? pick.guid : null);
		},

		openHistory(fileName)
		{
			this.patch({ file: fileName });
			this.showHistory = false;
		},
		closeHistory()
		{
			this.patch({ file: null });
		},

		closeEditors()
		{
			if (this.showConfigEditor) this.onConfigClose();
			this.showHistory = false;
		},
		editCurrentConfig()
		{
			if (!this.config) return;
			this.editingConfig = { ...this.config };
			this.savedConfigBackup = { ...this.config };
			this.showConfigEditor = true;
		},
		newConfig()
		{
			this.editingConfig = null;
			this.savedConfigBackup = null;
			this.showConfigEditor = true;
		},
		async onConfigSave(config)
		{
			const isNew = !config.guid;
			this.previewConfig = null;
			this.savedConfigBackup = null;
			this.showConfigEditor = false;
			const guid = await this.store.saveConfig(config);
			// A new configuration is shown in the pane it was made in.
			if (guid && isNew) this.selectConfig(guid);
		},
		onConfigClose()
		{
			const b = this.savedConfigBackup, p = this.previewConfig;
			if (b && p && this.status.isRunning && p.pingIntervalMs !== b.pingIntervalMs)
				this.store.setPingInterval(b.guid, b.pingIntervalMs);
			this.previewConfig = null;
			this.savedConfigBackup = null;
			this.showConfigEditor = false;
		},
		onConfigPreview(config)
		{
			// Only preview edits to the configuration whose graphs are on screen.
			if (!this.savedConfigBackup) return;
			this.previewConfig = config;
			const b = this.savedConfigBackup;
			if (this.status.isRunning && config.pingIntervalMs !== b.pingIntervalMs)
				this.store.setPingInterval(b.guid, config.pingIntervalMs);
		},
		onConfigDelete(guid)
		{
			this.store.deleteConfig(guid);
			this.previewConfig = null;
			this.showConfigEditor = false;
		},
	},
};
</script>

<style scoped>
.pane {
	display: flex;
	flex-direction: column;
	flex: 1;
	min-width: 0;
	min-height: 0;
	overflow: hidden;
	position: relative;
	outline: 1px solid transparent;
	outline-offset: -1px;
}
.pane.active { outline-color: #3d5f96; }
.pane.active :deep(.toolbar) { background: #1a1d2a; }

.banner {
	background: #1d2a3e;
	color: #cfe0ff;
	padding: 4px 12px;
	font-size: 12.5px;
	border-bottom: 1px solid #2c3e5a;
	display: flex;
	align-items: center;
	gap: 10px;
	flex-shrink: 0;
	min-width: 0;
	overflow: hidden;
	white-space: nowrap;
}

.banner-btn {
	background: #2a3d5c;
	color: #e6eeff;
	border: 1px solid #3f5a85;
	border-radius: 3px;
	padding: 1px 10px;
	cursor: pointer;
	font-size: 12px;
}

.main {
	flex: 1;
	min-height: 0;
	position: relative;
	display: flex;
}

.placeholder {
	position: absolute;
	inset: 0;
	display: flex;
	align-items: center;
	justify-content: center;
	background: #000;
	z-index: 5;
	padding: 12px;
}

.placeholder-box { text-align: center; max-width: 420px; }
.placeholder-title { font-size: 18px; color: #c8c8d4; margin-bottom: 8px; }
.placeholder-text { color: #7c7c8c; margin-bottom: 14px; line-height: 1.5; }
.placeholder-btn {
	background: #24481c;
	border: 1px solid #3a7030;
	color: #e8ffe8;
	padding: 6px 18px;
	border-radius: 3px;
	cursor: pointer;
	font-size: 13px;
}
.placeholder-btn:hover { background: #2f5e25; }
</style>
