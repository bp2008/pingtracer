using PingTracer.Services;
using PingTracer.Services.Pinging;
using PingTracer.Storage;
using System;
using System.Collections.Generic;
using System.Linq;
using System.Net;
using System.Threading;
using System.Threading.Tasks;
using Xunit;

namespace PingTracer.Tests
{
	public class RouteMonitorTests
	{
		private static readonly IPAddress Target = IPAddress.Parse("198.51.100.10");
		private static IPAddress Router(int ttl) => IPAddress.Parse("203.0.113." + ttl);

		/// <summary>A pinger whose answers come from a function, completing either immediately or when released by the test.</summary>
		private sealed class FakePinger : IPinger
		{
			public Func<int, PingOutcome> Respond;
			/// <summary>If set, answers instead of <see cref="Respond"/>, given the address pinged.</summary>
			public Func<IPAddress, int, PingOutcome> RespondTo;
			public readonly List<int> Sent = new List<int>();
			public readonly List<IPAddress> SentTo = new List<IPAddress>();
			public readonly List<int> Timeouts = new List<int>();
			public bool Manual;
			public readonly Dictionary<int, TaskCompletionSource<PingOutcome>> Waiting = new Dictionary<int, TaskCompletionSource<PingOutcome>>();

			public Task<PingOutcome> PingAsync(IPAddress target, int ttl, int timeoutMs, CancellationToken ct)
			{
				lock (Sent) { Sent.Add(ttl); SentTo.Add(target); Timeouts.Add(timeoutMs); }
				if (!Manual)
					return Task.FromResult(RespondTo != null ? RespondTo(target, ttl) : Respond(ttl));
				TaskCompletionSource<PingOutcome> tcs = new TaskCompletionSource<PingOutcome>();
				Waiting[ttl] = tcs;
				return tcs.Task;
			}

			public int Completed;
			public MonitoringSession Session;

			/// <summary>Completes the ping for a TTL and waits until the monitor has processed it.</summary>
			public void Release(int ttl)
			{
				int before = Volatile.Read(ref Completed);
				Waiting[ttl].SetResult(Respond(ttl));
				// Pings voided while pending raise no event, so this wait is bounded rather than asserted.
				SpinWait.SpinUntil(() => Volatile.Read(ref Completed) > before, 300);
				// The counter is incremented while the monitor holds the session lock; taking it waits for processing to finish.
				lock (Session.DataLock) { }
			}

			public Task<string> ReverseLookupAsync(IPAddress address) => Task.FromResult<string>(null);
		}

		/// <summary>Simulates a path where routers 1..length-1 answer TTL-expired and the target answers at TTL >= length.</summary>
		private static Func<int, PingOutcome> Path(Func<int> length, Func<int, bool> silent = null, bool destinationDown = false)
		{
			return ttl =>
			{
				int len = length();
				if (ttl >= len)
					return destinationDown ? PingOutcome.Lost : new PingOutcome(PingOutcomeKind.EchoReply, Target, 20);
				if (silent != null && silent(ttl))
					return PingOutcome.Lost;
				return new PingOutcome(PingOutcomeKind.TtlExpired, Router(ttl), ttl);
			};
		}

		private static (RouteMonitor monitor, MonitoringSession session, FakePinger pinger) Create(Func<int, PingOutcome> respond, int maxHops = 10, bool trace = true)
		{
			MonitoringSession s = new MonitoringSession(Target, "test", trace ? SessionMode.TraceRoute : SessionMode.Direct, 1000, 1000);
			FakePinger p = new FakePinger { Respond = respond, Session = s };
			s.SampleCompleted += (_, _, _) => Interlocked.Increment(ref p.Completed);
			s.SampleVoided += (_, _, r) => { };
			RouteMonitor m = new RouteMonitor(s, p, new RouteMonitorOptions { TraceRoute = trace, MaxHops = maxHops, TimeoutMs = 1000, IntervalMs = 1000 });
			return (m, s, p);
		}

		private static (int n, int succ) Totals(MonitoringSession s, int ttl)
		{
			const int msPerCol = 1_000_000_000;
			var q = s.Query(s.StartUnixMs / msPerCol, msPerCol, 2).FirstOrDefault(r => r.ttl == ttl);
			if (q.stats == null) return (0, 0);
			int n = q.stats.N[0] + q.stats.N[1];
			return (n, n - q.stats.Lost[0] - q.stats.Lost[1]);
		}

		[Fact]
		public void DiscoversDestinationAndVoidsTtlsBeyondIt()
		{
			var (m, s, p) = Create(Path(() => 5));
			m.RunCycle();
			Assert.Equal(Enumerable.Range(1, 10), p.Sent.OrderBy(x => x));
			Assert.Equal(5, s.DestinationTtl);
			for (int ttl = 1; ttl <= 5; ttl++)
				Assert.Equal((1, 1), Totals(s, ttl));
			for (int ttl = 6; ttl <= 10; ttl++)
				Assert.Equal((0, 0), Totals(s, ttl));

			p.Sent.Clear();
			m.RunCycle();
			Assert.Equal(Enumerable.Range(1, 5), p.Sent.OrderBy(x => x));
			Assert.Equal((2, 2), Totals(s, 5));
			Assert.Equal(new[] { 1, 2, 3, 4, 5 }, s.GetRepliedTtls());
		}

		[Fact]
		public void TimeoutAndMaxHopsChangeTheNextCycle()
		{
			var (m, s, p) = Create(Path(() => 5));
			m.RunCycle();
			Assert.Equal(5, s.DestinationTtl);
			Assert.All(p.Timeouts, t => Assert.Equal(1000, t));

			p.Sent.Clear();
			p.Timeouts.Clear();
			m.TimeoutMs = 300;
			m.MaxHops = 3;
			m.RunCycle();
			Assert.Equal(new[] { 1, 2, 3 }, p.Sent.OrderBy(x => x));
			Assert.All(p.Timeouts, t => Assert.Equal(300, t));

			p.Sent.Clear();
			m.MaxHops = 30;
			m.RunCycle();
			Assert.Equal(Enumerable.Range(1, 5), p.Sent.OrderBy(x => x));
			// Out-of-range values are clamped, as at construction.
			m.MaxHops = 0;
			m.TimeoutMs = 1;
			Assert.Equal(1, m.MaxHops);
			Assert.Equal(100, m.TimeoutMs);
		}

		[Fact]
		public async Task LoweringTheTimeoutKeepsTheLongerOneForPingsAlreadySent()
		{
			MonitoringSession s = new MonitoringSession(Target, "test", SessionMode.Direct, 1000, 400);
			s.SetTimeoutMs(100);
			Assert.Equal(100, s.TimeoutMs);
			Assert.Equal(400, s.LongestPendingTimeoutMs); // pings sent with 400 ms may still be in flight
			s.SetTimeoutMs(1000);
			Assert.Equal(1000, s.LongestPendingTimeoutMs);
			s.SetTimeoutMs(100);
			Assert.Equal(1000, s.LongestPendingTimeoutMs);
			await Task.Delay(1200);
			Assert.Equal(100, s.LongestPendingTimeoutMs);
		}

		[Fact]
		public void EchoArrivingOutOfOrderIsVoidedRetroactively()
		{
			var (m, s, p) = Create(Path(() => 5), maxHops: 8);
			p.Manual = true;
			List<int> voided = new List<int>();
			s.SampleVoided += (sess, ttl, r) => voided.Add(ttl);
			RouteMonitor.Cycle cycle = m.RunCycle();
			p.Release(7); // the destination's reply to TTL 7 arrives first
			p.Release(6);
			Assert.Equal(6, s.DestinationTtl);
			p.Release(5); // now the real destination TTL
			Assert.Equal(5, s.DestinationTtl);
			Assert.Equal(new[] { 6, 7 }, voided.OrderBy(x => x));
			Assert.DoesNotContain(6, s.GetRepliedTtls());
			Assert.DoesNotContain(7, s.GetRepliedTtls());
			Assert.All(s.GetRouteEvents().Where(e => e.Kind == RouteEventKind.DestinationTtl), e => Assert.True(e.Initial));
			foreach (int ttl in new[] { 1, 2, 3, 4, 8 })
				p.Release(ttl);
			Assert.True(cycle.Completion.IsCompleted);
			Assert.Equal((0, 0), Totals(s, 7));
			Assert.Equal((0, 0), Totals(s, 8));
			Assert.Equal((1, 1), Totals(s, 5));
		}

		[Fact]
		public void RouteShorteningIsDetectedImmediately()
		{
			int length = 6;
			var (m, s, p) = Create(Path(() => length));
			m.RunCycle();
			Assert.Equal(6, s.DestinationTtl);
			length = 4;
			m.RunCycle();
			Assert.Equal(4, s.DestinationTtl);
			// Second cycle's echoes at TTL 5 and 6 are beyond the new destination.
			Assert.Equal((1, 1), Totals(s, 5)); // only the first cycle's TTL-expired reply
			Assert.Equal((1, 1), Totals(s, 6));
			Assert.Contains(s.GetRouteEvents(), e => e.Kind == RouteEventKind.DestinationTtl && e.Ttl == 4 && e.Value == 6);
		}

		[Fact]
		public void RouteLengtheningIsDetectedWhenRouterAnswersAtDestinationTtl()
		{
			int length = 5;
			var (m, s, p) = Create(Path(() => length));
			m.RunCycle();
			Assert.Equal(5, s.DestinationTtl);
			length = 7;
			m.RunCycle(); // TTL 5 now answers TTL-expired: the route is longer.
			Assert.Equal(5, s.DestinationTtl);
			p.Sent.Clear();
			m.RunCycle(); // extension scan finds the destination at 7
			Assert.Contains(7, p.Sent);
			Assert.Equal(7, s.DestinationTtl);
			Assert.True(Totals(s, 7).succ >= 1);
		}

		[Fact]
		public void LostDestinationKeepsDestinationTtlAndVoidsExtensionProbes()
		{
			bool down = false;
			var (m, s, p) = Create(ttl => Path(() => 5, destinationDown: down)(ttl), maxHops: 20);
			m.RunCycle();
			Assert.Equal(5, s.DestinationTtl);
			down = true;
			bool extended = false;
			for (int i = 0; i < 30; i++)
			{
				p.Sent.Clear();
				m.RunCycle();
				if (p.Sent.Any(t => t > 5)) extended = true;
			}
			Assert.True(extended, "Expected periodic probing beyond the destination while it is not answering");
			Assert.Equal(5, s.DestinationTtl);
			for (int ttl = 6; ttl <= 20; ttl++)
				Assert.Equal((0, 0), Totals(s, ttl));
			var dest = Totals(s, 5);
			Assert.Equal(31, dest.n);
			Assert.Equal(1, dest.succ);
		}

		[Fact]
		public void SilentHopsAreThrottledButDestinationIsNot()
		{
			var (m, s, p) = Create(Path(() => 6, silent: ttl => ttl == 3));
			for (int i = 0; i < 40; i++)
				m.RunCycle();
			int sentToSilent = p.Sent.Count(t => t == 3);
			int sentToDest = p.Sent.Count(t => t == 6);
			Assert.Equal(40, sentToDest);
			// Never-answering hops are not throttled until enough pings go unanswered, then only every few cycles.
			Assert.InRange(sentToSilent, 10, 20);
		}

		[Fact]
		public void DirectModeRecordsAtTtlZero()
		{
			var (m, s, p) = Create(ttl => ttl >= 64 ? new PingOutcome(PingOutcomeKind.EchoReply, Target, 12) : PingOutcome.Lost, trace: false);
			m.RunCycle();
			m.RunCycle();
			Assert.All(p.Sent, ttl => Assert.Equal(128, ttl));
			Assert.Equal((2, 2), Totals(s, 0));
			Assert.Equal(0, s.DestinationTtl);
		}

		[Fact]
		public void NewAddressAtHopProducesRouteEvent()
		{
			IPAddress hop2 = Router(2);
			var (m, s, p) = Create(ttl =>
			{
				if (ttl >= 3) return new PingOutcome(PingOutcomeKind.EchoReply, Target, 5);
				if (ttl == 2) return new PingOutcome(PingOutcomeKind.TtlExpired, hop2, 2);
				return new PingOutcome(PingOutcomeKind.TtlExpired, Router(1), 1);
			});
			m.RunCycle();
			hop2 = IPAddress.Parse("192.0.2.99");
			m.RunCycle();
			List<RouteEvent> events = s.GetRouteEvents().Where(e => e.Kind == RouteEventKind.HopAddress && e.Ttl == 2).ToList();
			Assert.Equal(2, events.Count);
			// Both happened within the learning period, so both count as discovery.
			Assert.All(events, e => Assert.True(e.Initial));
			Assert.Equal(hop2, s.Addresses.GetAddress(events[1].Value));
		}

		private static readonly IPAddress OtherTarget = IPAddress.Parse("198.51.100.20");

		/// <summary>Two servers for one host name: <see cref="Target"/> at the given hop, and <see cref="OtherTarget"/> at another.</summary>
		private static Func<IPAddress, int, PingOutcome> TwoServers(int targetHops, int otherHops)
		{
			return (to, ttl) =>
			{
				int len = to.Equals(OtherTarget) ? otherHops : targetHops;
				if (ttl >= len)
					return new PingOutcome(PingOutcomeKind.EchoReply, to, 20);
				// The routes share their first hops and then diverge.
				return new PingOutcome(PingOutcomeKind.TtlExpired, ttl <= 2 || !to.Equals(OtherTarget) ? Router(ttl) : IPAddress.Parse("192.0.2." + ttl), ttl);
			};
		}

		[Fact]
		public void ChangingTheTargetPingsTheNewAddressAndFollowsItsRoute()
		{
			var (m, s, p) = Create(null);
			p.RespondTo = TwoServers(4, 6);
			m.RunCycle();
			Assert.Equal(4, s.DestinationTtl);
			Assert.All(p.SentTo, a => Assert.Equal(Target, a));

			Assert.True(s.UpdateTarget(OtherTarget, "test [other]"));
			Assert.False(s.UpdateTarget(OtherTarget, "test [other]"), "the same address again is not a change");
			RouteEvent change = Assert.Single(s.GetRouteEvents(), e => e.Kind == RouteEventKind.Target);
			Assert.False(change.Initial);
			Assert.Equal(OtherTarget, s.Addresses.GetAddress(change.Value));
			Assert.Equal(new[] { Target, OtherTarget }, s.GetTargets());

			lock (p.Sent) { p.Sent.Clear(); p.SentTo.Clear(); }
			for (int i = 0; i < 3; i++)
				m.RunCycle();
			Assert.All(p.SentTo, a => Assert.Equal(OtherTarget, a));
			// The new server is further away: found by the usual route-lengthening logic.
			Assert.Equal(6, s.DestinationTtl);
			Assert.Contains(s.GetRouteEvents(), e => e.Kind == RouteEventKind.DestinationTtl && e.Ttl == 6 && e.Value == 4 && !e.Initial);
			Assert.True(s.Addresses.TryGetId(IPAddress.Parse("192.0.2.3"), out _), "the new route's hops are recorded");
		}

		[Fact]
		public async Task LateRepliesToThePreviousTargetDoNotMoveTheDestination()
		{
			var (m, s, p) = Create(null);
			p.RespondTo = TwoServers(4, 6);
			m.RunCycle();
			Assert.Equal(4, s.DestinationTtl);

			// A cycle to the old server is still in flight when the name starts resolving to the new one.
			p.Manual = true;
			RouteMonitor.Cycle old = m.RunCycle();
			Assert.True(SpinWait.SpinUntil(() => p.Waiting.Count == 4, 2000));
			s.UpdateTarget(OtherTarget, "test [other]");
			p.Manual = false;
			for (int i = 0; i < 3; i++)
				m.RunCycle();
			Assert.Equal(6, s.DestinationTtl);

			// The old server's echo at TTL 4 arrives late.  It is recorded, but it says nothing about the route to the new server.
			foreach (int ttl in new[] { 4, 1, 2, 3 })
				p.Waiting[ttl].SetResult(TwoServers(4, 6)(Target, ttl));
			Assert.Same(old.Completion, await Task.WhenAny(old.Completion, Task.Delay(2000)));
			lock (s.DataLock) { }
			Assert.Equal(6, s.DestinationTtl);
			Assert.True(s.Addresses.TryGetId(Target, out ushort oldId));
			List<PingSample> hop4 = new List<PingSample>();
			lock (s.DataLock)
			{
				HopSeries h = s.GetHop(4);
				long cursor = h.FirstIndex;
				h.CopyStableRecords(ref cursor, long.MaxValue, hop4);
			}
			Assert.Equal(2, hop4.Count(r => r.IsSuccess && r.Addr == oldId)); // the first cycle's echo and the late one
		}

		[Fact]
		public async Task StartAfterStopDoesNothing()
		{
			// PingSession can create a monitor (a DNS retry) while it is being stopped; such a monitor must never run.
			var (m, s, p) = Create(Path(() => 3), maxHops: 4);
			await m.StopAsync();
			m.Start();
			await Task.Delay(100);
			lock (p.Sent) Assert.Empty(p.Sent);
			Assert.False(s.IsRunning);
		}

		[Fact]
		public async Task StopDoesNotWaitForPingsInFlight()
		{
			var (m, s, p) = Create(Path(() => 3), maxHops: 4);
			p.Manual = true;
			m.Start();
			Assert.True(SpinWait.SpinUntil(() => { lock (p.Sent) return p.Sent.Count >= 4; }, 2000));
			Assert.True(SpinWait.SpinUntil(() => p.Waiting.Count >= 4, 2000));
			p.Release(1); // one ping completes before the stop

			System.Diagnostics.Stopwatch sw = System.Diagnostics.Stopwatch.StartNew();
			await m.StopAsync();
			Assert.True(sw.ElapsedMilliseconds < 500, $"StopAsync took {sw.ElapsedMilliseconds} ms");
			Assert.False(s.IsRunning);
			Assert.Equal((1, 1), Totals(s, 1));
			// Pings still in flight were voided: neither replies nor losses.
			for (int ttl = 2; ttl <= 4; ttl++)
				Assert.Equal((0, 0), Totals(s, ttl));

			// Results arriving after the stop are ignored and change nothing.
			for (int ttl = 2; ttl <= 4; ttl++)
				p.Waiting[ttl].SetResult(p.Respond(ttl));
			await Task.Delay(50);
			lock (s.DataLock) { }
			for (int ttl = 2; ttl <= 4; ttl++)
				Assert.Equal((0, 0), Totals(s, ttl));
			Assert.Equal(0, s.DestinationTtl);
			Assert.All(s.GetRouteEvents(), e => Assert.True(e.Kind == RouteEventKind.HopAddress && e.Ttl == 1)); // only from the reply before the stop
		}

		[Fact]
		public async Task PausedMonitorSendsNothingUntilResumedThenPingsAtOnce()
		{
			MonitoringSession s = new MonitoringSession(Target, "test", SessionMode.Direct, 1000, 1000);
			FakePinger p = new FakePinger { Respond = _ => new PingOutcome(PingOutcomeKind.EchoReply, Target, 5), Session = s };
			RouteMonitor m = new RouteMonitor(s, p, new RouteMonitorOptions { TraceRoute = false, TimeoutMs = 1000, IntervalMs = 100, Paused = true });
			m.Start();
			try
			{
				await Task.Delay(350);
				lock (p.Sent) Assert.Empty(p.Sent);
				Assert.True(s.IsRunning);
				Assert.True(s.IsPaused);
				Assert.Equal(100, s.IntervalMs);

				m.Paused = false;
				lock (p.Sent) Assert.Single(p.Sent); // at once, not an interval later
				Assert.False(s.IsPaused);
				Assert.True(SpinWait.SpinUntil(() => { lock (p.Sent) return p.Sent.Count >= 3; }, 2000));

				m.Paused = true;
				await Task.Delay(50); // a cycle already being dispatched may still finish
				int sent;
				lock (p.Sent) sent = p.Sent.Count;
				await Task.Delay(350);
				lock (p.Sent) Assert.Equal(sent, p.Sent.Count);
				Assert.True(s.IsPaused);

				// Changing the interval while paused does not resume.
				m.IntervalMs = 200;
				await Task.Delay(350);
				lock (p.Sent) Assert.Equal(sent, p.Sent.Count);
				Assert.Equal(200, s.IntervalMs);
			}
			finally
			{
				await m.StopAsync();
			}
			Assert.False(s.IsRunning);
		}
	}
}
