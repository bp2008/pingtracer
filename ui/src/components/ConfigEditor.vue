<template>
	<div class="modal-overlay" @mousedown.self="onOutsideClick" @keydown.esc="requestClose"
		@keydown.enter="onEnter">
		<div class="modal-content" role="dialog" aria-modal="true" :aria-label="isNew ? 'New configuration' : 'Edit configuration'">
			<div class="modal-header">
				<h3>{{ isNew ? 'New Configuration' : 'Edit Configuration' }}</h3>
				<button class="btn-close" @click="$emit('close')">&times;</button>
			</div>

			<div class="modal-body">
				<div class="form-group">
					<label>Display Name</label>
					<input v-model="form.displayName" type="text" class="form-input" placeholder="e.g. Google DNS" />
				</div>

				<div v-if="processSupported" class="form-group">
					<label>Monitor</label>
					<div class="segmented" role="radiogroup" aria-label="What to monitor">
						<button type="button" role="radio" :aria-checked="!processMode" :class="{ on: !processMode }" @click="setProcessMode(false)">Hosts</button>
						<button type="button" role="radio" :aria-checked="processMode" :class="{ on: processMode }" @click="setProcessMode(true)">A program's connections</button>
					</div>
				</div>

				<div v-if="processMode" class="form-group">
					<label for="cfg-process">Program <span class="hint">(its executable file name. While it runs, PingTracer finds the hosts it communicates with and monitors each of them, updating the list as connections come and go.)</span></label>
					<input id="cfg-process" ref="processName" v-model="form.processName" type="text" class="form-input" placeholder="e.g. Game.exe"
						autocomplete="off" spellcheck="false" />
					<div class="proc-picker">
						<div class="proc-head"><span>Recent windows, then programs using the network</span><span class="proc-num">Hosts</span><span class="proc-num">Traffic</span></div>
						<div class="proc-rows">
							<button v-for="(p, i) in processRows" :key="p.name" type="button" class="proc-row"
								:class="{ on: p.name.toLowerCase() === chosenProcess, 'recent-last': p.recent && !(processRows[i + 1] && processRows[i + 1].recent) && i < processRows.length - 1 }"
								@click="chooseProcess(p.name)" :title="processTitle(p)">
								<span class="proc-name">{{ p.name }}<span v-if="p.instances > 1" class="proc-inst"> ×{{ p.instances }}</span></span>
								<span class="proc-num">{{ p.remotes || (p.recent ? '' : p.remotes) }}</span>
								<span class="proc-num">{{ p.sentBps + p.recvBps > 0 ? formatRate(p.sentBps + p.recvBps) : '' }}</span>
							</button>
							<div v-if="!store.processes" class="proc-empty">Looking for programs…</div>
							<div v-else-if="processRows.length === 0" class="proc-empty">{{ form.processName ? 'No program by that name is using the network now. It can still be monitored once it starts.' : 'No programs are using the network.' }}</div>
						</div>
						<div v-if="store.processes && store.processes.note" class="proc-note">{{ store.processes.note }}</div>
					</div>
				</div>

				<div v-else class="form-group">
					<label>Hosts <span class="hint">(separated by commas, spaces or new lines; one host traces the route, several hosts are pinged directly. Enter <code>sim:demo</code> for a simulated network.)</span></label>
					<textarea v-model="hostsText" class="form-input form-textarea" rows="3"
						placeholder="8.8.8.8, google.com" ref="hosts"></textarea>
				</div>

				<div class="form-row">
					<div class="form-group">
						<label for="cfg-ping-rate">{{ form.pingIntervalCustom ? 'Milliseconds between pings' : 'Ping Rate' }}</label>
						<div v-if="!form.pingIntervalCustom" class="rate-control">
							<input id="cfg-ping-rate" v-model.number="sliderPos" type="range" class="rate-slider" step="1"
								:min="sliderMin" :max="sliderMax" list="cfg-ping-rate-ticks" :title="sliderTitle" />
							<datalist id="cfg-ping-rate-ticks">
								<option v-for="n in sliderMax - sliderMin + 1" :key="n" :value="sliderMin + n - 1"></option>
							</datalist>
							<span class="rate-label" :class="{ paused: sliderPos === 0 }">{{ sliderText }}</span>
						</div>
						<div v-else class="rate-control">
							<input id="cfg-ping-rate" ref="intervalMs" v-model.number="customMs" type="number" class="form-input interval-input"
								:class="{ invalid: !customValid }" step="1" :min="minIntervalMs" :max="maxIntervalMs"
								:aria-invalid="!customValid" :title="intervalRangeText" />
							<span class="rate-label" :class="{ invalid: !customValid }">{{ customValid ? describeInterval(customMs) : intervalRangeText }}</span>
						</div>
					</div>
					<div class="form-group">
						<label>&nbsp;</label>
						<label class="checkbox-label" title="Enter the time between pings in milliseconds instead of using the slider">
							<input type="checkbox" v-model="form.pingIntervalCustom" @change="onCustomIntervalToggled" />
							Enter milliseconds
						</label>
					</div>
				</div>

				<div class="form-row">
					<label class="checkbox-label" :title="processMode ? 'Checked: trace the full route to each host the program uses. Unchecked: ping only the hosts themselves.' : ''">
						<input type="checkbox" v-model="form.doTraceRoute" /> {{ processMode ? 'Trace the route to each host' : 'Trace Route' }}</label>
					<label class="checkbox-label"><input type="checkbox" v-model="form.reverseDnsLookup" /> Reverse DNS</label>
					<label v-if="!processMode" class="checkbox-label"><input type="checkbox" v-model="form.preferIPv4" /> Prefer IPv4</label>
					<label class="checkbox-label" title="Hops that never answer are normally drawn as thin rows. Check this to draw them at full size."><input type="checkbox" v-model="form.monitorUnresponsiveHops" /> Full-size rows for silent hops</label>
				</div>

				<div class="form-group">
					<label>Keep full-resolution data for</label>
					<select v-model.number="form.dataRetentionOverrideSeconds" class="form-input retention">
						<option :value="0">{{ globalRetentionLabel }}</option>
						<option v-for="o in retentionOptions" :key="o.v" :value="o.v">{{ o.label }}</option>
					</select>
					<div class="hint">of monitoring. Time this configuration is not running does not count, so stopping it never loses data; older data is deleted while it runs. Summaries for the zoomed-out graphs are kept apart from this: by the minute for 31 days, by the quarter hour for a year, and by the hour for good.</div>
				</div>

				<h4>Graph Display</h4>
				<div class="form-row">
					<label class="checkbox-label"><input type="checkbox" v-model="form.drawServerNames" /> Server Names</label>
					<label class="checkbox-label"><input type="checkbox" v-model="form.drawLastPing" /> Last Ping</label>
					<label class="checkbox-label"><input type="checkbox" v-model="form.drawAverage" /> Average</label>
					<label class="checkbox-label"><input type="checkbox" v-model="form.drawJitter" /> Jitter</label>
					<label class="checkbox-label"><input type="checkbox" v-model="form.drawMinMax" /> Min/Max</label>
					<label class="checkbox-label"><input type="checkbox" v-model="form.drawPacketLoss" /> Packet Loss</label>
					<label class="checkbox-label"><input type="checkbox" v-model="form.drawLimitText" /> Limit Text</label>
				</div>

				<div class="form-row">
					<div class="form-group form-group-narrow">
						<label>Bad Threshold (ms)</label>
						<input v-model.number="form.badThreshold" type="number" class="form-input" min="0" />
					</div>
					<div class="form-group form-group-narrow">
						<label>Worse Threshold (ms)</label>
						<input v-model.number="form.worseThreshold" type="number" class="form-input" min="0" />
					</div>
					<div class="form-group form-group-narrow">
						<label>Upper Limit (ms)</label>
						<input v-model.number="form.upperLimit" type="number" class="form-input" min="0" />
					</div>
					<div class="form-group form-group-narrow">
						<label>Lower Limit (ms)</label>
						<input v-model.number="form.lowerLimit" type="number" class="form-input" min="0" />
					</div>
				</div>

				<div class="form-group">
					<label>Y-Axis Scaling Method</label>
					<select v-model.number="form.scalingMethodID" class="form-input">
						<option :value="0">Classic (1px = 1ms, zoom out if needed)</option>
						<option :value="1">Zoom (fit data, respect limits)</option>
						<option :value="2">Zoom Unlimited (fit data freely)</option>
						<option :value="3">Fixed (exact range, no zoom)</option>
					</select>
				</div>

				<div class="form-group">
					<label class="checkbox-label"><input type="checkbox" v-model="form.eventLogFile" /> Write an event log file</label>
					<div class="hint">Outages, packet loss, latency spikes, route changes and hourly statistics, in a text file named after this configuration in the <code>Event Logs</code> folder of the data folder. Its <code>README.txt</code> explains the format.</div>
				</div>
			</div>

			<div v-if="error" class="form-error" role="alert">{{ error }}</div>
			<div class="modal-footer">
				<button v-if="!isNew" class="btn btn-danger" @click="onDelete">Delete</button>
				<div class="spacer"></div>
				<button class="btn" @click="$emit('close')">Cancel</button>
				<button class="btn btn-primary" @click="onSave">Save</button>
			</div>
		</div>
	</div>
</template>

<script>
import { usePingStore } from '@/stores/ping';
import { formatRetention, retentionChoices, formatRate } from '@/library/format';
import {
	SLIDER_MIN, SLIDER_MAX, MIN_INTERVAL_MS, MAX_INTERVAL_MS, sliderToIntervalMs, sliderLabel, intervalMsToSlider,
	isSliderInterval, isValidIntervalMs, describeIntervalMs,
} from '@/library/pingRate';

/** As the server compares program names: lower case, no path, ".exe" added when there is no extension. */
function normalizeProcessName(name)
{
	const n = (name || '').trim().split(/[\\/]/).pop().toLowerCase();
	return n && !n.includes('.') ? n + '.exe' : n;
}

export default {
	name: 'ConfigEditor',
	props: {
		config: { type: Object, default: null },
	},
	emits: ['save', 'delete', 'close', 'preview'],
	setup()
	{
		return { store: usePingStore() };
	},
	data()
	{
		const defaults = {
			guid: '',
			displayName: '',
			hosts: [],
			/** The executable name of the program whose remote hosts are monitored, or '' to monitor `hosts`. */
			processName: '',
			/** Milliseconds between pings; 0: paused. */
			pingIntervalMs: 1000,
			/** Whether the interval is entered in milliseconds instead of with the slider. */
			pingIntervalCustom: false,
			doTraceRoute: true,
			reverseDnsLookup: true,
			preferIPv4: true,
			monitorUnresponsiveHops: false,
			drawServerNames: true,
			drawLastPing: true,
			drawAverage: true,
			drawJitter: false,
			drawMinMax: false,
			drawPacketLoss: true,
			drawLimitText: false,
			badThreshold: 100,
			worseThreshold: 200,
			upperLimit: 300,
			lowerLimit: 0,
			scalingMethodID: 0,
			eventLogFile: true,
			/** 0: the global setting. */
			dataRetentionOverrideSeconds: 0,
		};

		const form = this.config ? { ...defaults, ...this.config } : { ...defaults };
		const ms = form.pingIntervalMs === 0 || isValidIntervalMs(form.pingIntervalMs) ? form.pingIntervalMs : defaults.pingIntervalMs;
		form.pingIntervalMs = ms;
		// An interval the slider cannot set is shown in milliseconds; paused can only be set with the slider.
		form.pingIntervalCustom = ms !== 0 && (!!form.pingIntervalCustom || !isSliderInterval(ms));

		return {
			form,
			hostsText: (form.hosts || []).join(', '),
			/** Monitoring a program's connections instead of a list of hosts. */
			processMode: !!form.processName,
			error: '',
			/** The slider's position (see library/pingRate.js). */
			sliderPos: intervalMsToSlider(ms),
			/** The milliseconds entered; may be invalid while being typed (then the form keeps the last valid interval). */
			customMs: ms > 0 ? ms : 1000,
			sliderMin: SLIDER_MIN,
			sliderMax: SLIDER_MAX,
			minIntervalMs: MIN_INTERVAL_MS,
			maxIntervalMs: MAX_INTERVAL_MS,
			intervalRangeText: `${MIN_INTERVAL_MS} to ${MAX_INTERVAL_MS.toLocaleString('en-US')} (1 day)`,
			sliderTitle: 'Right of the middle: pings per second.  Left of the middle: seconds per ping.\n'
				+ 'The middle: paused (the configuration keeps running but sends no pings).\n'
				+ 'A rate of 1 ping per second is recommended for long-term monitoring.',
		};
	},
	computed: {
		isNew() { return !this.form.guid; },
		processSupported() { return !!this.store.features.processMonitoring || this.processMode; },
		chosenProcess() { return normalizeProcessName(this.form.processName); },
		/** The picker's programs: those whose name contains what has been typed (all of them once one is chosen). */
		processRows()
		{
			const items = this.store.processes?.items || [];
			const typed = (this.form.processName || '').trim().toLowerCase();
			if (!typed || items.some(p => p.name.toLowerCase() === this.chosenProcess)) return items;
			return items.filter(p => p.name.toLowerCase().includes(typed));
		},
		sliderText() { return sliderLabel(this.sliderPos); },
		customValid() { return isValidIntervalMs(this.customMs); },
		/** The interval the controls set, or null while the milliseconds entered are invalid. */
		chosenIntervalMs()
		{
			if (this.form.pingIntervalCustom) return this.customValid ? this.customMs : null;
			return sliderToIntervalMs(this.sliderPos);
		},
		retentionOptions() { return retentionChoices(this.form.dataRetentionOverrideSeconds); },
		globalRetentionLabel()
		{
			const g = this.store.settings?.dataRetentionSeconds;
			return g > 0 ? `Global setting (${formatRetention(g)})` : 'Global setting';
		},
	},
	watch: {
		processMode: {
			immediate: true,
			handler(on)
			{
				clearInterval(this.processTimer);
				this.processTimer = null;
				if (!on) return;
				// Kept current while the picker is shown.
				this.store.listProcesses();
				this.processTimer = setInterval(() => this.store.listProcesses(), 2000);
			},
		},
		chosenIntervalMs(ms)
		{
			if (ms !== null) this.form.pingIntervalMs = ms;
		},
		form: {
			deep: true,
			handler(val)
			{
				this.$emit('preview', { ...val });
			}
		}
	},
	mounted()
	{
		this.initialState = this.snapshot();
		this.$nextTick(() => (this.$refs.hosts || this.$refs.processName)?.focus());
	},
	beforeUnmount()
	{
		clearInterval(this.processTimer);
	},
	methods: {
		snapshot() { return JSON.stringify([this.form, this.hostsText, this.processMode, this.form.pingIntervalCustom ? this.customMs : null]); },
		formatRate(bps) { return formatRate(bps); },
		setProcessMode(on)
		{
			this.processMode = on;
			this.$nextTick(() => (on ? this.$refs.processName : this.$refs.hosts)?.focus());
		},
		chooseProcess(name)
		{
			const old = this.form.processName;
			this.form.processName = name;
			// The display name follows the program until it is given one of its own.
			if (!this.form.displayName || this.form.displayName === old) this.form.displayName = name;
		},
		processTitle(p)
		{
			if (p.recent && !p.remotes) return 'A program you used recently. It is not using the network now; it can still be monitored once it does.';
			const parts = [`${p.remotes} remote host${p.remotes === 1 ? '' : 's'}`];
			if (p.recent) parts.unshift('A program you used recently');
			if (p.tcpConnections) parts.push(`${p.tcpConnections} TCP connection${p.tcpConnections === 1 ? '' : 's'}`);
			if (p.sentBps || p.recvBps) parts.push(`sending ${formatRate(p.sentBps)}, receiving ${formatRate(p.recvBps)}`);
			return parts.join(' · ');
		},
		describeInterval(ms) { return describeIntervalMs(ms); },
		/** Switching between the slider and milliseconds keeps the interval, or the nearest one the slider has. */
		onCustomIntervalToggled()
		{
			const ms = this.form.pingIntervalMs;
			if (this.form.pingIntervalCustom)
			{
				// Paused cannot be entered in milliseconds.
				this.customMs = ms > 0 ? ms : 1000;
				this.$nextTick(() => this.$refs.intervalMs?.focus());
			}
			else
				this.sliderPos = intervalMsToSlider(ms);
		},
		isDirty() { return this.snapshot() !== this.initialState; },
		/** Escape: closes at once if nothing was changed, otherwise asks first. */
		requestClose()
		{
			if (!this.isDirty() || confirm('Discard your changes to this configuration?'))
				this.$emit('close');
		},
		/** A click beside the dialog closes it only when nothing would be lost (a stray click must not discard edits). */
		onOutsideClick()
		{
			if (!this.isDirty()) this.$emit('close');
		},
		/** Enter in a text field saves, as does Ctrl+Enter in the hosts box (where Enter starts a new line). */
		onEnter(e)
		{
			const t = e.target;
			if (t.tagName === 'TEXTAREA' ? (e.ctrlKey || e.metaKey) : (t.tagName === 'INPUT' && t.type !== 'checkbox'))
			{
				e.preventDefault();
				this.onSave();
			}
		},
		onSave()
		{
			// Hosts may be separated by commas, spaces or new lines (the server splits them the same way).
			const hosts = this.hostsText
				.split(/[,\s]+/)
				.map(s => s.trim())
				.filter(s => s.length > 0);
			const f = this.form;
			const isNum = (v) => typeof v === 'number' && Number.isFinite(v) && v >= 0;
			const processName = this.processMode ? (f.processName || '').trim() : '';
			if (this.processMode && !processName)
				return this.fail('Enter or choose the program whose connections to monitor.', 'processName');
			if (!this.processMode && hosts.length === 0)
				return this.fail('Enter at least one host to ping.', 'hosts');
			if (f.pingIntervalCustom && !this.customValid)
				return this.fail(`The time between pings must be a whole number of milliseconds from ${this.intervalRangeText}.`, 'intervalMs');
			if (f.pingIntervalMs !== 0 && !isValidIntervalMs(f.pingIntervalMs))
				return this.fail('Choose a ping rate.');
			if (![f.badThreshold, f.worseThreshold, f.upperLimit, f.lowerLimit].every(isNum))
				return this.fail('Thresholds and limits must be whole numbers of milliseconds, 0 or more.');
			if (f.upperLimit <= f.lowerLimit)
				return this.fail('The upper limit must be greater than the lower limit.');
			this.error = '';
			this.$emit('save', { ...f, processName, hosts: this.processMode ? [] : hosts });
		},
		fail(message, focusRef)
		{
			this.error = message;
			if (focusRef && this.$refs[focusRef]) this.$refs[focusRef].focus();
		},
		onDelete()
		{
			if (confirm('Delete configuration "' + this.form.displayName + '" and its saved graph data?'))
				this.$emit('delete', this.form.guid);
		}
	}
};
</script>

<style scoped>
.retention { width: auto; }

.segmented { display: inline-flex; border: 1px solid #444; border-radius: 4px; overflow: hidden; }
.segmented button {
	background: #2a2a3a;
	color: #b8b8c8;
	border: none;
	padding: 5px 14px;
	font-size: 13px;
	cursor: pointer;
}
.segmented button + button { border-left: 1px solid #444; }
.segmented button.on { background: #2a5a9a; color: #fff; }
.segmented button:not(.on):hover { background: #34344a; }

.proc-picker { margin-top: 6px; border: 1px solid #3a3a4c; border-radius: 3px; background: #181826; font-size: 12.5px; }
.proc-head, .proc-row {
	display: grid;
	grid-template-columns: minmax(0, 1fr) 56px 84px;
	gap: 8px;
	align-items: center;
	padding: 3px 8px;
}
.proc-head { color: #8f93aa; font-size: 11px; border-bottom: 1px solid #2c2c3c; }
.proc-rows { max-height: 168px; overflow-y: auto; }
.proc-row {
	width: 100%;
	background: none;
	border: none;
	color: #e0e0e0;
	text-align: left;
	font: inherit;
	cursor: pointer;
}
.proc-row:hover { background: #26263a; }
.proc-row.on { background: #23406a; }
/* The last of the programs with recently used windows, which lead the list. */
.proc-row.recent-last { border-bottom: 1px solid #2c2c3c; }
.proc-name { overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.proc-inst { color: #8f93aa; }
.proc-num { text-align: right; font-variant-numeric: tabular-nums; white-space: nowrap; }
.proc-empty { padding: 8px; color: #8f93aa; }
.proc-note { padding: 6px 8px; border-top: 1px solid #2c2c3c; color: #e3c46f; font-size: 11.5px; line-height: 1.4; }
.modal-overlay {
	position: fixed;
	top: 0;
	left: 0;
	right: 0;
	bottom: 0;
	background: rgba(0, 0, 0, 0.6);
	display: flex;
	/* A fixed distance from the top, so that the dialog does not move when its height changes (switching between hosts
	   and a program, for example). */
	align-items: flex-start;
	justify-content: center;
	padding-top: min(40px, 5vh);
	box-sizing: border-box;
	z-index: 1000;
}

.modal-content {
	background: #1e1e2e;
	border: 1px solid #444;
	border-radius: 6px;
	width: 600px;
	max-width: 95vw;
	max-height: calc(100vh - 2 * min(40px, 5vh));
	display: flex;
	flex-direction: column;
	color: #e0e0e0;
}

.modal-header {
	display: flex;
	justify-content: space-between;
	align-items: center;
	padding: 12px 16px;
	border-bottom: 1px solid #333;
}

.modal-header h3 {
	margin: 0;
	font-size: 16px;
}

.btn-close {
	background: none;
	border: none;
	color: #aaa;
	font-size: 20px;
	cursor: pointer;
}

.btn-close:hover {
	color: #fff;
}

.modal-body {
	padding: 16px;
	overflow-y: auto;
}

.modal-body h4 {
	margin: 12px 0 6px;
	font-size: 13px;
	color: #aaa;
	border-bottom: 1px solid #333;
	padding-bottom: 4px;
}

.modal-footer {
	display: flex;
	gap: 8px;
	padding: 12px 16px;
	border-top: 1px solid #333;
}

.spacer {
	flex: 1;
}

.form-error {
	margin: 0 16px 10px;
	padding: 6px 10px;
	border-radius: 4px;
	background: #3a1414;
	border: 1px solid #7a2a2a;
	color: #ffb4b4;
	font-size: 13px;
}

.form-group {
	margin-bottom: 10px;
}

.form-group label {
	display: block;
	font-size: 12px;
	color: #aaa;
	margin-bottom: 3px;
}

.form-group-narrow {
	flex: 1;
	min-width: 100px;
}

.form-input {
	width: 100%;
	background: #2a2a3a;
	color: #e0e0e0;
	border: 1px solid #444;
	border-radius: 3px;
	padding: 5px 8px;
	font-size: 13px;
	box-sizing: border-box;
}

.form-textarea {
	resize: vertical;
	font-family: monospace;
}

.form-row {
	display: flex;
	flex-wrap: wrap;
	gap: 10px;
	margin-bottom: 10px;
}

.checkbox-label {
	display: flex;
	align-items: center;
	gap: 4px;
	font-size: 13px;
	cursor: pointer;
	white-space: nowrap;
}

.rate-control {
	display: flex;
	flex-wrap: wrap;
	align-items: center;
	gap: 4px 8px;
}

.rate-slider {
	width: 220px;
	min-width: 120px;
	flex: 0 1 auto;
}

.rate-label {
	font-size: 13px;
	/* Wide enough for every slider label, so the checkbox beside it stays put while the slider moves. */
	min-width: 140px;
	white-space: nowrap;
}

.rate-label.paused {
	color: #e3c46f;
}

.rate-label.invalid {
	color: #ff9a9a;
}

.interval-input {
	width: 130px;
}

.interval-input.invalid {
	border-color: #b04040;
}

.hint {
	font-size: 11px;
	opacity: 0.65;
}

.hint code {
	background: #2a2a3a;
	padding: 0 3px;
	border-radius: 2px;
}

.btn {
	background: #333348;
	color: #e0e0e0;
	border: 1px solid #555;
	border-radius: 3px;
	padding: 6px 14px;
	cursor: pointer;
	font-size: 13px;
}

.btn:hover {
	background: #444460;
}

.btn-primary {
	background: #2a5a9a;
	border-color: #3a6aba;
}

.btn-primary:hover {
	background: #3a6aba;
}

.btn-danger {
	background: #702020;
	border-color: #903030;
}

.btn-danger:hover {
	background: #903030;
}
</style>
