<template>
	<div ref="box" class="layout">
		<div v-for="r in geometry.panes" :key="r.pane.id" class="slot" :style="rectStyle(r)">
			<PingPane :pane="r.pane" />
		</div>
		<div v-for="d in geometry.dividers" :key="d.key" class="divider" :class="[d.dir, { dragging: dragKey === d.key }]"
			:style="rectStyle(d)" title="Drag to resize" @pointerdown="startDrag($event, d)"></div>
	</div>
</template>

<script>
import PingPane from '@/components/PingPane.vue';
import { useLayoutStore } from '@/stores/layout';

/** Width (CSS px) of the gap between panes. */
const GAP = 5;
/** Width (CSS px) of the grab area of a border. */
const GRAB = 9;
/** Smallest height (CSS px) of a pane: its toolbar alone (ToolBar's .toolbar height). */
const MIN_PANE_H = 32;
/** Smallest width (CSS px) of a pane: its toolbar at its narrowest (ToolBar's MIN_WIDTH). */
const MIN_PANE_W = 140;

/** Smallest size (CSS px) of a layout node along one axis. */
function minSize(node, horizontal)
{
	if (node.type === 'pane') return horizontal ? MIN_PANE_W : MIN_PANE_H;
	const mins = node.children.map(c => minSize(c, horizontal));
	// Side by side along this axis, the children's minimums add up; across it, the largest one counts.
	if ((node.dir === 'row') === horizontal) return mins.reduce((a, b) => a + b, 0) + GAP * (mins.length - 1);
	return Math.max(...mins);
}

/**
 * Shares `avail` px out among children by their fractions, but gives none less than its minimum: a child that would
 * be too small gets its minimum, and the rest share what is left.  When even the minimums do not fit, every child gets
 * the same share of its minimum.
 */
function distribute(avail, fractions, mins)
{
	const n = fractions.length;
	const minTotal = mins.reduce((a, b) => a + b, 0);
	if (minTotal >= avail) return mins.map(m => (minTotal > 0 ? m * avail / minTotal : avail / n));
	const sizes = new Array(n);
	const pinned = new Array(n).fill(false);
	for (;;)
	{
		let free = avail, share = 0;
		for (let i = 0; i < n; i++)
		{
			if (pinned[i]) free -= mins[i];
			else share += fractions[i];
		}
		let changed = false;
		for (let i = 0; i < n; i++)
		{
			if (pinned[i]) { sizes[i] = mins[i]; continue; }
			sizes[i] = share > 0 ? fractions[i] / share * free : free / n;
			if (sizes[i] < mins[i]) { pinned[i] = true; changed = true; }
		}
		if (!changed) return sizes;
	}
}

/**
 * Lays out the panes of the layout tree (see stores/layout.js).  The panes are rendered flat, each positioned from the
 * tree, so splitting or closing a pane never re-creates the others (their graphs keep their zoom and position).
 *
 * The tree stores each split's shares as fractions; the layout turns them into pixels for the current window, giving no
 * pane less than its toolbar.  Shrinking the window therefore never hides a pane, and enlarging it again restores the
 * stored proportions.
 */
export default {
	name: 'LayoutView',
	components: { PingPane },
	setup()
	{
		return { layout: useLayoutStore() };
	},
	data()
	{
		return { dragKey: null, boxW: 0, boxH: 0 };
	},
	computed: {
		/** Every pane's rectangle and every border, in CSS px. */
		geometry()
		{
			const panes = [], dividers = [];
			const visit = (node, x, y, w, h) =>
			{
				if (node.type === 'pane')
				{
					panes.push({ pane: node, x, y, w, h });
					return;
				}
				const row = node.dir === 'row';
				const total = row ? w : h;
				const n = node.children.length;
				const avail = Math.max(0, total - GAP * (n - 1));
				const mins = node.children.map(c => minSize(c, row));
				const sizes = distribute(avail, node.sizes, mins);
				const split = { id: node.id, horizontal: row, avail, sizes, mins };
				// Edges are rounded to whole pixels so borders stay sharp.
				const origin = row ? x : y;
				let pos = 0, start = origin;
				node.children.forEach((child, i) =>
				{
					pos += sizes[i];
					const end = i === n - 1 ? origin + total : Math.round(origin + pos + GAP * i);
					if (row) visit(child, start, y, end - start, h);
					else visit(child, x, start, w, end - start);
					if (i < n - 1)
					{
						const mid = end + GAP / 2;
						dividers.push(row
							? { key: node.id + ':' + i, dir: 'row', split, index: i, x: mid - GRAB / 2, y, w: GRAB, h }
							: { key: node.id + ':' + i, dir: 'column', split, index: i, x, y: mid - GRAB / 2, w, h: GRAB });
					}
					start = end + GAP;
				});
			};
			visit(this.layout.root, 0, 0, this.boxW, this.boxH);
			// Panes in a stable order, so moving the layout around does not reorder (and re-create) their elements.
			panes.sort((a, b) => (a.pane.id < b.pane.id ? -1 : 1));
			return { panes, dividers };
		},
	},
	mounted()
	{
		const measure = () =>
		{
			const box = this.$refs.box;
			if (!box) return;
			this.boxW = box.clientWidth;
			this.boxH = box.clientHeight;
		};
		measure();
		this.resizeObserver = new ResizeObserver(measure);
		this.resizeObserver.observe(this.$refs.box);
	},
	beforeUnmount()
	{
		this.resizeObserver?.disconnect();
	},
	methods: {
		rectStyle(r)
		{
			return { left: r.x + 'px', top: r.y + 'px', width: Math.max(0, r.w) + 'px', height: Math.max(0, r.h) + 'px' };
		},
		startDrag(e, d)
		{
			if (e.button !== 0) return;
			e.preventDefault();
			const { split, index } = d;
			const sizes = split.sizes.slice(), mins = split.mins;
			// Too small for even the minimums: there is nothing to give either side.
			if (!(split.avail > 0) || mins.reduce((a, b) => a + b, 0) >= split.avail) return;
			const el = e.currentTarget;
			el.setPointerCapture(e.pointerId);
			// Start from the sizes as shown (the stored fractions may have given a pane less than its minimum).
			this.layout.setSizes(split.id, sizes);
			const pair = sizes[index] + sizes[index + 1];
			let last = split.horizontal ? e.clientX : e.clientY;
			this.dragKey = d.key;
			const move = (ev) =>
			{
				const pos = split.horizontal ? ev.clientX : ev.clientY;
				if (pos === last) return;
				const before = sizes[index];
				// Neither side may shrink below its minimum (or further below it, if it already was).
				const lo = Math.min(mins[index], before), hi = Math.max(pair - mins[index + 1], before);
				const a = Math.max(lo, Math.min(hi, before + pos - last));
				sizes[index] = a;
				sizes[index + 1] = pair - a;
				this.layout.setSizes(split.id, sizes);
				// Count only the movement that was applied, so the border stays under the pointer at the limits.
				last += a - before;
			};
			const end = () =>
			{
				this.dragKey = null;
				el.removeEventListener('pointermove', move);
				el.removeEventListener('pointerup', end);
				el.removeEventListener('pointercancel', end);
			};
			el.addEventListener('pointermove', move);
			el.addEventListener('pointerup', end);
			el.addEventListener('pointercancel', end);
		},
	},
};
</script>

<style scoped>
.layout {
	position: relative;
	flex: 1;
	min-height: 0;
	overflow: hidden;
	background: #2a2a38;
}
.slot {
	position: absolute;
	display: flex;
	overflow: hidden;
	background: #000;
}
.divider {
	position: absolute;
	z-index: 20;
	touch-action: none;
}
.divider.row { cursor: col-resize; }
.divider.column { cursor: row-resize; }
.divider::after {
	content: '';
	position: absolute;
	inset: 0;
	margin: auto;
	background: transparent;
}
.divider.row::after { width: 3px; }
.divider.column::after { height: 3px; }
.divider:hover::after, .divider.dragging::after { background: #4a6ea8; }
</style>
