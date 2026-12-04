/** Formats a duration in milliseconds compactly, e.g. "250 ms", "1.5 s", "12 min", "3.2 h", "4 days". */
export function formatSpan(ms)
{
	if (ms < 1000) return Math.round(ms) + ' ms';
	const s = ms / 1000;
	if (s < 60) return trim(s) + ' s';
	const m = s / 60;
	if (m < 60) return trim(m) + ' min';
	const h = m / 60;
	if (h < 48) return trim(h) + ' h';
	return trim(h / 24) + ' days';
}

function trim(v)
{
	return v >= 10 || Number.isInteger(v) ? String(Math.round(v)) : v.toFixed(1).replace(/\.0$/, '');
}

export function formatClock(ms, withMs = false)
{
	const d = new Date(ms);
	let s = d.toLocaleTimeString([], { hour: 'numeric', minute: '2-digit', second: '2-digit' });
	if (withMs) s = s.replace(/(\d+:\d+:\d+)/, `$1.${String(d.getMilliseconds()).padStart(3, '0')}`);
	return s;
}

/** Formats the time range covered by one graph column. */
export function formatColumnRange(startMs, endMs, msPerCol)
{
	const d = new Date(startMs);
	const datePart = d.toDateString() === new Date().toDateString() ? '' : d.toLocaleDateString([], { month: 'short', day: 'numeric' }) + ', ';
	if (msPerCol < 1000) return datePart + formatClock(startMs, true);
	if (msPerCol === 1000) return datePart + formatClock(startMs, false);
	return datePart + formatClock(startMs) + ' – ' + formatClock(endMs) + `  (${formatSpan(endMs - startMs)})`;
}

export function formatDateTime(ms)
{
	const d = new Date(ms);
	return d.toLocaleDateString([], { year: 'numeric', month: 'short', day: 'numeric' }) + ' ' + d.toLocaleTimeString([], { hour: 'numeric', minute: '2-digit' });
}

export function formatBytes(n)
{
	if (n < 1024) return n + ' B';
	if (n < 1024 * 1024) return (n / 1024).toFixed(1) + ' KB';
	if (n < 1024 * 1024 * 1024) return (n / 1024 / 1024).toFixed(1) + ' MB';
	return (n / 1024 / 1024 / 1024).toFixed(2) + ' GB';
}

const DAY = 86400;

/** Describes a graph data retention period given in seconds, e.g. "6 hours", "1 week", "2.5 days". */
export function formatRetention(sec)
{
	const named = { 3600: '1 hour', [DAY]: '1 day', [7 * DAY]: '1 week', [365 * DAY]: '1 year' };
	if (named[sec]) return named[sec];
	return sec >= DAY ? `${+(sec / DAY).toFixed(1)} days` : `${+(sec / 3600).toFixed(1)} hours`;
}

/**
 * The choices for "Keep graph data for", in seconds, ascending: the usual periods, and `current` too if it is not one of
 * them (a value set by hand in the settings file).
 */
export function retentionChoices(current)
{
	const opts = [3600, 6 * 3600, DAY, 3 * DAY, 7 * DAY, 30 * DAY, 90 * DAY, 365 * DAY];
	if (current > 0 && !opts.includes(current)) opts.push(current);
	return opts.sort((a, b) => a - b).map(v => ({ v, label: formatRetention(v) }));
}

/** Formats a data rate in bytes per second, e.g. "0 B/s", "850 B/s", "12.4 KB/s", "3.1 MB/s". */
export function formatRate(bytesPerSecond)
{
	const v = Math.max(0, bytesPerSecond || 0);
	if (v < 1000) return Math.round(v) + ' B/s';
	if (v < 1e6) return trim(v / 1000) + ' KB/s';
	if (v < 1e9) return trim(v / 1e6) + ' MB/s';
	return trim(v / 1e9) + ' GB/s';
}
