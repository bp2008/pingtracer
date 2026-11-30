using PingTracer.Services;
using System;
using System.Collections.Generic;
using System.Drawing;
using System.Linq;
using System.Net.NetworkInformation;
using System.Windows.Forms;

namespace PingTracer
{
	/// <summary>
	/// Chooses where the web interface listens: this computer only (the default), all network interfaces, or particular network
	/// adapters.  The result is a list of interface entries (see <see cref="Settings.webListenInterfaces"/>).
	/// </summary>
	public class NetworkAccessForm : Form
	{
		private readonly CheckedListBox list;
		private readonly List<string> entries = new List<string>();

		/// <summary>The chosen interface entries.  Valid after the dialog returns OK.</summary>
		public List<string> SelectedEntries { get; private set; }

		public NetworkAccessForm(IEnumerable<string> current)
		{
			Text = "Web Interface Network Access";
			AutoScaleMode = AutoScaleMode.Font;
			FormBorderStyle = FormBorderStyle.FixedDialog;
			MaximizeBox = false;
			MinimizeBox = false;
			ShowInTaskbar = false;
			StartPosition = FormStartPosition.CenterParent;
			AutoSize = true;
			AutoSizeMode = AutoSizeMode.GrowAndShrink;
			Padding = new Padding(12);

			TableLayoutPanel layout = new TableLayoutPanel { AutoSize = true, AutoSizeMode = AutoSizeMode.GrowAndShrink, ColumnCount = 1, Dock = DockStyle.Fill };

			layout.Controls.Add(new Label
			{
				Text = "Choose where the web interface accepts connections:",
				AutoSize = true,
				Margin = new Padding(3, 0, 3, 6),
			});

			list = new CheckedListBox { CheckOnClick = true, Width = 520, Height = 160, IntegralHeight = false, HorizontalScrollbar = true };
			layout.Controls.Add(list);

			Label warning = new Label
			{
				Text = "The web interface has no password.  Anyone who can connect to it can view your graphs and change or delete "
					+ "PingTracer's configurations, so only allow access from networks you trust.  Windows Firewall may ask, or may need "
					+ "to be configured, before other computers can connect.",
				AutoSize = true,
				MaximumSize = new Size(520, 0),
				ForeColor = Color.FromArgb(160, 80, 0),
				Margin = new Padding(3, 8, 3, 8),
			};
			layout.Controls.Add(warning);

			FlowLayoutPanel buttons = new FlowLayoutPanel { AutoSize = true, FlowDirection = FlowDirection.RightToLeft, Dock = DockStyle.Fill, Margin = new Padding(0) };
			Button btnCancel = new Button { Text = "Cancel", DialogResult = DialogResult.Cancel, AutoSize = true };
			Button btnOk = new Button { Text = "OK", AutoSize = true };
			btnOk.Click += btnOk_Click;
			buttons.Controls.Add(btnCancel);
			buttons.Controls.Add(btnOk);
			layout.Controls.Add(buttons);

			Controls.Add(layout);
			AcceptButton = btnOk;
			CancelButton = btnCancel;

			Populate(WebListenerManager.Normalize(current));
		}

		private void Populate(List<string> current)
		{
			void add(string entry, string text)
			{
				entries.Add(entry);
				list.Items.Add(text, current.Any(c => c.Equals(entry, StringComparison.OrdinalIgnoreCase)));
			}
			add(WebListenerManager.Loopback, "This computer (127.0.0.1 and ::1)");
			add(WebListenerManager.AnyInterface, "All network interfaces (every address of this computer, now and later)");

			NetworkInterface[] nics;
			try { nics = NetworkInterface.GetAllNetworkInterfaces(); }
			catch (NetworkInformationException) { nics = new NetworkInterface[0]; }
			// Windows lists many adapters that are down or are virtual filter layers with no address; only those that are up and
			// have an address are useful (plus any already chosen, so they can be unchosen).
			foreach (NetworkInterface nic in nics.Where(n => n.NetworkInterfaceType != NetworkInterfaceType.Loopback).OrderBy(n => n.Name))
			{
				bool chosen = current.Any(c => c.Equals(WebListenerManager.NicPrefix + nic.Id, StringComparison.OrdinalIgnoreCase));
				string addresses = string.Join(", ", WebListenerManager.GetListenableAddresses(nic));
				if (!chosen && (nic.OperationalStatus != OperationalStatus.Up || addresses.Length == 0))
					continue;
				string text = nic.Name + " (" + nic.Description + ")" + (addresses.Length > 0 ? ": " + addresses : "") + (nic.OperationalStatus == OperationalStatus.Up ? "" : " [" + nic.OperationalStatus + "]");
				add(WebListenerManager.NicPrefix + nic.Id, text);
			}

			// Keep saved entries that are not listed above (an IP address, or an adapter that is not present) so they are not lost.
			foreach (string c in current)
				if (!entries.Any(e => e.Equals(c, StringComparison.OrdinalIgnoreCase)))
					add(c, c.StartsWith(WebListenerManager.NicPrefix, StringComparison.OrdinalIgnoreCase) ? "Network adapter that is not present (" + c + ")" : "Address " + c);
		}

		private void btnOk_Click(object sender, EventArgs e)
		{
			List<string> selected = list.CheckedIndices.Cast<int>().Select(i => entries[i]).ToList();
			if (selected.Count == 0)
			{
				MessageBox.Show(this, "Choose at least one.  \"This computer only\" is the safest choice.", Text, MessageBoxButtons.OK, MessageBoxIcon.Information);
				return;
			}
			SelectedEntries = selected;
			DialogResult = DialogResult.OK;
		}

		/// <summary>
		/// Describes interface entries in a few words, for the main window.
		/// </summary>
		public static string Describe(IEnumerable<string> entriesToDescribe)
		{
			List<string> e = WebListenerManager.Normalize(entriesToDescribe);
			if (e.Contains(WebListenerManager.AnyInterface))
				return "All network interfaces";
			if (e.Count == 1 && e[0] == WebListenerManager.Loopback)
				return "This computer only";
			int others = e.Count(x => x != WebListenerManager.Loopback);
			return (e.Contains(WebListenerManager.Loopback) ? "This computer and " : "") + others + " network " + (others == 1 ? "interface" : "interfaces");
		}
	}
}
