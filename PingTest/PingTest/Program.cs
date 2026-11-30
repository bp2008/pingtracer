using BPUtil;
using PingTracer.Hosting;
using PingTracer.Services;
using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.Linq;
using System.ServiceProcess;
using System.Threading;
using System.Windows.Forms;

namespace PingTracer
{
	static class Program
	{
		/// <summary>The web server, while this process is monitoring (not while the window only controls the background service).</summary>
		public static WebServer webServer;
		/// <summary>The web server's sockets, while this process is monitoring.</summary>
		public static WebListenerManager webListeners;
		/// <summary>The loaded settings, while this process is monitoring.</summary>
		public static Settings settings;

		/// <summary>
		/// The main entry point for the application.
		/// <para>Arguments:</para>
		/// <list type="bullet">
		/// <item>(none): open the window, and monitor unless the background service owns the data folder.</item>
		/// <item><c>--data "folder"</c>: use this data folder instead of the usual one (see <see cref="Settings.SettingsFolderPath"/>).</item>
		/// <item><c>--service</c> (or <c>svc</c>): run without a window, as the background service.</item>
		/// <item><c>--port N</c>: listen on this port (not saved, unless N is 0 and a port is assigned).</item>
		/// <item>One of <see cref="BackgroundService.Command"/>: install or control the background service (needs administrator rights).</item>
		/// </list>
		/// <para>The environment variable PINGTRACER_WEB_PORT also sets the port without saving it, so that a second instance
		/// (with its own data folder) can run beside the usual one.</para>
		/// </summary>
		[STAThread]
		static int Main(string[] args)
		{
			CommandLine cl = CommandLine.Parse(args);
			if (cl.DataFolder != null)
				Settings.DataFolderOverride = cl.DataFolder;
			Globals.InitializeApplicationData(null);
			Globals.SetWritableDirectory(Settings.SettingsFolderPath);
			Globals.SetLoggerMonthly(Settings.SettingsFolderPath + "Logs/");
			Logger.CatchAll();

			if (cl.ServiceCommand != null)
				return BackgroundService.RunCommand(cl.ServiceCommand, Settings.SettingsFolderPath, cl.Port, cl.Listen);
			if (cl.RunAsService)
			{
				RunService(cl);
				return 0;
			}

			Application.SetHighDpiMode(HighDpiMode.DpiUnawareGdiScaled);
			Application.EnableVisualStyles();
			Application.SetCompatibleTextRenderingDefault(false);

			string dataFolder = Settings.SettingsFolderPath;
			if (BackgroundService.IsInstalledFor(dataFolder, out _))
			{
				// The service owns this data folder; the window controls it.
				Application.Run(new MainForm(serviceMode: true));
				return 0;
			}
			if (!InstanceLock.TryAcquire(dataFolder, TimeSpan.FromSeconds(cl.WaitForLock ? 30 : 1)))
			{
				ShowAlreadyRunning(dataFolder);
				return 1;
			}
			Logger.Info("PingTracer " + Globals.AssemblyVersion + " starting from " + Globals.EntryAssemblyLocation);
			StartMonitoring(cl.Port ?? GetPortFromEnvironment());
			try
			{
				Application.Run(new MainForm(serviceMode: false));
			}
			finally
			{
				StopMonitoring();
			}
			return 0;
		}

		/// <summary>
		/// Loads the settings, starts the configurations that were running, and starts the web server.  The caller must hold the
		/// <see cref="InstanceLock"/>.
		/// </summary>
		/// <param name="portOverride">If not null, the port to listen on instead of the saved one.</param>
		public static void StartMonitoring(int? portOverride)
		{
			settings = new Settings();
			settings.Load();
			SetLogSizeLimit(settings.logSizeLimitMB);
			// One-time migration from legacy HostSettings to PingConfigurations
			PingConfigurations.MigrateFromSettings(settings);

			webServer = new WebServer(settings);
			webListeners = new WebListenerManager(webServer, settings, portOverride);
		}

		/// <summary>
		/// Stops the configurations and the web server, if they were started.
		/// </summary>
		public static void StopMonitoring()
		{
			if (webServer == null && webListeners == null)
				return;
			Stopwatch sw = Stopwatch.StartNew();
			webListeners?.Shutdown();
			webServer?.PingWsHandler.Shutdown();
			webServer?.Stop();
			webListeners = null;
			webServer = null;
			// Windows allows only a few seconds for this when it shuts down (see MainForm.WndProc, PingTracerService.OnShutdown).
			Logger.Info("Monitoring stopped and all data saved in " + sw.ElapsedMilliseconds + " ms.");
		}

		/// <summary>
		/// Keeps the log files in the data folder's Logs folder under this size: culls them now (on a background thread) and every
		/// day at midnight, but only while this process holds the <see cref="InstanceLock"/>, because other processes (such as the
		/// window that controls the background service) log to the same folder.
		/// </summary>
		/// <param name="sizeLimitMB">The size limit, in megabytes of 1,000,000 bytes.</param>
		public static void SetLogSizeLimit(int sizeLimitMB)
		{
			if (Globals.MonthlyLogDirectory != null) // Not set in tests.
				Logger.StartLogCullingBackgroundThread(sizeLimitMB, () => InstanceLock.IsHeld);
		}

		private static int? GetPortFromEnvironment()
		{
			if (int.TryParse(Environment.GetEnvironmentVariable("PINGTRACER_WEB_PORT"), out int port) && port > 0 && port <= 65535)
				return port;
			return null;
		}

		/// <summary>
		/// Another process is running from this data folder.  Says so, and offers to open its web interface.
		/// </summary>
		private static void ShowAlreadyRunning(string dataFolder)
		{
			string url = null;
			try
			{
				// Without a settings file, the other process uses the defaults.
				Settings s = new Settings();
				s.Load();
				url = WebListenerManager.GetLocalUrl(s.webPort, s.webListenInterfaces);
			}
			catch (Exception) { }
			string message = "PingTracer is already running from this data folder:" + Environment.NewLine + Environment.NewLine
				+ BackgroundService.ToNativeFolderPath(dataFolder) + Environment.NewLine + Environment.NewLine
				+ "Only one copy of PingTracer can use a data folder at a time.";
			if (url != null)
			{
				if (MessageBox.Show(message + Environment.NewLine + Environment.NewLine + "Open its web interface (" + url + ")?", "PingTracer", MessageBoxButtons.YesNo, MessageBoxIcon.Information) == DialogResult.Yes)
				{
					try { Process.Start(new ProcessStartInfo(url) { UseShellExecute = true }); }
					catch (Exception ex) { MessageBox.Show(ex.Message, "Unable to open the web interface"); }
				}
			}
			else
				MessageBox.Show(message, "PingTracer", MessageBoxButtons.OK, MessageBoxIcon.Information);
		}

		/// <summary>
		/// Runs without a window: as a Windows service when started by the service manager, otherwise (systemd, or a console)
		/// until the process is told to exit.
		/// </summary>
		private static void RunService(CommandLine cl)
		{
			if (OperatingSystem.IsWindows() && !Environment.UserInteractive)
			{
				ServiceBase.Run(new PingTracerService(cl.Port));
				return;
			}
			ServiceRunner runner = new ServiceRunner();
			ManualResetEventSlim exit = new ManualResetEventSlim(false);
			AppDomain.CurrentDomain.ProcessExit += (s, e) => { runner.Stop(); exit.Set(); };
			Console.CancelKeyPress += (s, e) => { e.Cancel = true; exit.Set(); };
			runner.Start(cl.Port ?? GetPortFromEnvironment());
			exit.Wait();
			runner.Stop();
		}

		/// <summary>Parsed command line arguments.</summary>
		private class CommandLine
		{
			public string DataFolder;
			public bool RunAsService;
			public string ServiceCommand;
			public int? Port;
			public List<string> Listen;
			public bool WaitForLock;

			public static CommandLine Parse(string[] args)
			{
				CommandLine cl = new CommandLine();
				for (int i = 0; i < args.Length; i++)
				{
					string a = args[i];
					string next() => i + 1 < args.Length ? args[++i] : throw new ArgumentException(a + " needs a value.");
					if (a == "--data")
						cl.DataFolder = next();
					else if (a == "--service" || a == "svc")
						cl.RunAsService = true;
					else if (a == "--port" && int.TryParse(next(), out int port) && port >= 0 && port <= 65535)
						cl.Port = port;
					else if (a == "--listen")
						cl.Listen = next().Split(',').ToList();
					else if (a == "--wait-for-lock")
						cl.WaitForLock = true;
					else if (BackgroundService.Command.All.Contains(a))
						cl.ServiceCommand = a;
				}
				return cl;
			}
		}
	}

	/// <summary>
	/// Starts monitoring for the background service, once no other process is running from the data folder.  Waiting for the
	/// lock happens in the background, so the service starts promptly even while the window that installed it is still
	/// handing over.
	/// </summary>
	public class ServiceRunner
	{
		private readonly CancellationTokenSource cts = new CancellationTokenSource();
		private Thread thread;
		private volatile bool started = false;

		public void Start(int? portOverride)
		{
			thread = new Thread(() =>
			{
				try
				{
					if (!InstanceLock.TryAcquire(Settings.SettingsFolderPath, Timeout.InfiniteTimeSpan, cts.Token))
						return;
					Logger.Info("PingTracer " + Globals.AssemblyVersion + " service starting from " + Globals.EntryAssemblyLocation);
					lock (this)
					{
						if (cts.IsCancellationRequested)
							return;
						Program.StartMonitoring(portOverride);
						started = true;
					}
				}
				catch (Exception ex)
				{
					Logger.Debug(ex, "The service failed to start.");
				}
			});
			thread.IsBackground = true;
			thread.Name = "Service startup";
			thread.Start();
		}

		public void Stop()
		{
			cts.Cancel();
			lock (this)
			{
				if (started)
					Program.StopMonitoring();
				started = false;
			}
			InstanceLock.Release();
		}
	}

	/// <summary>
	/// The Windows service.
	/// </summary>
	public class PingTracerService : ServiceBase
	{
		private readonly ServiceRunner runner = new ServiceRunner();
		private readonly int? portOverride;

		public PingTracerService(int? portOverride)
		{
			ServiceName = BackgroundService.ServiceName;
			CanShutdown = true;
			this.portOverride = portOverride;
		}

		protected override void OnStart(string[] args)
		{
			// Arguments given when the service is started (see BackgroundService.Reconfigure) take precedence.
			int? port = portOverride;
			for (int i = 0; i + 1 < args.Length; i++)
				if (args[i] == "--port" && int.TryParse(args[i + 1], out int p) && p >= 0 && p <= 65535)
					port = p;
			runner.Start(port);
		}

		protected override void OnStop()
		{
			runner.Stop();
		}

		protected override void OnShutdown()
		{
			runner.Stop();
		}
	}
}
