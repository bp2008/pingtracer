using PingTracer.Tracer;
using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.IO;
using System.Linq;
using System.Text;
using System.Xml;
using System.Xml.Serialization;

namespace PingTracer
{
	public class Settings : SerializableObjectBase
	{
		public bool logTextOutputToFile = true;
		public bool delayMostRecentPing = true;
		public bool warnGraphNotLive = true;
		/// <summary>
		/// Legacy field retained during PingTracer 2.x lifecycle for backward-compatible deserialization and one-time migration from PingTracer 1.x format.
		/// After migration, this list will be empty.
		/// </summary>
		public List<HostSettings> hostHistory = new List<HostSettings>();
		/// <summary>
		/// Legacy field retained only for backward-compatible XML deserialization.
		/// PingTracer 3+ uses time-based retention via <see cref="dataRetentionPeriod"/>.
		/// </summary>
		[Obsolete("PingTracer 3+ uses time-based retention. See dataRetentionPeriod.")]
		public int cacheSize = 360000;
		public bool fastRefreshScrollingGraphs = true;
		public int graphScrollMultiplier = 50;
		public bool showDateOnGraphTimeline = true;
		public string customTimeStr;
		public WindowParams lastWindowParams = null;
		public int osWindowTopMargin = 0;
		public int osWindowLeftMargin = 7;
		public int osWindowRightMargin = 7;
		public int osWindowBottomMargin = 7;
		public int maxHeightOfPingTimeoutLine = 10000;
		public int pingPayloadSizeBytes = 32;
		/// <summary>
		/// The Guid of the most recently loaded PingConfiguration, used to auto-load on next launch.
		/// </summary>
		public string lastLoadedConfigurationGuid = null;
		/// <summary>
		/// Guids of the configurations that are running.  When PingTracer starts, it starts them again.  A configuration is
		/// removed when the user stops it, but not when PingTracer closes.
		/// </summary>
		public List<string> runningConfigurations = new List<string>();
		/// <summary>
		/// Guids of the configurations in the order the user arranged them (the web interface's Reorder).  Configurations not
		/// listed (all of them, until the user reorders) follow the listed ones in alphabetical order.
		/// </summary>
		public List<string> configurationOrder = new List<string>();

		// --- PingTracer 3 monitoring/retention/persistence settings ---

		/// <summary>
		/// How much graph data to keep, measured in monitoring time (time a configuration was running), not calendar time, for
		/// every configuration that does not set its own (<see cref="PingConfiguration.dataRetentionOverrideSeconds"/>).
		/// See <see cref="RetentionSecondsFor"/>.  (Renamed from <c>dataRetentionSeconds</c>, whose saved value of 1 day was
		/// never chosen by the user, so that this default applies.)
		/// </summary>
		public long globalDataRetentionSeconds = (long)TimeSpan.FromDays(30).TotalSeconds;

		/// <summary>
		/// Size limit of the log files in the data folder's Logs folder (one per month), in megabytes of 1,000,000 bytes.  The
		/// oldest are deleted to stay under it (see <see cref="Program.SetLogSizeLimit"/>).
		/// </summary>
		public int logSizeLimitMB = 100;

		/// <summary>Largest TTL the route monitor will ever probe.</summary>
		public int maxHopsDefault = 30;

		/// <summary>Milliseconds after which an unanswered ping is considered lost.</summary>
		public int pingTimeoutMs = 4000;

		/// <summary>
		/// If true, each configuration's graph data is saved to disk (and loaded again when the configuration is selected), so
		/// it survives closing PingTracer.  Old data is deleted according to each configuration's retention.
		/// </summary>
		public bool saveSessionData = true;

		/// <summary>Legacy flush interval (10 seconds), ignored.  See <see cref="dataFlushIntervalSeconds"/>.</summary>
		public int diskFlushIntervalSeconds = 10;

		/// <summary>
		/// How often graph data is written to disk.  Longer intervals compress better (Brotli restarts its entropy coding at
		/// every flush); a crash loses at most this much data.
		/// </summary>
		public int dataFlushIntervalSeconds = 60;

		/// <summary>
		/// Directory where data files are written. Null means <c>{Globals.WritableDirectoryBase}/data/</c>, which holds a
		/// subdirectory per configuration.
		/// </summary>
		public string dataDirectory = null;

		// --- Web interface ---

		/// <summary>
		/// TCP port of the web interface, which accepts http and https on the same port.  Never 0: when the user asks for port 0,
		/// the port that the operating system assigns is saved here instead (see <see cref="Services.WebListenerManager"/>).
		/// </summary>
		public int webPort = 8010;

		/// <summary>
		/// <para>Where the web interface listens.  Empty means <see cref="Services.WebListenerManager.Loopback"/>, so that by
		/// default only this computer can reach it.</para>
		/// <para>Each entry is <c>loopback</c>, <c>any</c> (all network interfaces), <c>nic:{network interface id}</c> (whatever
		/// addresses that network adapter has at the time), or an IP address.</para>
		/// </summary>
		public List<string> webListenInterfaces = new List<string>();

		/// <summary>
		/// Password of <c>PingTracer.pfx</c> in the data folder, for a certificate that the user put there (an empty string for one
		/// without a password).  Null means the password of the certificate that PingTracer generates when the file does not exist.
		/// </summary>
		public string httpsCertificatePassword = null;

		/// <summary>The directory holding every configuration's data directory.</summary>
		[XmlIgnore]
		public string DataRoot => Storage.PingDataFile.ResolveDataDirectory(dataDirectory, BPUtil.Globals.WritableDirectoryBase);

		/// <summary>
		/// The graph data retention that applies to a configuration, in seconds of monitoring time: its own, or else the global
		/// <see cref="globalDataRetentionSeconds"/>.
		/// </summary>
		public long RetentionSecondsFor(Tracer.PingConfiguration cfg)
			=> cfg != null && cfg.dataRetentionOverrideSeconds > 0 ? cfg.dataRetentionOverrideSeconds : globalDataRetentionSeconds;

		public bool Save()
		{
			return Save(settingsFilePath);
		}
		public bool Load()
		{
			return Load(settingsFilePath);
		}
		/// <summary>
		/// Gets the absolute path to the settings file.
		/// </summary>
		private static string settingsFilePath
		{
			get
			{
				return SettingsFolderPath + "settings.cfg";
			}
		}
		/// <summary>
		/// If set (by the <c>--data</c> command line argument, which the background service uses), the data folder.  Otherwise see
		/// <see cref="SettingsFolderPath"/>.
		/// </summary>
		public static string DataFolderOverride = null;
		/// <summary>
		/// Gets the absolute path (with a trailing '/') of PingTracer's data folder, which holds settings, configurations, logs,
		/// graph data, and the https certificate: <see cref="DataFolderOverride"/> if set, else the current directory if it has a
		/// settings.cfg (portable mode), else %APPDATA%/PingTracer/.
		/// </summary>
		public static string SettingsFolderPath
		{
			get
			{
				if (!string.IsNullOrWhiteSpace(DataFolderOverride))
					return Path.GetFullPath(DataFolderOverride).TrimEnd('/', '\\') + '/';
				string path = Environment.CurrentDirectory.TrimEnd('/', '\\') + '/';
				if (!File.Exists(path + "settings.cfg"))
				{
					path = Environment.GetFolderPath(Environment.SpecialFolder.ApplicationData).TrimEnd('/', '\\') + "/PingTracer/";
				}
				return path;
			}
		}
		/// <summary>
		/// In Explorer, opens the folder containing the settings file.
		/// </summary>
		public void OpenSettingsFolder()
		{
			Process.Start(new ProcessStartInfo(SettingsFolderPath) { UseShellExecute = true });
		}
	}
}
