using System;
using System.Collections.Generic;
using System.Runtime.InteropServices;
using System.Windows.Forms;

namespace PingTracer
{
	static class Program
	{
		[DllImport("kernel32.dll")]
		private static extern IntPtr GetCurrentProcess();
		[DllImport("kernel32.dll")]
		private static extern bool TerminateProcess(IntPtr hProcess, uint uExitCode);

		/// <summary>
		/// The main entry point for the application.
		/// </summary>
		[STAThread]
		static void Main(string[] args)
		{
			Application.EnableVisualStyles();
			Application.SetCompatibleTextRenderingDefault(false);
			Application.Run(new MainForm(args));

			// End the process now instead of letting the runtime shut down normally.  On .NET Framework, a normal shutdown
			// runs the finalizers of the unmanaged resources held by any Ping that is still awaiting a reply:
			//  - The reply buffer is freed, but Windows still writes the reply into it when the ping completes or times out.
			//    If that happens before the process is gone, it corrupts the heap and the process crashes (0xC0000374 / 0xC0000005).
			//  - Closing the ICMP handle blocks until the outstanding pings complete, so the runtime stalls for about 2 seconds
			//    before giving up, and can occasionally hang.
			// Pings cannot be cancelled, so the only alternatives are waiting up to the ping timeout or skipping the finalizers.
			// Every window is closed and all files have been written by this point, so nothing is lost by ending here.
			TerminateProcess(GetCurrentProcess(), 0);
		}
	}
}
