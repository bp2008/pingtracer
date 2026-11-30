using Newtonsoft.Json.Linq;
using PingTracer.Services;
using PingTracer.Tracer;
using System;
using System.IO;
using Xunit;

namespace PingTracer.Tests
{
	/// <summary>The ping interval of a configuration: its range, its conversion from PingTracer 2.x rates, and its validation.</summary>
	public class PingIntervalTests
	{
		[Theory]
		// PingTracer 2.x's rate slider ran from -10 (10 seconds per ping) through 0 (paused) to 10 (10 pings per second).
		[InlineData(10, true, 100)]
		[InlineData(9, true, 111)]
		[InlineData(7, true, 142)]
		[InlineData(3, true, 333)]
		[InlineData(2, true, 500)]
		[InlineData(1, true, 1000)]
		[InlineData(0, true, 0)]
		[InlineData(0, false, 0)]
		[InlineData(1, false, 1000)]
		[InlineData(5, false, 5000)]
		[InlineData(10, false, 10000)]
		// Rates outside the slider's range (2.x accepted them from its settings file), limited as 2.x did, and to one day.
		[InlineData(50, true, 100)]
		[InlineData(60, false, 60000)]
		[InlineData(1000000, false, 86_400_000)]
		[InlineData(-3, true, 0)]
		public void LegacyRatesConvertAsPingTracer2Did(int rate, bool pingsPerSecond, int expectedMs)
		{
			Assert.Equal(expectedMs, PingConfiguration.LegacyRateToIntervalMs(rate, pingsPerSecond));
		}

		[Theory]
		[InlineData(0, true)]
		[InlineData(100, true)]
		[InlineData(86_400_000, true)]
		[InlineData(1, false)]
		[InlineData(99, false)]
		[InlineData(-1, false)]
		[InlineData(86_400_001, false)]
		public void ValidIntervalsArePausedOrFrom100MsToOneDay(long ms, bool valid)
		{
			Assert.Equal(valid, PingConfiguration.IsValidPingIntervalMs(ms));
		}

		[Fact]
		public void HostsFileFromPingTracer2KeepsItsRateAndIsSavedWithoutIt()
		{
			string dir = Path.Combine(Path.GetTempPath(), "pingtracer-tests-" + Guid.NewGuid().ToString("N"));
			Directory.CreateDirectory(dir);
			try
			{
				string path = Path.Combine(dir, "hosts.cfg");
				File.WriteAllText(path, @"<?xml version=""1.0""?>
<PingConfigurations xmlns:xsi=""http://www.w3.org/2001/XMLSchema-instance"" xmlns:xsd=""http://www.w3.org/2001/XMLSchema"">
  <configurations>
    <PingConfiguration><guid>a</guid><displayName>Slow</displayName><rate>5</rate><pingsPerSecond>false</pingsPerSecond></PingConfiguration>
    <PingConfiguration><guid>b</guid><displayName>Paused</displayName><rate>0</rate><pingsPerSecond>true</pingsPerSecond></PingConfiguration>
    <PingConfiguration><guid>c</guid><displayName>Fast</displayName><rate>4</rate><pingsPerSecond>true</pingsPerSecond></PingConfiguration>
    <PingConfiguration><guid>d</guid><displayName>New</displayName><pingIntervalMs>2500</pingIntervalMs><pingIntervalCustom>true</pingIntervalCustom></PingConfiguration>
  </configurations>
</PingConfigurations>");
				PingConfigurations all = new PingConfigurations();
				Assert.True(all.Load(path));
				Assert.Equal(5000, all.GetByGuid("a").pingIntervalMs);
				Assert.Equal(0, all.GetByGuid("b").pingIntervalMs);
				Assert.Equal(250, all.GetByGuid("c").pingIntervalMs);
				Assert.Equal(2500, all.GetByGuid("d").pingIntervalMs);
				Assert.True(all.GetByGuid("d").pingIntervalCustom);

				Assert.True(all.Save(path));
				string saved = File.ReadAllText(path);
				Assert.DoesNotContain("<rate>", saved);
				Assert.DoesNotContain("<pingsPerSecond>", saved);
				Assert.Contains("<pingIntervalMs>5000</pingIntervalMs>", saved);
				PingConfigurations again = new PingConfigurations();
				Assert.True(again.Load(path));
				Assert.Equal(0, again.GetByGuid("b").pingIntervalMs);
				Assert.Equal(250, again.GetByGuid("c").pingIntervalMs);
			}
			finally
			{
				try { Directory.Delete(dir, true); } catch { }
			}
		}

		[Theory]
		[InlineData("{\"v\":0}", 0)]
		[InlineData("{\"v\":100}", 100)]
		[InlineData("{\"v\":86400000}", 86_400_000)]
		[InlineData("{\"v\":1500.0}", 1500)]
		[InlineData("{\"v\":\"5000\"}", 5000)]
		public void ServerAcceptsWholeMillisecondsInRange(string json, int expected)
		{
			Assert.True(PingWebSocketHandler.TryReadPingIntervalMs(JObject.Parse(json), "v", out int? ms, out string error));
			Assert.Equal(expected, ms);
			Assert.Null(error);
		}

		[Theory]
		[InlineData("{\"v\":99}")]
		[InlineData("{\"v\":1}")]
		[InlineData("{\"v\":-100}")]
		[InlineData("{\"v\":86400001}")]
		[InlineData("{\"v\":9999999999999}")]
		[InlineData("{\"v\":1500.5}")]
		[InlineData("{\"v\":\"1e3\"}")]
		[InlineData("{\"v\":\"fast\"}")]
		[InlineData("{\"v\":\"\"}")]
		[InlineData("{\"v\":true}")]
		[InlineData("{\"v\":[1000]}")]
		public void ServerRejectsOtherIntervals(string json)
		{
			Assert.False(PingWebSocketHandler.TryReadPingIntervalMs(JObject.Parse(json), "v", out int? ms, out string error));
			Assert.Null(ms);
			Assert.Contains("100 to 86400000", error);
		}

		[Fact]
		public void MissingIntervalIsValidAndLeavesTheSavedOne()
		{
			Assert.True(PingWebSocketHandler.TryReadPingIntervalMs(JObject.Parse("{}"), "v", out int? ms, out _));
			Assert.Null(ms);
			Assert.True(PingWebSocketHandler.TryReadPingIntervalMs(JObject.Parse("{\"v\":null}"), "v", out ms, out _));
			Assert.Null(ms);
		}
	}
}
