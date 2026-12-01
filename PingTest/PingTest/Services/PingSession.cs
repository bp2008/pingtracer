using PingTracer.Services.Pinging;
using PingTracer.Storage;
using PingTracer.Tracer;
using System;
using System.Collections.Generic;
using System.Linq;
using System.Net;
using System.Net.Sockets;
using System.Threading;
using System.Threading.Tasks;

namespace PingTracer.Services
{
	/// <summary>
	/// One run of a <see cref="PingConfiguration"/>: a <see cref="MonitoringSession"/> and <see cref="RouteMonitor"/> per host,
	/// plus disk writers and periodic pruning.  Independent of any user interface.
	/// <para>
	/// Given a <see cref="ConfigDataSet"/>, a run continues the sessions it already holds (matched by host and mode), so the
	/// graphs pick up where the previous run left off, and it saves to and prunes the configuration's data directory.
	/// </para>
	/// </summary>
	public sealed class PingSession
	{
		/// <summary>Creates the pinger for a host string. Tests replace this.</summary>
		public Func<string, IPinger> PingerFactory { get; set; }

		/// <summary>
		/// Resolves a host string to the address to ping and a display name, given the address currently pinged for it (null at
		/// first), which it should keep while the name still resolves to it.  Throws if the name cannot be resolved.  Tests
		/// replace this.
		/// </summary>
		public Func<string, IPAddress, (IPAddress ip, string displayName)> HostResolver { get; set; }

		/// <summary>How often the host names of a running session are resolved again, to follow DNS changes.</summary>
		public static readonly TimeSpan ReresolveInterval = TimeSpan.FromMinutes(5);

		public PingConfiguration Configuration { get; }
		public bool IsRunning { get; private set; }

		private readonly Settings settings;
		private readonly ConfigDataSet data;
		private ConfigDataSet.RunLock runLock;
		private readonly object stateLock = new object();
		private readonly List<MonitoringSession> sessions = new List<MonitoringSession>();
		private readonly List<RouteMonitor> monitors = new List<RouteMonitor>();
		/// <summary>The writer saving each session, while saving is on.  Guarded by stateLock; changed only with writerLock held.</summary>
		private readonly Dictionary<MonitoringSession, PingDataWriter> writers = new Dictionary<MonitoringSession, PingDataWriter>();
		/// <summary>Held while deciding whether a session gets a writer.  Taken before stateLock.</summary>
		private readonly object writerLock = new object();
		private readonly Dictionary<MonitoringSession, LossTracker> lossTrackers = new Dictionary<MonitoringSession, LossTracker>();
		private Timer pruneTimer;
		private Timer resolveTimer;
		private Timer reresolveTimer;
		private readonly object reresolveLock = new object();
		/// <summary>The host string each monitored session was started from.  Guarded by stateLock.</summary>
		private readonly List<(string host, MonitoringSession session)> hostSessions = new List<(string, MonitoringSession)>();
		private bool traceRoute;
		private readonly List<string> unresolvedHosts = new List<string>();
		private readonly object retryLock = new object();
		private volatile bool stopRequested;
		/// <summary>True once Start has reported "Running" (or "Paused"), so that pausing and resuming may change the status.
		/// Guarded by stateLock.</summary>
		private bool runningStatusShown;
		private readonly TaskCompletionSource<bool> startFinished = new TaskCompletionSource<bool>(TaskCreationOptions.RunContinuationsAsynchronously);
		private long sent;
		private long lost;

		public long SentCount => Interlocked.Read(ref sent);
		public long LostCount => Interlocked.Read(ref lost);

		public IReadOnlyList<MonitoringSession> Sessions
		{
			get { lock (stateLock) return sessions.ToArray(); }
		}

		/// <summary>Raised for each new session as it is created, before its monitor starts.  (Resumed sessions already exist.)</summary>
		public event Action<MonitoringSession> SessionCreated;
		public event Action<string> Log;
		public event Action<string> StatusChanged;
		/// <summary>Raised after the session has fully stopped (monitors stopped, files closed).</summary>
		public event Action Stopped;

		/// <param name="config">The configuration to run.</param>
		/// <param name="settings">Application settings.</param>
		/// <param name="data">The configuration's data, whose sessions are resumed and which is saved to disk if
		/// <see cref="Settings.saveSessionData"/> is set.  Null for a run that is neither resumed nor saved.</param>
		/// <param name="runLock">The configuration's run lock, released when the run stops.</param>
		public PingSession(PingConfiguration config, Settings settings, ConfigDataSet data = null, ConfigDataSet.RunLock runLock = null)
		{
			Configuration = config ?? throw new ArgumentNullException(nameof(config));
			this.settings = settings ?? throw new ArgumentNullException(nameof(settings));
			this.data = data;
			this.runLock = runLock;
			PingerFactory = DefaultPingerFactory;
			HostResolver = (host, current) => (ResolveHost(host, Configuration.preferIPv4, out string displayName, current), displayName);
		}

		/// <summary>
		/// Monitoring time to keep: the configuration's own, or else the global setting (read every time, so changing the global
		/// setting applies to a run in progress).
		/// </summary>
		private long RetentionMs => Math.Max(60, settings.RetentionSecondsFor(Configuration)) * 1000L;

		private bool SaveToDisk => data != null && settings.saveSessionData;

		/// <summary>Host entries of a configuration, split and trimmed.</summary>
		public static List<string> GetHostList(PingConfiguration config)
		{
			return (config.hosts ?? new List<Host>())
				.SelectMany(h => (h?.hostname ?? "").Split(new[] { ',', ' ', '\r', '\n', '\t' }, StringSplitOptions.RemoveEmptyEntries))
				.Select(h => h.Trim())
				.Where(h => h.Length > 0)
				.ToList();
		}

		/// <summary>The (host key, mode) pairs a run of the configuration creates sessions for, in display order.</summary>
		public static List<(string hostKey, SessionMode mode)> GetSessionKeys(PingConfiguration config)
		{
			List<string> hosts = GetHostList(config);
			SessionMode mode = config.doTraceRoute && hosts.Count == 1 ? SessionMode.TraceRoute : SessionMode.Direct;
			return hosts.Select(h => (MonitoringSession.NormalizeHostKey(h), mode)).Distinct().ToList();
		}

		/// <summary>The interval a session is created with while the configuration is paused (it says how far apart pings
		/// are once they are sent again; until then nothing is recorded).</summary>
		public const int PausedSessionIntervalMs = 1000;

		/// <summary>The status shown while running: "Paused" while the configuration's interval is 0, else "Running".</summary>
		private string RunningStatus => Configuration.pingIntervalMs == 0 ? "Paused" : "Running";

		private IPinger DefaultPingerFactory(string host)
		{
			if (SimulatedNetwork.IsSimulatedHost(host))
				return new SimulatedNetwork();
			return new SmartPinger(() => settings.pingPayloadSizeBytes); // read for every ping, so a change applies at once
		}

		/// <summary>
		/// Resolves hosts and starts monitoring. Blocks during DNS resolution, so call from a background thread.
		/// Returns false if nothing could be started.
		/// </summary>
		public bool Start()
		{
			lock (stateLock)
			{
				if (IsRunning) return true;
				IsRunning = true;
			}
			try
			{
				return StartInternal();
			}
			finally
			{
				startFinished.TrySetResult(true);
			}
		}

		private bool StartInternal()
		{
			StatusChanged?.Invoke("Starting...");

			List<string> hosts = GetHostList(Configuration);
			if (hosts.Count == 0)
			{
				Log?.Invoke("Unable to start: the configuration has no hosts.");
				FailStart();
				return false;
			}

			traceRoute = Configuration.doTraceRoute && hosts.Count == 1;
			if (data != null)
			{
				long now = ServerClock.NowUnixMs;
				data.BeginRun(now);
				// Starting is when old data is discarded (never merely loading it): see ConfigDataSet.
				try
				{
					int deleted = data.ApplyRetention(RetentionMs, now, deleteFiles: SaveToDisk, Log);
					if (deleted > 0)
						Log?.Invoke("Deleted " + deleted + " saved data file" + (deleted == 1 ? "" : "s") + " older than the configuration keeps.");
				}
				catch (Exception ex)
				{
					Log?.Invoke("Unable to discard old data: " + ex.Message);
				}
			}
			List<string> unresolved = new List<string>();
			foreach (string host in hosts)
			{
				if (stopRequested)
					break;
				if (!TryStartHost(host, false))
					unresolved.Add(host);
			}

			lock (stateLock)
			{
				if (monitors.Count == 0)
				{
					Log?.Invoke("No hosts could be resolved. Pinging will not start.");
					FailStart();
					return false;
				}
				unresolvedHosts.AddRange(unresolved);
			}
			if (unresolved.Count > 0)
			{
				Log?.Invoke("Will keep trying to resolve " + string.Join(", ", unresolved) + " every " + ResolveRetrySeconds + " seconds.");
				resolveTimer = new Timer(_ => RetryUnresolved(), null, TimeSpan.FromSeconds(ResolveRetrySeconds), TimeSpan.FromSeconds(ResolveRetrySeconds));
			}
			pruneTimer = new Timer(_ => RunPrune(), null, TimeSpan.FromMinutes(1), TimeSpan.FromMinutes(1));
			reresolveTimer = new Timer(_ => RefreshTargets(), null, ReresolveInterval, ReresolveInterval);
			if (!stopRequested)
			{
				lock (stateLock) runningStatusShown = true;
				StatusChanged?.Invoke(RunningStatus);
			}
			return true;
		}

		/// <summary>How often hosts that could not be resolved at start are retried.</summary>
		public const int ResolveRetrySeconds = 30;

		/// <summary>Retries hosts whose names could not be resolved, so a DNS failure at start does not drop them for the whole run.</summary>
		private void RetryUnresolved()
		{
			if (!Monitor.TryEnter(retryLock)) return;
			try
			{
				List<string> pending;
				lock (stateLock) pending = new List<string>(unresolvedHosts);
				foreach (string host in pending)
				{
					if (stopRequested) return;
					if (!TryStartHost(host, true))
						continue;
					lock (stateLock) unresolvedHosts.Remove(host);
				}
				lock (stateLock)
				{
					if (unresolvedHosts.Count == 0)
						Interlocked.Exchange(ref resolveTimer, null)?.Dispose();
				}
			}
			finally
			{
				Monitor.Exit(retryLock);
			}
		}

		/// <summary>
		/// Resolves the host names of the running sessions again (every <see cref="ReresolveInterval"/>) and switches each one
		/// whose name no longer resolves to the address being pinged.  Without this, a long run keeps tracing the route to the
		/// one server a name such as www.google.com resolved to at Start, and never sees the routes to the servers DNS hands
		/// out later.  A switch is recorded as a <see cref="RouteEventKind.Target"/> route event; changes to the hops that
		/// follow are detected as usual.  Public so tests can run it directly.
		/// </summary>
		public void RefreshTargets()
		{
			if (!Monitor.TryEnter(reresolveLock)) return;
			try
			{
				List<(string host, MonitoringSession session)> list;
				lock (stateLock) list = new List<(string, MonitoringSession)>(hostSessions);
				foreach ((string host, MonitoringSession session) in list)
				{
					if (stopRequested) return;
					if (IPAddress.TryParse(host.Trim(), out _))
						continue; // an address, not a name
					IPAddress current = session.TargetAddress;
					IPAddress ip;
					string displayName;
					try
					{
						(ip, displayName) = HostResolver(host, current);
					}
					catch (Exception ex)
					{
						// Keep pinging the address we have; DNS may be down only briefly.
						BPUtil.Logger.Debug(ex, "Re-resolving " + host);
						continue;
					}
					if (ip == null || ip.Equals(current) || stopRequested)
						continue;
					if (session.UpdateTarget(ip, displayName))
						Log?.Invoke(host + " now resolves to " + ip + " (was " + current + "). Pinging the new address.");
				}
			}
			finally
			{
				Monitor.Exit(reresolveLock);
			}
		}

		/// <summary>Resolves a host and starts monitoring it. Returns false if the name could not be resolved.</summary>
		private bool TryStartHost(string host, bool quietFailure)
		{
			int timeoutMs = Math.Clamp(settings.pingTimeoutMs, 200, 30000);
			SessionMode mode = traceRoute ? SessionMode.TraceRoute : SessionMode.Direct;
			string hostKey = MonitoringSession.NormalizeHostKey(host);
			MonitoringSession session = data?.Find(hostKey, mode);
			bool isNew = session == null;
			// While paused, a session keeps the interval it had (a new one gets a placeholder) until pings resume.
			int configured = Configuration.pingIntervalMs;
			bool paused = configured <= 0;
			int intervalMs = !paused ? configured : session != null && session.IntervalMs > 0 ? session.IntervalMs : PausedSessionIntervalMs;
			IPAddress ip;
			string displayName;
			try
			{
				// A resumed session keeps the address it pinged before while the name still resolves to it.
				(ip, displayName) = HostResolver(host, session?.TargetAddress);
			}
			catch (Exception ex)
			{
				if (!quietFailure)
					Log?.Invoke(ex.Message);
				return false;
			}

			IPinger pinger = PingerFactory(host);
			lock (stateLock)
			{
				// The same host listed twice: monitor it once.
				if (sessions.Any(s => s.HostKey == hostKey && s.Mode == mode))
					return true;
			}
			IPAddress previousTarget = null;
			if (isNew)
				session = new MonitoringSession(ip, displayName, mode, intervalMs, timeoutMs, hostKey: hostKey);
			else
				previousTarget = session.TargetAddress;
			if (Configuration.reverseDnsLookup)
				session.HostnameResolver = pinger.ReverseLookupAsync;
			RouteMonitor monitor = new RouteMonitor(session, pinger, new RouteMonitorOptions
			{
				TraceRoute = traceRoute,
				IntervalMs = intervalMs,
				Paused = paused,
				TimeoutMs = timeoutMs,
				MaxHops = settings.maxHopsDefault,
			});
			monitor.Log += msg => Log?.Invoke(msg);

			// A retry that finishes after Stop must not start anything, because StopAsync only stops the monitors it finds
			// in the list.  (While Start itself runs, StopAsync waits for it, so Start's monitors are always found.)
			lock (stateLock)
			{
				if (stopRequested && quietFailure)
					return true;
			}
			WireSessionEvents(session);
			// Under writerLock, so that turning saving on or off (ApplySettings) cannot miss this session.
			lock (writerLock)
			{
				PingDataWriter writer = null;
				if (SaveToDisk)
					writer = TryCreateWriter(session);
				lock (stateLock)
				{
					if (stopRequested && quietFailure)
					{
						writer?.Dispose();
						UnwireSessionEvents(session);
						return true;
					}
					sessions.Add(session);
					monitors.Add(monitor);
					hostSessions.Add((host, session));
					if (writer != null) writers[session] = writer;
				}
			}
			if (isNew)
			{
				data?.Add(session);
				SessionCreated?.Invoke(session);
			}
			else
			{
				// After the writer exists, so that a change of address (a route event) is saved.
				session.ResetRouteTracking();
				if (session.UpdateTarget(ip, displayName, timeoutMs))
					Log?.Invoke(host + " now resolves to " + ip + " (was " + previousTarget + ").");
			}
			Log?.Invoke((traceRoute ? "Tracing route to " : "Pinging ") + displayName + (paused ? " (paused)" : " every " + intervalMs + " ms") + (isNew ? "" : " (continuing the saved graph)"));
			// The interval may have changed while this host was being resolved; the monitor must not miss that.
			lock (stateLock)
			{
				int now = Configuration.pingIntervalMs;
				if (now > 0) monitor.IntervalMs = now;
				monitor.Paused = now <= 0;
			}
			monitor.Start();
			return true;
		}

		private void FailStart()
		{
			data?.CancelRun();
			ReleaseRunLock();
			lock (stateLock) IsRunning = false;
			StatusChanged?.Invoke("Idle");
			Stopped?.Invoke();
		}

		/// <summary>Stops all monitors, waits for in-flight pings, and closes data files.</summary>
		public async Task StopAsync()
		{
			List<RouteMonitor> ms;
			List<PingDataWriter> ws;
			lock (stateLock)
			{
				if (!IsRunning) return;
				stopRequested = true;
			}
			// If Start is still resolving hosts, let it finish so that every monitor it creates gets stopped.
			await startFinished.Task.ConfigureAwait(false);
			lock (stateLock)
			{
				if (!IsRunning) return; // Start gave up on its own.
				ms = new List<RouteMonitor>(monitors);
				ws = new List<PingDataWriter>(writers.Values);
				monitors.Clear();
				writers.Clear();
			}
			StatusChanged?.Invoke("Stopping...");
			Interlocked.Exchange(ref pruneTimer, null)?.Dispose();
			Interlocked.Exchange(ref resolveTimer, null)?.Dispose();
			Interlocked.Exchange(ref reresolveTimer, null)?.Dispose();
			await Task.WhenAll(ms.Select(m => m.StopAsync())).ConfigureAwait(false);
			FlushLossSummaries();
			foreach (PingDataWriter w in ws)
			{
				try { w.Dispose(); } catch { }
			}
			List<MonitoringSession> ended;
			lock (stateLock) ended = new List<MonitoringSession>(sessions);
			if (data != null)
			{
				long end = 0;
				foreach (MonitoringSession s in ended)
					end = Math.Max(end, s.ToUnixMs(s.LastRecordTimeMs));
				data.EndRun(end > 0 ? Math.Min(end, ServerClock.NowUnixMs) : ServerClock.NowUnixMs);
			}
			foreach (MonitoringSession s in ended)
				UnwireSessionEvents(s);
			ReleaseRunLock();
			lock (stateLock) IsRunning = false;
			StatusChanged?.Invoke("Idle");
			Log?.Invoke("Stopped.");
			Stopped?.Invoke();
		}

		/// <summary>
		/// Changes the interval between pings of the running configuration (and of hosts it starts later), or pauses it with 0:
		/// a paused configuration keeps running but sends no pings until the interval is raised again, when it pings at once.
		/// </summary>
		/// <param name="intervalMs">0 to pause, or from <see cref="PingConfiguration.MinPingIntervalMs"/> to <see cref="PingConfiguration.MaxPingIntervalMs"/>.</param>
		public void SetPingInterval(int intervalMs)
		{
			if (!PingConfiguration.IsValidPingIntervalMs(intervalMs))
				throw new ArgumentOutOfRangeException(nameof(intervalMs), "The ping interval must be 0 (paused) or from " + PingConfiguration.MinPingIntervalMs + " to " + PingConfiguration.MaxPingIntervalMs + " milliseconds.");
			bool paused = intervalMs == 0;
			bool statusChanged;
			lock (stateLock)
			{
				bool wasPaused = Configuration.pingIntervalMs <= 0;
				Configuration.pingIntervalMs = intervalMs;
				foreach (RouteMonitor m in monitors)
				{
					if (!paused) m.IntervalMs = intervalMs;
					m.Paused = paused;
				}
				statusChanged = paused != wasPaused && runningStatusShown && !stopRequested;
			}
			if (statusChanged)
				StatusChanged?.Invoke(RunningStatus);
		}

		/// <summary>
		/// Applies changed <see cref="Settings"/> to the run in progress: the ping timeout and maximum hops (for pings sent from
		/// now on), and saving to disk, which starts or stops for every host.  (The payload size is read for every ping, and the
		/// retention every time data is pruned, so they need nothing here.)  Hosts that start later read the settings anyway.
		/// </summary>
		public void ApplySettings()
		{
			int timeoutMs = Math.Clamp(settings.pingTimeoutMs, 200, 30000);
			int maxHops = settings.maxHopsDefault;
			List<RouteMonitor> ms;
			lock (stateLock)
			{
				if (!IsRunning || stopRequested)
					return;
				ms = new List<RouteMonitor>(monitors);
			}
			foreach (RouteMonitor m in ms)
			{
				// The session first: it must know about a longer timeout before any ping is sent with it (see PingDataWriter).
				m.Session.SetTimeoutMs(timeoutMs);
				m.TimeoutMs = timeoutMs;
				m.MaxHops = maxHops;
			}
			UpdateWriters();
		}

		/// <summary>Starts saving the sessions that are not being saved, or stops saving all of them, as the settings say.</summary>
		private void UpdateWriters()
		{
			List<PingDataWriter> stopped = new List<PingDataWriter>();
			int started = 0;
			lock (writerLock)
			{
				List<MonitoringSession> list;
				lock (stateLock)
				{
					if (stopRequested)
						return;
					if (!SaveToDisk)
					{
						stopped.AddRange(writers.Values);
						writers.Clear();
						list = null;
					}
					else
						list = sessions.Where(s => !writers.ContainsKey(s)).ToList();
				}
				foreach (MonitoringSession s in list ?? new List<MonitoringSession>())
				{
					PingDataWriter w = TryCreateWriter(s);
					if (w == null)
						continue;
					lock (stateLock)
					{
						if (stopRequested)
						{
							stopped.Add(w);
							continue;
						}
						writers[s] = w;
					}
					started++;
				}
			}
			// The monitors keep running, so only the records that can no longer change are written.
			foreach (PingDataWriter w in stopped)
			{
				try { w.StopWhileRunning(); } catch { }
			}
			if (started > 0)
				Log?.Invoke("Saving graph data to disk from now on.");
			else if (stopped.Count > 0 && !stopRequested)
				Log?.Invoke("Stopped saving graph data to disk.");
		}

		private void ReleaseRunLock()
		{
			Interlocked.Exchange(ref runLock, null)?.Dispose();
		}

		public void RunPrune()
		{
			if (data != null)
			{
				try
				{
					int deleted = data.ApplyRetention(RetentionMs, ServerClock.NowUnixMs, deleteFiles: SaveToDisk, Log);
					if (deleted > 0)
						Log?.Invoke("Deleted " + deleted + " saved data file" + (deleted == 1 ? "" : "s") + " older than the configuration keeps.");
				}
				catch (Exception ex)
				{
					Log?.Invoke("Unable to discard old data: " + ex.Message);
				}
				return;
			}
			TimeSpan retention = TimeSpan.FromMilliseconds(RetentionMs);
			foreach (MonitoringSession s in Sessions)
			{
				try { s.PruneOlderThan(retention); } catch { }
			}
		}

		private PingDataWriter TryCreateWriter(MonitoringSession session)
		{
			try
			{
				PingDataWriter w = new PingDataWriter(session, data.Directory, data.ConfigGuid, settings.dataFlushIntervalSeconds);
				w.WriteFailed += ex => Log?.Invoke("Saving data for " + session.DisplayName + " failed and has been disabled: " + ex.Message);
				w.SegmentClosed += data.NoteSegmentClosed;
				return w;
			}
			catch (Exception ex)
			{
				Log?.Invoke("Data for " + session.DisplayName + " will not be saved (could not create a file): " + ex.Message);
				return null;
			}
		}

		/// <summary>Event handlers this run attached to each session, so they can be detached when it stops (sessions outlive runs).</summary>
		private readonly Dictionary<MonitoringSession, (Action<MonitoringSession, int, PingSample> completed, Action<MonitoringSession, int, PingSample> voided, Action<MonitoringSession, RouteEvent> route)> handlers
			= new Dictionary<MonitoringSession, (Action<MonitoringSession, int, PingSample>, Action<MonitoringSession, int, PingSample>, Action<MonitoringSession, RouteEvent>)>();

		private void UnwireSessionEvents(MonitoringSession session)
		{
			lock (stateLock)
			{
				if (!handlers.Remove(session, out var h))
					return;
				lock (session.DataLock)
				{
					session.SampleCompleted -= h.completed;
					session.SampleVoided -= h.voided;
					session.RouteEventAdded -= h.route;
				}
			}
		}

		private void WireSessionEvents(MonitoringSession session)
		{
			LossTracker tracker = new LossTracker(t => FormatTime(session, t));
			lock (stateLock) lossTrackers[session] = tracker;

			Action<MonitoringSession, int, PingSample> completed = (s, ttl, record) =>
			{
				Interlocked.Increment(ref sent);
				if (record.IsLost)
					Interlocked.Increment(ref lost);
				int destTtl = s.Mode == SessionMode.Direct ? 0 : s.DestinationTtl;
				if (ttl == destTtl && (s.Mode == SessionMode.Direct || destTtl > 0))
					TrackDestinationResult(s, tracker, record);
			};
			Action<MonitoringSession, int, PingSample> voided = (s, ttl, record) =>
			{
				Interlocked.Decrement(ref sent);
				if (record.IsLost)
					Interlocked.Decrement(ref lost);
			};
			Action<MonitoringSession, RouteEvent> route = (s, e) =>
			{
				if (e.Initial || e.Kind != RouteEventKind.HopAddress)
					return;
				IPAddress ip = s.Addresses.GetAddress(e.Value);
				string host = s.Addresses.GetHostname(e.Value);
				Log?.Invoke($"{s.DisplayName}: hop {e.Ttl} is now answering from {ip}{(string.IsNullOrEmpty(host) ? "" : " (" + host + ")")}");
			};
			lock (stateLock)
			{
				handlers[session] = (completed, voided, route);
				lock (session.DataLock)
				{
					session.SampleCompleted += completed;
					session.SampleVoided += voided;
					session.RouteEventAdded += route;
				}
			}
		}

		private void TrackDestinationResult(MonitoringSession s, LossTracker t, PingSample record)
		{
			if (Configuration.logFailures)
			{
				string summary = t.Add(record.IsLost, record.TimeMs, Environment.TickCount64);
				if (summary != null)
					Log?.Invoke(s.DisplayName + ": " + summary);
			}
			if (!record.IsLost && Configuration.logSuccesses)
				Log?.Invoke($"{s.DisplayName}: reply in {record.Rtt} ms at {FormatTime(s, record.TimeMs)}");
		}

		/// <summary>Logs the loss summaries that are still being collected (when monitoring stops).</summary>
		private void FlushLossSummaries()
		{
			List<KeyValuePair<MonitoringSession, LossTracker>> all;
			lock (stateLock) all = lossTrackers.ToList();
			foreach ((MonitoringSession s, LossTracker t) in all)
			{
				string summary = t.Flush();
				if (summary != null)
					Log?.Invoke(s.DisplayName + ": " + summary);
			}
		}

		private static string FormatTime(MonitoringSession s, long timeMs) => ServerClock.ToDateTime(s.ToUnixMs(timeMs)).ToLocalTime().ToString("HH:mm:ss");

		/// <summary>
		/// Turns the destination's lost pings into log lines: one summary per <see cref="WindowMs"/> of results that had
		/// any loss, e.g. "12 of 100 pings lost (12%) from 13:58:10 to 13:58:19".  Per-ping lines flood the log at high ping
		/// rates, and results do not arrive in order (a lost ping reports at its timeout, after newer replies), so
		/// "loss started / replies resumed" messages cannot be derived from the arrival order.
		/// </summary>
		internal sealed class LossTracker
		{
			public const int WindowMs = 10_000;
			private readonly Func<long, string> formatTime;
			private long windowStartTick = -1;
			private int total, lost;
			private long firstLostMs = long.MaxValue, lastLostMs = long.MinValue;

			/// <param name="formatTime">Formats a record time for the log.</param>
			public LossTracker(Func<long, string> formatTime) { this.formatTime = formatTime; }

			/// <summary>Counts one result.  Returns a summary line when this result closes a window that had loss.</summary>
			public string Add(bool isLost, long timeMs, long nowTick)
			{
				lock (this)
				{
					string summary = null;
					if (windowStartTick >= 0 && nowTick - windowStartTick >= WindowMs)
						summary = FlushLocked();
					if (windowStartTick < 0)
						windowStartTick = nowTick;
					total++;
					if (isLost)
					{
						lost++;
						firstLostMs = Math.Min(firstLostMs, timeMs);
						lastLostMs = Math.Max(lastLostMs, timeMs);
					}
					return summary;
				}
			}

			private static string FormatPercent(double p) => p < 1 ? "<1%" : Math.Round(p) + "%";

			/// <summary>Ends the current window.  Returns its summary, or null if it had no loss.</summary>
			public string Flush()
			{
				lock (this) return FlushLocked();
			}

			private string FlushLocked()
			{
				string summary = null;
				if (lost == 1)
					summary = "ping lost at " + formatTime(firstLostMs);
				else if (lost > 1)
				{
					string range = "from " + formatTime(firstLostMs) + " to " + formatTime(lastLostMs);
					summary = lost == total
						? $"all {lost} pings lost {range}"
						: $"{lost} of {total} pings lost ({FormatPercent(100.0 * lost / total)}) {range}";
				}
				windowStartTick = -1;
				total = lost = 0;
				firstLostMs = long.MaxValue;
				lastLostMs = long.MinValue;
				return summary;
			}
		}

		/// <summary>Resolves a host string to an address. Also handles the simulated-network <c>sim:</c> prefix.</summary>
		/// <param name="host">A host name or address.</param>
		/// <param name="preferIPv4">Choose an IPv4 address when the name has both kinds.</param>
		/// <param name="displayName">Receives the name to show for the host.</param>
		/// <param name="keep">The address currently pinged for this host, if any.  It is returned again while the name still
		/// resolves to it (among the addresses of the preferred family), so that a name with several addresses in rotating
		/// order does not switch servers each time it is resolved.</param>
		public static IPAddress ResolveHost(string host, bool preferIPv4, out string displayName, IPAddress keep = null)
		{
			host = host.Trim();
			if (SimulatedNetwork.IsSimulatedHost(host))
			{
				displayName = host;
				return SimulatedNetwork.DestinationAddress;
			}
			if (IPAddress.TryParse(host, out IPAddress literal))
			{
				displayName = literal.ToString();
				return literal;
			}
			IPAddress[] addresses;
			try
			{
				addresses = Dns.GetHostAddresses(host);
			}
			catch (SocketException ex)
			{
				// Windows hides the addresses of a family the computer has no global address for, so a name with only IPv6
				// addresses (ipv6.google.com) "does not exist" on a computer without IPv6 internet.  Query DNS directly so the
				// host is monitored anyway and its graph shows that it is unreachable.
				addresses = WindowsDns.Query(host, AddressFamily.InterNetworkV6);
				if (addresses.Length == 0)
					addresses = WindowsDns.Query(host, AddressFamily.InterNetwork);
				if (addresses.Length == 0)
					throw new Exception("Unable to resolve \"" + host + "\": " + ex.Message, ex);
			}
			catch (Exception ex)
			{
				throw new Exception("Unable to resolve \"" + host + "\": " + ex.Message, ex);
			}
			AddressFamily preferred = preferIPv4 ? AddressFamily.InterNetwork : AddressFamily.InterNetworkV6;
			IPAddress[] candidates = addresses.Where(a => a.AddressFamily == preferred).ToArray();
			if (candidates.Length == 0)
				candidates = addresses;
			IPAddress ip = keep != null && candidates.Contains(keep) ? keep : candidates.FirstOrDefault();
			if (ip == null)
				throw new Exception("Unable to resolve \"" + host + "\": no addresses found.");
			displayName = host + " [" + ip + "]";
			return ip;
		}
	}
}
