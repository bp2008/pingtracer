<template>
	<div class="dlg-overlay" @mousedown.self="$emit('close')" @keydown.esc="$emit('close')" tabindex="-1" ref="root">
		<div class="dlg startup" role="dialog" aria-modal="true" aria-label="Startup">
			<div class="dlg-header">
				<h3>Open PingTracer when you sign in</h3>
				<button class="dlg-close" @click="$emit('close')">&times;</button>
			</div>
			<div class="dlg-body">
				<p class="intro">A startup shortcut opens a PingTracer window like this one each time you sign in: the same configurations,
					panes, position and size. For several windows, add a shortcut from each.</p>

				<h4>This window</h4>
				<div class="opts">
					<label class="check"><input type="checkbox" v-model="withLocation" /> Position and size</label>
					<label class="check"><input type="checkbox" v-model="graphsOnly" /> Graphs only</label>
					<!-- The overview names no configurations, so there is nothing to start. -->
					<label v-if="shown.length" class="check" :title="startTitle"><input type="checkbox" v-model="start" /> Start monitoring {{ shown.length === 1 ? 'its configuration' : 'its configurations' }}</label>
				</div>
				<div class="cmd-row">
					<textarea readonly rows="3" class="mono" :value="commandLine" @focus="$event.target.select()" title="The arguments that open a window like this one"></textarea>
					<button class="btn" :disabled="!commandLine" @click="copy">{{ copied ? 'Copied!' : 'Copy' }}</button>
				</div>
				<p class="help">{{ shownText }}</p>
				<div class="add-row">
					<span class="row-label">Shortcut name</span>
					<input type="text" v-model="name" :placeholder="defaultName" @keydown.enter="add" />
					<button class="btn primary" :disabled="busy || !line" @click="add">Add to startup</button>
				</div>

				<h4>Windows that open when you sign in</h4>
				<div v-if="list === null" class="muted">Reading the startup folder…</div>
				<div v-else-if="list.entries.length === 0" class="muted">None yet.</div>
				<div v-else class="entries">
					<div v-for="e in list.entries" :key="e.file" class="entry" :class="{ fresh: e.file === freshFile }">
						<div class="entry-head">
							<span class="entry-name">{{ e.name }}</span>
							<span class="spacer"></span>
							<button class="btn" :disabled="busy" @click="launch(e)" title="Open this window now, as signing in will">Open now</button>
							<button class="btn" :disabled="busy || !line" @click="replace(e)" title="Make this shortcut open a window like this one">Use this window</button>
							<button class="btn" :disabled="busy" @click="remove(e)" title="Move this shortcut to the Recycle Bin">Remove</button>
						</div>
						<div class="mono entry-args">{{ e.args || '(no arguments)' }}</div>
						<div v-if="!e.thisExe" class="other-exe">
							Opens another copy of PingTracer: <span class="mono">{{ e.exe }}</span>
							<button class="btn" :disabled="busy" @click="retarget(e)" title="Open this copy of PingTracer instead, with the same arguments">Use this copy</button>
						</div>
					</div>
				</div>
				<div class="row folder-row">
					<button class="btn" @click="openFolder">Open the startup folder</button>
					<span class="help">To monitor from the moment the computer starts, even before anyone signs in, install the background
						service (Settings, Web interface &amp; service).</span>
				</div>
				<div v-if="error" class="form-error" role="alert">{{ error }}</div>

				<details class="doc">
					<summary>Command line arguments</summary>
					<table>
						<tr><td class="mono">-h "name"</td><td>Show a configuration, found by display name or host. Each <span class="mono">-h</span> is a pane. A
							configuration that does not exist is created with that name as its host.</td></tr>
						<tr><td class="mono">-4, -6</td><td>After <span class="mono">-h</span>: prefer a configuration that uses IPv4 / IPv6 (and create it so).</td></tr>
						<tr><td class="mono">-t1, -t0</td><td>After <span class="mono">-h</span>: prefer a configuration that traces the route / does not.</td></tr>
						<tr><td class="mono">--panes col(1,2,3)</td><td>Arrange the panes: <span class="mono">col(…)</span> one above the other, <span class="mono">row(…)</span>
							side by side, nested as needed. Numbers are the <span class="mono">-h</span> panes in order (0: an empty pane), optionally with a
							share of the space: <span class="mono">row(1:70,col(2,3):30)</span>. Without it, panes are one above the other.</td></tr>
						<tr><td class="mono">-l x,y,w,h</td><td>The window's position and size on the screen, in pixels (width and height are optional).</td></tr>
						<tr><td class="mono">-s</td><td>Start monitoring the configurations shown.</td></tr>
						<tr><td class="mono">-m</td><td>Graphs only: no title bar, menus or toolbars.</td></tr>
						<tr><td class="mono">--data "folder"</td><td>Use this data folder instead of the usual one.</td></tr>
					</table>
					<p class="help">Shortcuts made for PingTracer 2 work too. Every PingTracer window uses the same configurations and data: the
						first one open monitors, and the others show its graphs. When it closes, another takes over.</p>
				</details>
			</div>
		</div>
	</div>
</template>

<script>
import { usePingStore } from '@/stores/ping';
import { useLayoutStore } from '@/stores/layout';
import { windowCommandLine, startupList, startupAdd, startupUpdate, startupRemove, startupLaunch, openStartupFolder } from '@/library/desktop';

/**
 * Startup shortcuts: this window's command line (what it shows, and where), shortcuts in the startup folder that open
 * windows like it when the user signs in, and the arguments' documentation.
 */
export default {
	name: 'StartupDialog',
	props: {
		/** The page shown: 'overview', 'config' (one configuration, `singleGuid`) or 'panes'. */
		view: { type: String, required: true },
		singleGuid: { type: String, default: null },
	},
	emits: ['close'],
	setup()
	{
		return { store: usePingStore(), layout: useLayoutStore() };
	},
	data()
	{
		return {
			withLocation: true,
			graphsOnly: this.layout.graphsOnly,
			start: false,
			name: '',
			/** { args, exe, workingDir } for the current choices. */
			line: null,
			list: null,
			busy: false,
			error: '',
			copied: false,
			/** The shortcut just added or changed, highlighted. */
			freshFile: '',
		};
	},
	computed: {
		/** What the window shows: { layout, guids } (see layout.describe), or nothing on the overview. */
		arrangement()
		{
			if (this.view === 'panes') return this.layout.describe();
			if (this.view === 'config' && this.singleGuid) return { layout: { pane: 1 }, guids: [this.singleGuid] };
			return { layout: null, guids: [] };
		},
		shown() { return this.arrangement.guids.map(g => this.store.configOf(g)).filter(Boolean); },
		spec()
		{
			const a = this.arrangement;
			const hosts = a.guids.map((g) =>
			{
				const c = this.store.configOf(g);
				return c ? { name: c.displayName || (c.hosts || []).join(', '), preferIPv4: !!c.preferIPv4, doTraceRoute: !!c.doTraceRoute } : { name: '' };
			});
			return { hosts, layout: a.layout, start: this.start && hosts.length > 0, graphsOnly: this.graphsOnly, location: this.withLocation };
		},
		commandLine() { return this.line ? this.line.args : ''; },
		startTitle()
		{
			return 'Adds -s: when the window opens, it starts monitoring what it shows, if that is not running already.\n'
				+ 'Without it, configurations that were running when PingTracer closed start again anyway; this also starts ones you had stopped.';
		},
		defaultName()
		{
			const names = this.shown.map(c => c.displayName);
			return names.length ? 'PingTracer - ' + names.join(', ') : 'PingTracer';
		},
		shownText()
		{
			const n = this.shown.length;
			if (this.view === 'overview')
				return 'This window shows the overview. To open configurations, open them in panes (Panes) or one graph, then come back here.';
			return n === 0 ? 'This window shows no configuration.' : n === 1 ? 'This window shows 1 configuration.' : `This window shows ${n} configurations in panes.`;
		},
	},
	watch: {
		spec: { deep: true, handler() { this.refreshLine(); } },
	},
	mounted()
	{
		this.$refs.root.focus();
		// Start monitoring at sign-in if everything shown is running now.
		this.start = this.shown.length > 0 && this.shown.every(c => this.store.statusOf(c.guid).isRunning);
		this.refreshLine();
		this.refreshList();
		// The window may be moved or resized while this is open.
		this.timer = setInterval(() => this.refreshLine(), 1000);
	},
	beforeUnmount()
	{
		clearInterval(this.timer);
	},
	methods: {
		async refreshLine()
		{
			try { this.line = await windowCommandLine(this.spec); }
			catch (err) { this.error = String(err); }
		},
		async refreshList()
		{
			try { this.list = await startupList(); }
			catch (err)
			{
				this.list = { entries: [] };
				this.error = String(err);
			}
		},
		async act(fn)
		{
			this.error = '';
			this.busy = true;
			try { await fn(); }
			catch (err) { this.error = String(err); }
			this.busy = false;
			await this.refreshList();
		},
		async copy()
		{
			try { await navigator.clipboard.writeText(this.commandLine); }
			catch
			{
				const input = this.$el.querySelector('.cmd-row textarea');
				input.select();
				document.execCommand('copy');
			}
			this.copied = true;
			clearTimeout(this.copiedTimer);
			this.copiedTimer = setTimeout(() => { this.copied = false; }, 1500);
		},
		add()
		{
			if (this.busy || !this.line) return;
			const name = this.name.trim() || this.defaultName;
			this.act(async () => { this.freshFile = await startupAdd(name, this.line.args); });
		},
		replace(e)
		{
			if (!confirm(`Make "${e.name}" open a window like this one?\n\nIt opens now:\n${e.args || '(no arguments)'}\n\nIt will open:\n${this.line.args}`)) return;
			this.act(async () => { await startupUpdate(e.file, this.line.args); this.freshFile = e.file; });
		},
		retarget(e)
		{
			this.act(async () => { await startupUpdate(e.file, null); this.freshFile = e.file; });
		},
		remove(e)
		{
			if (!confirm(`Remove "${e.name}" from startup? It goes to the Recycle Bin.`)) return;
			this.act(() => startupRemove(e.file));
		},
		launch(e) { this.act(() => startupLaunch(e.file)); },
		async openFolder()
		{
			try { await openStartupFolder(); }
			catch (err) { this.error = String(err); }
		},
	},
};
</script>

<style scoped>
.startup { width: 720px; }
.dlg-body p { margin: 0 0 8px; line-height: 1.45; }
.intro { color: #c8c8d4; }
h4 { margin: 16px 0 8px; font-size: 13px; color: #b0b0c0; border-top: 1px solid #2c2c3a; padding-top: 12px; }
.mono { font-family: ui-monospace, Consolas, monospace; font-size: 11.5px; }
.opts { display: flex; gap: 16px; flex-wrap: wrap; margin-bottom: 8px; }
.cmd-row, .add-row { display: flex; gap: 6px; align-items: center; margin-bottom: 6px; }
.cmd-row { align-items: flex-start; }
.cmd-row textarea {
	flex: 1;
	min-width: 0;
	resize: none;
	background: #252533;
	color: #e6e6e6;
	border: 1px solid #44445a;
	border-radius: 3px;
	padding: 5px 8px;
	line-height: 1.45;
	word-break: break-all;
}
.add-row input { flex: 1; min-width: 0; }
.row-label { color: #a8a8b8; font-size: 12px; flex-shrink: 0; }
.help { font-size: 12px; color: #8c8c9c; }
.entries { display: flex; flex-direction: column; gap: 6px; max-height: 280px; overflow: auto; }
.entry { border: 1px solid #33334a; border-radius: 4px; padding: 6px 8px; background: #16161e; }
.entry.fresh { border-color: #3d5f96; }
.entry-head { display: flex; align-items: center; gap: 6px; }
.entry-head .spacer { flex: 1; }
.entry-name { font-weight: 600; color: #dcdce8; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.entry-args { margin-top: 4px; color: #b8b8c8; word-break: break-all; }
.other-exe { margin-top: 4px; font-size: 12px; color: #e0b060; display: flex; align-items: center; gap: 6px; flex-wrap: wrap; }
.other-exe .mono { word-break: break-all; }
.row { display: flex; align-items: center; gap: 10px; }
.folder-row { margin-top: 10px; }
.folder-row .help { flex: 1; }
.doc { margin-top: 14px; font-size: 12px; color: #b8b8c4; }
.doc summary { cursor: pointer; color: #b0b0c0; font-size: 13px; }
.doc table { border-collapse: collapse; margin: 8px 0; }
.doc td { padding: 3px 12px 3px 0; vertical-align: top; line-height: 1.45; }
.doc td:first-child { white-space: nowrap; color: #d8d8e4; }
.form-error {
	margin-top: 10px;
	padding: 6px 10px;
	border-radius: 4px;
	background: #3a1414;
	border: 1px solid #7a2a2a;
	color: #ffb4b4;
	font-size: 13px;
	white-space: pre-wrap;
}
</style>
