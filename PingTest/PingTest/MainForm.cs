using System;
using System.Diagnostics;
using System.Drawing;
using System.Runtime.InteropServices;
using System.Windows.Forms;

namespace PingTracer
{
	/// <summary>
	/// PingTracer's only window.  Monitoring and graphs live in the web interface; this window shows its address, and closing
	/// it exits PingTracer.
	/// </summary>
	public class MainForm : Form
	{
		private readonly TextBox txtUrl;
		private readonly Button btnCopy;
		private readonly Button btnOpen;
		private readonly Timer copiedTimer = new Timer { Interval = 1500 };

		/// <summary>The web interface's address.</summary>
		public static string WebInterfaceUrl => "http://localhost:" + Program.WebPort + "/";

		public MainForm()
		{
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
				RowCount = 2,
				Dock = DockStyle.Fill,
			};
			layout.ColumnStyles.Add(new ColumnStyle(SizeType.AutoSize));
			layout.ColumnStyles.Add(new ColumnStyle(SizeType.AutoSize));
			layout.ColumnStyles.Add(new ColumnStyle(SizeType.AutoSize));

			Label lblInfo = new Label
			{
				Text = "PingTracer is running.  Use the web interface to monitor hosts and view graphs:",
				AutoSize = true,
				Margin = new Padding(3, 0, 3, 8),
			};
			layout.Controls.Add(lblInfo, 0, 0);
			layout.SetColumnSpan(lblInfo, 3);

			txtUrl = new TextBox
			{
				Text = WebInterfaceUrl,
				ReadOnly = true,
				Width = 260,
				Anchor = AnchorStyles.Left | AnchorStyles.Right,
			};
			txtUrl.GotFocus += (s, e) => BeginInvoke((Action)txtUrl.SelectAll);
			layout.Controls.Add(txtUrl, 0, 1);

			btnCopy = new Button { Text = "Copy to Clipboard", AutoSize = true, Anchor = AnchorStyles.Left };
			btnCopy.Click += btnCopy_Click;
			layout.Controls.Add(btnCopy, 1, 1);

			btnOpen = new Button { Text = "Open in Browser", AutoSize = true, Anchor = AnchorStyles.Left };
			btnOpen.Click += btnOpen_Click;
			layout.Controls.Add(btnOpen, 2, 1);

			Controls.Add(layout);
			AcceptButton = btnOpen;
			ActiveControl = btnOpen;

			copiedTimer.Tick += (s, e) =>
			{
				copiedTimer.Stop();
				btnCopy.Text = "Copy to Clipboard";
			};
		}

		private void btnCopy_Click(object sender, EventArgs e)
		{
			try
			{
				Clipboard.SetText(WebInterfaceUrl);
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
			try
			{
				Process.Start(new ProcessStartInfo(WebInterfaceUrl) { UseShellExecute = true });
			}
			catch (Exception ex)
			{
				MessageBox.Show(this, ex.Message, "Unable to open the web interface");
			}
		}

		protected override void Dispose(bool disposing)
		{
			if (disposing)
				copiedTimer.Dispose();
			base.Dispose(disposing);
		}
	}
}
