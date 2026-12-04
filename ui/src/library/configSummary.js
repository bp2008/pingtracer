import { describeIntervalMs } from './pingRate';

/** A configuration's settings in a few short lines, for tooltips and menus (its hosts are listed separately). */
export function configDetails(cfg)
{
	const lines = [];
	const how = cfg.processName
		? (cfg.doTraceRoute ? 'Traces the route to each host it uses' : 'Pings each host it uses')
		: (cfg.doTraceRoute ? 'Traces the route' : 'Pings directly');
	lines.push(`${how} · ${describeIntervalMs(cfg.pingIntervalMs)}`);
	lines.push(`Bad above ${cfg.badThreshold} ms, worse above ${cfg.worseThreshold} ms`);
	return lines;
}

/** A configuration's hosts as one short line ("a.com, b.net and 3 more"). */
export function hostsLine(cfg, max = 2)
{
	if (cfg.processName) return `Hosts of ${cfg.processName}`;
	const hosts = cfg.hosts || [];
	if (hosts.length === 0) return 'No hosts';
	if (hosts.length <= max + 1) return hosts.join(', ');
	return `${hosts.slice(0, max).join(', ')} and ${hosts.length - max} more`;
}
