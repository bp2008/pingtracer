using BPUtil;
using BPUtil.SimpleHttp;
using BPUtil.SimpleHttp.WebSockets;
using Newtonsoft.Json;
using Newtonsoft.Json.Linq;
using PingTracer.Storage;
using PingTracer.Tracer;
using System;
using System.Collections.Concurrent;
using System.Collections.Generic;
using System.IO;
using System.Linq;
using System.Net;
using System.Threading;
using System.Threading.Tasks;

namespace PingTracer.Services
{
	/// <summary>
	/// Runs any number of configurations at once and serves the web interface over a single WebSocket per browser tab.
	/// <para><b>Control plane</b> (JSON text frames): configurations, run control, status, logs, session metadata, addresses and route events.</para>
	/// <para><b>Data plane</b> (binary frames, see <see cref="BinaryFrameType"/>): live ping results and responses to column queries.</para>
	/// <para>
	/// <b>Channels:</b> a browser tab may show several configurations (and saved sessions) at once, all over its one socket.
	/// It subscribes to a channel for each: <c>cfg:{guid}</c> is a configuration's live and saved data, <c>file:{path}</c> a
	/// saved session file.  Session metadata names its channel; session ids are unique in the process, so queries and live
	/// batches need no channel.
	/// </para>
	/// <para>
	/// Consistency: live results and query responses for a session are both queued while holding that session's
	/// <see cref="MonitoringSession.DataLock"/>, and each client's queue is delivered in order.  A query response therefore
	/// contains exactly the samples completed before every live item that follows it, so the browser can replace a cached
	/// range with a query response and then apply subsequent live items without double counting or gaps.
	/// </para>
	/// <para>
	/// Running configurations are recorded in <see cref="Settings.runningConfigurations"/> and started again when PingTracer
	/// starts.  Only a stop requested from the web interface removes one; <see cref="Shutdown"/> leaves the list alone.
	/// </para>
	/// </summary>
	public class PingWebSocketHandler
	{
		private const int MaxLogLines = 1000;
		private const int MaxQueryColumns = 4096;
		/// <summary>A configuration's saved data stays in memory this long after nothing uses it (no run, no subscriber).</summary>
		private static readonly TimeSpan UnloadDelay = TimeSpan.FromMinutes(2);

		public const string ConfigChannelPrefix = "cfg:";
		public const string FileChannelPrefix = "file:";

		private readonly Settings settings;
		/// <summary>Guards changes to <see cref="settings"/> and saving it (several configurations start and stop independently).</summary>
		private readonly object settingsLock = new object();
		private readonly ConcurrentDictionary<string, ClientConnection> clients = new ConcurrentDictionary<string, ClientConnection>();
		private readonly ConcurrentDictionary<string, ConfigRuntime> runtimes = new ConcurrentDictionary<string, ConfigRuntime>();
		/// <summary>Guards <see cref="channels"/>, <see cref="feedsById"/> and every channel's feeds and subscribers.  Taken after a runtime's lock.</summary>
		private readonly object hubLock = new object();
		private readonly Dictionary<string, Channel> channels = new Dictionary<string, Channel>();
		private readonly Dictionary<int, SessionFeed> feedsById = new Dictionary<int, SessionFeed>();
		private readonly List<string> logBuffer = new List<string>();
		private readonly object logLock = new object();
		private readonly Timer statusTimer;

		public PingWebSocketHandler(Settings settings)
		{
			this.settings = settings;
			settings.runningConfigurations ??= new List<string>();
			settings.configurationOrder ??= new List<string>();
			statusTimer = new Timer(_ =>
			{
				foreach (ConfigRuntime rt in runtimes.Values)
					if (rt.Run?.IsRunning == true)
						BroadcastStatus(rt);
			}, null, 1000, 1000);
			ResumeRunningConfigurations();
		}

		#region Configuration runtimes

		/// <summary>The state of one configuration: its saved data, its run (if any) and its channel.</summary>
		private sealed class ConfigRuntime
		{
			public readonly string Guid;
			public readonly Channel Channel;
			/// <summary>Guards the fields below.  Taken before hubLock.</summary>
			public readonly object Lock = new object();
			/// <summary>The configuration's graph data (kept across runs), or null while it loads or when unloaded.</summary>
			public ConfigDataSet Data;
			public Task<ConfigDataSet> DataLoad;
			public int LoadGeneration;
			public bool Loading;
			/// <summary>True from a Start request until the run has been created.</summary>
			public bool Starting;
			public PingSession Run;
			public string Status = "Idle";
			public Timer UnloadTimer;

			public ConfigRuntime(string guid, Channel channel)
			{
				Guid = guid;
				Channel = channel;
			}

			public bool IsBusy => Run?.IsRunning == true || Starting;
		}

		private ConfigRuntime GetRuntime(string guid)
		{
			return runtimes.GetOrAdd(guid, g =>
			{
				// GetOrAdd may run this twice at once; both get the same channel.
				string key = ConfigChannelPrefix + g;
				lock (hubLock)
				{
					if (!channels.TryGetValue(key, out Channel ch))
						ch = channels[key] = new Channel(key);
					return new ConfigRuntime(g, ch);
				}
			});
		}

		/// <summary>
		/// Starts loading a configuration's saved graph data in the background, replacing the data shown.  The returned task
		/// completes with the loaded data (or an empty set if saving is disabled or loading failed).
		/// </summary>
		private Task<ConfigDataSet> BeginLoad(ConfigRuntime rt, PingConfiguration cfg)
		{
			string guid = cfg.guid;
			List<(string, SessionMode)> keys = PingSession.GetSessionKeys(cfg);
			long retentionMs = Math.Max(60, settings.RetentionSecondsFor(cfg)) * 1000L;
			string displayName = cfg.displayName;
			Task<ConfigDataSet> load;
			lock (rt.Lock)
			{
				int gen = ++rt.LoadGeneration;
				rt.Data = null;
				rt.Loading = true;
				ResetChannel(rt.Channel);
				load = rt.DataLoad = Task.Run(() =>
				{
					ConfigDataSet d;
					System.Diagnostics.Stopwatch sw = System.Diagnostics.Stopwatch.StartNew();
					try
					{
						d = settings.saveSessionData
							? ConfigDataSet.Load(settings.DataRoot, guid, keys, retentionMs, OnLog)
							: new ConfigDataSet(settings.DataRoot, guid);
					}
					catch (Exception ex)
					{
						OnLog("Unable to load the saved data for " + displayName + ": " + ex.Message);
						Logger.Debug(ex, "ConfigDataSet.Load");
						d = new ConfigDataSet(settings.DataRoot, guid);
					}
					lock (rt.Lock)
					{
						if (gen != rt.LoadGeneration)
							return d;
						rt.Data = d;
						rt.Loading = false;
						foreach (MonitoringSession s in d.Sessions)
							AddToChannel(rt.Channel, s);
					}
					IReadOnlyList<MonitoringSession> loaded = d.Sessions;
					if (loaded.Count > 0)
					{
						long records = 0;
						foreach (MonitoringSession s in loaded)
							foreach (HopSeries h in s.GetHops())
								records += h.Count;
						OnLog("Loaded the saved data for " + displayName + " (" + records.ToString("N0") + " pings) in " + sw.ElapsedMilliseconds + " ms.");
					}
					BroadcastStatus(rt);
					MaybeScheduleUnload(rt);
					return d;
				});
			}
			BroadcastStatus(rt);
			return load;
		}

		/// <summary>The data of a configuration: the data being loaded or already loaded for it, or a new load.</summary>
		private Task<ConfigDataSet> GetData(ConfigRuntime rt, PingConfiguration cfg)
		{
			lock (rt.Lock)
			{
				rt.UnloadTimer?.Dispose();
				rt.UnloadTimer = null;
				if (rt.DataLoad != null)
					return rt.DataLoad;
			}
			return BeginLoad(rt, cfg);
		}

		/// <summary>Frees a configuration's saved data some time after nothing uses it any more.</summary>
		private void MaybeScheduleUnload(ConfigRuntime rt)
		{
			lock (rt.Lock)
			{
				if (!IsUnused(rt) || rt.UnloadTimer != null)
					return;
				rt.UnloadTimer = new Timer(_ =>
				{
					lock (rt.Lock)
					{
						rt.UnloadTimer?.Dispose();
						rt.UnloadTimer = null;
						if (!IsUnused(rt))
							return;
						rt.LoadGeneration++;
						rt.Data = null;
						rt.DataLoad = null;
						rt.Loading = false;
						ResetChannel(rt.Channel);
					}
				}, null, UnloadDelay, Timeout.InfiniteTimeSpan);
			}
		}

		/// <summary>Whether a configuration's data is loaded (or loading) but not needed.  Call while holding the runtime's lock.</summary>
		private bool IsUnused(ConfigRuntime rt)
		{
			if (rt.IsBusy || rt.DataLoad == null || rt.Loading)
				return false;
			lock (hubLock)
				return rt.Channel.Subscribers.Count == 0;
		}

		/// <summary>Starts the configurations that were running when PingTracer last closed.</summary>
		private void ResumeRunningConfigurations()
		{
			List<string> guids;
			lock (settingsLock)
				guids = settings.runningConfigurations.Distinct().ToList();
			foreach (string guid in guids)
			{
				PingConfiguration cfg = LoadConfig(guid);
				if (cfg == null)
				{
					SetRemembered(guid, false);
					continue;
				}
				OnLog("Resuming " + cfg.displayName + ", which was running when PingTracer closed.");
				HandleStart(guid);
			}
		}

		/// <summary>Adds or removes a configuration from the list of those started again when PingTracer starts.</summary>
		private void SetRemembered(string guid, bool running)
		{
			lock (settingsLock)
			{
				List<string> list = settings.runningConfigurations;
				bool changed = running ? !list.Contains(guid) : list.RemoveAll(g => g == guid) > 0;
				if (running && changed)
					list.Add(guid);
				if (running)
					settings.lastLoadedConfigurationGuid = guid;
				if (changed || running)
					settings.Save();
			}
		}

		#endregion

		#region Connection lifecycle

		/// <summary>
		/// Handles a WebSocket upgrade request on /ws.  The returned task completes when the connection closes; no thread is
		/// held while it is open (the WebSocket has its own reader thread and <see cref="ClientConnection"/> its own sender).
		/// </summary>
		public async Task HandleConnectionAsync(HttpProcessor p)
		{
			string clientId = Guid.NewGuid().ToString("N").Substring(0, 8);
			ClientConnection client = null;
			try
			{
				WebSocket ws = new WebSocket(p);
				ws.ReceiveTimeout = 300000;
				ws.SendTimeout = 30000;
				client = new ClientConnection(clientId, ws);
				clients[clientId] = client;
				SendInitialState(client);
				ws.StartReading(frame =>
				{
					if (frame is WebSocketTextFrame tf)
						HandleClientMessage(client, tf.Text);
				}, close => client.Close());
				await client.Closed.ConfigureAwait(false);
			}
			catch (Exception ex)
			{
				if (!HttpProcessor.IsOrdinaryDisconnectException(ex))
					Logger.Debug(ex, "PingWebSocketHandler");
			}
			finally
			{
				clients.TryRemove(clientId, out _);
				client?.Close();
				if (client != null)
				{
					List<string> subscribed;
					lock (hubLock)
						subscribed = channels.Values.Where(c => c.Subscribers.Contains(client)).Select(c => c.Key).ToList();
					foreach (string key in subscribed)
						Unsubscribe(client, key);
				}
			}
		}

		private void SendInitialState(ClientConnection client)
		{
			client.EnqueueJson(Json(new { type = "hello", serverTime = ServerClock.NowUnixMs, version = 4 }));
			client.EnqueueJson(BuildConfigurationsJson());
			foreach (ConfigRuntime rt in runtimes.Values)
				client.EnqueueJson(BuildStatusJson(rt));
			client.EnqueueJson(BuildSettingsJson());
			lock (logLock)
				client.EnqueueJson(Json(new { type = "logHistory", messages = logBuffer.ToArray() }));
		}

		#endregion

		#region Channels and session feeds

		/// <summary>A set of sessions shown together (a configuration's, or a saved file's) and the clients subscribed to it.  Guarded by hubLock.</summary>
		private sealed class Channel
		{
			public readonly string Key;
			public readonly List<SessionFeed> Feeds = new List<SessionFeed>();
			public readonly HashSet<ClientConnection> Subscribers = new HashSet<ClientConnection>();
			public Channel(string key) { Key = key; }
		}

		/// <summary>
		/// Connects a <see cref="MonitoringSession"/> to the web clients.  Session events are forwarded to subscribed clients
		/// from within the session's data lock, preserving order.
		/// </summary>
		private sealed class SessionFeed
		{
			public readonly MonitoringSession Session;
			public readonly string ChannelKey;
			private readonly HashSet<ClientConnection> subscribers = new HashSet<ClientConnection>();
			private ClientConnection[] subscriberArray = Array.Empty<ClientConnection>();

			public SessionFeed(MonitoringSession session, string channelKey)
			{
				Session = session;
				ChannelKey = channelKey;
				lock (session.DataLock)
				{
					session.SampleCompleted += OnSample;
					session.SampleVoided += OnVoid;
					session.AddressAdded += OnAddressAdded;
					session.HostnameResolved += OnHostname;
					session.RouteEventAdded += OnRouteEvent;
					session.StateChanged += OnStateChanged;
				}
			}

			public void Detach()
			{
				lock (Session.DataLock)
				{
					Session.SampleCompleted -= OnSample;
					Session.SampleVoided -= OnVoid;
					Session.AddressAdded -= OnAddressAdded;
					Session.HostnameResolved -= OnHostname;
					Session.RouteEventAdded -= OnRouteEvent;
					Session.StateChanged -= OnStateChanged;
					subscribers.Clear();
					subscriberArray = Array.Empty<ClientConnection>();
				}
			}

			/// <summary>Sends the session's full metadata to the client, then streams changes.</summary>
			public void Subscribe(ClientConnection client)
			{
				lock (Session.DataLock)
				{
					if (!subscribers.Add(client))
						return;
					subscriberArray = subscribers.ToArray();
					client.EnqueueJson(BuildSessionJson(Session, ChannelKey));
					client.EnqueueJson(Json(new
					{
						type = "addresses",
						sessionId = Session.Id,
						items = Session.Addresses.All().Select(a => new { id = a.id, ip = a.address.ToString(), host = a.hostname ?? "" }).ToArray(),
					}));
					client.EnqueueJson(BuildRouteEventsJson(Session, Session.GetRouteEvents()));
				}
			}

			public void Unsubscribe(ClientConnection client)
			{
				if (client == null) return;
				lock (Session.DataLock)
				{
					if (subscribers.Remove(client))
						subscriberArray = subscribers.ToArray();
				}
			}

			private void OnSample(MonitoringSession s, int ttl, PingSample r)
			{
				LiveItem item = new LiveItem { SessionId = s.Id, Ttl = (byte)ttl, Kind = 0, TimeUnixMs = s.ToUnixMs(r.TimeMs), Rtt = r.Rtt, Addr = r.Addr };
				foreach (ClientConnection c in subscriberArray)
					c.EnqueueLive(item);
			}

			private void OnVoid(MonitoringSession s, int ttl, PingSample previous)
			{
				LiveItem item = new LiveItem { SessionId = s.Id, Ttl = (byte)ttl, Kind = 1, TimeUnixMs = s.ToUnixMs(previous.TimeMs), Rtt = previous.Rtt, Addr = previous.Addr };
				foreach (ClientConnection c in subscriberArray)
					c.EnqueueLive(item);
			}

			private void OnAddressAdded(MonitoringSession s, ushort id, IPAddress ip)
			{
				SendAll(Json(new { type = "addresses", sessionId = s.Id, items = new[] { new { id, ip = ip.ToString(), host = s.Addresses.GetHostname(id) ?? "" } } }));
			}

			private void OnHostname(MonitoringSession s, ushort id, string host)
			{
				SendAll(Json(new { type = "addresses", sessionId = s.Id, items = new[] { new { id, ip = s.Addresses.GetAddress(id)?.ToString() ?? "", host = host ?? "" } } }));
			}

			private void OnRouteEvent(MonitoringSession s, RouteEvent e)
			{
				SendAll(BuildRouteEventsJson(s, new[] { e }));
			}

			private void OnStateChanged(MonitoringSession s)
			{
				SendAll(BuildSessionJson(s, ChannelKey));
			}

			private void SendAll(string json)
			{
				foreach (ClientConnection c in subscriberArray)
					c.EnqueueJson(json);
			}
		}

		private static string BuildSessionJson(MonitoringSession s, string channelKey)
		{
			return Json(new
			{
				type = "session",
				channel = channelKey,
				id = s.Id,
				target = s.TargetAddress.ToString(),
				// Every address the session has pinged as its destination (its host name may have resolved differently over time).
				targets = s.GetTargets().Select(ip => ip.ToString()).ToArray(),
				displayName = s.DisplayName,
				startMs = s.DataStartUnixMs,
				endMs = s.IsRunning ? (long?)null : Math.Max(s.DataStartUnixMs, s.ToUnixMs(s.LastRecordTimeMs)),
				// Times between runs when nothing was monitored: [[start, end], ...]
				gaps = s.Gaps.Select(g => new[] { g.start, g.end }).ToArray(),
				mode = s.Mode == SessionMode.Direct ? "direct" : "trace",
				intervalMs = s.IntervalMs,
				timeoutMs = s.TimeoutMs,
				destTtl = s.DestinationTtl,
				repliedTtls = s.GetRepliedTtls(),
				running = s.IsRunning,
				// Running, but sending no pings (the configuration's ping rate is 0).
				paused = s.IsRunning && s.IsPaused,
				readOnly = s.IsReadOnly,
			});
		}

		private static string BuildRouteEventsJson(MonitoringSession s, IEnumerable<RouteEvent> events)
		{
			return Json(new
			{
				type = "routeEvents",
				sessionId = s.Id,
				items = events.Select(e => new
				{
					t = s.ToUnixMs(e.TimeMs),
					kind = e.Kind switch { RouteEventKind.HopAddress => "addr", RouteEventKind.Target => "target", _ => "dest" },
					ttl = e.Ttl,
					value = e.Value,
					initial = e.Initial,
				}).ToArray(),
			});
		}

		/// <summary>Removes all sessions from a channel (its subscribers are told to drop them).</summary>
		private void ResetChannel(Channel ch)
		{
			lock (hubLock)
			{
				foreach (SessionFeed f in ch.Feeds)
				{
					f.Detach();
					feedsById.Remove(f.Session.Id);
				}
				bool hadFeeds = ch.Feeds.Count > 0;
				ch.Feeds.Clear();
				if (hadFeeds)
				{
					string json = Json(new { type = "channelReset", channel = ch.Key });
					foreach (ClientConnection c in ch.Subscribers)
						c.EnqueueJson(json);
				}
			}
		}

		/// <summary>Adds a session to a channel (unless it is there already) and sends it to the channel's subscribers.</summary>
		private void AddToChannel(Channel ch, MonitoringSession session)
		{
			lock (hubLock)
			{
				if (feedsById.ContainsKey(session.Id))
					return;
				SessionFeed feed = new SessionFeed(session, ch.Key);
				ch.Feeds.Add(feed);
				feedsById[session.Id] = feed;
				foreach (ClientConnection c in ch.Subscribers)
					feed.Subscribe(c);
			}
		}

		private SessionFeed FindFeed(int sessionId)
		{
			lock (hubLock)
				return feedsById.TryGetValue(sessionId, out SessionFeed f) ? f : null;
		}

		/// <summary>The sessions currently in a configuration's channel.</summary>
		private List<MonitoringSession> ChannelSessions(ConfigRuntime rt)
		{
			lock (hubLock)
				return rt.Channel.Feeds.Select(f => f.Session).ToList();
		}

		private void Subscribe(ClientConnection client, string key)
		{
			if (string.IsNullOrEmpty(key))
				return;
			if (key.StartsWith(ConfigChannelPrefix, StringComparison.Ordinal))
			{
				string guid = key.Substring(ConfigChannelPrefix.Length);
				PingConfiguration cfg = LoadConfig(guid);
				if (cfg == null)
				{
					client.EnqueueJson(Json(new { type = "channelError", channel = key, message = "Configuration not found." }));
					return;
				}
				ConfigRuntime rt = GetRuntime(guid);
				lock (hubLock)
				{
					if (rt.Channel.Subscribers.Add(client))
						foreach (SessionFeed f in rt.Channel.Feeds)
							f.Subscribe(client);
				}
				client.EnqueueJson(BuildStatusJson(rt));
				GetData(rt, cfg);
			}
			else if (key.StartsWith(FileChannelPrefix, StringComparison.Ordinal))
			{
				string fileName = key.Substring(FileChannelPrefix.Length);
				string path = ResolveHistoryPath(fileName);
				if (path == null)
				{
					client.EnqueueJson(Json(new { type = "channelError", channel = key, message = "Invalid file name." }));
					return;
				}
				Channel ch;
				bool created = false;
				lock (hubLock)
				{
					if (!channels.TryGetValue(key, out ch))
					{
						ch = channels[key] = new Channel(key);
						created = true;
					}
					if (ch.Subscribers.Add(client))
						foreach (SessionFeed f in ch.Feeds)
							f.Subscribe(client);
				}
				if (created)
					Task.Run(() => LoadFileChannel(ch, path, fileName));
			}
		}

		private void LoadFileChannel(Channel ch, string path, string fileName)
		{
			try
			{
				PingDataReader.Result result = PingDataReader.Load(path);
				lock (hubLock)
				{
					// Everyone may have left while it loaded.
					if (!channels.TryGetValue(ch.Key, out Channel current) || current != ch)
						return;
					AddToChannel(ch, result.Session);
				}
				OnLog("Opened saved session " + fileName + (result.Truncated ? " (the file ends with an incomplete block, which was ignored)" : ""));
			}
			catch (Exception ex)
			{
				string json = Json(new { type = "channelError", channel = ch.Key, message = "Unable to open " + fileName + ": " + ex.Message });
				lock (hubLock)
				{
					foreach (ClientConnection c in ch.Subscribers)
						c.EnqueueJson(json);
					if (channels.TryGetValue(ch.Key, out Channel current) && current == ch)
						channels.Remove(ch.Key);
				}
			}
		}

		private void Unsubscribe(ClientConnection client, string key)
		{
			if (string.IsNullOrEmpty(key))
				return;
			lock (hubLock)
			{
				if (!channels.TryGetValue(key, out Channel ch) || !ch.Subscribers.Remove(client))
					return;
				foreach (SessionFeed f in ch.Feeds)
					f.Unsubscribe(client);
				if (key.StartsWith(FileChannelPrefix, StringComparison.Ordinal) && ch.Subscribers.Count == 0)
				{
					foreach (SessionFeed f in ch.Feeds)
					{
						f.Detach();
						feedsById.Remove(f.Session.Id);
					}
					ch.Feeds.Clear();
					channels.Remove(key);
				}
			}
			if (key.StartsWith(ConfigChannelPrefix, StringComparison.Ordinal) && runtimes.TryGetValue(key.Substring(ConfigChannelPrefix.Length), out ConfigRuntime rt))
				MaybeScheduleUnload(rt);
		}

		#endregion

		#region Client messages

		private void HandleClientMessage(ClientConnection client, string message)
		{
			try
			{
				JObject msg = JObject.Parse(message);
				string action = msg.Value<string>("action");
				switch (action)
				{
					case "time":
						client.EnqueueJson(Json(new { type = "time", c = msg.Value<double>("c"), s = ServerClock.NowUnixMs }));
						break;
					case "query":
						HandleQuery(client, msg);
						break;
					case "subscribe":
						Subscribe(client, msg.Value<string>("channel"));
						break;
					case "unsubscribe":
						Unsubscribe(client, msg.Value<string>("channel"));
						break;
					case "start":
						HandleStart(msg.Value<string>("guid"));
						break;
					case "stop":
						HandleStop(msg.Value<string>("guid"));
						break;
					case "getConfigurations":
						client.EnqueueJson(BuildConfigurationsJson());
						break;
					case "saveConfig":
						HandleSaveConfig(client, msg["config"], msg.Value<string>("rid"));
						break;
					case "deleteConfig":
						HandleDeleteConfig(msg.Value<string>("guid"));
						break;
					case "setConfigurationOrder":
						HandleSetConfigurationOrder(msg["guids"] as JArray);
						break;
					case "setPingInterval":
						{
							// Previews an edited interval on the running configuration (and reverts it when the edit is cancelled).
							string guid = msg.Value<string>("guid");
							if (!TryReadPingIntervalMs(msg, "intervalMs", out int? intervalMs, out string error) || intervalMs == null)
							{
								client.EnqueueJson(Json(new { type = "error", message = error ?? PingIntervalError }));
								break;
							}
							if (guid != null && runtimes.TryGetValue(guid, out ConfigRuntime rt))
								rt.Run?.SetPingInterval(intervalMs.Value);
						}
						break;
					case "saveSettings":
						HandleSaveSettings(msg["settings"]);
						break;
					case "listHistory":
						client.EnqueueJson(BuildHistoryJson());
						break;
				}
			}
			catch (Exception ex)
			{
				client.EnqueueJson(Json(new { type = "error", message = ex.Message }));
			}
		}

		private void HandleQuery(ClientConnection client, JObject msg)
		{
			uint queryId = (uint)(msg.Value<long?>("qid") ?? 0);
			int sessionId = msg.Value<int?>("sessionId") ?? 0;
			int msPerCol = msg.Value<int?>("msPerCol") ?? 1000;
			long startCol = (long)(msg.Value<double?>("startCol") ?? 0);
			int colCount = Math.Clamp(msg.Value<int?>("colCount") ?? 0, 0, MaxQueryColumns);
			if (msPerCol < 1) msPerCol = 1;

			SessionFeed feed = FindFeed(sessionId);
			if (feed == null)
			{
				client.EnqueueBinary(BuildQueryFrame(queryId, sessionId, msPerCol, startCol, colCount, new List<(int, ColumnStats, int)>()));
				return;
			}
			MonitoringSession s = feed.Session;
			lock (s.DataLock)
			{
				List<(int ttl, ColumnStats stats, int nonEmpty)> results = s.Query(startCol, msPerCol, colCount);
				client.EnqueueBinary(BuildQueryFrame(queryId, sessionId, msPerCol, startCol, colCount, results));
			}
		}

		internal static byte[] BuildQueryFrame(uint queryId, int sessionId, int msPerCol, long startCol, int colCount, List<(int ttl, ColumnStats stats, int nonEmpty)> results)
		{
			int estimate = 32 + results.Sum(r => 3 + r.nonEmpty * 17);
			BinaryFrameWriter w = new BinaryFrameWriter(estimate);
			w.U8(BinaryFrameType.QueryResult);
			w.U32(queryId);
			w.U16((ushort)sessionId);
			w.U32((uint)msPerCol);
			w.F64(startCol);
			w.U16((ushort)colCount);
			w.U16((ushort)results.Count);
			foreach ((int ttl, ColumnStats st, int nonEmpty) in results)
			{
				w.U8((byte)ttl);
				w.U16((ushort)nonEmpty);
				for (int c = 0; c < st.Length; c++)
				{
					if (st.N[c] == 0) continue;
					w.U16((ushort)c);
					w.U16(st.N[c]);
					w.U16(st.Lost[c]);
					w.U16(st.Min[c]);
					w.U16(st.Max[c]);
					w.F32(st.Sum[c]);
					w.U16(st.Addr[c]);
					w.U8(st.Flags[c]);
				}
			}
			return w.ToArray();
		}

		private void HandleStart(string guid)
		{
			PingConfiguration cfg = LoadConfig(guid);
			if (cfg == null)
			{
				BroadcastError(string.IsNullOrEmpty(guid) ? "No configuration selected." : "Configuration not found.");
				return;
			}
			ConfigRuntime rt = GetRuntime(guid);
			lock (rt.Lock)
			{
				if (rt.IsBusy)
					return;
				rt.Starting = true;
				rt.UnloadTimer?.Dispose();
				rt.UnloadTimer = null;
			}
			BroadcastStatus(rt);
			Task.Run(async () =>
			{
				try
				{
					await StartAsync(rt, cfg).ConfigureAwait(false);
				}
				catch (Exception ex)
				{
					OnLog(cfg.displayName + ": failed to start: " + ex.Message);
					Logger.Debug(ex, "PingSession.Start");
				}
				finally
				{
					lock (rt.Lock) rt.Starting = false;
					BroadcastStatus(rt);
					MaybeScheduleUnload(rt);
				}
			});
		}

		private async Task StartAsync(ConfigRuntime rt, PingConfiguration cfg)
		{
			ConfigDataSet d = await GetData(rt, cfg).ConfigureAwait(false);
			ConfigDataSet.RunLock runLock;
			try
			{
				runLock = d.TryAcquireRunLock();
			}
			catch (Exception ex)
			{
				BroadcastError("Unable to start " + cfg.displayName + ": " + ex.Message);
				return;
			}
			if (runLock == null)
			{
				BroadcastError("\"" + cfg.displayName + "\" is already running in another PingTracer instance.");
				return;
			}
			try
			{
				if (settings.saveSessionData && d.IsStale())
				{
					OnLog("Reloading the saved data for " + cfg.displayName + ": another PingTracer instance has run it since it was loaded.");
					d = await BeginLoad(rt, cfg).ConfigureAwait(false);
				}
			}
			catch
			{
				runLock.Dispose();
				throw;
			}
			string name = cfg.displayName;
			PingSession run = new PingSession(cfg, settings, d, runLock);
			lock (rt.Lock)
			{
				rt.Run = run;
				// The sessions being continued must be on the channel (they are, unless the data was replaced meanwhile).
				foreach (MonitoringSession s in d.Sessions)
					AddToChannel(rt.Channel, s);
			}
			run.SessionCreated += s => AddToChannel(rt.Channel, s);
			run.Log += m => OnLog(name + ": " + m);
			run.StatusChanged += s =>
			{
				rt.Status = s;
				BroadcastStatus(rt);
			};
			run.Stopped += () =>
			{
				BroadcastStatus(rt);
				// Re-send session metadata so clients learn each session's end time.
				foreach (MonitoringSession s in ChannelSessions(rt))
					s.SetRunning(false);
				MaybeScheduleUnload(rt);
			};
			SetRemembered(cfg.guid, true);
			run.Start();
		}

		private void HandleStop(string guid)
		{
			if (string.IsNullOrEmpty(guid))
				return;
			// Asked for by the user: do not start it again when PingTracer next starts.
			SetRemembered(guid, false);
			if (!runtimes.TryGetValue(guid, out ConfigRuntime rt))
				return;
			PingSession run = rt.Run;
			if (run == null || !run.IsRunning)
				return;
			Task.Run(async () =>
			{
				try { await run.StopAsync().ConfigureAwait(false); }
				catch (Exception ex) { Logger.Debug(ex, "PingSession.StopAsync"); }
			});
		}

		/// <summary>
		/// Stops every run.  Called when the application exits.  The list of running configurations is left as it is, so they
		/// start again next time.
		/// </summary>
		public void Shutdown()
		{
			statusTimer.Dispose();
			List<Task> stopping = new List<Task>();
			foreach (ConfigRuntime rt in runtimes.Values)
			{
				PingSession run = rt.Run;
				if (run != null && run.IsRunning)
					stopping.Add(Task.Run(run.StopAsync));
			}
			try { Task.WaitAll(stopping.ToArray(), TimeSpan.FromSeconds(10)); } catch { }
		}

		private void HandleSaveConfig(ClientConnection client, JToken t, string requestId)
		{
			if (t == null)
			{
				BroadcastError("Invalid configuration data.");
				return;
			}
			string guid = t.Value<string>("guid");
			PingConfiguration cfg = string.IsNullOrEmpty(guid) ? null : LoadConfig(guid);
			// What decides which saved data is shown; when it changes, the configuration's data is reloaded.
			string dataIdentity = cfg == null ? null : DataIdentity(cfg);
			if (cfg == null)
			{
				cfg = new PingConfiguration();
				if (!string.IsNullOrEmpty(guid))
					cfg.guid = guid;
			}
			cfg.displayName = (t.Value<string>("displayName") ?? "").Trim();
			if (t["hosts"] is JArray hostsArray)
			{
				cfg.hosts = new List<Host>();
				foreach (JToken h in hostsArray)
				{
					string hostname = h.Type == JTokenType.String ? h.Value<string>() : h.Value<string>("hostname");
					if (!string.IsNullOrWhiteSpace(hostname))
						cfg.hosts.Add(new Host { hostname = hostname.Trim() });
				}
			}
			if (cfg.hosts == null || cfg.hosts.Count == 0)
			{
				BroadcastError("A configuration needs at least one host.");
				return;
			}
			if (string.IsNullOrWhiteSpace(cfg.displayName))
				cfg.displayName = cfg.GetHostString();
			if (!TryReadPingIntervalMs(t, "pingIntervalMs", out int? intervalMs, out string intervalError))
			{
				BroadcastError(intervalError);
				return;
			}
			cfg.pingIntervalMs = intervalMs ?? cfg.pingIntervalMs;
			cfg.pingIntervalCustom = t.Value<bool?>("pingIntervalCustom") ?? cfg.pingIntervalCustom;
			cfg.doTraceRoute = t.Value<bool?>("doTraceRoute") ?? cfg.doTraceRoute;
			cfg.reverseDnsLookup = t.Value<bool?>("reverseDnsLookup") ?? cfg.reverseDnsLookup;
			cfg.preferIPv4 = t.Value<bool?>("preferIPv4") ?? cfg.preferIPv4;
			cfg.monitorUnresponsiveHops = t.Value<bool?>("monitorUnresponsiveHops") ?? cfg.monitorUnresponsiveHops;
			cfg.drawServerNames = t.Value<bool?>("drawServerNames") ?? cfg.drawServerNames;
			cfg.drawLastPing = t.Value<bool?>("drawLastPing") ?? cfg.drawLastPing;
			cfg.drawAverage = t.Value<bool?>("drawAverage") ?? cfg.drawAverage;
			cfg.drawJitter = t.Value<bool?>("drawJitter") ?? cfg.drawJitter;
			cfg.drawMinMax = t.Value<bool?>("drawMinMax") ?? cfg.drawMinMax;
			cfg.drawPacketLoss = t.Value<bool?>("drawPacketLoss") ?? cfg.drawPacketLoss;
			cfg.drawLimitText = t.Value<bool?>("drawLimitText") ?? cfg.drawLimitText;
			cfg.badThreshold = IntOrNull(t, "badThreshold") ?? cfg.badThreshold;
			cfg.worseThreshold = IntOrNull(t, "worseThreshold") ?? cfg.worseThreshold;
			cfg.upperLimit = IntOrNull(t, "upperLimit") ?? cfg.upperLimit;
			cfg.lowerLimit = IntOrNull(t, "lowerLimit") ?? cfg.lowerLimit;
			cfg.ScalingMethodID = IntOrNull(t, "scalingMethodID") ?? cfg.ScalingMethodID;
			cfg.logFailures = t.Value<bool?>("logFailures") ?? cfg.logFailures;
			cfg.logSuccesses = t.Value<bool?>("logSuccesses") ?? cfg.logSuccesses;
			// 0 (or less) means the global setting.
			long? retentionSeconds = LongOrNull(t, "dataRetentionOverrideSeconds");
			if (retentionSeconds.HasValue)
				cfg.dataRetentionOverrideSeconds = retentionSeconds.Value <= 0 ? 0 : Math.Clamp(retentionSeconds.Value, MinRetentionSeconds, MaxRetentionSeconds);
			cfg.badThreshold = Math.Max(0, cfg.badThreshold);
			cfg.worseThreshold = Math.Max(0, cfg.worseThreshold);
			cfg.lowerLimit = Math.Max(0, cfg.lowerLimit);
			if (cfg.upperLimit <= cfg.lowerLimit)
				cfg.upperLimit = cfg.lowerLimit + 1;

			PingConfigurations.SaveSingleConfiguration(cfg);
			// A running configuration pings at the saved rate from now on (the editor's preview has usually set it already).
			if (runtimes.TryGetValue(cfg.guid, out ConfigRuntime running) && running.Run is PingSession run && run.IsRunning)
				run.SetPingInterval(cfg.pingIntervalMs);
			Broadcast(BuildConfigurationsJson());
			// Only the client that saved it: a pane there may be waiting to show a new configuration.
			client.EnqueueJson(Json(new { type = "configSaved", guid = cfg.guid, rid = requestId }));
			// The saved data shown depends on the hosts and retention; reload it if they changed (and it is loaded, and not running).
			if (dataIdentity != null && dataIdentity != DataIdentity(cfg) && runtimes.TryGetValue(cfg.guid, out ConfigRuntime rt))
			{
				bool reload;
				lock (rt.Lock)
					reload = !rt.IsBusy && rt.DataLoad != null;
				if (reload)
					BeginLoad(rt, cfg);
			}
		}

		public const long MinRetentionSeconds = 600;
		public const long MaxRetentionSeconds = 400L * 86400;
		/// <summary>Largest log size limit (1 TB), in megabytes.</summary>
		public const int MaxLogSizeLimitMB = 1000000;

		private string DataIdentity(PingConfiguration cfg)
			=> string.Join("|", PingSession.GetSessionKeys(cfg).Select(k => k.hostKey + "/" + k.mode)) + "#" + settings.RetentionSecondsFor(cfg);

		/// <summary>Reads a numeric field as a whole number; anything else (missing, not a number) is null.</summary>
		private static long? LongOrNull(JToken t, string name)
		{
			JToken v = t[name];
			if (v == null || (v.Type != JTokenType.Integer && v.Type != JTokenType.Float)) return null;
			double d = v.Value<double>();
			return double.IsFinite(d) ? (long)Math.Clamp(Math.Round(d), -1e15, 1e15) : null;
		}

		private static readonly string PingIntervalError = "The ping interval must be a whole number of milliseconds from "
			+ PingConfiguration.MinPingIntervalMs + " to " + PingConfiguration.MaxPingIntervalMs + " (one day), or 0 to pause.";

		/// <summary>
		/// Reads a ping interval field (see <see cref="PingConfiguration.pingIntervalMs"/>).  Returns false, with an error
		/// message, if the field is present but is not a whole number of milliseconds that is 0 (paused) or from
		/// <see cref="PingConfiguration.MinPingIntervalMs"/> to <see cref="PingConfiguration.MaxPingIntervalMs"/>.  A missing
		/// (or null) field is valid and reads as null.
		/// </summary>
		internal static bool TryReadPingIntervalMs(JToken t, string name, out int? intervalMs, out string error)
		{
			intervalMs = null;
			error = null;
			JToken v = t?[name];
			if (v == null || v.Type == JTokenType.Null)
				return true;
			long ms;
			if (v.Type == JTokenType.Integer)
				ms = v.Value<long>();
			else if (v.Type == JTokenType.Float && double.IsFinite(v.Value<double>()) && Math.Floor(v.Value<double>()) == v.Value<double>()
				&& Math.Abs(v.Value<double>()) < 1e15)
				ms = (long)v.Value<double>();
			else if (v.Type == JTokenType.String && long.TryParse(v.Value<string>(), System.Globalization.NumberStyles.Integer, System.Globalization.CultureInfo.InvariantCulture, out long parsed))
				ms = parsed;
			else
			{
				error = PingIntervalError;
				return false;
			}
			if (!PingConfiguration.IsValidPingIntervalMs(ms))
			{
				error = PingIntervalError;
				return false;
			}
			intervalMs = (int)ms;
			return true;
		}

		/// <summary>Reads an integer field, accepting numbers or numeric strings; anything else (missing, empty, not a number) is null.</summary>
		private static int? IntOrNull(JToken t, string name)
		{
			JToken v = t[name];
			if (v == null) return null;
			if (v.Type == JTokenType.Integer) return (int)Math.Clamp(v.Value<long>(), int.MinValue, int.MaxValue);
			if (v.Type == JTokenType.Float)
			{
				double d = v.Value<double>();
				return double.IsFinite(d) ? (int)Math.Clamp(Math.Round(d), int.MinValue, int.MaxValue) : null;
			}
			if (v.Type == JTokenType.String && int.TryParse(v.Value<string>(), System.Globalization.NumberStyles.Integer, System.Globalization.CultureInfo.InvariantCulture, out int i))
				return i;
			return null;
		}

		private void HandleDeleteConfig(string guid)
		{
			if (string.IsNullOrEmpty(guid))
			{
				BroadcastError("Invalid configuration id.");
				return;
			}
			runtimes.TryGetValue(guid, out ConfigRuntime rt);
			if (rt != null && rt.IsBusy)
			{
				BroadcastError("Stop the configuration before deleting it.");
				return;
			}
			try
			{
				if (!ConfigDataSet.DeleteData(settings.DataRoot, guid))
				{
					BroadcastError("This configuration is running in another PingTracer instance, so it cannot be deleted now.");
					return;
				}
			}
			catch (Exception ex)
			{
				BroadcastError("Unable to delete the configuration's saved data: " + ex.Message);
				return;
			}
			if (rt != null)
			{
				lock (rt.Lock)
				{
					rt.LoadGeneration++;
					rt.Data = null;
					rt.DataLoad = null;
					rt.Loading = false;
					rt.UnloadTimer?.Dispose();
					rt.UnloadTimer = null;
					ResetChannel(rt.Channel);
				}
				runtimes.TryRemove(guid, out _);
				lock (hubLock)
					channels.Remove(rt.Channel.Key);
			}
			SetRemembered(guid, false);
			PingConfigurations all = new PingConfigurations();
			all.Load();
			all.configurations.RemoveAll(c => c.guid == guid);
			all.Save();
			Broadcast(BuildConfigurationsJson());
			Broadcast(Json(new { type = "configDeleted", guid }));
		}

		/// <summary>Saves the order the user arranged the configurations in (see <see cref="Settings.configurationOrder"/>).</summary>
		private void HandleSetConfigurationOrder(JArray guids)
		{
			if (guids == null) return;
			PingConfigurations all = new PingConfigurations();
			all.Load();
			HashSet<string> known = new HashSet<string>(all.configurations.Select(c => c.guid));
			List<string> order = guids.Select(g => g.Type == JTokenType.String ? (string)g : null)
				.Where(g => g != null && known.Contains(g)).Distinct().ToList();
			lock (settingsLock)
			{
				settings.configurationOrder = order;
				settings.Save();
			}
			Broadcast(BuildConfigurationsJson());
		}

		private void HandleSaveSettings(JToken t)
		{
			if (t == null) return;
			long oldRetention, newRetention;
			int oldLogLimit, newLogLimit;
			bool savingTurnedOn;
			lock (settingsLock)
			{
				bool wasSaving = settings.saveSessionData;
				oldLogLimit = settings.logSizeLimitMB;
				settings.logSizeLimitMB = Math.Clamp(IntOrNull(t, "logSizeLimitMB") ?? settings.logSizeLimitMB, 1, MaxLogSizeLimitMB);
				newLogLimit = settings.logSizeLimitMB;
				settings.pingTimeoutMs = Math.Clamp(IntOrNull(t, "pingTimeoutMs") ?? settings.pingTimeoutMs, 200, 30000);
				settings.maxHopsDefault = Math.Clamp(IntOrNull(t, "maxHops") ?? settings.maxHopsDefault, 1, 255);
				settings.pingPayloadSizeBytes = Math.Clamp(IntOrNull(t, "payloadBytes") ?? settings.pingPayloadSizeBytes, 0, 65500);
				settings.saveSessionData = t.Value<bool?>("saveSessionData") ?? settings.saveSessionData;
				savingTurnedOn = settings.saveSessionData && !wasSaving;
				oldRetention = settings.globalDataRetentionSeconds;
				settings.globalDataRetentionSeconds = Math.Clamp(LongOrNull(t, "dataRetentionSeconds") ?? settings.globalDataRetentionSeconds, MinRetentionSeconds, MaxRetentionSeconds);
				newRetention = settings.globalDataRetentionSeconds;
				settings.Save();
			}
			Broadcast(BuildSettingsJson());
			if (newLogLimit != oldLogLimit)
				Program.SetLogSizeLimit(newLogLimit); // Culls now if the limit is exceeded.
			// Runs in progress take the new ping timeout, maximum hops and saving setting now.  (They read the payload size and
			// the global retention themselves.)  In the background: starting or stopping saving writes files.
			foreach (ConfigRuntime rt in runtimes.Values)
			{
				PingSession run = rt.Run;
				if (run != null && run.IsRunning)
				{
					Task.Run(() =>
					{
						try { run.ApplySettings(); }
						catch (Exception ex) { Logger.Debug(ex, "PingSession.ApplySettings"); }
					});
				}
			}
			// Saved data that is loaded but not running was loaded with the old settings: reload it for the configurations whose
			// data they change (with saving off, nothing was loaded from disk; the retention matters to those using the global one).
			if ((newRetention != oldRetention || savingTurnedOn) && !runtimes.IsEmpty)
			{
				PingConfigurations all = new PingConfigurations();
				all.Load();
				foreach (PingConfiguration cfg in all.configurations)
				{
					if (!runtimes.TryGetValue(cfg.guid, out ConfigRuntime rt))
						continue;
					if (!savingTurnedOn && cfg.dataRetentionOverrideSeconds > 0)
						continue;
					bool reload;
					lock (rt.Lock)
						reload = !rt.IsBusy && rt.DataLoad != null;
					if (reload)
						BeginLoad(rt, cfg);
				}
			}
		}

		private string DataDirectory => settings.DataRoot;

		private string BuildHistoryJson()
		{
			List<PingDataFile.FileInfoSummary> files = PingDataFile.ListSessionFiles(DataDirectory, recursive: true);
			return Json(new
			{
				type = "history",
				directory = Path.GetFullPath(DataDirectory),
				files = files.Select(f => new
				{
					fileName = f.FileName,
					sizeBytes = f.SizeBytes,
					startMs = f.StartUnixMs,
					lastWriteMs = f.LastWriteUnixMs,
					endMs = f.EndUnixMs,
					displayName = f.DisplayName,
					target = f.Target,
					mode = f.Mode == SessionMode.Direct ? "direct" : "trace",
				}).ToArray(),
			});
		}

		/// <summary>Resolves a history file name (a path relative to the data directory) to a full path inside it, or null.</summary>
		private string ResolveHistoryPath(string fileName)
		{
			if (string.IsNullOrWhiteSpace(fileName) || !fileName.EndsWith(PingDataFile.FileExtension, StringComparison.OrdinalIgnoreCase))
				return null;
			foreach (string part in fileName.Split('/', '\\'))
				if (part.Length == 0 || part == "." || part == ".." || part.IndexOfAny(Path.GetInvalidFileNameChars()) >= 0)
					return null;
			string root = Path.GetFullPath(DataDirectory).TrimEnd(Path.DirectorySeparatorChar, Path.AltDirectorySeparatorChar) + Path.DirectorySeparatorChar;
			string full = Path.GetFullPath(Path.Combine(root, fileName));
			return full.StartsWith(root, StringComparison.OrdinalIgnoreCase) ? full : null;
		}

		#endregion

		#region JSON builders

		private static readonly JsonSerializerSettings jsonSettings = new JsonSerializerSettings { NullValueHandling = NullValueHandling.Include };

		private static string Json(object o) => JsonConvert.SerializeObject(o, jsonSettings);

		private static PingConfiguration LoadConfig(string guid)
		{
			if (string.IsNullOrEmpty(guid)) return null;
			PingConfigurations all = new PingConfigurations();
			all.Load();
			return all.configurations.FirstOrDefault(c => c.guid == guid);
		}

		/// <summary>Every configuration, with all of its settings.</summary>
		private string BuildConfigurationsJson()
		{
			PingConfigurations all = new PingConfigurations();
			all.Load();
			// In the user's order; those not in it (new ones) after, alphabetically (as loaded).
			Dictionary<string, int> rank = new Dictionary<string, int>();
			lock (settingsLock)
				for (int i = 0; i < settings.configurationOrder.Count; i++)
					rank[settings.configurationOrder[i]] = i;
			List<PingConfiguration> ordered = all.configurations
				.Select((c, i) => (c, i))
				.OrderBy(x => rank.TryGetValue(x.c.guid ?? "", out int r) ? r : int.MaxValue)
				.ThenBy(x => x.i)
				.Select(x => x.c)
				.ToList();
			return Json(new
			{
				type = "configurations",
				configurations = ordered.Select(ConfigJson).ToList(),
				// The configuration a browser with no saved layout shows first.
				defaultGuid = settings.lastLoadedConfigurationGuid,
			});
		}

		private static object ConfigJson(PingConfiguration cfg)
		{
			return new
			{
				guid = cfg.guid,
				displayName = cfg.displayName,
				hosts = cfg.hosts?.Select(h => h.hostname).ToList() ?? new List<string>(),
				pingIntervalMs = cfg.pingIntervalMs,
				pingIntervalCustom = cfg.pingIntervalCustom,
				doTraceRoute = cfg.doTraceRoute,
				reverseDnsLookup = cfg.reverseDnsLookup,
				preferIPv4 = cfg.preferIPv4,
				monitorUnresponsiveHops = cfg.monitorUnresponsiveHops,
				drawServerNames = cfg.drawServerNames,
				drawLastPing = cfg.drawLastPing,
				drawAverage = cfg.drawAverage,
				drawJitter = cfg.drawJitter,
				drawMinMax = cfg.drawMinMax,
				drawPacketLoss = cfg.drawPacketLoss,
				drawLimitText = cfg.drawLimitText,
				badThreshold = cfg.badThreshold,
				worseThreshold = cfg.worseThreshold,
				upperLimit = cfg.upperLimit,
				lowerLimit = cfg.lowerLimit,
				scalingMethodID = cfg.ScalingMethodID,
				logFailures = cfg.logFailures,
				logSuccesses = cfg.logSuccesses,
				dataRetentionOverrideSeconds = cfg.dataRetentionOverrideSeconds,
			};
		}

		private static string BuildStatusJson(ConfigRuntime rt)
		{
			PingSession run = rt.Run;
			bool running = run?.IsRunning ?? false;
			string status = rt.Starting && !running ? "Starting…" : rt.Loading && !running ? "Loading saved data…" : rt.Status;
			return Json(new
			{
				type = "status",
				guid = rt.Guid,
				status,
				isRunning = running,
				starting = rt.Starting,
				loading = rt.Loading,
				sent = run?.SentCount ?? 0,
				lost = run?.LostCount ?? 0,
				serverTime = ServerClock.NowUnixMs,
			});
		}

		private string BuildSettingsJson()
		{
			return Json(new
			{
				type = "settings",
				pingTimeoutMs = settings.pingTimeoutMs,
				maxHops = settings.maxHopsDefault,
				payloadBytes = settings.pingPayloadSizeBytes,
				saveSessionData = settings.saveSessionData,
				dataRetentionSeconds = settings.globalDataRetentionSeconds,
				dataDirectory = Path.GetFullPath(DataDirectory),
				logSizeLimitMB = settings.logSizeLimitMB,
				logDirectory = Globals.MonthlyLogDirectory == null ? null : Path.GetFullPath(Globals.MonthlyLogDirectory),
			});
		}

		#endregion

		#region Broadcasting

		private void BroadcastStatus(ConfigRuntime rt) => Broadcast(BuildStatusJson(rt));

		private void OnLog(string message)
		{
			// The date too: the log keeps lines from runs that last for days.
			string line = DateTime.Now.ToString("yyyy-MM-dd HH:mm:ss", System.Globalization.CultureInfo.InvariantCulture) + "  " + message;
			lock (logLock)
			{
				logBuffer.Add(line);
				if (logBuffer.Count > MaxLogLines)
					logBuffer.RemoveRange(0, logBuffer.Count - MaxLogLines);
			}
			Broadcast(Json(new { type = "log", message = line }));
		}

		private void Broadcast(string json)
		{
			foreach (ClientConnection c in clients.Values)
				c.EnqueueJson(json);
		}

		private void BroadcastError(string message) => Broadcast(Json(new { type = "error", message }));

		#endregion
	}
}
