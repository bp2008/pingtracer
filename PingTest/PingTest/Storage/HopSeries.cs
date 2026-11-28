using System;
using System.Collections.Generic;

namespace PingTracer.Storage
{
	/// <summary>
	/// All pings sent to one TTL position of a <see cref="MonitoringSession"/>, in send order.
	/// <para>
	/// Every record carries the id of the address that replied, so a hop whose responding router changes
	/// (route change) or alternates (ECMP load balancing) remains a single, gap-free series.  This is the
	/// central design decision of the storage layer: series are keyed by TTL, never by (TTL, address).
	/// </para>
	/// <para>
	/// Records live in fixed-size chunks so that appends are O(1), lookups by <see cref="RecordHandle"/> are
	/// O(1), time-range lookups are O(log n), and old data can be pruned by dropping whole chunks.  Each chunk has
	/// a 64-bit base time and its records store 32-bit offsets from it, so records stay 8 bytes while sessions can
	/// run indefinitely.
	/// </para>
	/// <para>Not thread safe. All access is synchronized by <see cref="MonitoringSession.DataLock"/>.</para>
	/// </summary>
	public sealed class HopSeries
	{
		public const int ChunkSize = 4096;

		/// <summary>TTL of this hop (1-255), or 0 for a direct (non-traceroute) ping series.</summary>
		public readonly int Ttl;

		private readonly List<PingRecord[]> chunks = new List<PingRecord[]>();
		private readonly List<long> chunkBase = new List<long>();
		/// <summary>Used slots per chunk. Chunks other than the last are normally full, but a chunk is started early if its 32-bit offsets would overflow.</summary>
		private readonly List<int> chunkUsed = new List<int>();
		private int firstLogicalChunk = 0;
		private long lastTimeMs = 0;

		/// <summary>Number of record slots currently held (including pending and void records).</summary>
		public long Count { get; private set; }
		/// <summary>Number of successful replies currently recorded (excluding voided ones).</summary>
		public long ReplyCount { get; private set; }
		/// <summary>Session-relative time of the most recent successful reply, or -1 if none.</summary>
		public long LastReplyTimeMs { get; private set; } = -1;
		/// <summary>Number of pings sent since the most recent successful reply.</summary>
		public int SentSinceLastReply { get; private set; }

		public HopSeries(int ttl)
		{
			Ttl = ttl;
		}

		/// <summary>Logical index of the first record still held. Increases as chunks are pruned.</summary>
		public long FirstIndex => (long)firstLogicalChunk * ChunkSize;
		/// <summary>Logical index one past the last record.</summary>
		public long EndIndex => chunks.Count == 0 ? FirstIndex : FirstIndex + (long)(chunks.Count - 1) * ChunkSize + chunkUsed[chunks.Count - 1];

		/// <summary>
		/// Appends a pending record.  Timestamps are clamped to be non-decreasing so that binary search remains valid.
		/// </summary>
		public RecordHandle Begin(long timeMs)
		{
			SentSinceLastReply++;
			return Append(timeMs, PingRecordStatus.Pending, AddressTable.None);
		}

		/// <summary>Appends an already-completed sample (used when loading from disk).</summary>
		public void AppendCompleted(PingSample s)
		{
			Append(s.TimeMs, s.Rtt, s.Addr);
			NoteCompletion(new PingSample(Math.Max(s.TimeMs, lastTimeMs), s.Rtt, s.Addr));
		}

		private RecordHandle Append(long timeMs, ushort rtt, ushort addr)
		{
			if (timeMs < lastTimeMs)
				timeMs = lastTimeMs;
			lastTimeMs = timeMs;
			if (chunks.Count == 0 || chunkUsed[chunks.Count - 1] == ChunkSize || timeMs - chunkBase[chunkBase.Count - 1] > uint.MaxValue)
			{
				chunks.Add(new PingRecord[ChunkSize]);
				chunkBase.Add(timeMs);
				chunkUsed.Add(0);
			}
			int listIndex = chunks.Count - 1;
			int slot = chunkUsed[listIndex]++;
			chunks[listIndex][slot] = new PingRecord((uint)(timeMs - chunkBase[listIndex]), rtt, addr);
			Count++;
			InvalidateBucket(timeMs);
			return new RecordHandle(firstLogicalChunk + listIndex, slot);
		}

		/// <summary>
		/// Sets the result of a pending record.  Returns false if the record no longer exists (pruned) or was already completed.
		/// </summary>
		public bool Complete(RecordHandle h, ushort rtt, ushort addr, out PingSample completed)
		{
			completed = default;
			if (!TryGetSlot(h, out int listIndex, out int slot))
				return false;
			ref PingRecord r = ref chunks[listIndex][slot];
			if (r.Rtt != PingRecordStatus.Pending)
				return false;
			r.Rtt = rtt;
			r.Addr = addr;
			completed = new PingSample(chunkBase[listIndex] + r.OffsetMs, rtt, addr);
			InvalidateBucket(completed.TimeMs);
			NoteCompletion(completed);
			return true;
		}

		private void NoteCompletion(PingSample s)
		{
			if (s.IsSuccess)
			{
				ReplyCount++;
				if (s.TimeMs > LastReplyTimeMs)
					LastReplyTimeMs = s.TimeMs;
				SentSinceLastReply = 0;
			}
		}

		/// <summary>
		/// Marks a record as void (excluded from all statistics).  Returns the sample as it was before being voided,
		/// or false if the record does not exist or is already void.
		/// </summary>
		public bool MakeVoid(RecordHandle h, out PingSample previous)
		{
			previous = default;
			if (!TryGetSlot(h, out int listIndex, out int slot))
				return false;
			ref PingRecord r = ref chunks[listIndex][slot];
			if (r.Rtt == PingRecordStatus.Void)
				return false;
			previous = new PingSample(chunkBase[listIndex] + r.OffsetMs, r.Rtt, r.Addr);
			if (previous.IsSuccess)
				ReplyCount--;
			r.Rtt = PingRecordStatus.Void;
			InvalidateBucket(previous.TimeMs);
			return true;
		}

		public bool TryGet(RecordHandle h, out PingSample sample)
		{
			if (TryGetSlot(h, out int listIndex, out int slot))
			{
				PingRecord r = chunks[listIndex][slot];
				sample = new PingSample(chunkBase[listIndex] + r.OffsetMs, r.Rtt, r.Addr);
				return true;
			}
			sample = default;
			return false;
		}

		private bool TryGetSlot(RecordHandle h, out int listIndex, out int slot)
		{
			listIndex = h.ChunkIndex - firstLogicalChunk;
			slot = h.SlotIndex;
			if ((uint)listIndex >= (uint)chunks.Count)
				return false;
			return (uint)slot < (uint)chunkUsed[listIndex];
		}

		private int UsedIn(int listIndex) => chunkUsed[listIndex];

		/// <summary>Converts a logical index to (chunk, slot), skipping the unused tail of a chunk that was started early.</summary>
		private bool Locate(ref long index, out int listIndex, out int slot)
		{
			while (true)
			{
				listIndex = (int)((index - FirstIndex) / ChunkSize);
				slot = (int)((index - FirstIndex) % ChunkSize);
				if (listIndex >= chunks.Count)
					return false;
				if (slot < chunkUsed[listIndex])
					return true;
				index = FirstIndex + (long)(listIndex + 1) * ChunkSize;
			}
		}

		private long LastTimeOf(int listIndex) => chunkBase[listIndex] + chunks[listIndex][UsedIn(listIndex) - 1].OffsetMs;

		/// <summary>
		/// Returns the logical index of the first record with time &gt;= <paramref name="timeMs"/>, or <see cref="EndIndex"/> if none.
		/// </summary>
		public long LowerBound(long timeMs)
		{
			if (chunks.Count == 0)
				return FirstIndex;
			int lo = 0, hi = chunks.Count - 1;
			if (LastTimeOf(hi) < timeMs)
				return EndIndex;
			while (lo < hi)
			{
				int mid = (lo + hi) >> 1;
				if (LastTimeOf(mid) < timeMs)
					lo = mid + 1;
				else
					hi = mid;
			}
			PingRecord[] c = chunks[lo];
			long baseMs = chunkBase[lo];
			int a = 0, b = UsedIn(lo) - 1;
			while (a <= b)
			{
				int mid = (a + b) >> 1;
				if (baseMs + c[mid].OffsetMs < timeMs)
					a = mid + 1;
				else
					b = mid - 1;
			}
			return FirstIndex + (long)lo * ChunkSize + a;
		}

		/// <summary>
		/// Aggregates completed records into time-aligned columns.  Column <c>k</c> covers absolute Unix time
		/// [(startCol + k) * msPerCol, (startCol + k + 1) * msPerCol).
		/// <para>
		/// Columns of at least <see cref="MinBucketedColumnMs"/> are made mostly from cached statistics of whole
		/// <see cref="BucketMs"/> buckets (see <see cref="BucketSummary"/>), so the cost of a zoomed-out query does not grow
		/// with the number of records it covers.  Only the parts of a column that do not fill a whole bucket are read record
		/// by record.
		/// </para>
		/// </summary>
		/// <returns>The number of non-empty columns written into <paramref name="target"/>.</returns>
		public int Aggregate(long sessionStartUnixMs, long startCol, int msPerCol, ColumnStats target)
		{
			int colCount = target.Length;
			long rangeStartUnix = startCol * msPerCol;
			long relStart = rangeStartUnix - sessionStartUnixMs;
			long relEnd = (startCol + colCount) * msPerCol - sessionStartUnixMs;
			if (relEnd <= 0 || chunks.Count == 0 || colCount == 0)
				return 0;
			int nonEmpty = 0;
			if (msPerCol < MinBucketedColumnMs)
			{
				AggregateRecords(relStart, relEnd, relStart, msPerCol, target, ref nonEmpty);
				return nonEmpty;
			}

			SetBucketOrigin(sessionStartUnixMs);
			// Only columns that overlap the data can hold anything.
			long dataStart = chunkBase[0] + chunks[0][0].OffsetMs, dataEnd = lastTimeMs + 1;
			int k0 = (int)Math.Clamp(FloorDiv(dataStart - relStart, msPerCol), 0, colCount);
			int k1 = (int)Math.Clamp(FloorDiv(dataEnd - 1 - relStart, msPerCol) + 1, k0, colCount);
			if (k0 >= k1)
				return 0;
			EnsureBuckets(BucketOf(Math.Max(relStart, dataStart)), BucketOf(Math.Min(relEnd, dataEnd) - 1) + 1);
			for (int k = k0; k < k1; k++)
			{
				long u0 = rangeStartUnix + (long)k * msPerCol, u1 = u0 + msPerCol;
				// Whole buckets [b0, b1) lie inside the column; the rest of it is read record by record.
				long b0 = FloorDiv(u0 + BucketMs - 1, BucketMs), b1 = FloorDiv(u1, BucketMs);
				if (b0 >= b1)
				{
					AggregateRecords(u0 - sessionStartUnixMs, u1 - sessionStartUnixMs, relStart, msPerCol, target, ref nonEmpty);
					continue;
				}
				if (u0 < b0 * BucketMs)
					AggregateRecords(u0 - sessionStartUnixMs, b0 * BucketMs - sessionStartUnixMs, relStart, msPerCol, target, ref nonEmpty);
				long bFrom = Math.Max(b0, bucketFirst), bTo = Math.Min(b1, bucketFirst + bucketCount);
				for (long b = bFrom; b < bTo; b++)
				{
					ref BucketSummary s = ref buckets[b - bucketFirst];
					if (!s.Valid)
						ComputeBucket(b, ref s);
					AddBucket(target, k, in s, ref nonEmpty);
				}
				if (b1 * BucketMs < u1)
					AggregateRecords(b1 * BucketMs - sessionStartUnixMs, u1 - sessionStartUnixMs, relStart, msPerCol, target, ref nonEmpty);
			}
			return nonEmpty;
		}

		/// <summary>
		/// Adds the completed records in session time [<paramref name="relFrom"/>, <paramref name="relTo"/>) to the columns of
		/// <paramref name="msPerCol"/> that start at session time <paramref name="relColumn0"/>.
		/// </summary>
		private void AggregateRecords(long relFrom, long relTo, long relColumn0, int msPerCol, ColumnStats target, ref int nonEmpty)
		{
			int colCount = target.Length;
			long index = LowerBound(relFrom);
			long end = EndIndex;

			ushort[] n = target.N, lost = target.Lost, min = target.Min, max = target.Max, addr = target.Addr;
			float[] sum = target.Sum;
			byte[] flags = target.Flags;
			int[] votes = target.Votes;

			while (index < end && Locate(ref index, out int listIndex, out int slot))
			{
				PingRecord[] c = chunks[listIndex];
				long baseMs = chunkBase[listIndex];
				int used = UsedIn(listIndex);
				for (; slot < used; slot++, index++)
				{
					PingRecord r = c[slot];
					long t = baseMs + r.OffsetMs;
					if (t >= relTo)
						return;
					ushort rtt = r.Rtt;
					if (rtt == PingRecordStatus.Pending || rtt == PingRecordStatus.Void)
						continue;
					long colL = (t - relColumn0) / msPerCol;
					if ((ulong)colL >= (ulong)colCount)
						continue;
					int col = (int)colL;
					if (n[col] == 0)
					{
						nonEmpty++;
						min[col] = ushort.MaxValue;
						max[col] = 0;
						addr[col] = AddressTable.None;
					}
					if (n[col] < ushort.MaxValue)
						n[col]++;
					if (rtt == PingRecordStatus.Lost)
					{
						if (lost[col] < ushort.MaxValue)
							lost[col]++;
						continue;
					}
					sum[col] += rtt;
					if (rtt < min[col]) min[col] = rtt;
					if (rtt > max[col]) max[col] = rtt;
					// Boyer-Moore majority vote for the dominant responding address.
					ushort a = r.Addr;
					if (votes[col] == 0)
					{
						if (addr[col] != AddressTable.None && addr[col] != a)
							flags[col] |= ColumnStats.FlagMultipleAddresses;
						addr[col] = a;
						votes[col] = 1;
					}
					else if (addr[col] == a)
						votes[col]++;
					else
					{
						flags[col] |= ColumnStats.FlagMultipleAddresses;
						votes[col]--;
					}
				}
			}
		}

		#region Bucket summaries

		/// <summary>Width of the time buckets whose statistics are cached (aligned to multiples of it in Unix time).</summary>
		public const int BucketMs = 60_000;
		/// <summary>Columns at least this wide are aggregated from bucket summaries (see <see cref="Aggregate"/>).</summary>
		public const int MinBucketedColumnMs = BucketMs;

		/// <summary>
		/// Statistics of the completed records in one bucket, computed when first needed and kept until a record in the bucket
		/// changes (only recent buckets do: pings complete or are voided within seconds).  The address is the Boyer-Moore
		/// majority candidate with its remaining votes, which merges with other buckets as weighted votes.
		/// </summary>
		private struct BucketSummary
		{
			public bool Valid;
			public byte Flags;
			public ushort Min, Max, Addr;
			public int N, Lost, Votes;
			public double Sum;
		}

		private BucketSummary[] buckets = Array.Empty<BucketSummary>();
		/// <summary>Unix bucket index of buckets[0].</summary>
		private long bucketFirst;
		private int bucketCount;
		/// <summary>Unix time of session time 0, which aligns buckets to Unix time; set by the first bucketed query.</summary>
		private long bucketOriginUnix;

		private static long FloorDiv(long a, long b)
		{
			long q = a / b;
			return (a % b != 0 && (a < 0) != (b < 0)) ? q - 1 : q;
		}

		/// <summary>Unix bucket index of a session time.</summary>
		private long BucketOf(long relMs) => FloorDiv(relMs + bucketOriginUnix, BucketMs);

		private void SetBucketOrigin(long sessionStartUnixMs)
		{
			if (bucketOriginUnix == sessionStartUnixMs && bucketCount > 0)
				return;
			bucketOriginUnix = sessionStartUnixMs;
			bucketCount = 0;
		}

		/// <summary>Makes the summary array cover Unix buckets [<paramref name="lo"/>, <paramref name="hi"/>).</summary>
		private void EnsureBuckets(long lo, long hi)
		{
			if (hi <= lo)
				return;
			if (bucketCount == 0)
				bucketFirst = lo;
			long newFirst = Math.Min(lo, bucketFirst);
			long newEnd = Math.Max(hi, bucketFirst + bucketCount);
			int shift = (int)(bucketFirst - newFirst);
			int newCount = (int)(newEnd - newFirst);
			if (shift == 0 && newCount <= buckets.Length)
			{
				// Slots past the old end may hold summaries from before a prune or reset.
				Array.Clear(buckets, bucketCount, newCount - bucketCount);
				bucketCount = newCount;
				return;
			}
			// Room to grow at the end, where a running session adds a bucket every minute.
			BucketSummary[] grown = new BucketSummary[newCount + Math.Max(64, newCount / 2)];
			Array.Copy(buckets, 0, grown, shift, bucketCount);
			buckets = grown;
			bucketFirst = newFirst;
			bucketCount = newCount;
		}

		/// <summary>After records were pruned: drops the summaries of buckets before the first record and forgets that record's (now partial) bucket.</summary>
		private void TrimBuckets()
		{
			if (bucketCount == 0 || chunks.Count == 0)
				return;
			long first = BucketOf(chunkBase[0] + chunks[0][0].OffsetMs);
			long drop = first - bucketFirst;
			if (drop >= bucketCount)
			{
				bucketCount = 0;
				return;
			}
			if (drop > 0)
			{
				Array.Copy(buckets, drop, buckets, 0, bucketCount - drop);
				bucketCount -= (int)drop;
				bucketFirst = first;
			}
			if (first >= bucketFirst)
				buckets[first - bucketFirst].Valid = false;
		}

		/// <summary>Forgets the summary of the bucket holding a record that changed.</summary>
		private void InvalidateBucket(long relMs)
		{
			if (bucketCount == 0)
				return;
			long i = BucketOf(relMs) - bucketFirst;
			if ((ulong)i < (ulong)bucketCount)
				buckets[i].Valid = false;
		}

		private void ComputeBucket(long b, ref BucketSummary s)
		{
			s = default;
			s.Valid = true;
			s.Min = ushort.MaxValue;
			s.Addr = AddressTable.None;
			long rel0 = b * BucketMs - bucketOriginUnix, rel1 = rel0 + BucketMs;
			long index = LowerBound(rel0);
			long end = EndIndex;
			while (index < end && Locate(ref index, out int listIndex, out int slot))
			{
				PingRecord[] c = chunks[listIndex];
				long baseMs = chunkBase[listIndex];
				int used = UsedIn(listIndex);
				for (; slot < used; slot++, index++)
				{
					PingRecord r = c[slot];
					if (baseMs + r.OffsetMs >= rel1)
						return;
					ushort rtt = r.Rtt;
					if (rtt == PingRecordStatus.Pending || rtt == PingRecordStatus.Void)
						continue;
					s.N++;
					if (rtt == PingRecordStatus.Lost)
					{
						s.Lost++;
						continue;
					}
					s.Sum += rtt;
					if (rtt < s.Min) s.Min = rtt;
					if (rtt > s.Max) s.Max = rtt;
					ushort a = r.Addr;
					if (s.Votes == 0)
					{
						if (s.Addr != AddressTable.None && s.Addr != a)
							s.Flags |= ColumnStats.FlagMultipleAddresses;
						s.Addr = a;
						s.Votes = 1;
					}
					else if (s.Addr == a)
						s.Votes++;
					else
					{
						s.Flags |= ColumnStats.FlagMultipleAddresses;
						s.Votes--;
					}
				}
			}
		}

		/// <summary>Adds a bucket summary to column <paramref name="col"/>, the same as adding its records one by one.</summary>
		private static void AddBucket(ColumnStats target, int col, in BucketSummary s, ref int nonEmpty)
		{
			if (s.N == 0)
				return;
			if (target.N[col] == 0)
			{
				nonEmpty++;
				target.Min[col] = ushort.MaxValue;
				target.Max[col] = 0;
				target.Addr[col] = AddressTable.None;
			}
			target.N[col] = (ushort)Math.Min(ushort.MaxValue, target.N[col] + s.N);
			target.Lost[col] = (ushort)Math.Min(ushort.MaxValue, target.Lost[col] + s.Lost);
			target.Flags[col] |= s.Flags;
			if (s.N == s.Lost)
				return;
			target.Sum[col] += (float)s.Sum;
			if (s.Min < target.Min[col]) target.Min[col] = s.Min;
			if (s.Max > target.Max[col]) target.Max[col] = s.Max;
			// Merge the majority candidates as weighted votes.
			ref ushort addr = ref target.Addr[col];
			ref int votes = ref target.Votes[col];
			if (votes == 0)
			{
				if (addr != AddressTable.None && addr != s.Addr)
					target.Flags[col] |= ColumnStats.FlagMultipleAddresses;
				addr = s.Addr;
				votes = s.Votes;
			}
			else if (addr == s.Addr)
				votes += s.Votes;
			else
			{
				target.Flags[col] |= ColumnStats.FlagMultipleAddresses;
				if (s.Votes > votes)
				{
					addr = s.Addr;
					votes = s.Votes - votes;
				}
				else
					votes -= s.Votes;
			}
		}

		#endregion

		/// <summary>
		/// Drops leading chunks whose records are all older than <paramref name="cutoffMs"/>.  The final chunk is never dropped.
		/// </summary>
		public void PruneOlderThan(long cutoffMs)
		{
			int drop = 0;
			while (drop < chunks.Count - 1 && LastTimeOf(drop) < cutoffMs)
				drop++;
			if (drop == 0)
				return;
			for (int i = 0; i < drop; i++)
				Count -= chunkUsed[i];
			chunks.RemoveRange(0, drop);
			chunkBase.RemoveRange(0, drop);
			chunkUsed.RemoveRange(0, drop);
			firstLogicalChunk += drop;
			TrimBuckets();
		}

		/// <summary>
		/// Copies completed records starting at logical index <paramref name="cursor"/> into <paramref name="output"/>, stopping at the
		/// first record that is still pending or that is not older than <paramref name="stableBeforeMs"/>.  Void records are skipped.
		/// Advances <paramref name="cursor"/> past everything consumed.
		/// </summary>
		public void CopyStableRecords(ref long cursor, long stableBeforeMs, List<PingSample> output)
		{
			if (cursor < FirstIndex)
				cursor = FirstIndex;
			long end = EndIndex;
			while (cursor < end && Locate(ref cursor, out int listIndex, out int slot))
			{
				PingRecord r = chunks[listIndex][slot];
				long t = chunkBase[listIndex] + r.OffsetMs;
				if (t >= stableBeforeMs || r.Rtt == PingRecordStatus.Pending)
					return;
				if (r.Rtt != PingRecordStatus.Void)
					output.Add(new PingSample(t, r.Rtt, r.Addr));
				cursor++;
			}
		}
	}

	/// <summary>
	/// Per-column aggregation results for one hop.  Arrays are indexed by column offset.
	/// </summary>
	public sealed class ColumnStats
	{
		public const byte FlagMultipleAddresses = 1;

		public readonly int Length;
		/// <summary>Completed pings (successes + losses).</summary>
		public readonly ushort[] N;
		public readonly ushort[] Lost;
		public readonly ushort[] Min;
		public readonly ushort[] Max;
		/// <summary>Sum of successful RTTs.</summary>
		public readonly float[] Sum;
		/// <summary>Dominant responding address id.</summary>
		public readonly ushort[] Addr;
		public readonly byte[] Flags;
		internal readonly int[] Votes;

		public ColumnStats(int length)
		{
			Length = length;
			N = new ushort[length];
			Lost = new ushort[length];
			Min = new ushort[length];
			Max = new ushort[length];
			Sum = new float[length];
			Addr = new ushort[length];
			Flags = new byte[length];
			Votes = new int[length];
			Array.Fill(Addr, AddressTable.None);
		}
	}
}
