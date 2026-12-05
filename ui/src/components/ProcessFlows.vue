<template>
	<div class="flows" :class="{ collapsed }" @mouseenter="freeze" @mouseleave="unfreeze">
		<button type="button" class="flows-head" :aria-expanded="!collapsed" @click="toggle">
			<span class="chevron" aria-hidden="true">{{ collapsed ? '▸' : '▾' }}</span>
			<span class="summary">{{ summary }}</span>
			<span v-if="info && info.running && totals" class="totals">
				<span title="Sent by the program">↑ {{ formatRate(totals.sent) }}</span>
				<span title="Received by the program">↓ {{ formatRate(totals.recv) }}</span>
			</span>
		</button>
		<template v-if="!collapsed">
			<div v-if="info && info.note" class="note">{{ info.note }}</div>
			<div v-if="rows.length > 0" class="table" role="table" aria-label="Remote hosts">
				<div class="row head" role="row">
					<span role="columnheader">Remote host</span>
					<span role="columnheader">Protocol</span>
					<span role="columnheader" class="num">Sent</span>
					<span role="columnheader" class="num">Received</span>
					<span role="columnheader">Monitoring</span>
					<span role="columnheader" class="lamp-head" title="Recent health of the pings to each host, like the LIVE strip beside the graph">Live</span>
				</div>
				<TransitionGroup tag="div" name="flow" class="body">
					<div v-for="f in rows" :key="f.ip" class="row" role="row"
						:class="{ idle: !f.monitored || f.gone, hot: f.ip === hotIp, pointed: f.ip === tipIp }"
						@mouseenter="onRowEnter(f, $event)" @mouseleave="onRowLeave(f)">
						<span class="host">
							<span v-if="f.host" class="name">{{ f.host }}</span>
							<span class="ip" :class="{ only: !f.host }">{{ f.ip }}</span>
						</span>
						<span class="proto">{{ protocol(f) }}</span>
						<span class="num">{{ info.tracing && !f.gone ? formatRate(f.sentBps) : '' }}</span>
						<span class="num">{{ info.tracing && !f.gone ? formatRate(f.recvBps) : '' }}</span>
						<span class="state" :class="{ on: f.monitored && !f.gone }">{{ state(f) }}</span>
						<FlowLamp :sessionId="f.monitored && !f.gone ? f.sessionId : null" :config="config" />
					</div>
				</TransitionGroup>
				<div v-if="info.total > liveRows.length" class="more">and {{ info.total - liveRows.length }} more</div>
			</div>
		</template>
		<div v-if="tip" class="flow-tip" :style="tip.style" role="tooltip">
			<div class="tip-title">{{ tip.title }}</div>
			<div v-if="tip.subtitle" class="tip-sub">{{ tip.subtitle }}</div>
			<template v-if="tip.chart">
				<svg class="chart" :width="CHART_W" :height="CHART_H" :viewBox="`0 0 ${CHART_W} ${CHART_H}`" aria-hidden="true">
					<line class="grid" x1="0" :x2="CHART_W" :y1="CHART_PAD" :y2="CHART_PAD" />
					<line class="grid" x1="0" :x2="CHART_W" :y1="CHART_H - 0.5" :y2="CHART_H - 0.5" />
					<polyline class="recv" :points="tip.chart.recv" />
					<polyline class="sent" :points="tip.chart.sent" />
				</svg>
				<div class="chart-axis"><span>60 s ago</span><span>peak {{ formatRate(tip.chart.max) }}</span><span>now</span></div>
				<div class="legend">
					<span class="key sent">↑ Sent {{ formatRate(tip.sent) }}</span>
					<span class="key recv">↓ Received {{ formatRate(tip.recv) }}</span>
				</div>
			</template>
			<div v-else class="tip-sub">{{ tip.noChart }}</div>
		</div>
	</div>
</template>

<script>
import { h, ref } from 'vue';
import { usePingStore, flowHistoryOf } from '@/stores/ping';
import { formatRate, formatSpan } from '@/library/format';
import { sessionLamp } from '@/library/GraphRenderer';
import socket from '@/library/WebSocketService';

const COLLAPSED_KEY = 'pingtracer.processFlowsCollapsed';
const CHART_W = 240, CHART_H = 64, CHART_PAD = 4;
/** The span of the traffic chart (the store remembers as much, see flowHistoryOf). */
const CHART_SPAN_MS = 60000;

function readCollapsed()
{
	try { return localStorage.getItem(COLLAPSED_KEY) === '1'; }
	catch { return false; }
}

/**
 * Advances a few times a second while any list is shown, so that the lamps (each its own small component) repaint
 * without the list re-rendering.
 */
const lampTick = ref(0);
let lampTimer = 0, lampUsers = 0;

/**
 * A small square showing the recent health of a monitored host, like the lamps in the graph's live strip (see
 * healthLamp): loss hangs from the top in red, in proportion; below it the color of the latency.  A ring for a host
 * that is not monitored.
 */
const FlowLamp = {
	name: 'FlowLamp',
	props: { sessionId: { type: Number, default: null }, config: { type: Object, default: null } },
	setup(props)
	{
		return () =>
		{
			void lampTick.value;
			if (props.sessionId == null) return h('span', { class: 'lamp off', title: 'Not monitored' });
			const lamp = sessionLamp(props.sessionId, props.config, socket.serverNow());
			if (!lamp) return h('span', { class: 'lamp', style: { background: '#24242e' } });
			const red = lamp.lost > 0 ? Math.max(20, Math.round(lamp.lost * 100)) : 0;
			const background = red === 0 ? lamp.color
				: red >= 100 ? '#ff0000' : `linear-gradient(to bottom, #ff0000 0 ${red}%, ${lamp.color} ${red}% 100%)`;
			const title = lamp.lost > 0 ? `Recent health: ${Math.round(lamp.lost * 100)}% of pings lost` : 'Recent health';
			return h('span', { class: 'lamp', style: { background }, title });
		};
	},
};

/**
 * The remote hosts of the program a configuration monitors: which of them PingTracer pings, and how much the program
 * sends to and receives from each.  Shown below the graphs of a configuration that monitors a program.
 *
 * The list is in the order the server gives (busiest first), except that the host whose graph the mouse is over comes
 * first, and that while the mouse is over the list its order stays as it was (hosts that go stay, dimmed, and new
 * ones are added at the bottom), so that what is under the mouse does not move.
 */
export default {
	name: 'ProcessFlows',
	components: { FlowLamp },
	props: {
		config: { type: Object, required: true },
		isRunning: Boolean,
		/** The session whose graph the mouse is over, or null. */
		graphHoverSession: { type: Number, default: null },
	},
	emits: ['hoverSession'],
	setup()
	{
		return { store: usePingStore(), CHART_W, CHART_H, CHART_PAD };
	},
	data()
	{
		return {
			collapsed: readCollapsed(),
			/** While the mouse is over the list: the order of the hosts when it came, and their last details. */
			frozen: null,
			/** The host under the mouse, and the row's position (for the tooltip). */
			tipIp: null,
			tipRect: null,
		};
	},
	computed: {
		info() { return this.store.processFlows[this.config.guid] || null; },
		liveRows() { return this.info ? this.info.flows : []; },
		hotIp()
		{
			if (this.graphHoverSession == null) return null;
			const f = this.liveRows.find(r => r.monitored && r.sessionId === this.graphHoverSession);
			return f ? f.ip : null;
		},
		rows()
		{
			const live = this.liveRows;
			if (this.frozen)
			{
				const byIp = new Map(live.map(f => [f.ip, f]));
				const out = this.frozen.order.map(ip => byIp.get(ip) || { ...this.frozen.last.get(ip), gone: true });
				for (const f of live) if (!this.frozen.last.has(f.ip)) out.push(f);
				return out;
			}
			if (this.hotIp == null) return live;
			const hot = live.find(f => f.ip === this.hotIp);
			return [hot, ...live.filter(f => f !== hot)];
		},
		totals()
		{
			if (!this.info || !this.info.tracing) return null;
			let sent = 0, recv = 0;
			for (const f of this.liveRows) { sent += f.sentBps; recv += f.recvBps; }
			return { sent, recv };
		},
		summary()
		{
			const name = this.config.processName;
			const i = this.info;
			if (!this.isRunning || !i) return `${name}: press Start to find the hosts it communicates with`;
			if (!i.running) return `Waiting for ${name} to start`;
			const inst = i.instances > 1 ? ` (${i.instances} instances)` : '';
			if (i.total === 0) return `${name}${inst} is running and has no connections to other computers`;
			return `${name}${inst}: ${i.total} remote host${i.total === 1 ? '' : 's'}, ${i.monitoredCount} monitored`;
		},
		/** The tooltip of the host under the mouse: its traffic over the last minute. */
		tip()
		{
			if (this.tipIp == null || !this.tipRect || !this.info) return null;
			const f = this.rows.find(r => r.ip === this.tipIp);
			if (!f) return null;
			const r = this.tipRect;
			const style = {
				left: Math.max(4, Math.min(r.left + 30, window.innerWidth - CHART_W - 30)) + 'px',
				bottom: (window.innerHeight - r.top + 6) + 'px',
			};
			const tip = {
				style,
				title: f.host ? `${f.host} (${f.ip})` : f.ip,
				subtitle: f.gone ? 'No longer among the program\'s hosts' : this.state(f),
				sent: f.sentBps,
				recv: f.recvBps,
				chart: null,
				noChart: '',
			};
			if (!this.info.tracing) { tip.noChart = 'Traffic is not measured (see the note above).'; return tip; }
			const hist = flowHistoryOf(this.config.guid, f.ip);
			if (hist.length < 2) { tip.noChart = 'Collecting traffic figures…'; return tip; }
			tip.chart = this.chart(hist);
			return tip;
		},
	},
	watch: {
		collapsed(c) { if (c) this.onRowLeave(null); },
	},
	mounted()
	{
		if (lampUsers++ === 0) lampTimer = setInterval(() => { lampTick.value++; }, 500);
	},
	beforeUnmount()
	{
		if (--lampUsers === 0) { clearInterval(lampTimer); lampTimer = 0; }
		if (this.tipIp != null) this.$emit('hoverSession', null);
	},
	methods: {
		formatRate(v) { return formatRate(v); },
		toggle()
		{
			this.collapsed = !this.collapsed;
			try { localStorage.setItem(COLLAPSED_KEY, this.collapsed ? '1' : '0'); }
			catch { /* not remembered */ }
		},
		freeze()
		{
			const rows = this.rows;
			this.frozen = { order: rows.map(f => f.ip), last: new Map(rows.map(f => [f.ip, f])) };
		},
		unfreeze() { this.frozen = null; },
		onRowEnter(f, e)
		{
			this.tipIp = f.ip;
			this.tipRect = e.currentTarget.getBoundingClientRect();
			this.$emit('hoverSession', f.monitored && !f.gone ? f.sessionId : null);
		},
		onRowLeave(f)
		{
			if (f && f.ip !== this.tipIp) return;
			this.tipIp = null;
			this.tipRect = null;
			this.$emit('hoverSession', null);
		},
		/** Polylines of the sent and received rates over the last minute (newest at the right). */
		chart(hist)
		{
			const now = hist[hist.length - 1].t;
			let max = 1;
			for (const p of hist) max = Math.max(max, p.sent, p.recv);
			const x = t => (CHART_W * (1 - (now - t) / CHART_SPAN_MS)).toFixed(1);
			const y = v => (CHART_H - 1 - (CHART_H - 1 - CHART_PAD) * v / max).toFixed(1);
			return {
				max,
				sent: hist.map(p => `${x(p.t)},${y(p.sent)}`).join(' '),
				recv: hist.map(p => `${x(p.t)},${y(p.recv)}`).join(' '),
			};
		},
		protocol(f)
		{
			const kinds = [f.tcp ? 'TCP' : '', f.udp ? 'UDP' : ''].filter(Boolean).join('+');
			const ports = (f.ports || []).slice(0, 3).join(', ') + ((f.ports || []).length > 3 ? ', …' : '');
			return ports ? `${kinds} ${ports}` : kinds;
		},
		state(f)
		{
			if (f.gone) return 'No longer listed';
			const idle = f.idleMs != null && f.idleMs >= 5000 && !f.tcpConnections ? `, idle ${formatSpan(f.idleMs)}` : '';
			if (f.monitored) return (this.config.doTraceRoute ? 'Tracing route' : 'Pinging') + idle;
			if (f.tcpConnections || (f.idleMs != null && f.idleMs < 20000)) return 'Not monitored (limit reached)';
			return 'Not in use' + idle;
		},
	},
};
</script>

<style scoped>
.flows {
	flex-shrink: 0;
	max-height: 34%;
	display: flex;
	flex-direction: column;
	background: #12121c;
	border-top: 1px solid #2c2c3c;
	font-size: 12px;
	color: #d0d2e0;
	min-height: 0;
	/* Dark native scrollbars, to match the page (the operating system's theme may be light). */
	color-scheme: dark;
}
.flows.collapsed { max-height: none; }
.flows-head {
	display: flex;
	align-items: center;
	gap: 8px;
	padding: 4px 10px;
	background: none;
	border: none;
	color: inherit;
	font: inherit;
	text-align: left;
	cursor: pointer;
	flex-shrink: 0;
	min-width: 0;
	transition: background-color 80ms;
}
.flows-head:hover { background: #2a3552; color: #fff; }
.flows-head:hover .chevron { color: #cfe0ff; }
.flows-head:focus-visible { outline: 1px solid #8cc4ff; outline-offset: -1px; }
.chevron { color: #8f93aa; width: 10px; }
.summary { flex: 1; min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.totals { display: flex; gap: 12px; color: #a9b8d8; font-variant-numeric: tabular-nums; white-space: nowrap; }
.note { padding: 4px 10px 6px 28px; color: #e3c46f; line-height: 1.4; flex-shrink: 0; }
.table { overflow-y: auto; overflow-x: hidden; min-height: 0; padding-bottom: 4px; }
.body { position: relative; }
.row {
	display: grid;
	grid-template-columns: minmax(140px, 2.2fr) minmax(70px, 1fr) 76px 76px minmax(110px, 1.2fr) 24px;
	gap: 10px;
	padding: 2px 10px 2px 28px;
	align-items: center;
	border-left: 2px solid transparent;
}
.row.head { color: #8f93aa; font-size: 11px; position: sticky; top: 0; z-index: 1; background: #12121c; }
.row.idle { color: #8a8c9e; }
.row.pointed { background: #1c2236; }
.row.hot { background: #22304a; border-left-color: #8cc4ff; color: #fff; }
.lamp { width: 10px; height: 10px; border-radius: 2px; box-sizing: border-box; justify-self: center; }
.lamp-head { justify-self: center; }
.lamp.off { border: 1px solid #4a4a58; }
.host { min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.name { margin-right: 6px; }
.ip { color: #8f93aa; font-variant-numeric: tabular-nums; }
.ip.only { color: inherit; }
.proto { overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.num { text-align: right; font-variant-numeric: tabular-nums; white-space: nowrap; }
.state { white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
.state.on { color: #8fd18f; }
.more { padding: 2px 10px 2px 28px; color: #8f93aa; }

/* Rows that come, go or move slide quickly, so that the eye can follow a host (see TransitionGroup). */
.flow-move, .flow-enter-active, .flow-leave-active { transition: transform 180ms ease-out, opacity 180ms ease-out; }
.flow-enter-from, .flow-leave-to { opacity: 0; transform: translateX(-16px); }
.flow-leave-active { position: absolute; left: 0; right: 0; }
@media (prefers-reduced-motion: reduce) {
	.flow-move, .flow-enter-active, .flow-leave-active { transition: none; }
}

.flow-tip {
	position: fixed;
	z-index: 50;
	pointer-events: none;
	background: rgba(20, 20, 30, 0.96);
	border: 1px solid #3a3a50;
	border-radius: 4px;
	padding: 6px 8px;
	box-shadow: 0 4px 14px rgba(0, 0, 0, 0.5);
	color: #e0e2ee;
	box-sizing: content-box;
	width: 240px;
}
.tip-title { font-weight: 600; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.tip-sub { color: #9a9db4; margin-top: 2px; }
.chart { display: block; margin-top: 6px; background: #0c0c14; }
.chart .grid { stroke: #262636; stroke-width: 1; }
.chart polyline { fill: none; stroke-width: 1.5; stroke-linejoin: round; }
.chart .sent { stroke: #7fb0ff; }
.chart .recv { stroke: #8fd18f; }
.chart-axis { display: flex; justify-content: space-between; color: #7c7f96; font-size: 10px; margin-top: 2px; }
.legend { display: flex; gap: 12px; margin-top: 4px; font-variant-numeric: tabular-nums; }
.key.sent { color: #7fb0ff; }
.key.recv { color: #8fd18f; }

@media (max-width: 640px) {
	.row { grid-template-columns: minmax(120px, 1fr) 70px 70px 24px; }
	.row > :nth-child(2), .row > :nth-child(5) { display: none; }
}
</style>
