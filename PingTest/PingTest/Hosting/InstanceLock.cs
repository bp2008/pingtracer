using System;
using System.IO;
using System.Threading;

namespace PingTracer.Hosting
{
	/// <summary>
	/// <para>Ensures that only one PingTracer process at a time runs from a data folder, so that two processes never run the same
	/// configurations or write the same files.  Processes using different data folders (for example a portable copy with its own
	/// settings.cfg) do not conflict.</para>
	/// <para>The lock is <see cref="LockFileName"/> in the data folder, held open without sharing.  The operating system closes
	/// (and deletes) it when the process ends, even if it crashes, and it works the same for the background service, which runs
	/// as a different user.</para>
	/// </summary>
	public static class InstanceLock
	{
		/// <summary>Name of the lock file in the data folder.</summary>
		public const string LockFileName = "PingTracer.lock";

		private static FileStream lockFile;
		private static readonly object myLock = new object();

		/// <summary>True if this process holds the lock.</summary>
		public static bool IsHeld { get { lock (myLock) return lockFile != null; } }

		/// <summary>
		/// Tries to take the lock for the data folder, retrying until <paramref name="wait"/> elapses or the token is cancelled.
		/// Returns true if this process now holds it.
		/// </summary>
		/// <param name="dataFolder">The data folder.</param>
		/// <param name="wait">How long to keep trying.  <see cref="Timeout.InfiniteTimeSpan"/> to wait until cancelled.</param>
		/// <param name="cancellationToken">Cancels waiting.</param>
		public static bool TryAcquire(string dataFolder, TimeSpan wait, CancellationToken cancellationToken = default)
		{
			DateTime giveUpAt = wait == Timeout.InfiniteTimeSpan ? DateTime.MaxValue : DateTime.UtcNow + wait;
			string path = Path.Combine(dataFolder, LockFileName);
			while (true)
			{
				lock (myLock)
				{
					if (lockFile != null)
						return true;
					try
					{
						Directory.CreateDirectory(dataFolder);
						lockFile = new FileStream(path, FileMode.OpenOrCreate, FileAccess.ReadWrite, FileShare.None, 1, FileOptions.DeleteOnClose);
						return true;
					}
					catch (IOException) { } // Another process has it open.
					catch (UnauthorizedAccessException) { } // Another process has it open and is deleting it on close.
				}
				if (DateTime.UtcNow >= giveUpAt || cancellationToken.IsCancellationRequested)
					return false;
				cancellationToken.WaitHandle.WaitOne(250);
			}
		}

		/// <summary>
		/// Releases the lock, if held, so that another process (such as the background service) can run from the data folder.
		/// </summary>
		public static void Release()
		{
			lock (myLock)
			{
				lockFile?.Dispose();
				lockFile = null;
			}
		}
	}
}
