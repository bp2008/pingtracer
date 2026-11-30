using BPUtil;
using PingTracer.Hosting;
using PingTracer.Services;
using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.Drawing;
using System.Linq;
using System.Net.Sockets;
using System.Runtime.InteropServices;
using System.Threading.Tasks;
using System.Windows.Forms;

namespace PingTracer
{
	/// <summary>
	/// <para>PingTracer's only window.  Monitoring and graphs live in the web interface; this window shows its address and
	/// whether it is listening, sets its port and network access, installs the background service, and opens the data folder.</para>
	/// <para>Normally this process monitors, and closing the window exits PingTracer.  When the background service owns the data
	/// folder (service mode), the service monitors and this window only controls it.</para>
	/// </summary>
	public class MainForm : Form
	{
		/// <summary>True when the background service monitors and this window controls it.</summary>
		private bool serviceMode;
		private bool busy = false;

		private readonly Label lblInfo;
		private readonly TextBox txtUrl;
		private readonly Button btnCopy;
		private readonly Button btnOpen;
		private readonly Label lblStatus;
		private readonly NumericUpDown nudPort;
		private readonly Button btnApplyPort;
		private readonly Label lblAccess;
		private readonly Button btnAccess;
		private readonly Label lblService;
		private readonly Button btnServiceInstall;
		private readonly Button btnServiceStartStop;
		private readonly LinkLabel lnkDataFolder;
		private readonly ToolTip toolTip = new ToolTip();
		private readonly Timer copiedTimer = new Timer { Interval = 1500 };
		private readonly Timer refreshTimer = new Timer { Interval = 1000 };

		/// <summary>In service mode, the web interface settings last read from the service's settings file.</summary>
		private int servicePort;
		private List<string> serviceInterfaces = new List<string>();
		/// <summary>In service mode, whether the web interface answered the last connection attempt (null: not tried yet).</summary>
		private bool? serviceResponding = null;
		private bool probing = false;
		/// <summary>The port shown in <see cref="nudPort"/> came from here; the box is reset when this changes and the user has not edited it.</summary>
		private int lastShownPort = -1;

		private string WebInterfaceUrl => serviceMode
			? WebListenerManager.GetLocalUrl(servicePort, serviceInterfaces)
			: Program.webListeners?.GetLocalUrl();

		public MainForm(bool serviceMode)
		{
			this.serviceMode = serviceMode;
			Text = "PingTracer " + System.Reflection.Assembly.GetExecutingAssembly().GetName().Version;
			try { Icon = Icon.ExtractAssociatedIcon(Application.ExecutablePath); }
			catch (Exception) { }
			AutoScaleMode = AutoScaleMode.Font;
			FormBorderStyle = FormBorderStyle.FixedSingle;
			MaximizeBox = false;
			StartPosition = FormStartPosition.CenterScreen;
			AutoSize = true;
			AutoSizeMode = AutoSizeMode.GrowAndShrink;
			Padding = new Padding(12);

			TableLayoutPanel layout = new TableLayoutPanel
			{
				AutoSize = true,
				AutoSizeMode = AutoSizeMode.GrowAndShrink,
				ColumnCount = 3,
				Dock = DockStyle.Fill,
			};
			layout.ColumnStyles.Add(new ColumnStyle(SizeType.AutoSize));
			layout.ColumnStyles.Add(new ColumnStyle(SizeType.AutoSize));
			layout.ColumnStyles.Add(new ColumnStyle(SizeType.AutoSize));
			int row = 0;
			void addFullRow(Control c)
			{
				layout.Controls.Add(c, 0, row);
				layout.SetColumnSpan(c, 3);
				row++;
			}
			FlowLayoutPanel flow() => new FlowLayoutPanel { AutoSize = true, AutoSizeMode = AutoSizeMode.GrowAndShrink, WrapContents = false, Margin = new Padding(0, 2, 0, 2) };
			Label rowLabel(string text) => new Label { Text = text, AutoSize = true, Anchor = AnchorStyles.Left, Margin = new Padding(3, 7, 3, 3), MinimumSize = new Size(120, 0) };

			lblInfo = new Label { AutoSize = true, Margin = new Padding(3, 0, 3, 8), MaximumSize = new Size(560, 0) };
			addFullRow(lblInfo);

			txtUrl = new TextBox
			{
				ReadOnly = true,
				Width = 300,
				Anchor = AnchorStyles.Left | AnchorStyles.Right,
			};
			txtUrl.GotFocus += (s, e) => BeginInvoke((Action)txtUrl.SelectAll);
			layout.Controls.Add(txtUrl, 0, row);
			btnCopy = new Button { Text = "Copy to Clipboard", AutoSize = true, Anchor = AnchorStyles.Left };
			btnCopy.Click += btnCopy_Click;
			layout.Controls.Add(btnCopy, 1, row);
			btnOpen = new Button { Text = "Open in Browser", AutoSize = true, Anchor = AnchorStyles.Left };
			btnOpen.Click += btnOpen_Click;
			layout.Controls.Add(btnOpen, 2, row);
			row++;

			lblStatus = new Label { AutoSize = true, Margin = new Padding(3, 6, 3, 10), MaximumSize = new Size(560, 0) };
			addFullRow(lblStatus);

			FlowLayoutPanel portRow = flow();
			portRow.Controls.Add(rowLabel("Port:"));
			nudPort = new NumericUpDown { Minimum = 0, Maximum = 65535, Width = 80, Margin = new Padding(3, 4, 3, 3) };
			nudPort.ValueChanged += (s, e) => UpdateButtons();
			nudPort.KeyUp += (s, e) => UpdateButtons();
			portRow.Controls.Add(nudPort);
			btnApplyPort = new Button { Text = "Apply", AutoSize = true };
			btnApplyPort.Click += btnApplyPort_Click;
			portRow.Controls.Add(btnApplyPort);
			portRow.Controls.Add(new Label { Text = "0 picks a free port.", AutoSize = true, ForeColor = SystemColors.GrayText, Margin = new Padding(3, 7, 3, 3) });
			addFullRow(portRow);

			FlowLayoutPanel accessRow = flow();
			accessRow.Controls.Add(rowLabel("Network access:"));
			lblAccess = new Label { AutoSize = true, Margin = new Padding(3, 7, 3, 3) };
			accessRow.Controls.Add(lblAccess);
			btnAccess = new Button { Text = "Change...", AutoSize = true };
			btnAccess.Click += btnAccess_Click;
			accessRow.Controls.Add(btnAccess);
			addFullRow(accessRow);

			FlowLayoutPanel serviceRow = flow();
			serviceRow.Controls.Add(rowLabel("Background service:"));
			lblService = new Label { AutoSize = true, Margin = new Padding(3, 7, 3, 3) };
			serviceRow.Controls.Add(lblService);
			btnServiceStartStop = new Button { Text = "Stop", AutoSize = true };
			btnServiceStartStop.Click += btnServiceStartStop_Click;
			serviceRow.Controls.Add(btnServiceStartStop);
			btnServiceInstall = new Button { Text = "Install...", AutoSize = true };
			btnServiceInstall.Click += btnServiceInstall_Click;
			serviceRow.Controls.Add(btnServiceInstall);
			addFullRow(serviceRow);
			toolTip.SetToolTip(btnServiceInstall, "Run PingTracer as a " + BackgroundService.KindName + ", so it keeps monitoring when nobody is logged in and starts with the computer.");

			lnkDataFolder = new LinkLabel { Text = "Open data folder", AutoSize = true, Margin = new Padding(3, 10, 3, 0) };
			lnkDataFolder.LinkClicked += lnkDataFolder_LinkClicked;
			toolTip.SetToolTip(lnkDataFolder, "Settings, configurations, graph data, logs, and the https certificate (" + WebServer.CertificateFileName + "):" + Environment.NewLine + DataFolder);
			addFullRow(lnkDataFolder);

			Controls.Add(layout);
			AcceptButton = btnOpen;
			ActiveControl = btnOpen;

			copiedTimer.Tick += (s, e) =>
			{
				copiedTimer.Stop();
				btnCopy.Text = "Copy to Clipboard";
			};
			refreshTimer.Tick += (s, e) => RefreshStatus();
			if (Program.webListeners != null)
				Program.webListeners.PortChanged += WebListeners_PortChanged;

			RefreshStatus();
			refreshTimer.Start();
		}

		/// <summary>The data folder, with native separators.</summary>
		private static string DataFolder => BackgroundService.ToNativeFolderPath(Settings.SettingsFolderPath);

		private void WebListeners_PortChanged(object sender, EventArgs e)
		{
			if (IsHandleCreated && !IsDisposed)
				BeginInvoke((Action)RefreshStatus);
		}

		#region Status
		private void RefreshStatus()
		{
			int port;
			IEnumerable<string> interfaces;
			BackgroundService.State serviceState = BackgroundService.GetState(out string serviceDataFolder);
			bool serviceIsOurs = serviceState != BackgroundService.State.NotInstalled && serviceDataFolder != null && BackgroundService.SamePath(serviceDataFolder, Settings.SettingsFolderPath);

			if (serviceMode)
			{
				Settings s = new Settings();
				try
				{
					if (s.Load())
					{
						servicePort = s.webPort;
						serviceInterfaces = WebListenerManager.Normalize(s.webListenInterfaces);
					}
				}
				catch (Exception) { }
				port = servicePort;
				interfaces = serviceInterfaces;
				lblInfo.Text = "PingTracer is running as a " + BackgroundService.KindName + ", which keeps monitoring when this window is closed "
					+ "and when nobody is logged in.  Use the web interface to monitor hosts and view graphs:";
				ShowServiceModeStatus(serviceState);
			}
			else
			{
				WebListenerManager wl = Program.webListeners;
				port = wl?.Port ?? 0;
				interfaces = wl?.Interfaces ?? new string[0];
				lblInfo.Text = "PingTracer is running.  Use the web interface to monitor hosts and view graphs:";
				ShowListenerStatus(wl);
			}

			string url = WebInterfaceUrl ?? "";
			if (txtUrl.Text != url)
				txtUrl.Text = url;

			// Show the port, unless the user is editing it.
			if (port != lastShownPort)
			{
				if (port != 0 && (lastShownPort == -1 || nudPort.Value == lastShownPort || nudPort.Value == 0))
					nudPort.Value = port;
				lastShownPort = port;
			}
			lblAccess.Text = NetworkAccessForm.Describe(interfaces);

			if (busy)
				return;
			if (!BackgroundService.IsSupported)
				lblService.Text = "Not supported on this platform";
			else if (serviceState == BackgroundService.State.NotInstalled)
				lblService.Text = "Not installed";
			else if (!serviceIsOurs)
				lblService.Text = "Installed for another data folder: " + (serviceDataFolder ?? "unknown");
			else
				lblService.Text = DescribeState(serviceState);
			btnServiceInstall.Text = serviceMode ? "Uninstall..." : "Install...";
			btnServiceStartStop.Visible = serviceMode;
			btnServiceStartStop.Text = serviceState == BackgroundService.State.Running || serviceState == BackgroundService.State.Starting ? "Stop" : "Start";
			UpdateButtons();
			btnServiceInstall.Enabled = BackgroundService.IsSupported && (serviceMode || serviceState == BackgroundService.State.NotInstalled);
		}

		private static string DescribeState(BackgroundService.State state)
		{
			switch (state)
			{
				case BackgroundService.State.Running: return "Running";
				case BackgroundService.State.Starting: return "Starting";
				case BackgroundService.State.Stopping: return "Stopping";
				case BackgroundService.State.Stopped: return "Stopped";
				default: return "Not installed";
			}
		}

		private void UpdateButtons()
		{
			int current = serviceMode ? servicePort : (Program.webListeners?.Port ?? 0);
			// While the user is typing, Value is not updated yet, so read the text.
			bool valid = int.TryParse(nudPort.Text, out int typed) && typed >= 0 && typed <= 65535;
			btnApplyPort.Enabled = !busy && valid && (typed != current || typed == 0);
			btnAccess.Enabled = !busy;
			btnServiceStartStop.Enabled = !busy;
		}

		private void ShowListenerStatus(WebListenerManager wl)
		{
			ListenerStatus[] status = wl?.GetStatus() ?? new ListenerStatus[0];
			if (status.Length == 0)
			{
				SetStatus(Color.Firebrick, "Not listening: none of the chosen network interfaces has an address.  Change the network access.");
				return;
			}
			if (wl.Port == 0)
			{
				SetStatus(SystemColors.GrayText, "Choosing a port...");
				return;
			}
			ListenerStatus[] listening = status.Where(s => s.IsListening).ToArray();
			ListenerStatus[] failed = status.Where(s => !s.IsListening && s.Error != null).ToArray();
			// Sockets that failed for the same reason share one explanation.
			string failures = string.Join("; ", failed.GroupBy(f => f.ErrorDescription).Select(g => JoinEndpoints(g) + ": " + g.Key));
			if (listening.Length == status.Length)
				SetStatus(Color.ForestGreen, "Listening on " + JoinEndpoints(listening));
			else if (listening.Length > 0)
				SetStatus(Color.DarkOrange, "Listening on " + JoinEndpoints(listening) + (failed.Length > 0 ? ", but not on " + failures : ""));
			else if (failed.Length > 0)
				SetStatus(Color.Firebrick, "Not listening on " + failures + ".  Retrying; choose another port if this continues.");
			else
				SetStatus(SystemColors.GrayText, "Starting...");
		}

		private static string JoinEndpoints(IEnumerable<ListenerStatus> s)
		{
			string[] e = s.Select(x => x.EndpointText).ToArray();
			return e.Length <= 1 ? string.Join("", e) : string.Join(", ", e.Take(e.Length - 1)) + " and " + e[e.Length - 1];
		}

		private void ShowServiceModeStatus(BackgroundService.State state)
		{
			if (state != BackgroundService.State.Running)
			{
				serviceResponding = null;
				SetStatus(state == BackgroundService.State.Stopped ? Color.Firebrick : SystemColors.GrayText,
					state == BackgroundService.State.Stopped ? "The service is stopped.  Start it to monitor and use the web interface."
					: state == BackgroundService.State.NotInstalled ? "The service is not installed." : "The service is " + DescribeState(state).ToLower() + "...");
				return;
			}
			ProbeWebInterface();
			if (serviceResponding == true)
				SetStatus(Color.ForestGreen, "The service is running and the web interface is answering on port " + servicePort + ".");
			else if (serviceResponding == false)
				SetStatus(Color.Firebrick, "The service is running, but the web interface is not answering on port " + servicePort + ".  The port may be in use by another program; choose another port.");
			else
				SetStatus(SystemColors.GrayText, "The service is running.");
		}

		/// <summary>In service mode, checks in the background whether the web interface accepts connections.</summary>
		private void ProbeWebInterface()
		{
			if (probing)
				return;
			string url = WebInterfaceUrl;
			if (url == null)
			{
				serviceResponding = false;
				return;
			}
			probing = true;
			Uri uri = new Uri(url);
			Task.Run(async () =>
			{
				bool ok = false;
				try
				{
					using (TcpClient c = new TcpClient(uri.HostNameType == UriHostNameType.IPv6 ? AddressFamily.InterNetworkV6 : AddressFamily.InterNetwork))
					{
						string host = uri.IsLoopback ? (uri.HostNameType == UriHostNameType.IPv6 ? "::1" : "127.0.0.1") : uri.DnsSafeHost;
						await c.ConnectAsync(host, uri.Port).WaitAsync(TimeSpan.FromSeconds(2)).ConfigureAwait(false);
						ok = c.Connected;
					}
				}
				catch (Exception) { }
				try
				{
					BeginInvoke((Action)(() =>
					{
						serviceResponding = ok;
						probing = false;
					}));
				}
				catch (Exception) { probing = false; }
			});
		}

		private void SetStatus(Color color, string text)
		{
			text = "● " + text;
			if (lblStatus.Text != text)
				lblStatus.Text = text;
			lblStatus.ForeColor = color;
		}
		#endregion

		#region Web interface address
		private void btnCopy_Click(object sender, EventArgs e)
		{
			string url = WebInterfaceUrl;
			if (url == null)
				return;
			try
			{
				Clipboard.SetText(url);
				// Keep the button's width while it says "Copied!" so the layout does not jump.
				btnCopy.MinimumSize = btnCopy.Size;
				btnCopy.Text = "Copied!";
				copiedTimer.Stop();
				copiedTimer.Start();
			}
			catch (ExternalException ex)
			{
				MessageBox.Show(this, "The clipboard is in use by another program.  " + ex.Message, "Unable to copy");
			}
		}

		private void btnOpen_Click(object sender, EventArgs e)
		{
			string url = WebInterfaceUrl;
			if (url == null)
			{
				MessageBox.Show(this, "The web interface is not listening on an address that this computer can open.", "Unable to open the web interface");
				return;
			}
			try
			{
				Process.Start(new ProcessStartInfo(url) { UseShellExecute = true });
			}
			catch (Exception ex)
			{
				MessageBox.Show(this, ex.Message, "Unable to open the web interface");
			}
		}
		#endregion

		#region Port and network access
		private void btnApplyPort_Click(object sender, EventArgs e)
		{
			int port = (int)nudPort.Value;
			if (serviceMode)
				ReconfigureService("--port", port.ToString());
			else
			{
				try
				{
					Program.webListeners?.Apply(port);
				}
				catch (Exception ex)
				{
					MessageBox.Show(this, ex.Message, "Unable to change the port");
				}
				// Show the assigned port when it arrives.
				lastShownPort = 0;
				RefreshStatus();
			}
		}

		private void btnAccess_Click(object sender, EventArgs e)
		{
			IEnumerable<string> current = serviceMode ? serviceInterfaces : (Program.webListeners?.Interfaces ?? new string[0]);
			using (NetworkAccessForm f = new NetworkAccessForm(current))
			{
				if (f.ShowDialog(this) != DialogResult.OK)
					return;
				if (serviceMode)
					ReconfigureService("--listen", string.Join(",", f.SelectedEntries));
				else
				{
					WebListenerManager wl = Program.webListeners;
					wl?.Apply(wl.Port, f.SelectedEntries);
					RefreshStatus();
				}
			}
		}

		private void ReconfigureService(params string[] args)
		{
			RunServiceCommand("Restarting the service...", BackgroundService.Command.Reconfigure, args, null);
		}
		#endregion

		#region Background service
		private void btnServiceInstall_Click(object sender, EventArgs e)
		{
			if (serviceMode)
				UninstallService();
			else
				InstallService();
		}

		private void InstallService()
		{
			string message = "PingTracer will be installed as a " + BackgroundService.KindName + " that starts with the computer and keeps "
				+ "monitoring when nobody is logged in.  It uses the same data folder, configurations, and web interface port as now:"
				+ Environment.NewLine + Environment.NewLine + DataFolder + Environment.NewLine + Environment.NewLine
				+ "The service runs PingTracer from its current location, so do not move or delete it while the service is installed:"
				+ Environment.NewLine + Environment.NewLine + Environment.ProcessPath + Environment.NewLine + Environment.NewLine
				+ "This needs administrator rights.  Continue?";
			if (MessageBox.Show(this, message, "Install Background Service", MessageBoxButtons.OKCancel, MessageBoxIcon.Question) != DialogResult.OK)
				return;
			RunServiceCommand("Installing...", BackgroundService.Command.Install, new string[0], () =>
			{
				// The service waits for this process to let go of the data folder.
				Program.StopMonitoring();
				InstanceLock.Release();
			}, () =>
			{
				serviceMode = true;
				lastShownPort = -1;
			});
		}

		private void UninstallService()
		{
			string message = "The background service will be stopped and removed.  PingTracer will then monitor from this window again, "
				+ "only while it is open.  This needs administrator rights.  Continue?";
			if (MessageBox.Show(this, message, "Uninstall Background Service", MessageBoxButtons.OKCancel, MessageBoxIcon.Question) != DialogResult.OK)
				return;
			RunServiceCommand("Uninstalling...", BackgroundService.Command.Uninstall, new string[0], null, () =>
			{
				// Start again as a normal (monitoring) instance.
				try
				{
					List<string> args = Environment.GetCommandLineArgs().Skip(1).Where(a => a != "--wait-for-lock").ToList();
					args.Add("--wait-for-lock");
					Process.Start(new ProcessStartInfo(Environment.ProcessPath, string.Join(" ", args.Select(BackgroundService.QuoteArgument))) { UseShellExecute = false });
					Close();
				}
				catch (Exception ex)
				{
					MessageBox.Show(this, "The service was removed, but PingTracer could not restart: " + ex.Message + Environment.NewLine + "Start PingTracer again to resume monitoring.", "PingTracer");
					Close();
				}
			});
		}

		private void btnServiceStartStop_Click(object sender, EventArgs e)
		{
			bool running = btnServiceStartStop.Text == "Stop";
			RunServiceCommand(running ? "Stopping..." : "Starting...", running ? BackgroundService.Command.Stop : BackgroundService.Command.Start, new string[0], null);
		}

		/// <summary>
		/// Runs a service command elevated, in the background.
		/// </summary>
		/// <param name="busyText">Shown while it runs.</param>
		/// <param name="command">One of <see cref="BackgroundService.Command"/>.</param>
		/// <param name="args">More arguments.</param>
		/// <param name="afterSuccessInBackground">Runs in the background after the command succeeds.</param>
		/// <param name="afterSuccess">Runs on the UI thread after the command (and <paramref name="afterSuccessInBackground"/>) succeed.</param>
		private void RunServiceCommand(string busyText, string command, string[] args, Action afterSuccessInBackground, Action afterSuccess = null)
		{
			busy = true;
			lblService.Text = busyText;
			btnServiceInstall.Enabled = false;
			UpdateButtons();
			string dataFolder = Settings.SettingsFolderPath;
			Task.Run(() =>
			{
				BackgroundService.ElevatedResult result;
				Exception error = null;
				try
				{
					result = BackgroundService.RunElevated(command, dataFolder, args);
					// If installing failed after the service was created (for example it would not start), the service still owns the
					// data folder, so hand over to it anyway.
					if (command == BackgroundService.Command.Install && result == BackgroundService.ElevatedResult.Failed && BackgroundService.IsInstalledFor(dataFolder, out _))
						result = BackgroundService.ElevatedResult.Succeeded;
					if (result == BackgroundService.ElevatedResult.Succeeded)
						afterSuccessInBackground?.Invoke();
				}
				catch (Exception ex)
				{
					result = BackgroundService.ElevatedResult.Failed;
					error = ex;
				}
				BeginInvoke((Action)(() =>
				{
					busy = false;
					if (error != null)
						MessageBox.Show(this, error.Message, "PingTracer " + BackgroundService.KindName, MessageBoxButtons.OK, MessageBoxIcon.Error);
					if (result == BackgroundService.ElevatedResult.Succeeded)
						afterSuccess?.Invoke();
					serviceResponding = null;
					RefreshStatus();
				}));
			});
		}
		#endregion

		private void lnkDataFolder_LinkClicked(object sender, LinkLabelLinkClickedEventArgs e)
		{
			try
			{
				System.IO.Directory.CreateDirectory(DataFolder);
				Process.Start(new ProcessStartInfo(DataFolder) { UseShellExecute = true });
			}
			catch (Exception ex)
			{
				MessageBox.Show(this, ex.Message, "Unable to open the data folder");
			}
		}

		private const int WM_QUERYENDSESSION = 0x0011;
		private const int WM_ENDSESSION = 0x0016;

		[DllImport("user32.dll", CharSet = CharSet.Unicode)]
		private static extern bool ShutdownBlockReasonCreate(IntPtr hWnd, string pwszReason);

		[DllImport("user32.dll")]
		private static extern bool ShutdownBlockReasonDestroy(IntPtr hWnd);

		/// <summary>
		/// Saves all graph data when Windows shuts down or the user signs out.  Closing the window normally saves it too (see
		/// <see cref="Program"/>), but only after the message loop ends, and Windows may end the process as soon as
		/// WM_ENDSESSION returns.  So monitoring is stopped, flushing every data file, before this message returns.
		/// </summary>
		protected override void WndProc(ref Message m)
		{
			if (!serviceMode && m.Msg == WM_QUERYENDSESSION)
			{
				// Shown by Windows only if saving holds up the shutdown for a while.
				try { ShutdownBlockReasonCreate(Handle, "Saving graph data"); } catch { }
			}
			else if (!serviceMode && m.Msg == WM_ENDSESSION)
			{
				if (m.WParam != IntPtr.Zero) // the session is ending (zero: the shutdown was cancelled)
				{
					Logger.Info("Windows is ending the session; stopping monitoring to save all data.");
					Program.StopMonitoring();
				}
				try { ShutdownBlockReasonDestroy(Handle); } catch { }
			}
			base.WndProc(ref m);
		}

		protected override void Dispose(bool disposing)
		{
			if (disposing)
			{
				if (Program.webListeners != null)
					Program.webListeners.PortChanged -= WebListeners_PortChanged;
				copiedTimer.Dispose();
				refreshTimer.Dispose();
				toolTip.Dispose();
			}
			base.Dispose(disposing);
		}
	}
}
