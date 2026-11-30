using BPUtil.SimpleHttp;
using PingTracer.Hosting;
using PingTracer.Services;
using System.Diagnostics;
using System.Net;
using System.Net.Http;
using System.Net.Sockets;
using Xunit;

namespace PingTracer.Tests
{
	/// <summary>
	/// Tests for how the web interface is hosted: where it listens, port 0, the embedded files, the single-instance lock, and the
	/// command lines used for the background service.
	/// </summary>
	public class WebHostingTests
	{
		/// <summary>Settings that count saves instead of writing settings.cfg.</summary>
		private sealed class MemorySettings : Settings
		{
			public readonly List<int> SavedPorts = new List<int>();
			public override bool Save(string filePath = null)
			{
				lock (SavedPorts)
					SavedPorts.Add(webPort);
				return true;
			}
		}

		[Fact]
		public void DefaultInterfacesAreLoopbackOnly()
		{
			Assert.Equal(new[] { WebListenerManager.Loopback }, WebListenerManager.Normalize(null));
			Assert.Equal(new[] { WebListenerManager.Loopback }, WebListenerManager.Normalize(new[] { " ", "" }));
			List<IPAddress> a = WebListenerManager.ResolveAddresses(new List<string>());
			Assert.All(a, ip => Assert.True(IPAddress.IsLoopback(ip)));
			Assert.Equal(IPAddress.Loopback, a[0]);
		}

		[Fact]
		public void AnyInterfaceReplacesSpecificAddresses()
		{
			List<IPAddress> a = WebListenerManager.ResolveAddresses(new[] { "loopback", "192.0.2.1", "ANY" });
			Assert.Contains(IPAddress.Any, a);
			Assert.DoesNotContain(IPAddress.Loopback, a);
			Assert.DoesNotContain(IPAddress.Parse("192.0.2.1"), a);
		}

		[Fact]
		public void AddressesAndUnknownEntriesResolve()
		{
			List<IPAddress> a = WebListenerManager.ResolveAddresses(new[] { "[::1]", "192.0.2.1", "192.0.2.1", "nic:{no-such-adapter}", "garbage" });
			Assert.Equal(new[] { IPAddress.Parse("192.0.2.1"), IPAddress.IPv6Loopback }, a);
		}

		[Fact]
		public void LocalUrlPrefersLocalhost()
		{
			Assert.Equal("http://localhost:8010/", WebListenerManager.GetLocalUrl(8010, null));
			Assert.Equal("http://localhost:8010/", WebListenerManager.GetLocalUrl(8010, new[] { "any" }));
			Assert.Equal("http://192.0.2.1:8010/", WebListenerManager.GetLocalUrl(8010, new[] { "192.0.2.1" }));
			Assert.Equal("http://[2001:db8::1]:8010/", WebListenerManager.GetLocalUrl(8010, new[] { "2001:db8::1" }));
			Assert.Null(WebListenerManager.GetLocalUrl(0, null));
		}

		/// <summary>
		/// Port 0: the operating system assigns a port, every address then listens on it, and it is saved; 0 never is.
		/// </summary>
		[Fact]
		public void PortZeroIsAssignedAppliedToEveryAddressAndSaved()
		{
			MemorySettings settings = new MemorySettings { saveSessionData = false, webPort = 0 };
			WebServer server = new WebServer(settings);
			WebListenerManager wl = new WebListenerManager(server, settings);
			try
			{
				Stopwatch sw = Stopwatch.StartNew();
				while ((wl.Port == 0 || wl.GetStatus().Any(s => !s.IsListening)) && sw.ElapsedMilliseconds < 10000)
					Thread.Sleep(20);
				int port = wl.Port;
				Assert.NotEqual(0, port);
				Assert.Equal(port, settings.webPort);
				Assert.DoesNotContain(0, settings.SavedPorts);
				Assert.Contains(port, settings.SavedPorts);
				ListenerStatus[] status = wl.GetStatus();
				Assert.Equal(WebListenerManager.ResolveAddresses(null).Count, status.Length);
				Assert.All(status, s => { Assert.True(s.IsListening); Assert.Equal(port, s.Endpoint.Port); });
				Assert.Equal("http://localhost:" + port + "/", wl.GetLocalUrl());

				// The embedded web interface is served.
				using HttpClient http = new HttpClient();
				HttpResponseMessage index = http.GetAsync("http://127.0.0.1:" + port + "/").Result;
				Assert.Equal(HttpStatusCode.OK, index.StatusCode);
				Assert.Contains("<div id=\"app\"", index.Content.ReadAsStringAsync().Result);
				Assert.Equal(HttpStatusCode.NotFound, http.GetAsync("http://127.0.0.1:" + port + "/no-such-file.js").Result.StatusCode);
			}
			finally
			{
				wl.Shutdown();
				server.Stop();
				server.PingWsHandler.Shutdown();
			}
		}

		/// <summary>
		/// A port that another program holds is reported as in use, not silently ignored.
		/// </summary>
		[Fact]
		public void PortInUseIsReported()
		{
			using TcpListener blocker = new TcpListener(IPAddress.Loopback, 0);
			blocker.Start();
			int port = ((IPEndPoint)blocker.LocalEndpoint).Port;
			MemorySettings settings = new MemorySettings { saveSessionData = false, webPort = port, webListenInterfaces = new List<string> { "127.0.0.1" } };
			WebServer server = new WebServer(settings);
			WebListenerManager wl = new WebListenerManager(server, settings);
			try
			{
				Stopwatch sw = Stopwatch.StartNew();
				while (wl.GetStatus().All(s => s.Error == null) && sw.ElapsedMilliseconds < 5000)
					Thread.Sleep(20);
				ListenerStatus s = Assert.Single(wl.GetStatus());
				Assert.False(s.IsListening);
				Assert.Contains("in use", s.ErrorDescription);
			}
			finally
			{
				wl.Shutdown();
				server.Stop();
				server.PingWsHandler.Shutdown();
			}
		}

		[Fact]
		public void WebInterfaceIsEmbedded()
		{
			List<string> paths = WebInterfaceFiles.EmbeddedPaths.ToList();
			Assert.Contains("index.html", paths);
			Assert.Contains(paths, p => p.StartsWith("assets/") && p.EndsWith(".js"));
		}

		[Fact]
		public void InstanceLockIsExclusive()
		{
			string dir = Path.Combine(Path.GetTempPath(), "PingTracerLockTest-" + Guid.NewGuid().ToString("N"));
			try
			{
				// Another process holds the lock.
				Directory.CreateDirectory(dir);
				using (new FileStream(Path.Combine(dir, InstanceLock.LockFileName), FileMode.OpenOrCreate, FileAccess.ReadWrite, FileShare.None, 1, FileOptions.DeleteOnClose))
					Assert.False(InstanceLock.TryAcquire(dir, TimeSpan.FromMilliseconds(300)));
				// It exited.
				Assert.True(InstanceLock.TryAcquire(dir, TimeSpan.Zero));
				Assert.True(InstanceLock.IsHeld);
				Assert.Throws<IOException>(() => new FileStream(Path.Combine(dir, InstanceLock.LockFileName), FileMode.OpenOrCreate, FileAccess.ReadWrite, FileShare.ReadWrite));
				InstanceLock.Release();
				Assert.False(File.Exists(Path.Combine(dir, InstanceLock.LockFileName)));
			}
			finally
			{
				InstanceLock.Release();
				Directory.Delete(dir, true);
			}
		}

		[Theory]
		[InlineData(@"C:\Program Files\PingTracer\PingTracer.exe")]
		[InlineData(@"C:\Users\x\AppData\Roaming\PingTracer")]
		[InlineData("plain")]
		[InlineData("with \"quotes\" and trailing backslash\\")]
		[InlineData("")]
		public void QuotedArgumentsRoundTrip(string arg)
		{
			// CommandLineToArgvW follows the same rules as the C runtime that parses PingTracer's (and sc.exe's) arguments.
			string cmd = "x.exe " + BackgroundService.QuoteArgument(arg);
			IntPtr argv = CommandLineToArgvW(cmd, out int argc);
			try
			{
				Assert.Equal(2, argc);
				Assert.Equal(arg, System.Runtime.InteropServices.Marshal.PtrToStringUni(System.Runtime.InteropServices.Marshal.ReadIntPtr(argv, IntPtr.Size)));
			}
			finally
			{
				LocalFree(argv);
			}
		}

		[System.Runtime.InteropServices.DllImport("shell32.dll", SetLastError = true, CharSet = System.Runtime.InteropServices.CharSet.Unicode)]
		private static extern IntPtr CommandLineToArgvW(string lpCmdLine, out int pNumArgs);
		[System.Runtime.InteropServices.DllImport("kernel32.dll")]
		private static extern IntPtr LocalFree(IntPtr hMem);

		[Fact]
		public void FolderPathsCanBeQuoted()
		{
			Assert.Equal(@"C:\Users\x\AppData\Roaming\PingTracer", BackgroundService.ToNativeFolderPath("C:/Users/x/AppData/Roaming/PingTracer/"));
			Assert.False(BackgroundService.ToNativeFolderPath("C:/").EndsWith("\\"));
			Assert.True(BackgroundService.SamePath("C:/Users/x/AppData/Roaming/PingTracer/", @"c:\users\x\appdata\roaming\pingtracer"));
		}
	}
}
