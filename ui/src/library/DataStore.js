/**
 * Client-side model of everything the graphs display.  Deliberately NOT reactive: Vue never sees the ping data, so
 * nothing re-renders through the reactivity system and the renderer reads typed arrays directly.
 *
 * Data is cached as time-aligned "columns".  For a zoom level of `msPerCol`, column c covers Unix time
 * [c * msPerCol, (c + 1) * msPerCol).  Because columns are aligned to absolute time, any cached column stays valid as the
 * view scrolls, and a live ping can be added to exactly one column per cached zoom level.
 *
 * Columns are cached in chunks of CHUNK_COLS, loaded from the server with column queries.  Live pings received while a
 * chunk is loading are folded into it and then superseded by the query response (the server guarantees the response
 * already includes them; see PingWebSocketHandler).
 */
import socket from './WebSocketService';

export const CHUNK_COLS = 256;
// 64 chunks x 256 columns is about a dozen screen widths per zoom level; roughly 5 KB per hop per chunk.
const MAX_CHUNKS_PER_ZOOM = 64;
// A full graph uses a few as it zooms; the overview's stepped time scales use up to seven at once.
const MAX_ZOOMS_PER_SESSION = 12;
/**
 * The server answers one query at a time, in order, so more queries in flight would only commit it to work that may be
 * stale by the time it gets to it.  Two keep it busy without waiting for a round trip between queries.
 */
const MAX_CONCURRENT_QUERIES = 2;
/** The server's limit on columns per query (PingWebSocketHandler.MaxQueryColumns), in chunks. */
const MAX_CHUNKS_PER_QUERY = 16;
/** Finer zoom levels than this many times the requested one are not used for provisional data (too many columns to add up). */
const MAX_PROVISIONAL_RATIO = 64;

const EMPTY = 0, LOADING = 1, LOADED = 2;
/** How long individual live results are kept for SessionData.recentHealth. */
const RECENT_KEEP_MS = 120000;

export const ADDR_NONE = 0xFFFF;
export const RTT_LOST = 0xFFFF;
export const FLAG_MULTI_ADDR = 1;
/** In the value of a 'host' route event: the change was an edit of the configuration. */
export const HOST_CONFIGURED = 1;

/*
 * Graph slots: a configuration's sessions are its graph slots (meta.slot, from 1), in order.  The host in a slot can
 * change (meta.occupants lists them, oldest first, with when each came: { sinceMs, key, mode, displayName, configured }),
 * and its rows continue.  A host pinged directly is in row 1.
 */

/** The host in a session's slot at time `t` (ms), or null. */
export function occupantAt(meta, t)
{
	const list = meta.occupants || [];
	let found = null;
	for (const o of list) { if (o.sinceMs <= t) found = o; else break; }
	return found || list[0] || null;
}

/** The name of the host in a session's slot at time `t`. */
export function nameAt(meta, t)
{
	const o = occupantAt(meta, t);
	return o && (meta.occupants || []).length > 1 ? (o.displayName || o.key || meta.displayName) : meta.displayName;
}

/** The host (as configured, or the address of a program's host) in a session's slot at time `t`. */
export function hostAt(meta, t)
{
	const o = occupantAt(meta, t);
	return (o && (meta.occupants || []).length > 1 ? o.key : '') || meta.target || meta.displayName;
}

/** Whether a slot had a traced route at some time (its rows are hops), though its host may be pinged directly now. */
export function everTraced(meta)
{
	return meta.mode === 'trace' || (meta.occupants || []).some(o => o.mode === 'trace');
}

/** How many graph slots a run of a configuration gives hosts: one per host listed (once each); none for a program. */
export function slotCount(cfg)
{
	if (!cfg || (cfg.processName || '').trim()) return 0;
	const seen = new Set();
	for (const h of cfg.hosts || [])
		for (const p of String(typeof h === 'string' ? h : (h && h.hostname) || '').split(/[,\s]+/))
			if (p.trim()) seen.add(p.trim().toLowerCase());
	return seen.size;
}

/** Aggregated statistics for up to CHUNK_COLS columns of one hop. */
export class HopChunk
{
	constructor()
	{
		this.n = new Uint16Array(CHUNK_COLS);
		this.lost = new Uint16Array(CHUNK_COLS);
		this.min = new Uint16Array(CHUNK_COLS);
		this.max = new Uint16Array(CHUNK_COLS);
		this.sum = new Float64Array(CHUNK_COLS);
		this.addr = new Uint16Array(CHUNK_COLS).fill(ADDR_NONE);
		this.flags = new Uint8Array(CHUNK_COLS);
		/** Incremented on every change; lets readers cache summaries of this chunk. */
		this.version = 0;
	}

	add(i, rtt, addr)
	{
		this.version++;
		if (this.n[i] === 0)
		{
			this.min[i] = 0xFFFF;
			this.max[i] = 0;
			this.addr[i] = ADDR_NONE;
		}
		if (this.n[i] < 0xFFFF) this.n[i]++;
		if (rtt === RTT_LOST)
		{
			if (this.lost[i] < 0xFFFF) this.lost[i]++;
			return;
		}
		this.sum[i] += rtt;
		if (rtt < this.min[i]) this.min[i] = rtt;
		if (rtt > this.max[i]) this.max[i] = rtt;
		const a = this.addr[i];
		if (a === ADDR_NONE) this.addr[i] = addr;
		else if (a !== addr)
		{
			this.flags[i] |= FLAG_MULTI_ADDR;
			this.addr[i] = addr; // the most recent responder wins for live data
		}
	}

	remove(i, rtt)
	{
		if (this.n[i] === 0) return;
		this.version++;
		this.n[i]--;
		if (rtt === RTT_LOST)
		{
			if (this.lost[i] > 0) this.lost[i]--;
		}
		else
			this.sum[i] = Math.max(0, this.sum[i] - rtt);
		if (this.n[i] === 0)
		{
			this.lost[i] = 0;
			this.sum[i] = 0;
			this.flags[i] = 0;
			this.addr[i] = ADDR_NONE;
		}
		else if (this.n[i] === this.lost[i])
		{
			this.sum[i] = 0;
			this.addr[i] = ADDR_NONE;
		}
	}
}

/**
 * Adds column `j` of hop chunk `src` into column `i` of hop chunk `t` (used for provisional data).  The address is the
 * one with the most replies among the merged columns; columns with different addresses are flagged as multi-address.
 */
function mergeColumn(t, i, src, j)
{
	const n = src.n[j], lost = src.lost[j], succ = n - lost;
	if (t.n[i] === 0)
	{
		t.min[i] = 0xFFFF;
		t.max[i] = 0;
		t.addr[i] = ADDR_NONE;
	}
	const tSucc = t.n[i] - t.lost[i];
	t.n[i] = Math.min(0xFFFF, t.n[i] + n);
	t.lost[i] = Math.min(t.n[i], t.lost[i] + lost);
	t.flags[i] |= src.flags[j];
	if (succ === 0) return;
	t.sum[i] += src.sum[j];
	if (src.min[j] < t.min[i]) t.min[i] = src.min[j];
	if (src.max[j] > t.max[i]) t.max[i] = src.max[j];
	const a = src.addr[j];
	if (a === ADDR_NONE) return;
	if (t.addr[i] === ADDR_NONE) t.addr[i] = a;
	else if (t.addr[i] !== a)
	{
		t.flags[i] |= FLAG_MULTI_ADDR;
		if (succ > tSucc) t.addr[i] = a;
	}
}

class Chunk
{
	constructor(index)
	{
		this.index = index;
		this.state = EMPTY;
		/** @type {Map<number, HopChunk>} ttl -> data */
		this.hops = new Map();
		this.touched = 0;
		this.generation = 0;
	}

	hop(ttl, create)
	{
		let h = this.hops.get(ttl);
		if (!h && create)
		{
			h = new HopChunk();
			this.hops.set(ttl, h);
		}
		return h;
	}
}

class ZoomCache
{
	constructor(msPerCol)
	{
		this.msPerCol = msPerCol;
		/** @type {Map<number, Chunk>} */
		this.chunks = new Map();
		this.touched = 0;
		/** Provisional data for chunks that are not loaded yet: chunk index -> { version, hops } (see DataStore.viewHops). */
		this.prov = new Map();
	}
}

export class SessionData
{
	constructor(meta)
	{
		this.id = meta.id;
		this.meta = meta;
		/** The subscription channel the session belongs to ('cfg:<guid>' or 'file:<path>'; see PingWebSocketHandler). */
		this.channel = meta.channel || '';
		/** @type {Map<number, {ip: string, host: string}>} */
		this.addresses = new Map();
		/** Route events sorted by time: { t, kind: 'addr'|'dest'|'target', ttl, value, initial } */
		this.routeEvents = [];
		/** ttl -> array of address ids in order of first appearance at that hop */
		this.hopAddresses = new Map();
		this.repliedTtls = new Set(meta.repliedTtls || []);
		/** @type {Map<number, ZoomCache>} */
		this.zooms = new Map();
		/** Ids of every address the session has pinged as its destination (its host name can resolve differently over time). */
		this.targetAddrIds = new Set();
		/**
		 * ttl -> recent live results { t: send time, rtt }, not necessarily in time order: a loss is only reported once
		 * the ping has timed out, after the replies to later pings.
		 */
		this.recent = new Map();
		/** viewer -> the touch counter of its latest ensure call (see DataStore.ensure). */
		this.wants = new Map();
	}

	_noteRecent(ttl, kind, t, rtt)
	{
		let list = this.recent.get(ttl);
		if (kind !== 0)
		{
			// A result withdrawn by the server.
			if (!list) return;
			for (let i = list.length - 1; i >= 0; i--)
				if (list[i].t === t && list[i].rtt === rtt) { list.splice(i, 1); break; }
			return;
		}
		if (!list) this.recent.set(ttl, list = []);
		list.push({ t, rtt });
		if (list.length >= (list.pruneAt || 256))
		{
			const kept = list.filter(r => r.t >= t - RECENT_KEEP_MS);
			kept.pruneAt = Math.max(256, kept.length * 2);
			this.recent.set(ttl, kept);
		}
	}

	/**
	 * Summarizes a hop's recent live results at time `now`, for the live strip.  Showing only the newest result would hide
	 * loss: a lost ping is reported a timeout after it was sent, while replies to later pings keep arriving.  So loss is
	 * counted only among pings old enough that their outcome is final (sent more than the timeout, plus a margin, ago),
	 * over a span of several intervals, while latency comes from all recent replies.  Returns null without results.
	 *   n, lost: final pings in the span and how many of them were lost
	 *   replies, avg: replies since the span began and their average round trip time
	 *   overdue: no reply for a while although the hop was answering (the ping outcomes are not final yet)
	 */
	recentHealth(ttl, now)
	{
		const list = this.recent.get(ttl);
		if (!list || list.length === 0) return null;
		const interval = this.meta.intervalMs || 1000, timeout = this.meta.timeoutMs || 4000;
		const finalTo = now - timeout - 1000, finalFrom = finalTo - Math.max(5000, interval * 5);
		let n = 0, lost = 0, replies = 0, sum = 0, newestReply = -Infinity;
		for (const r of list)
		{
			if (r.t < finalFrom) continue;
			const final = r.t <= finalTo;
			if (final) n++;
			if (r.rtt === RTT_LOST)
			{
				if (final) lost++;
				continue;
			}
			replies++;
			sum += r.rtt;
			if (r.t > newestReply) newestReply = r.t;
		}
		const overdue = replies >= 2 && now - newestReply > Math.max(2 * interval, 1500) + 500;
		return { n, lost, replies, avg: replies > 0 ? sum / replies : null, overdue };
	}

	/** True if an address id is (or was) the session's destination. */
	isTargetAddr(addrId)
	{
		return addrId !== ADDR_NONE && this.targetAddrIds.has(addrId);
	}

	/** Recomputes the destination address ids from the session's target addresses. */
	_updateTargets()
	{
		const ips = new Set(this.meta.targets || []);
		if (this.meta.target) ips.add(this.meta.target);
		this.targetAddrIds.clear();
		for (const [id, a] of this.addresses)
			if (ips.has(a.ip)) this.targetAddrIds.add(id);
	}

	/** Index of an address among the addresses seen at a hop (0 for the first), used to pick a stable color. */
	addressIndexAtHop(ttl, addrId)
	{
		const list = this.hopAddresses.get(ttl);
		if (!list) return 0;
		const i = list.indexOf(addrId);
		return i < 0 ? 0 : i;
	}

	_noteHopAddress(ttl, addrId)
	{
		let list = this.hopAddresses.get(ttl);
		if (!list) this.hopAddresses.set(ttl, list = []);
		if (!list.includes(addrId)) list.push(addrId);
	}
}

class DataStore
{
	constructor()
	{
		/** @type {Map<number, SessionData>} */
		this.sessions = new Map();
		/** Session ids in display order. */
		this.order = [];
		this.listeners = new Set();
		this.activeQueries = 0;
		this.queryQueue = [];
		this.touchCounter = 0;
		/** Incremented whenever metadata changes (sessions, addresses, route events). */
		this.metaVersion = 0;
		/** channel -> its own metadata version, so that a change in one channel does not redraw the graphs of others. */
		this.channelMeta = new Map();
		/** Incremented whenever any cached column changes; provisional data built before then is rebuilt. */
		this.dataVersion = 0;

		socket.on('channelReset', (m) => this._onChannelReset(m.channel));
		socket.on('session', (m) => this._onSession(m));
		socket.on('addresses', (m) => this._onAddresses(m));
		socket.on('routeEvents', (m) => this._onRouteEvents(m));
		socket.on('live', (v) => this._onLive(v));
		socket.on('disconnected', () => this.clear());
	}

	/**
	 * Subscribes to changes. The callback receives one of:
	 *   { type: 'meta', channel }  (channel null: every channel)
	 *   { type: 'columns', sessionId, msPerCol, c0, c1 }  (columns [c0, c1) changed)
	 */
	subscribe(cb)
	{
		this.listeners.add(cb);
		return () => this.listeners.delete(cb);
	}

	_notify(change)
	{
		for (const cb of this.listeners) cb(change);
	}

	/** Notes a metadata change in a channel (null: in every channel). */
	_meta(channel)
	{
		this.metaVersion++;
		if (channel == null)
			for (const k of this.channelMeta.keys()) this.channelMeta.set(k, this.metaVersion);
		else
			this.channelMeta.set(channel, this.metaVersion);
		this._notify({ type: 'meta', channel: channel == null ? null : channel });
	}

	/** Changes whenever the metadata of a channel's sessions changes. */
	metaVersionOf(channel)
	{
		let v = this.channelMeta.get(channel);
		if (v === undefined) this.channelMeta.set(channel, v = this.metaVersion);
		return v;
	}

	clear()
	{
		this.sessions.clear();
		this.order = [];
		this.queryQueue = [];
		this._meta(null);
	}

	/** The sessions of a channel, in display order. */
	getSessions(channel)
	{
		const list = [];
		for (const id of this.order)
		{
			const s = this.sessions.get(id);
			if (s && s.channel === channel) list.push(s);
		}
		return list;
	}

	// ----- Control-plane messages -----

	_onChannelReset(channel)
	{
		for (const [id, s] of this.sessions)
			if (s.channel === channel) this.sessions.delete(id);
		this.order = this.order.filter(id => this.sessions.has(id));
		this.queryQueue = this.queryQueue.filter(q => q.s.channel !== channel);
		this._meta(channel);
	}

	/** Forgets what a viewer (a graph that is going away) wanted loaded; see ensure. */
	forgetViewer(viewer)
	{
		for (const s of this.sessions.values()) s.wants.delete(viewer);
	}

	_onSession(m)
	{
		let s = this.sessions.get(m.id);
		if (!s)
		{
			s = new SessionData(m);
			this.sessions.set(m.id, s);
			this.order.push(m.id);
			// A configuration's sessions in slot order (a stable sort: those of other channels keep theirs).
			this.order.sort((a, b) => ((this.sessions.get(a).meta.slot || 0) - (this.sessions.get(b).meta.slot || 0)));
		}
		else
		{
			const endChanged = s.meta.endMs !== m.endMs;
			s.meta = m;
			s.repliedTtls = new Set(m.repliedTtls || []);
			s._updateTargets();
			if (endChanged)
			{
				// Chunks that were assumed empty because they were in the future may now be in range; reload them.
				for (const z of s.zooms.values())
					for (const c of z.chunks.values())
						if (c.state === LOADED && c.assumedEmpty) c.state = EMPTY;
				this.dataVersion++;
			}
		}
		this._meta(s.channel);
	}

	_onAddresses(m)
	{
		const s = this.sessions.get(m.sessionId);
		if (!s) return;
		for (const a of m.items)
		{
			const prev = s.addresses.get(a.id);
			s.addresses.set(a.id, { ip: a.ip || (prev && prev.ip) || '', host: a.host || (prev && prev.host) || '' });
		}
		s._updateTargets();
		this._meta(s.channel);
	}

	_onRouteEvents(m)
	{
		const s = this.sessions.get(m.sessionId);
		if (!s) return;
		for (const e of m.items)
		{
			s.routeEvents.push(e);
			if (e.kind === 'addr') s._noteHopAddress(e.ttl, e.value);
		}
		// Events normally arrive in order; keep the array sorted regardless.
		const arr = s.routeEvents;
		for (let i = arr.length - m.items.length; i > 0 && i < arr.length; i++)
		{
			if (arr[i - 1].t > arr[i].t)
			{
				arr.sort((a, b) => a.t - b.t);
				break;
			}
		}
		this._meta(s.channel);
	}

	// ----- Live data -----

	_onLive(v)
	{
		const count = v.getUint16(1, true);
		let o = 3;
		// Track the changed column range per (session, zoom) to send one notification each.
		const dirty = new Map();
		for (let i = 0; i < count; i++, o += 16)
		{
			const sessionId = v.getUint16(o, true);
			const ttl = v.getUint8(o + 2);
			const kind = v.getUint8(o + 3);
			const t = v.getFloat64(o + 4, true);
			const rtt = v.getUint16(o + 12, true);
			const addr = v.getUint16(o + 14, true);
			const s = this.sessions.get(sessionId);
			if (!s) continue;
			s._noteRecent(ttl, kind, t, rtt);
			if (kind === 0 && rtt !== RTT_LOST && !s.repliedTtls.has(ttl))
			{
				s.repliedTtls.add(ttl);
				this._meta(s.channel);
			}
			for (const z of s.zooms.values())
			{
				const col = Math.floor(t / z.msPerCol);
				const ci = Math.floor(col / CHUNK_COLS);
				const chunk = z.chunks.get(ci);
				if (!chunk || chunk.state === EMPTY) continue;
				const h = chunk.hop(ttl, kind === 0);
				if (!h) continue;
				const i2 = col - ci * CHUNK_COLS;
				if (kind === 0) h.add(i2, rtt, addr);
				else h.remove(i2, rtt);
				const key = sessionId + ':' + z.msPerCol;
				const d = dirty.get(key);
				if (!d) dirty.set(key, { sessionId, msPerCol: z.msPerCol, c0: col, c1: col + 1 });
				else
				{
					if (col < d.c0) d.c0 = col;
					if (col + 1 > d.c1) d.c1 = col + 1;
				}
			}
		}
		if (dirty.size > 0) this.dataVersion++;
		for (const d of dirty.values())
			this._notify({ type: 'columns', ...d });
	}

	// ----- Column access -----

	_zoom(s, msPerCol)
	{
		let z = s.zooms.get(msPerCol);
		if (!z)
		{
			z = new ZoomCache(msPerCol);
			s.zooms.set(msPerCol, z);
			if (s.zooms.size > MAX_ZOOMS_PER_SESSION)
			{
				let oldest = null;
				for (const zz of s.zooms.values())
					if (zz !== z && (!oldest || zz.touched < oldest.touched)) oldest = zz;
				if (oldest) s.zooms.delete(oldest.msPerCol);
			}
		}
		z.touched = ++this.touchCounter;
		return z;
	}

	/**
	 * Makes sure columns [c0, c1] of a session at a zoom level are loaded or loading.  Returns true if all are loaded.
	 *
	 * The chunks named by a viewer's latest call for a session (the view plus one chunk on each side) are the ones it
	 * wants.  Queries still waiting to be sent for chunks that no viewer wants any more are dropped, so after a quick
	 * series of zoom steps or a jump the server works only on what is on screen now.  (Several graphs can show the same
	 * session; `viewer` tells them apart.)  A viewer that never pans (a waterfall) passes `prefetch` false.
	 */
	ensure(sessionId, msPerCol, c0, c1, serverNow, viewer = null, prefetch = true)
	{
		const s = this.sessions.get(sessionId);
		if (!s) return true;
		const z = this._zoom(s, msPerCol);
		const touch = ++this.touchCounter;
		s.wants.set(viewer, touch);
		const first = Math.floor(c0 / CHUNK_COLS), last = Math.floor(c1 / CHUNK_COLS);
		const sessionEnd = s.meta.endMs != null ? s.meta.endMs : serverNow + 60000;
		let allLoaded = true;
		const urgent = [];
		let run = null; // consecutive visible chunks to load: one query, so they appear together
		const prefetches = [];
		// Prefetch one chunk on each side so panning does not immediately hit unloaded data.
		const side = prefetch ? 1 : 0;
		for (let ci = first - side; ci <= last + side; ci++)
		{
			let chunk = z.chunks.get(ci);
			if (!chunk)
			{
				chunk = new Chunk(ci);
				z.chunks.set(ci, chunk);
			}
			chunk.touched = touch;
			const visible = ci >= first && ci <= last;
			let queue = false;
			if (chunk.state === EMPTY)
			{
				const startMs = ci * CHUNK_COLS * msPerCol;
				const endMs = (ci + 1) * CHUNK_COLS * msPerCol;
				if (startMs > sessionEnd || endMs <= s.meta.startMs)
				{
					// Nothing can exist here yet (or ever). Live data will fill it in if it is in the future.
					chunk.state = LOADED;
					chunk.assumedEmpty = true;
					z.prov.delete(ci);
				}
				else
				{
					chunk.state = LOADING;
					queue = true;
				}
			}
			if (queue && visible)
			{
				if (!run) urgent.push(run = []);
				run.push(chunk);
				if (run.length === MAX_CHUNKS_PER_QUERY) run = null;
			}
			else
			{
				run = null;
				if (queue) prefetches.push([chunk]);
			}
			if (visible && chunk.state !== LOADED) allLoaded = false;
		}
		if (urgent.length > 0) this.queryQueue.unshift(...urgent.map(chunks => ({ s, z, chunks })));
		for (const chunks of prefetches) this.queryQueue.push({ s, z, chunks });
		if (urgent.length > 0 || prefetches.length > 0) this._pumpQueries();
		this._evict(z);
		return allLoaded;
	}

	_evict(z)
	{
		if (z.chunks.size <= MAX_CHUNKS_PER_ZOOM) return;
		const list = [...z.chunks.values()].filter(c => c.state !== LOADING).sort((a, b) => a.touched - b.touched);
		let excess = z.chunks.size - MAX_CHUNKS_PER_ZOOM;
		for (const c of list)
		{
			if (excess-- <= 0) break;
			z.chunks.delete(c.index);
			z.prov.delete(c.index);
		}
	}

	_pumpQueries()
	{
		while (this.activeQueries < MAX_CONCURRENT_QUERIES && this.queryQueue.length > 0)
		{
			const { s, z, chunks } = this.queryQueue.shift();
			const current = this.sessions.get(s.id) === s && s.zooms.get(z.msPerCol) === z;
			// Not wanted any more (the view moved on, or the data was discarded while the query waited): drop it.  Chunks
			// left in the LOADING state go back to EMPTY so that they are requested again if they come back into view.
			// (A chunk touched by several viewers has the latest one's touch, so it is wanted if it has any viewer's.)
			const wanted = new Set(s.wants.values());
			if (!current || !chunks.some(c => wanted.has(c.touched) && z.chunks.get(c.index) === c))
			{
				for (const c of chunks) if (c.state === LOADING) c.state = EMPTY;
				continue;
			}
			this.activeQueries++;
			const generations = chunks.map(c => ++c.generation);
			const firstCol = chunks[0].index * CHUNK_COLS;
			socket.query(s.id, z.msPerCol, firstCol, chunks.length * CHUNK_COLS)
				.then((res) =>
				{
					// Applied synchronously in the same task as the message, before any later live batch is processed.
					const fresh = chunks.map((c, k) => c.generation === generations[k] && z.chunks.get(c.index) === c);
					if (!fresh.includes(true)) return;
					chunks.forEach((c, k) => { if (fresh[k]) c.hops.clear(); });
					for (const hop of res.hops)
					{
						let k = -1, h = null;
						for (let i = 0; i < hop.count; i++)
						{
							const col = hop.col[i];
							const kk = Math.floor(col / CHUNK_COLS);
							if (kk !== k)
							{
								k = kk;
								h = k < chunks.length && fresh[k] ? chunks[k].hop(hop.ttl, true) : null;
							}
							if (h === null) continue;
							const c = col - k * CHUNK_COLS;
							h.n[c] = hop.n[i];
							h.lost[c] = hop.lost[i];
							h.min[c] = hop.min[i];
							h.max[c] = hop.max[i];
							h.sum[c] = hop.sum[i];
							h.addr[c] = hop.addr[i];
							h.flags[c] = hop.flags[i];
						}
					}
					let c0 = Infinity, c1 = -Infinity;
					chunks.forEach((c, k) =>
					{
						if (!fresh[k]) return;
						c.state = LOADED;
						c.assumedEmpty = false;
						z.prov.delete(c.index);
						c0 = Math.min(c0, c.index * CHUNK_COLS);
						c1 = Math.max(c1, (c.index + 1) * CHUNK_COLS);
					});
					this.dataVersion++;
					this._notify({ type: 'columns', sessionId: s.id, msPerCol: z.msPerCol, c0, c1, bulk: true });
				}, () =>
				{
					chunks.forEach((c, k) => { if (c.generation === generations[k] && c.state === LOADING) c.state = EMPTY; });
				})
				.finally(() =>
				{
					this.activeQueries--;
					this._pumpQueries();
				});
		}
	}

	/** True if chunk `ci` of a session's zoom level has been loaded (it may also hold live data received since). */
	isLoaded(session, msPerCol, ci)
	{
		const z = session.zooms.get(msPerCol);
		const c = z ? z.chunks.get(ci) : undefined;
		return c !== undefined && c.state === LOADED;
	}

	/**
	 * The hop data to display for chunk `ci` of a session's zoom level (a Map of ttl -> HopChunk), or null if there is none.
	 *
	 * That is the chunk itself once it has loaded.  Until then it is provisional data made from the other zoom levels in
	 * the cache: finer columns added up, or coarser ones repeated.  So while a zoom step or a jump waits for the server,
	 * the graph and the row labels show (approximately) the same data as before instead of going blank.  Provisional data
	 * is rebuilt whenever any cached data changed, and must not be modified.
	 */
	viewHops(session, msPerCol, ci)
	{
		const z = session.zooms.get(msPerCol);
		if (!z) return null;
		const chunk = z.chunks.get(ci);
		if (chunk && chunk.state === LOADED) return chunk.hops;
		let p = z.prov.get(ci);
		if (!p || p.version !== this.dataVersion)
		{
			if (z.prov.size >= MAX_CHUNKS_PER_ZOOM) z.prov.clear();
			p = { version: this.dataVersion, hops: this._buildProvisional(session, msPerCol, ci) };
			z.prov.set(ci, p);
		}
		// A chunk still loading may hold live pings received meanwhile; show those if nothing else covers it.
		if (p.hops === null && chunk && chunk.hops.size > 0) return chunk.hops;
		return p.hops;
	}

	_buildProvisional(s, ms, ci)
	{
		// Sources: the nearest finer levels first (their columns add up to nearly the right thing), then coarser ones.
		const finer = [], coarser = [];
		for (const z of s.zooms.values())
		{
			if (z.msPerCol < ms && ms / z.msPerCol <= MAX_PROVISIONAL_RATIO) finer.push(z);
			else if (z.msPerCol > ms) coarser.push(z);
		}
		if (finer.length === 0 && coarser.length === 0) return null;
		finer.sort((a, b) => b.msPerCol - a.msPerCol);
		coarser.sort((a, b) => a.msPerCol - b.msPerCol);

		const base = ci * CHUNK_COLS;
		const covered = new Uint8Array(CHUNK_COLS);
		const jFirst = new Float64Array(CHUNK_COLS), jLast = new Float64Array(CHUNK_COLS);
		let remaining = CHUNK_COLS;
		let out = null;
		for (const z of finer.concat(coarser))
		{
			if (remaining === 0) break;
			const m = z.msPerCol;
			const loadedChunk = (k) => { const c = z.chunks.get(k); return c !== undefined && c.state === LOADED ? c : null; };
			// Source columns that make up each target column: for a finer level, those that start inside it; for a coarser
			// level, the one that contains its start.  The target column is covered only if all of them are loaded.
			const take = [];
			for (let i = 0; i < CHUNK_COLS; i++)
			{
				if (covered[i]) continue;
				const t0 = (base + i) * ms;
				let a, b;
				if (m < ms) { a = Math.ceil(t0 / m); b = Math.ceil((t0 + ms) / m) - 1; }
				else a = b = Math.floor(t0 / m);
				if (b < a) continue;
				let ok = true;
				for (let k = Math.floor(a / CHUNK_COLS); k <= Math.floor(b / CHUNK_COLS) && ok; k++) ok = loadedChunk(k) !== null;
				if (!ok) continue;
				covered[i] = 1;
				remaining--;
				jFirst[i] = a;
				jLast[i] = b;
				take.push(i);
			}
			if (take.length === 0) continue;
			if (!out) out = new Map();
			for (const i of take)
			{
				for (let j = jFirst[i]; j <= jLast[i]; j++)
				{
					const k = Math.floor(j / CHUNK_COLS);
					const src = loadedChunk(k);
					const jj = j - k * CHUNK_COLS;
					for (const [ttl, h] of src.hops)
					{
						const n = h.n[jj];
						if (n === 0) continue;
						let t = out.get(ttl);
						if (!t) out.set(ttl, t = new HopChunk());
						mergeColumn(t, i, h, jj);
					}
				}
			}
		}
		return out;
	}

	/** Invalidates all cached columns (e.g. after a reconnect). */
	invalidateAll()
	{
		for (const s of this.sessions.values()) s.zooms.clear();
		this._meta(null);
	}
}

const dataStore = new DataStore();
export default dataStore;
