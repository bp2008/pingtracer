using BPUtil;
using BPUtil.SimpleHttp;
using System;
using System.Collections.Generic;
using System.Linq;
using System.Net;
using System.Net.NetworkInformation;
using System.Net.Sockets;
using System.Threading;

namespace PingTracer.Services
{
	/// <summary>
	/// <para>Decides which sockets the web interface listens on (from <see cref="Settings.webPort"/> and
	/// <see cref="Settings.webListenInterfaces"/>), applies them to the <see cref="WebServer"/>, and reports whether they are
	/// listening.</para>
	/// <para>Port 0 asks the operating system for a free port.  Only one socket is bound to port 0; once it has its port, that
	/// port is saved in the settings and the other addresses are bound to it too.  0 is never saved.</para>
	/// </summary>
	public class WebListenerManager
	{
		/// <summary>Interface entry meaning 127.0.0.1 and ::1: only this computer can connect.</summary>
		public const string Loopback = "loopback";
		/// <summary>Interface entry meaning every address of every network interface.</summary>
		public const string AnyInterface = "any";
		/// <summary>Prefix of an interface entry naming a network adapter by its <see cref="NetworkInterface.Id"/>.</summary>
		public const string NicPrefix = "nic:";

		private readonly WebServer server;
		private readonly Settings settings;
		private readonly object myLock = new object();
		/// <summary>The port being applied; 0 until the operating system assigns one.</summary>
		private int port;
		private List<string> interfaces;
		private readonly Action networkChangeDebounced;

		/// <summary>Raised (on a background thread) when the port changes, including when port 0 is assigned a port.</summary>
		public event EventHandler PortChanged = delegate { };

		/// <summary>
		/// Constructs the manager and starts listening.
		/// </summary>
		/// <param name="server">The web server.</param>
		/// <param name="settings">Settings providing the port and interfaces.  They are saved when either changes.</param>
		/// <param name="portOverride">If not null, the port to use instead of the saved one.  It is not saved, except that port 0 is replaced by the port the operating system assigns, which is saved.</param>
		public WebListenerManager(WebServer server, Settings settings, int? portOverride = null)
		{
			this.server = server;
			this.settings = settings;
			port = portOverride ?? settings.webPort;
			if (port < 0 || port > 65535)
				port = 8010;
			interfaces = Normalize(settings.webListenInterfaces);
			server.SocketBound += Server_SocketBound;
			networkChangeDebounced = Debounce.Create(() => { lock (myLock) UpdateBindings(); }, 2000, ex => Logger.Debug(ex, "Unable to update the web interface's bindings."));
			NetworkChange.NetworkAddressChanged += NetworkChange_NetworkAddressChanged;
			lock (myLock)
				UpdateBindings();
		}

		/// <summary>The port that the web interface listens on, or 0 while waiting for the operating system to assign one.</summary>
		public int Port { get { lock (myLock) return port; } }

		/// <summary>The interface entries in use (see <see cref="Settings.webListenInterfaces"/>).  Never empty.</summary>
		public string[] Interfaces { get { lock (myLock) return interfaces.ToArray(); } }

		/// <summary>
		/// Changes the port and/or interfaces, saves them in the settings (except port 0, which is saved once a port is assigned),
		/// and rebinds.
		/// </summary>
		/// <param name="newPort">Port number 0-65535.  0 asks the operating system for a free port.</param>
		/// <param name="newInterfaces">Interface entries, or null to keep the current ones.</param>
		public void Apply(int newPort, IEnumerable<string> newInterfaces = null)
		{
			if (newPort < 0 || newPort > 65535)
				throw new ArgumentOutOfRangeException(nameof(newPort), "The port number must be between 0 and 65535.");
			lock (myLock)
			{
				port = newPort;
				if (newInterfaces != null)
					interfaces = Normalize(newInterfaces);
				if (port != 0)
					settings.webPort = port;
				// The default (loopback only) is saved as an empty list.
				settings.webListenInterfaces = interfaces.SequenceEqual(new[] { Loopback }) ? new List<string>() : interfaces.ToList();
				settings.Save();
				UpdateBindings();
			}
			PortChanged(this, EventArgs.Empty);
		}

		/// <summary>
		/// Stops listening for network changes.  Call when the web server stops.
		/// </summary>
		public void Shutdown()
		{
			NetworkChange.NetworkAddressChanged -= NetworkChange_NetworkAddressChanged;
			server.SocketBound -= Server_SocketBound;
		}

		/// <summary>
		/// Gets the address that a browser on this computer should use to open the web interface, or null if it is not listening
		/// on any address that this computer can use (or the port is not assigned yet).
		/// </summary>
		public string GetLocalUrl()
		{
			int p = Port;
			if (p == 0)
				return null;
			HttpServerBase.Binding[] bindings = server.GetBindings();
			if (bindings.Length == 0)
				return null;
			// "localhost" works for loopback and wildcard listeners.  Otherwise use the first specific address.
			if (bindings.Any(b => IPAddress.IsLoopback(b.Endpoint.Address) || b.Endpoint.Address.Equals(IPAddress.Any) || b.Endpoint.Address.Equals(IPAddress.IPv6Any)))
				return "http://localhost:" + p + "/";
			IPAddress a = bindings.Select(b => b.Endpoint.Address).OrderBy(x => x.AddressFamily == AddressFamily.InterNetwork ? 0 : 1).First();
			return "http://" + (a.AddressFamily == AddressFamily.InterNetworkV6 ? "[" + a + "]" : a.ToString()) + ":" + p + "/";
		}

		/// <summary>
		/// Gets the address that a browser on this computer should use to open a web interface listening on the given port and
		/// interfaces (for example another process's, from its settings file), or null if there is none.
		/// </summary>
		public static string GetLocalUrl(int port, IEnumerable<string> interfaceEntries)
		{
			if (port <= 0 || port > 65535)
				return null;
			List<string> entries = Normalize(interfaceEntries);
			if (entries.Contains(Loopback) || entries.Contains(AnyInterface))
				return "http://localhost:" + port + "/";
			IPAddress a = ResolveAddresses(entries).FirstOrDefault();
			if (a == null)
				return null;
			return "http://" + (a.AddressFamily == AddressFamily.InterNetworkV6 ? "[" + a + "]" : a.ToString()) + ":" + port + "/";
		}

		/// <summary>
		/// Gets the status of each socket.
		/// </summary>
		public ListenerStatus[] GetStatus()
		{
			return server.GetListeners().Select(l => new ListenerStatus(l.Binding.Endpoint, l.IsListening, l.BindError)).ToArray();
		}

		private void Server_SocketBound(object sender, string e)
		{
			if (!(sender is HttpServerBase.ListenerData listener))
				return;
			bool assigned = false;
			lock (myLock)
			{
				int boundPort = listener.Binding.Endpoint.Port;
				if (port == 0 && boundPort != 0)
				{
					port = boundPort;
					settings.webPort = port;
					settings.Save();
					// Bind the remaining addresses to the assigned port.
					UpdateBindings();
					assigned = true;
				}
			}
			if (assigned)
			{
				Logger.Info("The web interface was assigned port " + listener.Binding.Endpoint.Port + ".");
				PortChanged(this, EventArgs.Empty);
			}
		}

		private void NetworkChange_NetworkAddressChanged(object sender, EventArgs e)
		{
			// Adapter addresses only matter when listening on a named adapter.
			bool hasNic;
			lock (myLock)
				hasNic = interfaces.Any(i => i.StartsWith(NicPrefix, StringComparison.OrdinalIgnoreCase));
			if (hasNic)
				networkChangeDebounced();
		}

		/// <summary>Must be called while holding <see cref="myLock"/>.</summary>
		private void UpdateBindings()
		{
			List<IPAddress> addresses = ResolveAddresses(interfaces);
			List<HttpServerBase.Binding> bindings = new List<HttpServerBase.Binding>();
			if (port == 0)
			{
				// One socket finds a free port; the others follow once it has one (see Server_SocketBound).
				if (addresses.Count > 0)
					bindings.Add(new HttpServerBase.Binding(AllowedConnectionTypes.httpAndHttps, new IPEndPoint(addresses[0], 0)));
			}
			else
			{
				foreach (IPAddress a in addresses)
					bindings.Add(new HttpServerBase.Binding(AllowedConnectionTypes.httpAndHttps, new IPEndPoint(a, port)));
			}
			server.SetBindings(bindings.ToArray());
		}

		/// <summary>
		/// Trims and de-duplicates interface entries, and returns [<see cref="Loopback"/>] if there are none.
		/// </summary>
		public static List<string> Normalize(IEnumerable<string> entries)
		{
			List<string> result = new List<string>();
			if (entries != null)
			{
				foreach (string raw in entries)
				{
					string e = raw?.Trim();
					if (string.IsNullOrEmpty(e))
						continue;
					if (e.IEquals(Loopback))
						e = Loopback;
					else if (e.IEquals(AnyInterface))
						e = AnyInterface;
					if (!result.Any(r => r.IEquals(e)))
						result.Add(e);
				}
			}
			if (result.Count == 0)
				result.Add(Loopback);
			return result;
		}

		/// <summary>
		/// Gets the IP addresses to listen on for the given interface entries, IPv4 first.  If <see cref="AnyInterface"/> is among
		/// them, only the wildcard addresses are returned (they include every other address).  Entries that do not resolve (an
		/// adapter that is absent or has no address, or text that is not an address) are skipped.
		/// </summary>
		/// <param name="entries">Interface entries (see <see cref="Settings.webListenInterfaces"/>).</param>
		/// <param name="nics">The network interfaces to look up "nic:" entries in.  Null to use this computer's.</param>
		public static List<IPAddress> ResolveAddresses(IEnumerable<string> entries, IEnumerable<NetworkInterface> nics = null)
		{
			List<string> list = Normalize(entries);
			List<IPAddress> result = new List<IPAddress>();
			void add(IPAddress a)
			{
				if (a.AddressFamily == AddressFamily.InterNetwork && !Socket.OSSupportsIPv4)
					return;
				if (a.AddressFamily == AddressFamily.InterNetworkV6 && !Socket.OSSupportsIPv6)
					return;
				if (!result.Contains(a))
					result.Add(a);
			}
			if (list.Contains(AnyInterface))
			{
				add(IPAddress.Any);
				add(IPAddress.IPv6Any);
				return result;
			}
			foreach (string e in list)
			{
				if (e == Loopback)
				{
					add(IPAddress.Loopback);
					add(IPAddress.IPv6Loopback);
				}
				else if (e.StartsWith(NicPrefix, StringComparison.OrdinalIgnoreCase))
				{
					string id = e.Substring(NicPrefix.Length);
					NetworkInterface nic = null;
					try
					{
						nic = (nics ?? NetworkInterface.GetAllNetworkInterfaces()).FirstOrDefault(n => n.Id.IEquals(id));
					}
					catch (NetworkInformationException ex)
					{
						Logger.Debug(ex, "Unable to list network interfaces.");
					}
					if (nic != null)
						foreach (IPAddress a in GetListenableAddresses(nic))
							add(a);
				}
				else if (IPAddress.TryParse(e.Trim('[', ']'), out IPAddress ip))
					add(ip);
			}
			return result.OrderBy(a => a.AddressFamily == AddressFamily.InterNetwork ? 0 : 1).ToList();
		}

		/// <summary>
		/// Gets the addresses of a network adapter that can be listened on: its IPv4 addresses and its IPv6 addresses other than
		/// link-local ones (which would need a scope id that changes with the adapter).
		/// </summary>
		public static IEnumerable<IPAddress> GetListenableAddresses(NetworkInterface nic)
		{
			IPInterfaceProperties props;
			try
			{
				props = nic.GetIPProperties();
			}
			catch (NetworkInformationException)
			{
				yield break;
			}
			foreach (UnicastIPAddressInformation u in props.UnicastAddresses)
			{
				IPAddress a = u.Address;
				if (a.AddressFamily == AddressFamily.InterNetwork || (a.AddressFamily == AddressFamily.InterNetworkV6 && !a.IsIPv6LinkLocal))
					yield return a;
			}
		}
	}

	/// <summary>
	/// The status of one socket of the web interface.
	/// </summary>
	public class ListenerStatus
	{
		/// <summary>The local endpoint.  Its port is 0 while the operating system has not assigned one.</summary>
		public readonly IPEndPoint Endpoint;
		/// <summary>True if the socket is bound and accepting connections.</summary>
		public readonly bool IsListening;
		/// <summary>The reason the socket could not be bound, or null.</summary>
		public readonly Exception Error;

		public ListenerStatus(IPEndPoint endpoint, bool isListening, Exception error)
		{
			Endpoint = endpoint;
			IsListening = isListening;
			Error = isListening ? null : error;
		}

		/// <summary>A short, plain-language explanation of <see cref="Error"/>, or null.</summary>
		public string ErrorDescription
		{
			get
			{
				if (Error == null)
					return null;
				if (Error is SocketException se)
				{
					if (se.SocketErrorCode == SocketError.AddressAlreadyInUse)
						return "port " + Endpoint.Port + " is in use by another program";
					if (se.SocketErrorCode == SocketError.AccessDenied)
						return "access to port " + Endpoint.Port + " was denied (Windows may reserve it; try another port)";
					if (se.SocketErrorCode == SocketError.AddressNotAvailable)
						return "the address " + Endpoint.Address + " is not assigned to this computer";
				}
				return Error.Message;
			}
		}

		/// <summary>The endpoint as text, with IPv6 addresses in brackets.</summary>
		public string EndpointText => (Endpoint.AddressFamily == AddressFamily.InterNetworkV6 ? "[" + Endpoint.Address + "]" : Endpoint.Address.ToString()) + ":" + Endpoint.Port;
	}
}
