using BPUtil;
using Microsoft.Win32;
using System;
using System.Collections.Generic;
using System.ComponentModel;
using System.Diagnostics;
using System.IO;
using System.Linq;
using System.ServiceProcess;
using System.Text;
using System.Text.RegularExpressions;

namespace PingTracer.Hosting
{
	/// <summary>
	/// <para>Installs, controls, and describes PingTracer's background service, which runs PingTracer without anyone logged in:
	/// a Windows service on Windows, a systemd unit on Linux.</para>
	/// <para>The service runs this executable with <c>--service --data "&lt;data folder&gt;"</c>, so it uses the data folder of
	/// the person who installed it (their settings, configurations, and graph data).  The window then controls the service
	/// instead of monitoring by itself; <see cref="InstanceLock"/> keeps the two from running at once.</para>
	/// <para>Installing and controlling the service needs administrator rights (root on Linux).  The window gets them by
	/// running a copy of PingTracer elevated with one of the <see cref="Command"/> arguments.</para>
	/// </summary>
	public static class BackgroundService
	{
		/// <summary>The service name (Windows) and unit name (systemd, in lower case).</summary>
		public const string ServiceName = "PingTracer";
		private const string LinuxUnitPath = "/etc/systemd/system/pingtracer.service";

		/// <summary>Command line arguments that perform a service operation and exit.</summary>
		public static class Command
		{
			public const string Install = "--install-service";
			public const string Uninstall = "--uninstall-service";
			public const string Start = "--start-service";
			public const string Stop = "--stop-service";
			/// <summary>Stops the service, saves <c>--port</c> and <c>--listen</c> in its settings, and starts it.</summary>
			public const string Reconfigure = "--reconfigure-service";
			public static readonly string[] All = { Install, Uninstall, Start, Stop, Reconfigure };
		}

		/// <summary>True if the background service is supported on this platform.</summary>
		public static bool IsSupported => OperatingSystem.IsWindows() || (OperatingSystem.IsLinux() && Directory.Exists("/run/systemd/system"));

		/// <summary>A word describing the service for this platform, for messages.</summary>
		public static string KindName => OperatingSystem.IsWindows() ? "Windows service" : "systemd service";

		#region Status
		/// <summary>The state of the background service.</summary>
		public enum State { NotInstalled, Stopped, Starting, Running, Stopping }

		/// <summary>
		/// Gets the state of the background service, and the data folder it was installed with (null if not installed or unknown).
		/// </summary>
		public static State GetState(out string dataFolder)
		{
			dataFolder = null;
			try
			{
				if (OperatingSystem.IsWindows())
				{
					// The window checks this every second, so look up the one service rather than listing them all.
					string imagePath = Registry.GetValue(@"HKEY_LOCAL_MACHINE\SYSTEM\CurrentControlSet\Services\" + ServiceName, "ImagePath", null) as string;
					if (imagePath == null)
						return State.NotInstalled;
					using (ServiceController sc = new ServiceController(ServiceName))
					{
						ServiceControllerStatus status;
						try
						{
							status = sc.Status;
						}
						catch (InvalidOperationException)
						{
							return State.NotInstalled; // Deleted, or marked for deletion.
						}
						dataFolder = ParseDataFolder(imagePath);
						switch (status)
						{
							case ServiceControllerStatus.Running: return State.Running;
							case ServiceControllerStatus.StartPending:
							case ServiceControllerStatus.ContinuePending: return State.Starting;
							case ServiceControllerStatus.StopPending:
							case ServiceControllerStatus.PausePending: return State.Stopping;
							default: return State.Stopped;
						}
					}
				}
				else if (OperatingSystem.IsLinux())
				{
					if (!File.Exists(LinuxUnitPath))
						return State.NotInstalled;
					string execStart = File.ReadAllLines(LinuxUnitPath).FirstOrDefault(l => l.StartsWith("ExecStart="));
					dataFolder = ParseDataFolder(execStart);
					string active = RunProcess("systemctl", "is-active", ServiceName.ToLower()).Trim();
					switch (active)
					{
						case "active": return State.Running;
						case "activating": case "reloading": return State.Starting;
						case "deactivating": return State.Stopping;
						default: return State.Stopped;
					}
				}
			}
			catch (Exception ex)
			{
				Logger.Debug(ex, "Unable to get the state of the background service.");
			}
			return State.NotInstalled;
		}

		/// <summary>
		/// Returns true if the background service is installed for the given data folder (so this data folder belongs to it).
		/// </summary>
		public static bool IsInstalledFor(string dataFolder, out State state)
		{
			state = GetState(out string serviceDataFolder);
			return state != State.NotInstalled && serviceDataFolder != null && SamePath(serviceDataFolder, dataFolder);
		}

		/// <summary>Returns true if the two paths name the same folder.</summary>
		public static bool SamePath(string a, string b)
		{
			string norm(string p) => Path.GetFullPath(p).Replace('\\', '/').TrimEnd('/');
			return string.Equals(norm(a), norm(b), OperatingSystem.IsWindows() ? StringComparison.OrdinalIgnoreCase : StringComparison.Ordinal);
		}

		private static string ParseDataFolder(string commandLine)
		{
			if (commandLine == null)
				return null;
			Match m = Regex.Match(commandLine, "--data\\s+\"([^\"]+)\"");
			return m.Success ? m.Groups[1].Value : null;
		}
		#endregion

		#region Elevation
		/// <summary>The outcome of running a command elevated.</summary>
		public enum ElevatedResult { Succeeded, Failed, Cancelled }

		/// <summary>
		/// Runs this executable elevated (Windows: with a UAC prompt) with the given command and the data folder, and waits for
		/// it.  The elevated process shows its own error message if the command fails.
		/// </summary>
		/// <param name="command">One of <see cref="Command"/>.</param>
		/// <param name="dataFolder">The data folder to pass with --data.</param>
		/// <param name="extraArgs">More arguments.</param>
		public static ElevatedResult RunElevated(string command, string dataFolder, params string[] extraArgs)
		{
			if (!OperatingSystem.IsWindows())
				throw new PlatformNotSupportedException("Run PingTracer with sudo and the argument " + command + " instead.");
			List<string> args = new List<string> { command, "--data", ToNativeFolderPath(dataFolder) };
			args.AddRange(extraArgs);
			ProcessStartInfo psi = new ProcessStartInfo(Environment.ProcessPath)
			{
				UseShellExecute = true,
				Verb = "runas",
				// ArgumentList can not be used with UseShellExecute.
				Arguments = string.Join(" ", args.Select(QuoteArgument)),
			};
			try
			{
				using (Process p = Process.Start(psi))
				{
					p.WaitForExit();
					return p.ExitCode == 0 ? ElevatedResult.Succeeded : ElevatedResult.Failed;
				}
			}
			catch (Win32Exception ex) when (ex.NativeErrorCode == 1223) // ERROR_CANCELLED: the user said no to the UAC prompt.
			{
				return ElevatedResult.Cancelled;
			}
		}

		/// <summary>Quotes a command line argument for the Windows C runtime's parsing rules.</summary>
		public static string QuoteArgument(string arg)
		{
			if (arg.Length > 0 && arg.IndexOfAny(new[] { ' ', '\t', '"' }) == -1)
				return arg;
			StringBuilder sb = new StringBuilder("\"");
			int backslashes = 0;
			foreach (char c in arg)
			{
				if (c == '\\')
				{
					backslashes++;
					continue;
				}
				if (c == '"')
					sb.Append('\\', backslashes * 2 + 1);
				else
					sb.Append('\\', backslashes);
				backslashes = 0;
				sb.Append(c);
			}
			sb.Append('\\', backslashes * 2);
			sb.Append('"');
			return sb.ToString();
		}

		/// <summary>The folder path with native separators and no trailing separator (so that it can be quoted safely).</summary>
		public static string ToNativeFolderPath(string folder)
		{
			string p = Path.GetFullPath(folder).TrimEnd('/', '\\');
			if (OperatingSystem.IsWindows())
			{
				p = p.Replace('/', '\\');
				if (p.EndsWith(":"))
					p += "\\."; // A drive root, which would otherwise end in a backslash.
			}
			return p;
		}
		#endregion

		#region Commands (run elevated)
		/// <summary>
		/// Performs a service command given on the command line and returns the process exit code.  Errors are shown in a message
		/// box when there is a desktop, and written to the console.
		/// </summary>
		/// <param name="command">One of <see cref="Command"/>.</param>
		/// <param name="dataFolder">The data folder (from --data).</param>
		/// <param name="port">For <see cref="Command.Reconfigure"/>, the port, or null to keep it.</param>
		/// <param name="listen">For <see cref="Command.Reconfigure"/>, the interface entries, or null to keep them.</param>
		public static int RunCommand(string command, string dataFolder, int? port, List<string> listen)
		{
			try
			{
				if (command == Command.Install)
					Install(dataFolder);
				else if (command == Command.Uninstall)
					Uninstall();
				else if (command == Command.Start)
					Start(null);
				else if (command == Command.Stop)
					Stop();
				else if (command == Command.Reconfigure)
					Reconfigure(port, listen);
				else
					throw new ArgumentException("Unknown command " + command);
				Console.WriteLine("Done.");
				return 0;
			}
			catch (Exception ex)
			{
				Logger.Debug(ex, "Background service command " + command + " failed.");
				Console.Error.WriteLine(ex.Message);
				if (OperatingSystem.IsWindows() && Environment.UserInteractive)
					System.Windows.Forms.MessageBox.Show(ex.Message, "PingTracer " + KindName, System.Windows.Forms.MessageBoxButtons.OK, System.Windows.Forms.MessageBoxIcon.Error);
				return 1;
			}
		}

		private static void Install(string dataFolder)
		{
			if (string.IsNullOrWhiteSpace(dataFolder))
				throw new ArgumentException("The data folder (--data) is required.");
			string exe = Environment.ProcessPath;
			string folder = ToNativeFolderPath(dataFolder);
			if (OperatingSystem.IsWindows())
			{
				if (GetState(out _) != State.NotInstalled)
					throw new Exception("The " + ServiceName + " service is already installed.");
				string binPath = QuoteArgument(exe) + " --service --data " + QuoteArgument(folder);
				RunSc("create", ServiceName, "binPath=", binPath, "start=", "delayed-auto", "DisplayName=", "PingTracer");
				RunSc("description", ServiceName, "Monitors network latency and packet loss.  The web interface shows the graphs.");
				// Restart after a crash: after 1 minute, three times, resetting the count after a day.
				RunSc("failure", ServiceName, "reset=", "86400", "actions=", "restart/60000/restart/60000/restart/60000");
				Start(null);
			}
			else if (OperatingSystem.IsLinux())
			{
				if (File.Exists(LinuxUnitPath))
					throw new Exception("The service is already installed: " + LinuxUnitPath);
				string unit = "[Unit]\n"
					+ "Description=PingTracer\n"
					+ "After=network-online.target\n"
					+ "Wants=network-online.target\n"
					+ "\n"
					+ "[Service]\n"
					+ "ExecStart=\"" + exe + "\" --service --data \"" + folder + "\"\n"
					+ "Restart=always\n"
					+ "RestartSec=10\n"
					+ "SyslogIdentifier=pingtracer\n"
					+ "TimeoutStopSec=30\n"
					+ "\n"
					+ "[Install]\n"
					+ "WantedBy=multi-user.target\n";
				File.WriteAllText(LinuxUnitPath, unit, ByteUtil.Utf8NoBOM);
				RunSystemctl("daemon-reload");
				RunSystemctl("enable", "--now", ServiceName.ToLower());
			}
			else
				throw new PlatformNotSupportedException("The background service is not supported on this platform yet.");
		}

		private static void Uninstall()
		{
			if (OperatingSystem.IsWindows())
			{
				if (GetState(out _) == State.NotInstalled)
					return;
				StopIfRunning();
				RunSc("delete", ServiceName);
			}
			else if (OperatingSystem.IsLinux())
			{
				if (!File.Exists(LinuxUnitPath))
					return;
				RunSystemctl("disable", "--now", ServiceName.ToLower());
				File.Delete(LinuxUnitPath);
				RunSystemctl("daemon-reload");
			}
		}

		private static void Start(string[] serviceArgs)
		{
			if (OperatingSystem.IsWindows())
			{
				using (ServiceController sc = new ServiceController(ServiceName))
				{
					if (sc.Status == ServiceControllerStatus.Running)
						return;
					if (serviceArgs != null && serviceArgs.Length > 0)
						sc.Start(serviceArgs);
					else
						sc.Start();
					sc.WaitForStatus(ServiceControllerStatus.Running, TimeSpan.FromSeconds(60));
				}
			}
			else if (OperatingSystem.IsLinux())
				RunSystemctl("start", ServiceName.ToLower());
		}

		private static void Stop()
		{
			if (OperatingSystem.IsWindows())
				StopIfRunning();
			else if (OperatingSystem.IsLinux())
				RunSystemctl("stop", ServiceName.ToLower());
		}

		private static void StopIfRunning()
		{
			if (!OperatingSystem.IsWindows())
				return;
			using (ServiceController sc = new ServiceController(ServiceName))
			{
				if (sc.Status == ServiceControllerStatus.Stopped)
					return;
				if (sc.Status != ServiceControllerStatus.StopPending)
					sc.Stop();
				sc.WaitForStatus(ServiceControllerStatus.Stopped, TimeSpan.FromSeconds(60));
			}
			// The service's process can outlive the Stopped status by a moment, while it still holds the instance lock.
			foreach (Process p in Process.GetProcessesByName(Path.GetFileNameWithoutExtension(Environment.ProcessPath)))
			{
				try
				{
					if (p.SessionId == 0 && p.Id != Environment.ProcessId)
						p.WaitForExit(10000);
				}
				catch (Exception) { }
				finally { p.Dispose(); }
			}
		}

		/// <summary>
		/// Stops the service, changes its web interface settings, and starts it.  The settings are those in the data folder of this
		/// process (--data).  Port 0 is not saved; it is passed to the service, which saves the port it is assigned.
		/// </summary>
		private static void Reconfigure(int? port, List<string> listen)
		{
			Stop();
			Settings settings = new Settings();
			settings.Load();
			if (port != null && port.Value != 0)
				settings.webPort = port.Value;
			if (listen != null)
			{
				List<string> normalized = Services.WebListenerManager.Normalize(listen);
				settings.webListenInterfaces = normalized.SequenceEqual(new[] { Services.WebListenerManager.Loopback }) ? new List<string>() : normalized;
			}
			if (!settings.Save())
				throw new Exception("Unable to save the settings file in " + Settings.SettingsFolderPath);
			if (OperatingSystem.IsWindows() && port == 0)
				Start(new[] { "--port", "0" });
			else
				Start(null);
		}

		private static void RunSc(params string[] args)
		{
			string output = RunProcess("sc.exe", args, out int exitCode);
			if (exitCode != 0)
				throw new Exception("sc " + args[0] + " failed (" + exitCode + "): " + output.Trim());
		}

		private static void RunSystemctl(params string[] args)
		{
			string output = RunProcess("systemctl", args, out int exitCode);
			if (exitCode != 0)
				throw new Exception("systemctl " + string.Join(" ", args) + " failed (" + exitCode + "): " + output.Trim());
		}

		private static string RunProcess(string exe, params string[] args) => RunProcess(exe, args, out _);

		private static string RunProcess(string exe, string[] args, out int exitCode)
		{
			ProcessStartInfo psi = new ProcessStartInfo(exe)
			{
				UseShellExecute = false,
				CreateNoWindow = true,
				RedirectStandardOutput = true,
				RedirectStandardError = true,
			};
			foreach (string a in args)
				psi.ArgumentList.Add(a);
			using (Process p = Process.Start(psi))
			{
				string output = p.StandardOutput.ReadToEnd() + p.StandardError.ReadToEnd();
				p.WaitForExit();
				exitCode = p.ExitCode;
				return output;
			}
		}
		#endregion
	}
}
