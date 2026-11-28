using PingTracer.Storage;
using System.Collections.Generic;
using Xunit;

namespace PingTracer.Tests
{
	public class HopSeriesTests
	{
		private static HopSeries Build(params (uint t, ushort rtt, ushort addr)[] records)
		{
			HopSeries h = new HopSeries(3);
			foreach (var r in records)
			{
				RecordHandle handle = h.Begin(r.t);
				if (r.rtt != PingRecordStatus.Pending)
					Assert.True(h.Complete(handle, r.rtt, r.addr, out _));
			}
			return h;
		}

		[Fact]
		public void BeginClampsBackwardsTime()
		{
			HopSeries h = new HopSeries(1);
			h.Begin(100);
			RecordHandle r = h.Begin(50);
			Assert.True(h.TryGet(r, out PingSample rec));
			Assert.Equal(100u, rec.TimeMs);
		}

		[Fact]
		public void SupportsSessionsLongerThan32BitMilliseconds()
		{
			HopSeries h = new HopSeries(1);
			long sixtyDays = 60L * 86400 * 1000;
			long[] times = { 0, 1000, uint.MaxValue - 5L, uint.MaxValue + 10L, sixtyDays, sixtyDays + 1000 };
			foreach (long t in times)
				h.Complete(h.Begin(t), 7, 0, out _);
			// Logical indices may skip when a chunk is started early to keep offsets in 32 bits, but must stay ordered.
			for (int i = 1; i < times.Length; i++)
				Assert.True(h.LowerBound(times[i]) > h.LowerBound(times[i - 1]));
			Assert.Equal(h.EndIndex, h.LowerBound(sixtyDays + 1001));
			// One column per day: the last two records fall on day 60.
			ColumnStats st = new ColumnStats(61);
			h.Aggregate(0, 0, 86400 * 1000, st);
			Assert.Equal(2, st.N[0]);
			Assert.Equal(2, st.N[49]);
			Assert.Equal(2, st.N[60]);
			h.PruneOlderThan(sixtyDays);
			ColumnStats after = new ColumnStats(61);
			h.Aggregate(0, 0, 86400 * 1000, after);
			Assert.Equal(0, after.N[0]);
			Assert.Equal(2, after.N[60]);
		}

		[Fact]
		public void CompleteOnlyOnce()
		{
			HopSeries h = new HopSeries(1);
			RecordHandle r = h.Begin(10);
			Assert.True(h.Complete(r, 5, 0, out _));
			Assert.False(h.Complete(r, 6, 0, out _));
			Assert.Equal(1, h.ReplyCount);
		}

		[Fact]
		public void AggregatesIntoAlignedColumns()
		{
			// Session starts at Unix ms 10_000; columns of 1000 ms starting at column 10 (= session start).
			HopSeries h = Build(
				(0, 10, 0), (500, 20, 0),          // column 0: two successes
				(1000, PingRecordStatus.Lost, AddressTable.None), (1500, 30, 1), // column 1: one loss, one success
				(2100, PingRecordStatus.Pending, 0), // pending: ignored
				(3000, 40, 0));                    // column 3
			ColumnStats st = new ColumnStats(5);
			int nonEmpty = h.Aggregate(10_000, 10, 1000, st);
			Assert.Equal(3, nonEmpty);
			Assert.Equal(2, st.N[0]); Assert.Equal(0, st.Lost[0]); Assert.Equal(10, st.Min[0]); Assert.Equal(20, st.Max[0]); Assert.Equal(30f, st.Sum[0]);
			Assert.Equal(2, st.N[1]); Assert.Equal(1, st.Lost[1]); Assert.Equal(30f, st.Sum[1]); Assert.Equal(1, st.Addr[1]);
			Assert.Equal(0, st.N[2]);
			Assert.Equal(1, st.N[3]); Assert.Equal(40, st.Max[3]);
		}

		[Fact]
		public void AggregationFlagsMultipleAddressesAndPicksMajority()
		{
			HopSeries h = Build((0, 10, 5), (100, 10, 6), (200, 10, 6), (300, 10, 6));
			ColumnStats st = new ColumnStats(1);
			h.Aggregate(0, 0, 1000, st);
			Assert.Equal(6, st.Addr[0]);
			Assert.Equal(ColumnStats.FlagMultipleAddresses, st.Flags[0]);

			HopSeries same = Build((0, 10, 2), (100, 12, 2));
			ColumnStats st2 = new ColumnStats(1);
			same.Aggregate(0, 0, 1000, st2);
			Assert.Equal(0, st2.Flags[0]);
		}

		[Fact]
		public void VoidRecordsAreExcluded()
		{
			HopSeries h = new HopSeries(1);
			RecordHandle a = h.Begin(0);
			h.Complete(a, 10, 0, out _);
			RecordHandle b = h.Begin(10);
			h.Complete(b, 20, 0, out _);
			Assert.True(h.MakeVoid(b, out PingSample prev));
			Assert.Equal(20, prev.Rtt);
			Assert.False(h.MakeVoid(b, out _));
			ColumnStats st = new ColumnStats(1);
			h.Aggregate(0, 0, 1000, st);
			Assert.Equal(1, st.N[0]);
			Assert.Equal(10f, st.Sum[0]);
		}

		[Fact]
		public void AggregationSpansChunksAndUsesBinarySearch()
		{
			HopSeries h = new HopSeries(1);
			int count = HopSeries.ChunkSize * 3 + 17;
			for (int i = 0; i < count; i++)
			{
				RecordHandle r = h.Begin((uint)(i * 10));
				h.Complete(r, (ushort)(i % 100), 0, out _);
			}
			// One column per 10 ms; ask for a window in the middle of chunk 2.
			long startCol = HopSeries.ChunkSize * 2 + 100;
			ColumnStats st = new ColumnStats(50);
			int nonEmpty = h.Aggregate(0, startCol, 10, st);
			Assert.Equal(50, nonEmpty);
			for (int c = 0; c < 50; c++)
				Assert.Equal((float)((startCol + c) % 100), st.Sum[c]);
			Assert.Equal(HopSeries.ChunkSize * 2 + 100, h.LowerBound((long)((HopSeries.ChunkSize * 2 + 100) * 10)));
		}

		[Fact]
		public void PruneDropsWholeChunksButKeepsLast()
		{
			HopSeries h = new HopSeries(1);
			for (int i = 0; i < HopSeries.ChunkSize * 3; i++)
				h.Complete(h.Begin((uint)i), 1, 0, out _);
			h.PruneOlderThan((uint)(HopSeries.ChunkSize * 2 + 5));
			Assert.Equal(HopSeries.ChunkSize * 2, h.FirstIndex);
			h.PruneOlderThan(uint.MaxValue);
			Assert.Equal(HopSeries.ChunkSize, h.Count);
		}

		/// <summary>A record as the test knows it, to compute expected column statistics independently of HopSeries.</summary>
		private sealed class Rec
		{
			public long T;
			public ushort Rtt;
			public ushort Addr;
			public RecordHandle Handle;
		}

		/// <summary>
		/// Builds a series of pings every ~500 ms over several hours with losses, pending and void records, and a hop that
		/// alternates between addresses in places.
		/// </summary>
		private static (HopSeries h, List<Rec> recs) BuildRandom(int seed, long durationMs)
		{
			System.Random rnd = new System.Random(seed);
			HopSeries h = new HopSeries(4);
			List<Rec> recs = new List<Rec>();
			long t = rnd.Next(0, 1000);
			while (t < durationMs)
			{
				Rec r = new Rec { T = t };
				r.Handle = h.Begin(t);
				double k = rnd.NextDouble();
				if (k < 0.05) r.Rtt = PingRecordStatus.Lost;
				else if (k < 0.06) r.Rtt = PingRecordStatus.Pending;
				else
				{
					r.Rtt = (ushort)rnd.Next(1, 400);
					// Mostly one address; some stretches alternate between three.
					r.Addr = (t / 600_000) % 3 == 0 ? (ushort)rnd.Next(1, 4) : (ushort)1;
				}
				if (r.Rtt != PingRecordStatus.Pending)
					Assert.True(h.Complete(r.Handle, r.Rtt, r.Rtt == PingRecordStatus.Lost ? AddressTable.None : r.Addr, out _));
				if (r.Rtt != PingRecordStatus.Pending && rnd.NextDouble() < 0.01)
				{
					Assert.True(h.MakeVoid(r.Handle, out _));
					r.Rtt = PingRecordStatus.Void;
				}
				recs.Add(r);
				t += 400 + rnd.Next(0, 200);
			}
			return (h, recs);
		}

		/// <summary>Checks a column aggregation against the records: counts, extremes, sums, majority address and the multi-address flag.</summary>
		private static void AssertMatchesRecords(HopSeries h, List<Rec> recs, long sessionStartUnix, long startCol, int msPerCol, int colCount, long fromT = long.MinValue)
		{
			ColumnStats st = new ColumnStats(colCount);
			int nonEmpty = h.Aggregate(sessionStartUnix, startCol, msPerCol, st);
			int expectNonEmpty = 0;
			for (int c = 0; c < colCount; c++)
			{
				long u0 = (startCol + c) * msPerCol, u1 = u0 + msPerCol;
				int n = 0, lost = 0, min = ushort.MaxValue, max = 0;
				double sum = 0;
				Dictionary<ushort, int> votes = new Dictionary<ushort, int>();
				foreach (Rec r in recs)
				{
					long u = r.T + sessionStartUnix;
					if (u < u0 || u >= u1 || r.T < fromT || r.Rtt == PingRecordStatus.Pending || r.Rtt == PingRecordStatus.Void)
						continue;
					n++;
					if (r.Rtt == PingRecordStatus.Lost) { lost++; continue; }
					sum += r.Rtt;
					min = System.Math.Min(min, r.Rtt);
					max = System.Math.Max(max, r.Rtt);
					votes[r.Addr] = votes.GetValueOrDefault(r.Addr) + 1;
				}
				string where = $"column {c} at {msPerCol} ms/col";
				Assert.True(n == st.N[c], $"{where}: n {st.N[c]}, expected {n}");
				if (n == 0)
					continue;
				expectNonEmpty++;
				Assert.True(lost == st.Lost[c], $"{where}: lost {st.Lost[c]}, expected {lost}");
				if (n == lost)
					continue;
				Assert.True(min == st.Min[c] && max == st.Max[c], $"{where}: min/max {st.Min[c]}/{st.Max[c]}, expected {min}/{max}");
				Assert.True(System.Math.Abs(sum - st.Sum[c]) <= sum * 1e-6, $"{where}: sum {st.Sum[c]}, expected {sum}");
				bool multi = votes.Count > 1;
				Assert.True(multi == ((st.Flags[c] & ColumnStats.FlagMultipleAddresses) != 0), $"{where}: multi-address flag");
				foreach (var kv in votes)
					if (kv.Value * 2 > n - lost)
						Assert.True(kv.Key == st.Addr[c], $"{where}: address {st.Addr[c]}, majority is {kv.Key}");
			}
			Assert.Equal(expectNonEmpty, nonEmpty);
		}

		[Theory]
		[InlineData(60_000)]
		[InlineData(90_000)]
		[InlineData(120_000)]
		[InlineData(150_000)]
		[InlineData(300_000)]
		[InlineData(450_000)]
		[InlineData(3_600_000)]
		[InlineData(14_400_000)]
		[InlineData(30_000)] // below the bucketed range, for comparison
		public void BucketedAggregationMatchesRecords(int msPerCol)
		{
			// A session start that is not aligned to buckets or columns.
			const long start = 1_795_000_000_123;
			(HopSeries h, List<Rec> recs) = BuildRandom(msPerCol, 5L * 3600 * 1000);
			long firstCol = start / msPerCol - 1;
			int cols = (int)(5L * 3600 * 1000 / msPerCol) + 3;
			AssertMatchesRecords(h, recs, start, firstCol, msPerCol, cols);
			// Again from the cache, and for a range that starts in the middle.
			AssertMatchesRecords(h, recs, start, firstCol, msPerCol, cols);
			AssertMatchesRecords(h, recs, start, firstCol + cols / 2, msPerCol, cols / 3 + 1);
		}

		[Fact]
		public void BucketSummariesFollowChanges()
		{
			const long start = 1_795_000_000_777;
			const int ms = 300_000;
			(HopSeries h, List<Rec> recs) = BuildRandom(7, 2L * 3600 * 1000);
			long firstCol = start / ms;
			int cols = 2 * 12 + 2;
			AssertMatchesRecords(h, recs, start, firstCol, ms, cols);

			// Complete pending pings, void some replies and append new pings, all in buckets that are already cached.
			foreach (Rec r in recs)
			{
				if (r.Rtt == PingRecordStatus.Pending)
				{
					r.Rtt = 123;
					r.Addr = 9;
					Assert.True(h.Complete(r.Handle, r.Rtt, r.Addr, out _));
				}
				else if (r.Rtt != PingRecordStatus.Void && r.T % 97 == 0)
				{
					Assert.True(h.MakeVoid(r.Handle, out _));
					r.Rtt = PingRecordStatus.Void;
				}
			}
			long last = recs[recs.Count - 1].T;
			for (int i = 1; i <= 50; i++)
			{
				Rec r = new Rec { T = last + i * 500, Rtt = 55, Addr = 2 };
				r.Handle = h.Begin(r.T);
				Assert.True(h.Complete(r.Handle, r.Rtt, r.Addr, out _));
				recs.Add(r);
			}
			AssertMatchesRecords(h, recs, start, firstCol, ms, cols);

			// Pruning drops whole storage chunks; what is left must still aggregate correctly.
			h.PruneOlderThan(3600L * 1000);
			long firstLeft = recs.Find(r => h.TryGet(r.Handle, out _)).T;
			Assert.True(firstLeft > 0);
			AssertMatchesRecords(h, recs, start, firstCol, ms, cols, firstLeft);
		}

		[Fact]
		public void CopyStableRecordsStopsAtPendingAndSkipsVoid()
		{
			HopSeries h = new HopSeries(1);
			h.Complete(h.Begin(0), 1, 0, out _);
			RecordHandle v = h.Begin(10);
			h.Complete(v, 2, 0, out _);
			h.MakeVoid(v, out _);
			h.Begin(20); // pending
			h.Complete(h.Begin(30), 4, 0, out _);
			long cursor = 0;
			List<PingSample> output = new List<PingSample>();
			h.CopyStableRecords(ref cursor, 1000, output);
			Assert.Single(output);
			Assert.Equal(2, cursor);

			// Records newer than the stability cutoff are not copied either.
			HopSeries h2 = new HopSeries(1);
			h2.Complete(h2.Begin(0), 1, 0, out _);
			h2.Complete(h2.Begin(500), 1, 0, out _);
			long c2 = 0;
			List<PingSample> out2 = new List<PingSample>();
			h2.CopyStableRecords(ref c2, 400, out2);
			Assert.Single(out2);
			Assert.Equal(1, c2);
		}
	}
}
