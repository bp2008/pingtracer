using System;
using System.Collections.Generic;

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

		public int rate = 1;
		public bool pingsPerSecond = true;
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
		/// How long to wait (in milliseconds) for a ping response before the ping is recorded as timed out.  A response which arrives later than this is discarded by the operating system and is graphed as a timeout.
		/// </summary>
		public int pingTimeoutMs = 5000;
		/// <summary>
		/// Lower bound for <see cref="pingTimeoutMs"/>.
		/// </summary>
		public const int pingTimeoutMsMin = 100;
		/// <summary>
		/// Upper bound for <see cref="pingTimeoutMs"/>.  Response times are stored as 16-bit signed integers, so the timeout must stay below 32768 ms.
		/// </summary>
		public const int pingTimeoutMsMax = 30000;
		/// <summary>
		/// Gets <see cref="pingTimeoutMs"/> clamped to the supported range.
		/// </summary>
		public int GetPingTimeoutMs()
		{
			return Math.Max(pingTimeoutMsMin, Math.Min(pingTimeoutMsMax, pingTimeoutMs));
		}
		/// <summary>
		/// How much longer (in milliseconds) to keep listening for a reply after the ping has been shown as timed out.  A reply which arrives in that time is recorded as late, with its real round trip time, so a late packet can be told apart from a lost one.  0 turns this off.
		/// </summary>
		public int lateReplyWaitMs = 0;
		/// <summary>
		/// Gets <see cref="lateReplyWaitMs"/>, limited so that the timeout plus this wait stays within <see cref="pingTimeoutMsMax"/>.
		/// </summary>
		public int GetLateReplyWaitMs()
		{
			return Math.Max(0, Math.Min(pingTimeoutMsMax - GetPingTimeoutMs(), lateReplyWaitMs));
		}
		/// <summary>
		/// Size in bytes of the payload sent with each ping, or -1 to use the program-wide <see cref="Settings.pingPayloadSizeBytes"/>.  Configurations saved before this field existed load as -1, so they keep behaving as they did.
		/// </summary>
		public int pingPayloadSizeBytes = -1;
		/// <summary>
		/// The largest payload a ping can carry.
		/// </summary>
		public const int pingPayloadSizeBytesMax = 65500;
		/// <summary>
		/// Gets the payload size to use for this configuration.
		/// </summary>
		/// <param name="programWideSize">The program-wide payload size, used when this configuration does not set its own.</param>
		public int GetPingPayloadSizeBytes(int programWideSize)
		{
			int size = pingPayloadSizeBytes >= 0 ? pingPayloadSizeBytes : programWideSize;
			return Math.Max(0, Math.Min(pingPayloadSizeBytesMax, size));
		}

		// --- Graph display options ---

		public bool drawServerNames = true;
		public bool drawLastPing = true;
		public bool drawAverage = true;
		public bool drawJitter = false;
		public bool drawMinMax = false;
		/// <summary>
		/// If true, a dashed line marks the lowest visible response time on each graph.
		/// </summary>
		public bool drawBaseline = false;
		/// <summary>
		/// If true, the response time which 99% of visible pings were at or below is overlaid in text form.
		/// </summary>
		public bool drawWorst1Percent = false;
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
			cfg.rate = hs.rate;
			cfg.pingsPerSecond = hs.pingsPerSecond;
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
