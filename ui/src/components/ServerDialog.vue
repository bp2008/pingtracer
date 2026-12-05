<template>
	<div class="dlg-overlay" @mousedown.self="$emit('close')" @keydown.esc="onEsc" tabindex="-1" ref="root">
		<div class="dlg server" role="dialog" aria-modal="true" aria-label="Web interface and background service">
			<div class="dlg-header">
				<h3>{{ choosingAccess ? 'Web interface network access' : 'Web interface and background service' }}</h3>
				<button class="dlg-close" @click="$emit('close')">&times;</button>
			</div>

			<!-- Where the web interface listens: the .NET build's Network Access window. -->
			<div v-if="choosingAccess" class="dlg-body">
				<p>Choose where the web interface accepts connections:</p>
				<div class="nic-list">
					<div v-if="!store.netInterfaces" class="muted">Listing the network interfaces…</div>
					<label v-for="i in store.netInterfaces || []" :key="i.entry" class="check nic">
						<input type="checkbox" :value="i.entry" v-model="accessChoice" /> <span>{{ i.text }}</span>
					</label>
				</div>
				<p class="warning">The web interface has no password. Anyone who can connect to it can view your graphs and change or delete
					PingTracer's configurations, so only allow access from networks you trust. Windows Firewall may ask, or may need to be
					configured, before other computers can connect.</p>
				<div v-if="accessError" class="form-error" role="alert">{{ accessError }}</div>
			</div>
			<div v-if="choosingAccess" class="dlg-footer">
				<div class="spacer"></div>
				<button class="btn" @click="choosingAccess = false">Cancel</button>
				<button class="btn primary" @click="applyAccess">OK</button>
			</div>

			<div v-else class="dlg-body">
				<p class="intro">{{ intro }}</p>
				<div class="url-row">
					<input type="text" readonly :value="web?.url || ''" :placeholder="web ? 'Not listening on an address this computer can open' : ''"
						@focus="$event.target.select()" />
					<button class="btn" :disabled="!web?.url" @click="copyUrl">{{ copied ? 'Copied!' : 'Copy' }}</button>
					<button class="btn primary" :disabled="!web?.url" @click="openInBrowser">Open in browser</button>
				</div>
				<div class="status" :class="webStatus.color"><span class="dot">●</span> {{ webStatus.text }}</div>

				<div class="row">
					<span class="row-label">Port</span>
					<input type="number" min="0" max="65535" v-model.number="portInput" :disabled="!web" @keydown.enter="applyPort" />
					<button class="btn" :disabled="!canApplyPort" @click="applyPort">Apply</button>
					<span class="muted">0 picks a free port.</span>
				</div>
				<div class="row">
					<span class="row-label">Network access</span>
					<span>{{ web?.access || '—' }}</span>
					<button class="btn" :disabled="!web" @click="openAccess">Change…</button>
				</div>

				<h4>Background service</h4>
				<template v-if="svc">
					<div class="row">
						<span class="row-label">State</span>
						<span :class="serviceClass">{{ busyText || serviceText }}</span>
						<template v-if="svc.supported && svc.ours">
							<button v-if="serviceRunning" class="btn" :disabled="!!busyText" @click="run('stop')"
								title="Stop the service, for example to replace PingTracer.exe with a new version. Graphs are not recorded while it is stopped.">Stop</button>
							<button v-else class="btn" :disabled="!!busyText || svc.state === 'stopping'" @click="run('start')">Start</button>
							<button class="btn" :disabled="!!busyText" @click="uninstall">Uninstall…</button>
						</template>
						<button v-else-if="svc.supported && svc.state === 'notInstalled'" class="btn" :disabled="!!busyText" @click="install"
							title="Run PingTracer as a Windows service, so it keeps monitoring when nobody is signed in and starts with the computer.">Install…</button>
					</div>
					<p v-if="svc.supported && svc.state === 'notInstalled'" class="help">Install PingTracer as a Windows service to keep monitoring
						when no PingTracer window is open and when nobody is signed in, from the moment the computer starts. PingTracer windows then
						show the service's graphs, just as now.</p>
					<p v-else-if="svc.ours" class="help">{{ serviceHelp }} The service starts with the computer and restarts by itself if it fails.
						Stop it to replace PingTracer.exe with a new version, then start it again.</p>
					<div v-if="svc.ours && !svc.exeMatches && svc.exe" class="notice">
						The service runs a different copy of PingTracer:
						<div class="path">{{ svc.exe }}</div>
						This window is:
						<div class="path">{{ store.desktop.exe }}</div>
						<button class="btn primary" :disabled="!!busyText" @click="migrate">Use this copy for the service…</button>
					</div>
				</template>
				<p v-else class="muted">…</p>

				<h4>Data folder</h4>
				<div class="row">
					<span class="path folder" :title="folderTitle">{{ store.desktop?.dataFolder || '' }}</span>
					<button class="btn" @click="openFolder">Open data folder</button>
				</div>
				<div v-if="error" class="form-error" role="alert">{{ error }}</div>
			</div>
		</div>
	</div>
</template>

<script>
import { usePingStore } from '@/stores/ping';
import { serviceCommand, openDataFolder, openUrl } from '@/library/desktop';

const STATE_TEXT = { running: 'Running', starting: 'Starting…', stopping: 'Stopping…', stopped: 'Stopped', notInstalled: 'Not installed' };

/**
 * The web interface's address and where it listens, the background service, and the data folder: what the .NET build's
 * window showed.  Only in PingTracer's own window (a browser may not change these).
 */
export default {
	name: 'ServerDialog',
	emits: ['close'],
	setup() { return { store: usePingStore() }; },
	data()
	{
		return {
			portInput: null,
			/** The port last shown in the box: the box follows the server's port unless the user has edited it. */
			shownPort: null,
			copied: false,
			choosingAccess: false,
			accessChoice: [],
			accessError: '',
			busyText: '',
			error: '',
		};
	},
	computed: {
		web() { return this.store.webServer; },
		svc() { return this.store.desktop?.service || null; },
		serviceRunning() { return this.svc && (this.svc.state === 'running' || this.svc.state === 'starting'); },
		intro()
		{
			const browser = 'Any browser on this computer can also show it at this address:';
			if (this.store.desktop?.mode === 'client')
				return this.store.headless
					? 'The PingTracer background service monitors; this window shows its graphs. ' + browser
					: 'Another PingTracer window monitors; this window shows its graphs, and takes over if that window closes. ' + browser;
			return 'This window monitors while it is open; other PingTracer windows show its graphs, and one of them takes over if it closes. ' + browser;
		},
		serviceHelp()
		{
			if (this.store.desktop?.mode === 'client' && this.store.headless) return 'The service monitors now.';
			if (this.serviceRunning) return 'The service takes over monitoring when the PingTracer windows are closed.';
			return 'While the service is stopped, PingTracer monitors only while a window is open.';
		},
		webStatus()
		{
			const w = this.web;
			if (!w) return { color: 'gray', text: 'Not connected to PingTracer.' };
			const ls = w.listeners || [];
			if (ls.length === 0)
				return { color: 'bad', text: 'Not listening: none of the chosen network interfaces has an address. Change the network access.' };
			if (w.port === 0) return { color: 'gray', text: 'Choosing a port…' };
			const join = (a) => a.length <= 1 ? a.join('') : a.slice(0, -1).join(', ') + ' and ' + a[a.length - 1];
			const listening = ls.filter(l => l.listening).map(l => l.endpoint);
			const failed = ls.filter(l => !l.listening && l.error);
			// Sockets that failed for the same reason share one explanation.
			const byReason = new Map();
			for (const f of failed) byReason.set(f.error, [...(byReason.get(f.error) || []), f.endpoint]);
			const failures = [...byReason].map(([reason, eps]) => join(eps) + ': ' + reason).join('; ');
			if (listening.length === ls.length) return { color: 'ok', text: 'Listening on ' + join(listening) };
			if (listening.length > 0) return { color: 'warn', text: 'Listening on ' + join(listening) + (failures ? ', but not on ' + failures : '') };
			if (failed.length > 0) return { color: 'bad', text: 'Not listening on ' + failures + '. Retrying; choose another port if this continues.' };
			return { color: 'gray', text: 'Starting…' };
		},
		canApplyPort()
		{
			const p = this.portInput;
			return !!this.web && Number.isInteger(p) && p >= 0 && p <= 65535 && (p !== this.web.port || p === 0);
		},
		serviceText()
		{
			const s = this.svc;
			if (!s.supported) return 'Not supported on this platform yet';
			if (s.state !== 'notInstalled' && !s.ours) return 'Installed for another data folder: ' + (s.dataFolder || 'unknown');
			return STATE_TEXT[s.state] || s.state;
		},
		serviceClass()
		{
			if (!this.svc?.ours) return '';
			return this.svc.state === 'running' ? 'ok-text' : this.svc.state === 'stopped' ? 'bad-text' : '';
		},
		folderTitle() { return 'Settings, configurations, graph data and logs'; },
	},
	watch: {
		'web.port': {
			immediate: true,
			handler(port)
			{
				if (port == null || port === 0) return;
				// Show the server's port, unless the user is editing the box.
				if (this.portInput == null || this.portInput === this.shownPort || this.portInput === 0) this.portInput = port;
				this.shownPort = port;
			},
		},
		'store.netInterfaces'(items)
		{
			if (items && this.choosingAccess && this.accessChoice.length === 0)
				this.accessChoice = items.filter(i => i.chosen).map(i => i.entry);
		},
	},
	mounted()
	{
		this.$refs.root.focus();
		this.store.refreshDesktop();
	},
	methods: {
		onEsc()
		{
			if (this.choosingAccess) this.choosingAccess = false;
			else this.$emit('close');
		},
		async copyUrl()
		{
			const url = this.web?.url;
			if (!url) return;
			try { await navigator.clipboard.writeText(url); }
			catch
			{
				// Without the clipboard API: copy the selected text.
				const input = this.$el.querySelector('.url-row input');
				input.select();
				document.execCommand('copy');
			}
			this.copied = true;
			clearTimeout(this.copiedTimer);
			this.copiedTimer = setTimeout(() => { this.copied = false; }, 1500);
		},
		async openInBrowser()
		{
			try { await openUrl(this.web.url); }
			catch (err) { this.error = String(err); }
		},
		applyPort()
		{
			if (!this.canApplyPort) return;
			this.store.setWebServer({ port: this.portInput });
			// Show the assigned port when it arrives.
			if (this.portInput === 0) this.shownPort = 0;
		},
		openAccess()
		{
			this.accessChoice = [];
			this.accessError = '';
			this.choosingAccess = true;
			this.store.listNetInterfaces();
		},
		applyAccess()
		{
			if (this.accessChoice.length === 0)
			{
				this.accessError = 'Choose at least one. "This computer" is the safest choice.';
				return;
			}
			this.store.setWebServer({ interfaces: this.accessChoice.slice() });
			this.choosingAccess = false;
		},
		async openFolder()
		{
			try { await openDataFolder(); }
			catch (err) { this.error = String(err); }
		},
		async run(command, busyText)
		{
			this.error = '';
			this.busyText = busyText || { start: 'Starting…', stop: 'Stopping…' }[command] || 'Working…';
			try
			{
				const r = await serviceCommand(command);
				if (r === 'cancelled') this.error = 'Administrator rights were not granted, so nothing was changed.';
			}
			catch (err) { this.error = String(err); }
			this.busyText = '';
			this.store.refreshDesktop();
		},
		install()
		{
			const d = this.store.desktop;
			const message = 'PingTracer will be installed as a Windows service that starts with the computer and keeps monitoring when '
				+ 'no PingTracer window is open and when nobody is signed in. While a window monitors, the service waits, and it takes over '
				+ 'when the windows close. It uses the same data folder, configurations and web interface as now:\n\n' + d.dataFolder
				+ '\n\nThe service runs PingTracer from its current location, so do not move or delete it while the service is installed '
				+ '(stop the service to replace it with a new version):\n\n' + d.exe + '\n\nThis needs administrator rights. Continue?';
			if (confirm(message)) this.run('install', 'Installing…');
		},
		uninstall()
		{
			const message = 'The background service will be stopped and removed. PingTracer will then monitor only while a PingTracer '
				+ 'window is open (an open window takes over at once). This needs administrator rights. Continue?';
			if (confirm(message)) this.run('uninstall', 'Uninstalling…');
		},
		migrate()
		{
			const d = this.store.desktop;
			const message = 'The service will be stopped, changed to run this copy of PingTracer, and started again:\n\n' + d.exe
				+ '\n\nIt keeps its data folder and configurations. This needs administrator rights. Continue?';
			if (confirm(message)) this.run('migrate', 'Moving the service…');
		},
	},
};
</script>

<style scoped>
.server { width: 640px; }
.dlg-body p { margin: 0 0 8px; line-height: 1.45; }
.intro { color: #c8c8d4; }
h4 { margin: 18px 0 8px; font-size: 13px; color: #b0b0c0; border-top: 1px solid #2c2c3a; padding-top: 12px; }
.url-row { display: flex; gap: 6px; margin-bottom: 6px; }
.url-row input { flex: 1; min-width: 0; }
.status { margin: 4px 0 12px; font-size: 12px; line-height: 1.4; }
.status .dot { font-size: 11px; }
.status.ok { color: #6cd46c; }
.status.warn { color: #f0a030; }
.status.bad { color: #ff7070; }
.status.gray { color: #8c8c9c; }
.ok-text { color: #6cd46c; }
.bad-text { color: #ff7070; }
.row { display: flex; align-items: center; gap: 8px; margin-bottom: 8px; flex-wrap: wrap; }
.row-label { width: 110px; color: #a8a8b8; font-size: 12px; flex-shrink: 0; }
.row input[type='number'] { width: 90px; }
.help { font-size: 12px; color: #8c8c9c; }
.notice {
	margin: 8px 0;
	padding: 8px 10px;
	border: 1px solid #6a5420;
	background: #2a2414;
	border-radius: 4px;
	font-size: 12px;
	line-height: 1.5;
}
.notice .btn { margin-top: 6px; }
.path { font-family: ui-monospace, Consolas, monospace; font-size: 11.5px; color: #d8d8e4; word-break: break-all; }
.folder { flex: 1; min-width: 0; }
.nic-list {
	max-height: 260px;
	overflow: auto;
	border: 1px solid #3c3c50;
	border-radius: 4px;
	padding: 6px 8px;
	background: #16161e;
}
.nic { align-items: flex-start; padding: 3px 0; font-size: 12px; line-height: 1.4; word-break: break-word; }
.nic input { margin-top: 2px; flex-shrink: 0; }
.warning { margin-top: 10px; font-size: 12px; color: #e0a050; }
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
