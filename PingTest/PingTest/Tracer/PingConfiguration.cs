using System;
using System.Collections.Generic;
using System.Xml.Serialization;

namespace PingTracer.Tracer
{
	/// <summary>
	/// Describes a distinct set of hosts and monitoring options.  Replaces <see cref="HostSettings"/>.
	/// </summary>
	public class PingConfiguration
	{
		/// <summary>
		/// A unique identifier for this configuration, used for programmatic identification.
		/// </summary>
		public string guid = Guid.NewGuid().ToString();
		/// <summary>
		/// The user-facing unique name of the configuration.
		/// </summary>
		public string displayName = "";
		/// <summary>
		/// A list of hosts to monitor.
		/// </summary>
		public List<Host> hosts = new List<Host>();

		// --- Monitoring options (carried over from HostSettings) ---

		/// <summary>
		/// Milliseconds between pings, or 0 while paused (the configuration can run while paused: it sends no pings until the
		/// interval is raised again).  Otherwise from <see cref="MinPingIntervalMs"/> to <see cref="MaxPingIntervalMs"/>.
		/// </summary>
		public int pingIntervalMs = 1000;
		/// <summary>
		/// True if the configuration editor shows the interval as a number of milliseconds instead of the ping rate slider.
		/// Only the editor uses this.
		/// </summary>
		public bool pingIntervalCustom = false;
		/// <summary>The shortest interval between pings, in milliseconds.</summary>
		public const int MinPingIntervalMs = 100;
		/// <summary>The longest interval between pings, in milliseconds (one day).</summary>
		public const int MaxPingIntervalMs = 86_400_000;

		/// <summary>The ping rate of PingTracer 2.x (pings or seconds, per <see cref="legacyPingsPerSecond"/>).  Read from an
		/// old hosts.cfg and converted to <see cref="pingIntervalMs"/> by <see cref="ApplyLegacyRate"/>; never saved.</summary>
		[XmlElement("rate")]
		public int? legacyRate;
		/// <summary>See <see cref="legacyRate"/>.</summary>
		[XmlElement("pingsPerSecond")]
		public bool? legacyPingsPerSecond;
		public bool doTraceRoute = true;
		public bool reverseDnsLookup = true;
		/// <summary>
		/// If true, prefer IPv4 addresses when DNS returns both IPv4 and IPv6. Applies to all hosts in this configuration.
		/// </summary>
		public bool preferIPv4 = true;
		/// <summary>
		/// If true, addresses that responded to the intial traceroute but refuse to respond to regular pings will continue to be monitored indefinitely.  If false, such addresses will be removed from monitoring after a timeout period.  This only applies to traceroute hops, not the main hosts being pinged.
		/// </summary>
		public bool monitorUnresponsiveHops = false;
		/// <summary>
		/// How much graph data to keep, measured in monitoring time (time this configuration was running), not calendar time,
		/// or 0 to use the global <see cref="Settings.globalDataRetentionSeconds"/> (see <see cref="Settings.RetentionSecondsFor"/>).
		/// See <see cref="PingTracer.Storage.ConfigDataSet"/>.
		/// </summary>
		public long dataRetentionOverrideSeconds = 0;

		// --- Graph display options ---

		public bool drawServerNames = true;
		public bool drawLastPing = true;
		public bool drawAverage = true;
		public bool drawJitter = false;
		public bool drawMinMax = false;
		public bool drawPacketLoss = true;
		public bool drawLimitText = false;
		public int badThreshold = 100;
		public int worseThreshold = 200;
		public int upperLimit = 300;
		public int lowerLimit = 0;
		public int ScalingMethodID = 0;

		// --- Logging options ---

		public bool logFailures = true;
		public bool logSuccesses = false;

		/// <summary>
		/// Creates a PingConfiguration from a legacy HostSettings object.
		/// </summary>
		public static PingConfiguration FromHostSettings(HostSettings hs)
		{
			PingConfiguration cfg = new PingConfiguration();
			cfg.displayName = string.IsNullOrWhiteSpace(hs.displayName) ? hs.host : hs.displayName;

			// Parse the legacy host field which may contain comma/space-separated hosts
			string[] addresses = (hs.host ?? "").Split(new char[] { ',', ' ' }, StringSplitOptions.RemoveEmptyEntries);
			cfg.hosts = new List<Host>();
			foreach (string address in addresses)
			{
				Host h = new Host();
				h.hostname = address.Trim();
				cfg.hosts.Add(h);
			}

			cfg.preferIPv4 = hs.preferIpv4;
			cfg.pingIntervalMs = LegacyRateToIntervalMs(hs.rate, hs.pingsPerSecond);
			cfg.doTraceRoute = hs.doTraceRoute;
			cfg.reverseDnsLookup = hs.reverseDnsLookup;
			cfg.drawServerNames = hs.drawServerNames;
			cfg.drawLastPing = hs.drawLastPing;
			cfg.drawAverage = hs.drawAverage;
			cfg.drawJitter = hs.drawJitter;
			cfg.drawMinMax = hs.drawMinMax;
			cfg.drawPacketLoss = hs.drawPacketLoss;
			cfg.drawLimitText = hs.drawLimitText;
			cfg.badThreshold = hs.badThreshold;
			cfg.worseThreshold = hs.worseThreshold;
			cfg.upperLimit = hs.upperLimit;
			cfg.lowerLimit = hs.lowerLimit;
			cfg.ScalingMethodID = hs.ScalingMethodID;
			cfg.logFailures = hs.logFailures;
			cfg.logSuccesses = hs.logSuccesses;

			return cfg;
		}

		/// <summary>True if <paramref name="ms"/> is a valid <see cref="pingIntervalMs"/>: 0 (paused), or from
		/// <see cref="MinPingIntervalMs"/> to <see cref="MaxPingIntervalMs"/>.</summary>
		public static bool IsValidPingIntervalMs(long ms) => ms == 0 || (ms >= MinPingIntervalMs && ms <= MaxPingIntervalMs);

		/// <summary>
		/// Converts a PingTracer 2.x ping rate to an interval, as PingTracer 2.x did: a rate of 0 is paused, otherwise
		/// <paramref name="rate"/> pings per second or one ping every <paramref name="rate"/> seconds, never faster than
		/// <see cref="MinPingIntervalMs"/>.
		/// </summary>
		public static int LegacyRateToIntervalMs(int rate, bool pingsPerSecond)
		{
			if (rate <= 0) return 0;
			if (pingsPerSecond) return Math.Max(MinPingIntervalMs, 1000 / rate);
			return (int)Math.Clamp(1000L * rate, MinPingIntervalMs, MaxPingIntervalMs);
		}

		/// <summary>Converts the ping rate read from a PingTracer 2.x hosts.cfg, if there was one, to <see cref="pingIntervalMs"/>.</summary>
		public void ApplyLegacyRate()
		{
			if (legacyRate.HasValue)
				pingIntervalMs = LegacyRateToIntervalMs(legacyRate.Value, legacyPingsPerSecond ?? true);
			legacyRate = null;
			legacyPingsPerSecond = null;
		}

		/// <summary>
		/// Returns the combined hosts string for use when starting pings (comma-separated hostnames).
		/// </summary>
		public string GetHostString()
		{
			if (hosts == null || hosts.Count == 0)
				return "";
			List<string> parts = new List<string>();
			foreach (Host h in hosts)
			{
				if (!string.IsNullOrWhiteSpace(h.hostname))
					parts.Add(h.hostname);
			}
			return string.Join(",", parts);
		}

		/// <summary>
		/// Returns the preferIPv4 value from the configuration level.
		/// </summary>
		public bool GetPreferIPv4()
		{
			return preferIPv4;
		}
	}
}
