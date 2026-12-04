<template>
	<Teleport to="body">
		<div ref="tip" class="wf-tip cfg-tip" :style="style">
			<div class="tip-title">{{ config.displayName }}</div>
			<template v-if="config.processName">
				<div class="tip-group">Process</div>
				<div class="hosts"><div class="host">{{ config.processName }}</div></div>
			</template>
			<div v-else class="tip-group">{{ hosts.length === 1 ? 'Host' : `${hosts.length} hosts` }}</div>
			<div v-if="!config.processName" class="hosts">
				<div v-for="(h, i) in shown" :key="i" class="host">{{ h }}</div>
				<div v-if="hosts.length > shown.length" class="host none">and {{ hosts.length - shown.length }} more</div>
				<div v-if="hosts.length === 0" class="host none">None</div>
			</div>
			<div v-for="(line, i) in details" :key="'d' + i" class="tip-time">{{ line }}</div>
		</div>
	</Teleport>
</template>

<script>
import { configDetails } from '@/library/configSummary';

const MAX_HOSTS = 30;

/** A configuration's summary (every host, one per line, and its main settings), shown below its name on the overview. */
export default {
	name: 'ConfigTip',
	props: {
		config: { type: Object, required: true },
		/** The name's bounding rectangle (client coordinates). */
		anchor: { type: Object, required: true },
	},
	data()
	{
		return { style: { left: this.anchor.left + 'px', top: this.anchor.bottom + 4 + 'px', visibility: 'hidden' } };
	},
	computed: {
		hosts() { return this.config.hosts || []; },
		/** As many as fit on any screen; the rest are counted. */
		shown() { return this.hosts.length > MAX_HOSTS ? this.hosts.slice(0, MAX_HOSTS - 1) : this.hosts; },
		details() { return configDetails(this.config); },
	},
	watch: {
		anchor() { this.$nextTick(() => this.place()); },
		config() { this.$nextTick(() => this.place()); },
	},
	mounted() { this.place(); },
	methods: {
		/** Below the name (above it if there is no room), kept on screen. */
		place()
		{
			const el = this.$refs.tip;
			if (!el) return;
			const a = this.anchor, w = el.offsetWidth, h = el.offsetHeight;
			const left = Math.max(4, Math.min(a.left, window.innerWidth - w - 8));
			const top = a.bottom + 4 + h <= window.innerHeight - 4 ? a.bottom + 4 : Math.max(4, a.top - 4 - h);
			this.style = { left: left + 'px', top: top + 'px' };
		},
	},
};
</script>

<style scoped>
.cfg-tip { max-width: min(420px, calc(100vw - 16px)); }
.hosts { margin: 1px 0 4px; }
.host { color: #e4e6f2; overflow-wrap: anywhere; font-variant-numeric: tabular-nums; }
.host.none { color: #8f93aa; }
</style>
