using System;
using System.Collections.Concurrent;
using System.Collections.Generic;
using System.Linq;
using System.Net.NetworkInformation;
using System.Text;

namespace PingTracer
{
	public static class PingInstancePool
	{
		static ConcurrentQueue<Ping> pool = new ConcurrentQueue<Ping>();
		public static Ping Get()
		{
			Ping pinger;
			if (!pool.TryDequeue(out pinger))
				pinger = new Ping();
			return pinger;
		}
		/// <summary>
		/// The most idle instances kept for reuse.  During an outage with a long timeout thousands of pings can be waiting at once; without a limit every one of their instances, and its operating system handles, would be kept for the rest of the run.
		/// </summary>
		const int maxIdle = 64;
		public static void Recycle(Ping pinger)
		{
			if (pool.Count < maxIdle)
				pool.Enqueue(pinger);
			else
				pinger.Dispose(); // Its ping has completed, so it is safe to release.
		}
	}
}
