/**
 * Connection to the PingTracer server: a WebSocket, or Tauri IPC inside the PingTracer application (which passes the
 * messages on to the background service when that monitors).
 *
 * Control plane: JSON text frames, dispatched to listeners by their `type` field.
 * Data plane: binary frames.  Live ping batches are handed to the `live` listeners as a DataView (parsed by the
 * DataStore without intermediate allocations); query responses resolve the promise returned by `query()`.
 *
 * Channels: every graph on the page shares this one socket (browsers allow only a few HTTP/1.1 connections per host,
 * and each WebSocket holds one).  A graph subscribes to the channel it shows ('cfg:<guid>' or 'file:<path>');
 * subscriptions are reference-counted, so graphs showing the same channel share one, and they are renewed after a
 * reconnect.
 *
 * Also keeps an estimate of the server's clock (see `serverNow()`), because every timestamp in the data plane comes
 * from the server's monotonic clock and the live edge of the graph must agree with it exactly.
 */

export const FrameType = Object.freeze({
	LiveBatch: 0x11,
	QueryResult: 0x12,
});

const QUERY_TIMEOUT_MS = 30000;
/** How long the last subscription to a channel lingers after it ends (see subscribe). */
const UNSUBSCRIBE_DELAY_MS = 1000;

/** True inside the PingTracer application (Tauri), which talks to the page over IPC instead of a WebSocket. */
const isTauri = typeof window !== 'undefined' && !!window.__TAURI_INTERNALS__;

function clientClock()
{
	return performance.timeOrigin + performance.now();
}

class PingTracerSocket
{
	constructor()
	{
		this.ws = null;
		/** The Tauri IPC connection: { invoke, client, outbox, sending }, while connected that way. */
		this.tauri = null;
		this.tauriConnecting = false;
		this.listeners = new Map();
		this.reconnectTimer = null;
		this.reconnectDelay = 500;
		this.nextQueryId = 1;
		this.pendingQueries = new Map();
		this.connected = false;
		this.shouldConnect = false;
		/** channel -> number of subscribers on this page */
		this.channels = new Map();
		/** channel -> timer of an unsubscription about to be sent (see subscribe) */
		this.pendingUnsubscribes = new Map();

		// Clock synchronization: offset = serverClock - clientClock.
		this.clockOffset = 0;
		this.clockSamples = [];
		this.clockTimer = null;
	}

	connect()
	{
		this.shouldConnect = true;
		if (isTauri)
		{
			this._connectTauri();
			return;
		}
		if (this.ws && (this.ws.readyState === WebSocket.OPEN || this.ws.readyState === WebSocket.CONNECTING))
			return;
		const protocol = location.protocol === 'https:' ? 'wss:' : 'ws:';
		const ws = new WebSocket(`${protocol}//${location.host}/ws`);
		ws.binaryType = 'arraybuffer';
		this.ws = ws;

		ws.onopen = () => this._onOpen();
		ws.onmessage = (e) => this._onFrame(e.data);
		ws.onclose = () =>
		{
			if (this.ws !== ws) return;
			this.ws = null;
			this._onClose();
		};
		ws.onerror = () => { /* onclose follows */ };
	}

	/**
	 * Connects through Tauri's IPC when the page runs inside the PingTracer application: the same messages as over the
	 * WebSocket, received through an IPC channel (JSON arrives as an object, binary frames as an ArrayBuffer) and sent with
	 * the `send` command.
	 */
	async _connectTauri()
	{
		if (this.tauri || this.tauriConnecting) return;
		this.tauriConnecting = true;
		const early = [];
		let ready = false;
		let conn = null;
		try
		{
			const { invoke, Channel } = await import('@tauri-apps/api/core');
			const channel = new Channel();
			// Messages sent before `connect` returns are handled after onopen, as over a WebSocket.  Those of an earlier
			// connection (that ended) are ignored.
			channel.onmessage = (data) =>
			{
				if (!ready) early.push(data);
				else if (this.tauri === conn) this._onFrame(data);
			};
			const client = await invoke('connect', { onMessage: channel });
			conn = { invoke, client, outbox: [], sending: false };
			this.tauri = conn;
		}
		catch (err)
		{
			console.error('Unable to connect to PingTracer', err);
			this.tauriConnecting = false;
			if (this.shouldConnect) this._scheduleReconnect();
			return;
		}
		this.tauriConnecting = false;
		this._onOpen();
		ready = true;
		for (const data of early) this._onFrame(data);
	}

	/** Sends the queued messages in one call, after the previous call has finished, so they arrive in order. */
	async _flushTauri()
	{
		const t = this.tauri;
		if (!t || t.sending || t.outbox.length === 0) return;
		t.sending = true;
		const messages = t.outbox;
		t.outbox = [];
		let alive = true;
		try { alive = await t.invoke('send', { client: t.client, messages }); }
		catch (err) { console.error('Failed to send to PingTracer', err); }
		t.sending = false;
		// The connection is gone (PingTracer switched to or from the background service, which restarted): connect again.
		if (!alive && this.tauri === t) { this._tauriLost(); return; }
		if (t.outbox.length > 0) this._flushTauri();
	}

	/** The Tauri connection ended: the background service stopped or restarted, or PingTracer switched to or from it. */
	_tauriLost()
	{
		if (!this.tauri) return;
		this.tauri = null;
		this._onClose();
	}

	_onOpen()
	{
		this.connected = true;
		this.reconnectDelay = 500;
		this.clockSamples = [];
		for (const channel of this.channels.keys()) this.send({ action: 'subscribe', channel });
		this._emit('connected');
		this._startClockSync();
	}

	/** A message from the server: an ArrayBuffer (binary frame), JSON text, or (over Tauri IPC) an object. */
	_onFrame(data)
	{
		if (Array.isArray(data)) data = new Uint8Array(data).buffer;
		else if (ArrayBuffer.isView(data)) data = data.buffer.slice(data.byteOffset, data.byteOffset + data.byteLength);
		if (data instanceof ArrayBuffer)
		{
			try { this._handleBinary(data); }
			catch (err) { console.error('Failed to decode binary frame', err); }
			return;
		}
		let msg = data;
		if (typeof data === 'string')
		{
			try { msg = JSON.parse(data); }
			catch (err) { console.error('Bad JSON frame', err); return; }
		}
		if (msg.type === 'connectionLost')
		{
			this._tauriLost();
			return;
		}
		if (msg.type === 'time')
			this._handleTime(msg);
		else if (msg.type === 'hello' || msg.type === 'status')
			this._roughClock(msg.serverTime);
		this._emit(msg.type, msg);
	}

	_onClose()
	{
		const wasConnected = this.connected;
		this.connected = false;
		clearInterval(this.clockTimer);
		this.clockTimer = null;
		for (const p of this.pendingQueries.values())
		{
			clearTimeout(p.timer);
			p.reject(new Error('Connection closed'));
		}
		this.pendingQueries.clear();
		if (wasConnected) this._emit('disconnected');
		if (this.shouldConnect) this._scheduleReconnect();
	}

	disconnect()
	{
		this.shouldConnect = false;
		clearTimeout(this.reconnectTimer);
		this.reconnectTimer = null;
		if (this.ws) this.ws.close();
		if (this.tauri)
		{
			const t = this.tauri;
			this.tauri = null;
			t.invoke('disconnect', { client: t.client }).catch(() => { });
			this._onClose();
		}
	}

	_scheduleReconnect()
	{
		if (this.reconnectTimer) return;
		this.reconnectTimer = setTimeout(() =>
		{
			this.reconnectTimer = null;
			// Inside the application, connecting is cheap (no network), and the background service restarts within seconds.
			this.reconnectDelay = Math.min(this.reconnectDelay * 1.6, isTauri ? 2000 : 10000);
			this.connect();
		}, this.reconnectDelay);
	}

	send(obj)
	{
		if (this.tauri)
		{
			this.tauri.outbox.push(JSON.stringify(obj));
			// Messages sent in the same task go together in one call.
			if (this.tauri.outbox.length === 1) queueMicrotask(() => this._flushTauri());
			return true;
		}
		if (this.ws && this.ws.readyState === WebSocket.OPEN)
		{
			this.ws.send(JSON.stringify(obj));
			return true;
		}
		return false;
	}

	/**
	 * Subscribes to a channel's sessions; returns a function that ends the subscription.  The last subscription to a
	 * channel ends a moment later (a pane that is re-created subscribes again at once), and then the channel's data is
	 * dropped here too (a 'channelReset' to the local listeners), since the server sends everything again on the next
	 * subscription.
	 */
	subscribe(channel)
	{
		const n = this.channels.get(channel) || 0;
		this.channels.set(channel, n + 1);
		const pending = this.pendingUnsubscribes.get(channel);
		if (pending)
		{
			clearTimeout(pending);
			this.pendingUnsubscribes.delete(channel);
		}
		else if (n === 0) this.send({ action: 'subscribe', channel });
		let done = false;
		return () =>
		{
			if (done) return;
			done = true;
			const left = (this.channels.get(channel) || 1) - 1;
			if (left > 0)
			{
				this.channels.set(channel, left);
				return;
			}
			this.channels.delete(channel);
			this.pendingUnsubscribes.set(channel, setTimeout(() =>
			{
				this.pendingUnsubscribes.delete(channel);
				if (this.channels.has(channel)) return;
				this.send({ action: 'unsubscribe', channel });
				this._emit('channelReset', { type: 'channelReset', channel });
			}, UNSUBSCRIBE_DELAY_MS));
		};
	}

	on(type, cb)
	{
		if (!this.listeners.has(type)) this.listeners.set(type, []);
		this.listeners.get(type).push(cb);
		return () => this.off(type, cb);
	}

	off(type, cb)
	{
		const arr = this.listeners.get(type);
		if (!arr) return;
		const i = arr.indexOf(cb);
		if (i >= 0) arr.splice(i, 1);
	}

	_emit(type, data)
	{
		const arr = this.listeners.get(type);
		if (!arr) return;
		for (const cb of arr)
		{
			try { cb(data); }
			catch (err) { console.error(`Error in "${type}" listener`, err); }
		}
	}

	// ----- Clock -----

	/** Current time on the server's clock, in Unix epoch milliseconds. */
	serverNow()
	{
		return clientClock() + this.clockOffset;
	}

	_roughClock(serverTime)
	{
		if (typeof serverTime === 'number' && this.clockSamples.length === 0)
			this.clockOffset = serverTime - clientClock();
	}

	_startClockSync()
	{
		let burst = 0;
		const ping = () => this.send({ action: 'time', c: clientClock() });
		ping();
		const burstTimer = setInterval(() =>
		{
			if (++burst >= 5) clearInterval(burstTimer);
			ping();
		}, 250);
		this.clockTimer = setInterval(ping, 30000);
	}

	_handleTime(msg)
	{
		const now = clientClock();
		const rtt = now - msg.c;
		if (rtt < 0 || rtt > 10000) return;
		this.clockSamples.push({ rtt, offset: msg.s - (msg.c + rtt / 2) });
		if (this.clockSamples.length > 12) this.clockSamples.shift();
		// Use the sample with the lowest round trip time; it has the least uncertainty.
		let best = this.clockSamples[0];
		for (const s of this.clockSamples) if (s.rtt < best.rtt) best = s;
		this.clockOffset = best.offset;
	}

	// ----- Data plane -----

	/**
	 * Requests aggregated columns.  Column k of the result covers [(startCol + k) * msPerCol, (startCol + k + 1) * msPerCol).
	 * Resolves with { sessionId, msPerCol, startCol, colCount, hops: [{ ttl, count, col, n, lost, min, max, sum, addr, flags }] }.
	 */
	query(sessionId, msPerCol, startCol, colCount)
	{
		const qid = this.nextQueryId++;
		return new Promise((resolve, reject) =>
		{
			const timer = setTimeout(() =>
			{
				this.pendingQueries.delete(qid);
				reject(new Error('Query timed out'));
			}, QUERY_TIMEOUT_MS);
			this.pendingQueries.set(qid, { resolve, reject, timer });
			if (!this.send({ action: 'query', qid, sessionId, msPerCol, startCol, colCount }))
			{
				clearTimeout(timer);
				this.pendingQueries.delete(qid);
				reject(new Error('Not connected'));
			}
		});
	}

	_handleBinary(buf)
	{
		const view = new DataView(buf);
		const type = view.getUint8(0);
		if (type === FrameType.LiveBatch)
			this._emit('live', view);
		else if (type === FrameType.QueryResult)
			this._handleQueryResult(view);
		else
			console.warn('Unknown binary frame type', type);
	}

	_handleQueryResult(v)
	{
		let o = 1;
		const qid = v.getUint32(o, true); o += 4;
		const sessionId = v.getUint16(o, true); o += 2;
		const msPerCol = v.getUint32(o, true); o += 4;
		const startCol = v.getFloat64(o, true); o += 8;
		const colCount = v.getUint16(o, true); o += 2;
		const hopCount = v.getUint16(o, true); o += 2;
		const hops = [];
		for (let h = 0; h < hopCount; h++)
		{
			const ttl = v.getUint8(o); o += 1;
			const count = v.getUint16(o, true); o += 2;
			const col = new Uint16Array(count), n = new Uint16Array(count), lost = new Uint16Array(count);
			const min = new Uint16Array(count), max = new Uint16Array(count), addr = new Uint16Array(count);
			const sum = new Float64Array(count), flags = new Uint8Array(count);
			for (let i = 0; i < count; i++)
			{
				col[i] = v.getUint16(o, true);
				n[i] = v.getUint16(o + 2, true);
				lost[i] = v.getUint16(o + 4, true);
				min[i] = v.getUint16(o + 6, true);
				max[i] = v.getUint16(o + 8, true);
				sum[i] = v.getFloat32(o + 10, true);
				addr[i] = v.getUint16(o + 14, true);
				flags[i] = v.getUint8(o + 16);
				o += 17;
			}
			hops.push({ ttl, count, col, n, lost, min, max, sum, addr, flags });
		}
		const p = this.pendingQueries.get(qid);
		if (!p) return;
		clearTimeout(p.timer);
		this.pendingQueries.delete(qid);
		p.resolve({ sessionId, msPerCol, startCol, colCount, hops });
	}
}

const socket = new PingTracerSocket();
export default socket;
