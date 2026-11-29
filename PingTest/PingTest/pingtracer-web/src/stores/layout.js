import { defineStore } from 'pinia';
import { ref, watch } from 'vue';

/**
 * The page's layout: a tree of panes, each showing one configuration (or a saved session), split side by side or one
 * above the other with draggable borders.  Kept in localStorage, so each browser has its own layout.
 *
 * This grid is an experiment (see ui-roadmap.md); it is expected to give way to an overview page of waterfalls.
 *
 * Nodes:
 *   { type: 'pane', id, guid, file }   guid: the configuration shown; file: a saved session being viewed instead (or null)
 *   { type: 'split', id, dir: 'row' | 'column', sizes: [fractions adding up to 1], children: [nodes] }
 */
const STORAGE_KEY = 'pingtracer.layout';
/** Smallest share of a split a pane may be dragged down to. */
export const MIN_FRACTION = 0.05;

function storageGet(key) { try { return localStorage.getItem(key); } catch { return null; } }
function storageSet(key, value) { try { localStorage.setItem(key, value); } catch { /* storage unavailable */ } }

let nextId = 1;
function newId() { return 'n' + (nextId++) + '-' + Math.random().toString(36).slice(2, 7); }

function makePane(guid = null) { return { type: 'pane', id: newId(), guid, file: null }; }

/** Checks and repairs a layout read from storage; returns null if it is unusable. */
function sanitize(node, depth = 0)
{
	if (!node || typeof node !== 'object' || depth > 12) return null;
	if (node.type === 'pane')
		return { type: 'pane', id: newId(), guid: typeof node.guid === 'string' ? node.guid : null, file: typeof node.file === 'string' ? node.file : null };
	if (node.type !== 'split' || !Array.isArray(node.children)) return null;
	const children = node.children.map(c => sanitize(c, depth + 1)).filter(Boolean);
	if (children.length === 0) return null;
	if (children.length === 1) return children[0];
	let sizes = Array.isArray(node.sizes) && node.sizes.length === node.children.length ? node.sizes.map(Number) : null;
	if (!sizes || sizes.some(s => !(s > 0)) || children.length !== node.children.length) sizes = children.map(() => 1);
	const total = sizes.reduce((a, b) => a + b, 0);
	return { type: 'split', id: newId(), dir: node.dir === 'column' ? 'column' : 'row', sizes: sizes.map(s => s / total), children };
}

export const useLayoutStore = defineStore('layout', () =>
{
	let restored;
	try { restored = sanitize(JSON.parse(storageGet(STORAGE_KEY))); } catch { restored = null; }
	/** True when there was no saved layout, so the first pane still needs a configuration chosen for it. */
	const isNew = ref(!restored);
	const root = ref(restored || makePane());
	/** The pane that keyboard shortcuts go to (the last one clicked or focused). */
	const activePaneId = ref(null);
	/** paneId -> { onKeyDown(e) } registered by mounted panes. */
	const handlers = new Map();

	watch(root, (r) => storageSet(STORAGE_KEY, JSON.stringify(r)), { deep: true });

	/** Calls fn(node, parent, index) for every node. */
	function walk(fn, node = root.value, parent = null, index = -1)
	{
		fn(node, parent, index);
		if (node.type === 'split') node.children.forEach((c, i) => walk(fn, c, node, i));
	}

	function panes()
	{
		const list = [];
		walk(n => { if (n.type === 'pane') list.push(n); });
		return list;
	}

	function find(id)
	{
		let found = null;
		walk((n, parent, index) => { if (n.id === id) found = { node: n, parent, index }; });
		return found;
	}

	/** Splits a pane in two: 'row' puts the new pane to its right, 'column' below it.  Returns the new pane. */
	function split(paneId, dir, guid = null)
	{
		const f = find(paneId);
		if (!f) return null;
		const pane = makePane(guid);
		const { node, parent, index } = f;
		if (parent && parent.dir === dir)
		{
			// Share the pane's space with the new one.
			const half = parent.sizes[index] / 2;
			parent.children.splice(index + 1, 0, pane);
			parent.sizes.splice(index, 1, half, half);
		}
		else
		{
			const s = { type: 'split', id: newId(), dir, sizes: [0.5, 0.5], children: [node, pane] };
			if (parent) parent.children[index] = s;
			else root.value = s;
		}
		activePaneId.value = pane.id;
		return pane;
	}

	/** Removes a pane; its space goes to its neighbors.  The last pane cannot be closed. */
	function close(paneId)
	{
		const f = find(paneId);
		if (!f || !f.parent) return;
		const { parent, index } = f;
		const share = parent.sizes[index];
		parent.children.splice(index, 1);
		parent.sizes.splice(index, 1);
		const rest = parent.sizes.reduce((a, b) => a + b, 0);
		for (let i = 0; i < parent.sizes.length; i++) parent.sizes[i] += share * parent.sizes[i] / rest;
		if (parent.children.length === 1)
		{
			const only = parent.children[0];
			const pf = find(parent.id);
			if (pf.parent)
			{
				// A split inside a split of the same direction merges into it.
				if (only.type === 'split' && only.dir === pf.parent.dir)
				{
					const s = pf.parent.sizes[pf.index];
					pf.parent.children.splice(pf.index, 1, ...only.children);
					pf.parent.sizes.splice(pf.index, 1, ...only.sizes.map(x => x * s));
				}
				else pf.parent.children[pf.index] = only;
			}
			else root.value = only;
		}
		if (activePaneId.value === paneId) activePaneId.value = null;
		handlers.delete(paneId);
	}

	/** Moves the border after child `i` of a split by `delta` (a fraction of the split's size). */
	function resize(splitId, i, delta, minFraction = MIN_FRACTION)
	{
		const f = find(splitId);
		if (!f || f.node.type !== 'split') return;
		const sizes = f.node.sizes;
		const pair = sizes[i] + sizes[i + 1];
		const a = Math.max(minFraction, Math.min(pair - minFraction, sizes[i] + delta));
		sizes[i] = a;
		sizes[i + 1] = pair - a;
	}

	function paneCount() { return panes().length; }

	/** Changes what a pane shows: { guid, file }. */
	function setPane(paneId, patch)
	{
		const f = find(paneId);
		if (f && f.node.type === 'pane') Object.assign(f.node, patch);
	}

	return { root, isNew, activePaneId, handlers, panes, find, split, close, resize, paneCount, setPane };
});
