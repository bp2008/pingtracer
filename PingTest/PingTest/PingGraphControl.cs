using System;
using System.Collections.Generic;
using System.ComponentModel;
using System.Drawing;
using System.Data;
using System.Text;
using System.Windows.Forms;
using System.Threading;
using System.Net.NetworkInformation;
using System.Linq;
using System.Net;

namespace PingTracer
{
	public partial class PingGraphControl : UserControl
	{
		#region Fields and Properties
		private Settings settings = new Settings();

		public static Brush brushSuccess = new SolidBrush(Color.FromArgb(64, 128, 64));
		public static Pen penSuccess = new Pen(brushSuccess, 1);
		public static Brush brushSuccessBad = new SolidBrush(Color.FromArgb(128, 128, 0));
		public static Pen penSuccessBad = new Pen(brushSuccessBad, 1);
		public static Brush brushSuccessWorse = new SolidBrush(Color.FromArgb(255, 255, 0));
		public static Pen penSuccessWorse = new Pen(brushSuccessWorse, 1);
		public static Brush brushFailure = new SolidBrush(Color.FromArgb(255, 0, 0));
		public static Pen penFailure = new Pen(brushFailure, 1);
		public static Brush brushLateReply = new SolidBrush(Color.FromArgb(255, 140, 0));
		public static Pen penLateReply = new Pen(brushLateReply, 1);
		public static Brush brushText = new SolidBrush(Color.FromArgb(255, 255, 255));
		public static Color colorBackground = Color.FromArgb(0, 0, 0);
		public static Brush brushBackgroundBad = new SolidBrush(Color.FromArgb(35, 35, 0));
		public static Brush brushBackgroundWorse = new SolidBrush(Color.FromArgb(40, 0, 0));
		public static Brush brushBackgroundTimestamps = new SolidBrush(Color.FromArgb(0, 0, 0));
		public static Brush brushTimestampsText = new SolidBrush(Color.FromArgb(200, 200, 200));
		public static Pen penTimestampsMark = new Pen(Color.FromArgb(128, 128, 128), 1);
		public static Pen penTimestampsBorder = new Pen(Color.FromArgb(128, 128, 128), 1);
		public static Pen penBaseline = new Pen(Color.FromArgb(170, 0, 200, 255), 1) { DashStyle = System.Drawing.Drawing2D.DashStyle.Dash };
		public static Font textFont = new Font(FontFamily.GenericSansSerif, 8.25f);
		/// <summary>
		/// Text that is displayed in the upper left corner of the graph.
		/// </summary>
		public string DisplayName = "";
		/// <summary>
		/// A buffer to store information for the most recent pings.
		/// </summary>
		private PingLog[] pings;
		/// <summary>
		/// Gets the number of pings currently cached within the graph control (slow).
		/// </summary>
		public int cachedPings
		{
			get
			{
				return pings.Count(x => x != null);
			}
		}
		/// <summary>
		/// The scroll X offset as a negative number, optionally offset by 1 if the "delay most recent ping" setting is set, in order to delay rendering of the most recent ping.
		/// </summary>
		private int countOffset
		{
			get
			{
				return (settings.delayMostRecentPing ? 0 : 1) - scrollXOffset;
			}
		}
		/// <summary>
		/// The start index to read from the buffer.
		/// </summary>
		private int StartIndex
		{
			get
			{
				long currentOffset = Interlocked.Read(ref _nextIndexOffset);
				if (currentOffset == -1)
					return 0;
				return (int)(((currentOffset + countOffset) - DisplayableCount) % pings.Length);
			}
		}
		private int BufferedCount
		{
			get
			{
				long currentOffset = Interlocked.Read(ref _nextIndexOffset);
				if (currentOffset == -1)
					return 0;
				else
				{
					return (int)Math.Min(currentOffset + countOffset, pings.Length);
				}
			}
		}
		/// <summary>
		/// Gets the number of pings we have data for in the current graph viewport. (the number of pings you should interate over, relatiev to StartIndex, when painting)
		/// </summary>
		private int DisplayableCount
		{
			get
			{
				return Math.Min(BufferedCount, this.Width);
			}
		}
		/// <summary>
		/// Counter for tracking the next index in the circular buffer.
		/// </summary>
		private long _nextIndexOffset = -1;
		/// <summary>
		/// The amount of pixels the graph has been scrolled to the left. Scroll position is clamped between 0 and the <see cref="pings"/> buffer size.
		/// </summary>
		private int scrollXOffset = 0;
		/// <summary>
		/// Gets or sets the amount of pixels the graph has been scrolled to the left.  Scroll position is clamped between 0 and the <see cref="pings"/> buffer size.
		/// </summary>
		public int ScrollXOffset
		{
			get
			{
				return scrollXOffset;
			}
			set
			{
				int v = value;
				if (v > pings.Length - this.Width)
					v = pings.Length - this.Width;
				if (v < 0)
					v = 0;
				scrollXOffset = v;
				if (scrollXOffset == 0)
					setLiveAtTime = Environment.TickCount;
			}
		}
		/// <summary>
		/// Remembers the TickCount (in milliseconds) when the graph was scrolled to the live position, so we can show a message for a short time.
		/// </summary>
		private int setLiveAtTime = 0;
		#endregion
		public PingGraphControl(Settings settings, IPAddress ipAddress, string hostName, bool reverseDnsLookup)
		{
			this.settings = settings;
			pings = new PingLog[settings.cacheSize];
			this.DisplayName = ipAddress.ToString();
			if (string.IsNullOrWhiteSpace(hostName))
			{
				if (reverseDnsLookup)
					ThreadPool.QueueUserWorkItem(LookupHostname, ipAddress);
			}
			else
				ConsumeHostName(hostName);
			InitializeComponent();
		}

		private void LookupHostname(object arg)
		{
			ConsumeHostName(GetIpHostname((IPAddress)arg));
		}

		private string GetIpHostname(IPAddress ip)
		{
			try
			{
				return Dns.GetHostEntry(ip).HostName;
			}
			catch (Exception)
			{
			}
			return string.Empty;
		}

		private void ConsumeHostName(string hostName)
		{
			if (string.IsNullOrWhiteSpace(hostName))
				return;
			this.DisplayName = hostName + " [" + this.DisplayName + "]";
		}

		public void AddPingLog(PingLog pingLog)
		{
			long newOffset = Interlocked.Increment(ref _nextIndexOffset);
			pings[newOffset % pings.Length] = pingLog;
			this.Invalidate();
		}
		public void AddPingLogToSpecificOffset(long offset, PingLog pingLog)
		{
			pings[offset % pings.Length] = pingLog;
			this.Invalidate();
		}
		/// <summary>
		/// I'm not sure this function is safe to call.
		/// </summary>
		/// <param name="offset"></param>
		public void ClearSpecificOffset(long offset)
		{
			pings[offset % pings.Length] = null;
			Interlocked.Exchange(ref _nextIndexOffset, offset);
			this.Invalidate();
		}
		public long ClearNextOffset()
		{
			long newOffset = Interlocked.Increment(ref _nextIndexOffset);
			pings[newOffset % pings.Length] = null;
			this.Invalidate();
			return newOffset;
		}
		public void ClearAll()
		{
			pings = new PingLog[pings.Length];
			Interlocked.Exchange(ref _nextIndexOffset, -1);
			this.Invalidate();
		}
		/// <summary>
		/// Header row matching the columns written by <see cref="WriteCsvRows"/>.  Sent and Received are local times to the microsecond; RoundTripMs is the operating system's figure in whole milliseconds; MeasuredMs is Received minus Sent as timed by this program.
		/// </summary>
		public const string CsvHeader = "Host,Sent,Received,Result,RoundTripMs,MeasuredMs";
		private const string csvTimeFormat = "yyyy-MM-dd HH:mm:ss.ffffff";
		/// <summary>
		/// Writes every completed ping currently held in the buffer, oldest first, as CSV rows (see <see cref="CsvHeader"/>).  Does not write a header row.
		/// </summary>
		/// <param name="writer">Destination for the CSV rows.</param>
		/// <returns>The number of rows written.</returns>
		public int WriteCsvRows(System.IO.TextWriter writer)
		{
			PingLog[] buffer = pings;
			long newest = Interlocked.Read(ref _nextIndexOffset);
			if (newest < 0)
				return 0;
			long total = Math.Min(newest + 1, buffer.Length);
			string hostName = DisplayName ?? "";
			// The name can come from a reverse DNS lookup, which the remote network controls.  Stop spreadsheet programs from treating it as a formula.
			if (hostName.Length > 0 && "=+-@\t\r".IndexOf(hostName[0]) >= 0)
				hostName = "'" + hostName;
			string hostColumn = "\"" + hostName.Replace("\"", "\"\"") + "\",";
			System.Globalization.CultureInfo invariant = System.Globalization.CultureInfo.InvariantCulture;
			int written = 0;
			for (long n = newest + 1 - total; n <= newest; n++)
			{
				PingLog p = buffer[n % buffer.Length];
				if (p == null)
					continue; // Never sent, or still waiting for a response.
				writer.Write(hostColumn);
				writer.Write(p.startTime.ToString(csvTimeFormat, invariant));
				writer.Write(',');
				bool success = p.result == IPStatus.Success;
				DateTime? received = success || p.late ? p.ReceivedTime : null;
				if (received.HasValue)
					writer.Write(received.Value.ToString(csvTimeFormat, invariant));
				if (success)
				{
					writer.Write(",Success,");
					writer.Write(p.pingTime.ToString(invariant));
					writer.Write(',');
					if (received.HasValue)
						writer.Write((p.measuredMicroseconds / 1000.0).ToString("0.000", invariant));
				}
				else if (p.late)
				{
					// Counted as timed out, but the reply did come, this long after it was sent.
					writer.Write(",Late,");
					writer.Write(p.pingTime.ToString(invariant));
					writer.Write(',');
					if (received.HasValue)
						writer.Write((p.measuredMicroseconds / 1000.0).ToString("0.000", invariant));
				}
				else
				{
					writer.Write(',');
					writer.Write(p.result.ToString());
					writer.Write(",,");
				}
				writer.WriteLine();
				written++;
			}
			return written;
		}

		int timestampsHeight = 13;
		public int TimestampsHeight
		{
			get
			{
				return timestampsHeight;
			}
		}
		private bool isInvalidatedSync = false;
		/// <summary>
		/// True if the InvalidateSync method has been called and the Paint operation has not yet been performed.
		/// </summary>
		public bool IsInvalidatedSync
		{
			get
			{
				return isInvalidatedSync;
			}
		}
		int min = 0, avg = 0, max = 0, last = 0, jitter = 0, height = short.MaxValue;
		int mouseX = -1;
		int mouseY = -1;
		/// <summary>
		/// This number defines the top of the graph.  Any response time greater than or equal to this MUST yield a full line on the graph.  Any response time less than this MAY yield a less-than-full line on the graph.
		/// </summary>
		int upperLimitDraw = 0;
		/// <summary>
		/// This number defines the bottom of the graph.  A ping response time must be greater than this number of milliseconds in order to appear on the graph.  For response times of 0ms to appear on the graph, this number must be negative.
		/// </summary>
		int lowerLimitDraw = 0;
		/// <summary>
		/// Gets the number of milliseconds of time covered by the Y axis.
		/// </summary>
		int drawHeight => upperLimitDraw - lowerLimitDraw;
		double vScale = 0;
		public bool AlwaysShowServerNames = false;
		public int Threshold_Bad = 100;
		public int Threshold_Worse = 100;
		public int upperLimit = 0;
		public int lowerLimit = 0;
		public bool ShowLastPing = false;
		public bool ShowAverage = false;
		public bool ShowJitter = false;
		public bool ShowMinMax = false;
		/// <summary>
		/// If true, a dashed line is drawn at the lowest visible response time (the latency of the path when nothing is queued).
		/// </summary>
		public bool ShowBaseline = false;
		/// <summary>
		/// If true, the response time which 99% of visible pings were at or below is overlaid in text form.
		/// </summary>
		public bool ShowWorst1Percent = false;
		/// <summary>
		/// Reusable counting buffer for <see cref="GetPercentile99"/>, so painting does not allocate.
		/// </summary>
		private int[] histogram = new int[0];
		public bool ShowPacketLoss = false;
		public bool ShowTimestamps = true;
		public bool DrawLimitText = false;
		public GraphScalingMethod ScalingMethod = GraphScalingMethod.Classic;

		private void PingGraphControl_Paint(object sender, PaintEventArgs e)
		{
			isInvalidatedSync = false;
			e.Graphics.Clear(colorBackground);

			bool showTimestampsThisTime = ShowTimestamps;
			height = Math.Min(this.Height - (showTimestampsThisTime ? timestampsHeight : 0), short.MaxValue);

			int start = StartIndex;
			if (start == -1)
				return;

			int count = DisplayableCount;

			max = int.MinValue;
			min = int.MaxValue;
			int sum = 0;
			int successCount = 0;
			int completedCount = 0;
			int lateCount = 0; // Timed out, but the reply came later.
			long jitterSum = 0;
			int jitterSamples = 0;
			int previousTime = -1; // Response time of the previous ping, or -1 if it did not get a response.

			// Loop through pings to calculate min, max, and average values
			for (int i = 0; i < count; i++)
			{
				int idx = (start + i) % pings.Length;
				PingLog p = pings[idx];
				if (p == null)
				{
					previousTime = -1;
					continue; // Still waiting for a response; neither a success nor a loss yet.
				}
				completedCount++;
				if (p.result == IPStatus.Success)
				{
					successCount++;
					last = p.pingTime;
					sum += last;
					max = Math.Max(max, last);
					min = Math.Min(min, last);
					if (previousTime >= 0)
					{
						jitterSum += Math.Abs(last - previousTime);
						jitterSamples++;
					}
					previousTime = last;
				}
				else
				{
					previousTime = -1;
					if (p.late)
						lateCount++;
				}
			}

			// Jitter is the mean absolute difference between the response times of consecutive pings.
			jitter = jitterSamples == 0 ? 0 : (int)Math.Round((double)jitterSum / jitterSamples);

			decimal packetLoss = 0;
			decimal lateShare = 0;
			if (completedCount > 0)
			{
				packetLoss = ((completedCount - successCount) / (decimal)completedCount) * 100;
				lateShare = (lateCount / (decimal)completedCount) * 100;
			}

			avg = sum == 0 || successCount == 0 ? 0 : (int)((double)sum / (double)successCount);
			if (min == int.MaxValue)
				min = 0;
			if (max == int.MinValue)
				max = 0;

			int worst1Percent = ShowWorst1Percent && successCount > 0 ? GetPercentile99(start, count, min, max) : 0;

			// Decide how to scale the Y-axis based on configuration and available data.
			switch (ScalingMethod)
			{
				case GraphScalingMethod.Classic:
					{
						// Zoom out if necessary to fit the response time data, otherwise prefer to draw at an exact ratio of 1px : 1ms.
						lowerLimitDraw = lowerLimit;
						upperLimitDraw = lowerLimit + height;
						if (max > upperLimitDraw)
						{
							// max value is too high to draw at 1px : 1ms ratio, so zoom out to fit
							upperLimitDraw = (int)(max * 1.1);
						}
						if (upperLimitDraw > upperLimit)
							upperLimitDraw = upperLimit;
					}
					break;
				case GraphScalingMethod.Zoom:
					{
						// Zoom in or out to fit the response time data, but adhere to user-specified limits.
						lowerLimitDraw = Math.Max(min - 1, lowerLimit);
						upperLimitDraw = Math.Min(max + 1, upperLimit);
					}
					break;
				case GraphScalingMethod.Zoom_Unlimited:
					{
						// Zoom in or out to fit the response time data.
						lowerLimitDraw = min - 1;
						upperLimitDraw = max + 1;
					}
					break;
				case GraphScalingMethod.Fixed:
					{
						// Adhere to user-specified limits, do not dynamically zoom based on the response time data.
						lowerLimitDraw = Math.Max(lowerLimit, 0);
						upperLimitDraw = Math.Max(upperLimit, 1);
					}
					break;
			}
			if (upperLimitDraw <= lowerLimitDraw)
				upperLimitDraw = lowerLimitDraw + 1; // Prevent vScale becoming "Infinity" which yields exception.

			vScale = (double)height / (upperLimitDraw - lowerLimitDraw);

			int scaledBadLine = (int)((Threshold_Bad - lowerLimitDraw) * vScale);
			int scaledWorseLine = (int)((Threshold_Worse - lowerLimitDraw) * vScale);

			if (scaledWorseLine < height)
				e.Graphics.FillRectangle(brushBackgroundWorse, new Rectangle(0, 0, this.Width, height - scaledWorseLine));
			if (scaledBadLine < height)
				e.Graphics.FillRectangle(brushBackgroundBad, new Rectangle(0, height - scaledWorseLine, this.Width, scaledWorseLine - scaledBadLine));

			if (showTimestampsThisTime)
				e.Graphics.DrawLine(penTimestampsBorder, new Point(0, height), new Point(this.Width - 1, height));
			//	e.Graphics.FillRectangle(brushBackgroundTimestamps, new Rectangle(0, this.Height - timestampsHeight, this.Width, timestampsHeight));

			Point pStart = new Point(this.Width - count, height - 1);
			Point pEnd = new Point(this.Width - count, height - 1);
			Point pTimestampMarkStart = new Point(this.Width - count, height + 1);
			Point pTimestampMarkEnd = new Point(this.Width - count, this.Height - 1);

			int lastStampedMinute = -1;
			string timelineOverlayString = "";

			Pen linePen = penSuccess;
			Brush lineBrush = brushSuccess;
			for (int i = 0; i < count; i++)
			{
				try
				{
					int idx = (start + i) % pings.Length;
					PingLog p = pings[idx];
					if (p == null)
						continue;

					bool drawMyLine = false;
					if (p.result == IPStatus.Success)
					{
						if (p.pingTime > lowerLimitDraw)
						{
							drawMyLine = true;
							if (p.pingTime < Threshold_Bad)
							{
								lineBrush = brushSuccess;
								linePen = penSuccess;
							}
							else if (p.pingTime < Threshold_Worse)
							{
								lineBrush = brushSuccessBad;
								linePen = penSuccessBad;
							}
							else
							{
								lineBrush = brushSuccessWorse;
								linePen = penSuccessWorse;
							}

							pStart.Y = (int)(height - ((p.pingTime - lowerLimitDraw) * vScale));
						}
					}
					else
					{
						drawMyLine = true;
						// A timeout whose reply came later is drawn in its own color: it counts as timed out, but it was late, not lost.
						lineBrush = p.late ? brushLateReply : brushFailure;
						linePen = p.late ? penLateReply : penFailure;
						if (height > settings.maxHeightOfPingTimeoutLine)
							pStart.Y = height - settings.maxHeightOfPingTimeoutLine;
						else
							pStart.Y = 0;
					}

					if (drawMyLine)
					{
						if (pStart == pEnd)
							e.Graphics.FillRectangle(lineBrush, pStart.X, pStart.Y, 1, 1);
						else
							e.Graphics.DrawLine(linePen, pStart, pEnd);
					}

					// Timestamp drawing logic
					if (showTimestampsThisTime)
					{
						if (lastStampedMinute == -1 || p.startTime.Minute != lastStampedMinute)
						{
							if (settings.showDateOnGraphTimeline && lastStampedMinute == -1)
								timelineOverlayString += p.startTime.ToString("yyyy-M-d ");
							if (p.startTime.Second < 2) // Only draw the line if this is close to the actual moment the minute struck.
								e.Graphics.DrawLine(penTimestampsMark, pTimestampMarkStart, pTimestampMarkEnd);

							string stamp = p.startTime.ToString("t");
							SizeF strSize = e.Graphics.MeasureString(stamp, textFont);
							e.Graphics.FillRectangle(brushBackgroundTimestamps, new Rectangle(pTimestampMarkStart.X + 1, pTimestampMarkStart.Y, (int)strSize.Width - 1, (int)timestampsHeight - 1));
							e.Graphics.DrawString(stamp, textFont, brushTimestampsText, pTimestampMarkStart.X, pTimestampMarkStart.Y - 1);

							lastStampedMinute = p.startTime.Minute;
						}
					}
				}
				finally
				{
					pStart.X++;
					pEnd.X++;
					pTimestampMarkStart.X++;
					pTimestampMarkEnd.X++;
				}
			}

			if (ShowBaseline && successCount > 0 && min > lowerLimitDraw && min < upperLimitDraw)
			{
				// Drawn after the response time lines, because every one of them reaches at least this high and would hide it.
				int baselineY = (int)(height - ((min - lowerLimitDraw) * vScale));
				e.Graphics.DrawLine(penBaseline, 0, baselineY, this.Width - 1, baselineY);
			}

			if (count <= 0 && Interlocked.Read(ref _nextIndexOffset) != -1)
				timelineOverlayString += "The graph begins " + -count + " lines to the right. ";
			else if (scrollXOffset == 0 && Math.Abs(setLiveAtTime - Environment.TickCount) < 1000)
				timelineOverlayString += "The graph is now displaying live data. ";

			if (timelineOverlayString.Length > 0)
			{
				SizeF strSize = e.Graphics.MeasureString(timelineOverlayString, textFont);
				e.Graphics.FillRectangle(brushBackgroundTimestamps, new Rectangle(0, pTimestampMarkStart.Y, (int)strSize.Width - 1, (int)timestampsHeight - 1));
				e.Graphics.DrawString(timelineOverlayString, textFont, brushTimestampsText, 0, pTimestampMarkStart.Y - 1);
			}

			if (DrawLimitText)
			{
				// Add lower and upper limit labels on the right side
				string lowerLimitLabel = lowerLimitDraw.ToString();
				string upperLimitLabel = upperLimitDraw.ToString();
				SizeF lowerLimitSize = e.Graphics.MeasureString(lowerLimitLabel, textFont);
				SizeF upperLimitSize = e.Graphics.MeasureString(upperLimitLabel, textFont);
				e.Graphics.DrawString(lowerLimitLabel, textFont, brushText, this.Width - lowerLimitSize.Width, height - lowerLimitSize.Height);
				e.Graphics.DrawString(upperLimitLabel, textFont, brushText, this.Width - upperLimitSize.Width, 0);
			}

			string statusStr = "";

			if (scrollXOffset != 0 && settings.warnGraphNotLive)
				statusStr += "NOT LIVE -" + scrollXOffset + ": ";
			if (ShowPacketLoss)
			{
				statusStr += packetLoss.ToString("0.00") + "% ";
				// Of the loss, the share whose replies came after the timeout: late, not lost.
				if (lateCount > 0)
					statusStr += "(" + lateShare.ToString("0.00") + "% late) ";
			}

			List<int> intVals = new List<int>();
			if (ShowLastPing)
				intVals.Add(last);
			if (ShowAverage)
				intVals.Add(avg);
			if (ShowJitter)
				intVals.Add(jitter);
			if (ShowMinMax)
			{
				intVals.Add(min);
				intVals.Add(max);
			}
			if (ShowWorst1Percent)
				intVals.Add(worst1Percent);

			if (intVals.Count > 0)
				statusStr += "[" + string.Join(",", intVals) + "] ";

			string MouseHintText = GetMouseoverHintText();
			if (!string.IsNullOrEmpty(MouseHintText))
			{
				if (!string.IsNullOrEmpty(DisplayName))
					statusStr += DisplayName + " ";
				statusStr += MouseHintText + " ";
			}
			else if (AlwaysShowServerNames && !string.IsNullOrEmpty(DisplayName))
				statusStr += DisplayName + " ";

			e.Graphics.DrawString(statusStr, textFont, brushText, 1, 1);
			//SizeF measuredSize = e.Graphics.MeasureString(statusStr, textFont);
			//e.Graphics.DrawString(statusStr, textFont, brushText, (this.Width - measuredSize.Width) - 15, 1);
		}

		private void PingGraphControl_Resize(object sender, EventArgs e)
		{
			this.Invalidate();
		}

		private string GetTimestamp(DateTime time)
		{
			if (!string.IsNullOrWhiteSpace(settings.customTimeStr))
			{
				try
				{
					return time.ToString(settings.customTimeStr);
				}
				catch { }
			}
			return time.ToString("h:mm:ss tt");
		}
		/// <summary>
		/// Invalidates the control, causing a redraw, and marking the IsInvalidatedSync flag = true
		/// </summary>
		public void InvalidateSync()
		{
			isInvalidatedSync = true;
			base.Invalidate();
		}
		#region Mouseover Hint
		private void PingGraphControl_MouseMove(object sender, MouseEventArgs e)
		{
			mouseX = e.X;
			mouseY = e.Y;
			this.Invalidate();
		}

		private void PingGraphControl_MouseLeave(object sender, EventArgs e)
		{
			mouseX = mouseY = -1;
			this.Invalidate();
		}
		/// <summary>
		/// Returns the 99th percentile of the successful response times in the given window: the smallest time which at least 99% of them were at or below.  With fewer than 100 pings this is the longest time.
		/// </summary>
		/// <param name="start">Buffer index of the first ping in the window.</param>
		/// <param name="count">Number of buffer slots in the window.</param>
		/// <param name="min">Shortest successful response time in the window.</param>
		/// <param name="max">Longest successful response time in the window.</param>
		private int GetPercentile99(int start, int count, int min, int max)
		{
			// Response times are whole milliseconds in a small range, so counting them is cheaper than sorting.
			int range = max - min + 1;
			if (histogram.Length < range)
				histogram = new int[range];
			else
				Array.Clear(histogram, 0, range);

			PingLog[] buffer = pings;
			int samples = 0;
			for (int i = 0; i < count; i++)
			{
				PingLog p = buffer[(start + i) % buffer.Length];
				if (p == null || p.result != IPStatus.Success)
					continue;
				int bin = p.pingTime - min;
				if (bin < 0 || bin >= range)
					continue; // A response which arrived after min and max were calculated.
				histogram[bin]++;
				samples++;
			}
			if (samples == 0)
				return 0;

			// Walk down from the longest time, passing over the slowest 1% of pings.
			// Integer division: samples - ceil(0.99 * samples) == floor(samples / 100), without floating-point rounding error.
			int allowedAbove = samples / 100;
			int seen = 0;
			for (int bin = range - 1; bin > 0; bin--)
			{
				seen += histogram[bin];
				if (seen > allowedAbove)
					return min + bin;
			}
			return min;
		}
		public string GetMouseoverHintText()
		{
			if (mouseX < 0 || mouseY < 0)
				return "";
			int mouseMs = GetScaledHeightValue(height - mouseY);
			try
			{
				int offset = mouseX - this.Width;
				int start = StartIndex + DisplayableCount;
				int i = (start + offset) % pings.Length;
				if (offset <= -pings.Length)
					return "Out of bounds, Mouse ms: " + mouseMs;
				else if (i < 0)
					return "No Data Yet, Mouse ms: " + mouseMs;
				PingLog pingLog = pings[i];
				if (pingLog == null)
					return "Waiting for response, Mouse ms: " + mouseMs;
				if (pingLog.late)
					return GetTimestamp(pingLog.startTime) + ": Timed out, late reply in " + pingLog.pingTime + " ms, Mouse ms: " + mouseMs;
				if (pingLog.result != IPStatus.Success)
					return GetTimestamp(pingLog.startTime) + ": " + pingLog.result.ToString() + ", Mouse ms: " + mouseMs;
				return GetTimestamp(pingLog.startTime) + ": " + pingLog.pingTime + " ms, Mouse ms: " + mouseMs;
			}
			catch (Exception)
			{
				return "Error, Mouse ms: " + mouseMs;
			}
		}
		private int GetScaledHeightValue(int v)
		{
			if (vScale == 0)
				return 0;
			double posRelative = (double)v / (double)height;
			int posMs = (int)(posRelative * drawHeight);
			return posMs + lowerLimitDraw;
		}
		#endregion
	}
}
