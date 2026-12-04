<template>
	<div class="flows" :class="{ collapsed }">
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
				</div>
				<div v-for="f in rows" :key="f.ip" class="row" :class="{ idle: !f.monitored }" role="row">
					<span class="host" :title="f.host ? `${f.host}\n${f.ip}` : f.ip">
						<span v-if="f.host" class="name">{{ f.host }}</span>
						<span class="ip" :class="{ only: !f.host }">{{ f.ip }}</span>
					</span>
					<span class="proto">{{ protocol(f) }}</span>
					<span class="num">{{ info.tracing ? formatRate(f.sentBps) : '' }}</span>
					<span class="num">{{ info.tracing ? formatRate(f.recvBps) : '' }}</span>
					<span class="state" :class="{ on: f.monitored }">{{ state(f) }}</span>
				</div>
				<div v-if="info.total > rows.length" class="more">and {{ info.total - rows.length }} more</div>
			</div>
		</template>
	</div>
</template>

<script>
import { usePingStore } from '@/stores/ping';
import { formatRate, formatSpan } from '@/library/format';

const COLLAPSED_KEY = 'pingtracer.processFlowsCollapsed';

function readCollapsed()
{
	try { return localStorage.getItem(COLLAPSED_KEY) === '1'; }
	catch { return false; }
}

/**
 * The remote hosts of the program a configuration monitors: which of them PingTracer pings, and how much the program
 * sends to and receives from each.  Shown below the graphs of a configuration that monitors a program.
 */
export default {
	name: 'ProcessFlows',
	props: {
		config: { type: Object, required: true },
		isRunning: Boolean,
	},
	setup()
	{
		return { store: usePingStore() };
	},
	data()
	{
		return { collapsed: readCollapsed() };
	},
	computed: {
		info() { return this.store.processFlows[this.config.guid] || null; },
		rows() { return this.info ? this.info.flows : []; },
		totals()
		{
			if (!this.info || !this.info.tracing) return null;
			let sent = 0, recv = 0;
			for (const f of this.rows) { sent += f.sentBps; recv += f.recvBps; }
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
	},
	methods: {
		formatRate(v) { return formatRate(v); },
		toggle()
		{
			this.collapsed = !this.collapsed;
			try { localStorage.setItem(COLLAPSED_KEY, this.collapsed ? '1' : '0'); }
			catch { /* not remembered */ }
		},
		protocol(f)
		{
			const kinds = [f.tcp ? 'TCP' : '', f.udp ? 'UDP' : ''].filter(Boolean).join('+');
			const ports = (f.ports || []).slice(0, 3).join(', ') + ((f.ports || []).length > 3 ? ', …' : '');
			return ports ? `${kinds} ${ports}` : kinds;
		},
		state(f)
		{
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
}
.flows-head:hover { background: #1a1a28; }
.chevron { color: #8f93aa; width: 10px; }
.summary { flex: 1; min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.totals { display: flex; gap: 12px; color: #a9b8d8; font-variant-numeric: tabular-nums; white-space: nowrap; }
.note { padding: 4px 10px 6px 28px; color: #e3c46f; line-height: 1.4; flex-shrink: 0; }
.table { overflow-y: auto; min-height: 0; padding-bottom: 4px; }
.row {
	display: grid;
	grid-template-columns: minmax(140px, 2.2fr) minmax(70px, 1fr) 76px 76px minmax(110px, 1.2fr);
	gap: 10px;
	padding: 2px 10px 2px 28px;
	align-items: baseline;
}
.row.head { color: #8f93aa; font-size: 11px; position: sticky; top: 0; background: #12121c; }
.row.idle { color: #8a8c9e; }
.host { min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.name { margin-right: 6px; }
.ip { color: #8f93aa; font-variant-numeric: tabular-nums; }
.ip.only { color: inherit; }
.proto { overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.num { text-align: right; font-variant-numeric: tabular-nums; white-space: nowrap; }
.state { white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
.state.on { color: #8fd18f; }
.more { padding: 2px 10px 2px 28px; color: #8f93aa; }
@media (max-width: 640px) {
	.row { grid-template-columns: minmax(120px, 1fr) 70px 70px; }
	.row > :nth-child(2), .row > :nth-child(5) { display: none; }
}
</style>
