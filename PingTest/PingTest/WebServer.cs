using BPUtil;
using BPUtil.MVC;
using BPUtil.SimpleHttp;
using BPUtil.SimpleHttp.WebSockets;
using Newtonsoft.Json;
using PingTracer.Controllers;
using PingTracer.Services;
using System;
using System.Collections.Generic;
using System.IO;
using System.Reflection;
using System.Text;
using System.Threading;
using System.Threading.Tasks;

namespace PingTracer
{
	public class WebServer : HttpServerAsync
	{
		MVCMain mvcMain;
		ViteProxy viteProxy = null;
		public static string projectDirPath { get; private set; } = "";
		public PingWebSocketHandler PingWsHandler { get; private set; }
		public WebServer(Settings settings) : base(CreateCertificateSelector(settings))
		{
			PingWsHandler = new PingWebSocketHandler(settings);
			MVCGlobals.RemoteClientsMaySeeExceptionDetails = true;
			MvcJson.DeserializeObject = JsonConvert.DeserializeObject;
			MvcJson.SerializeObject = JsonConvert.SerializeObject;
			mvcMain = new MVCMain(Assembly.GetExecutingAssembly(), typeof(PTControllerBase).Namespace, MvcErrorHandler);
#if DEBUG
			if (System.Diagnostics.Debugger.IsAttached)
			{
				string binFolderPath = FileUtil.FindAncestorDirectory(Globals.ApplicationDirectoryBase, "bin");
				if (binFolderPath == null)
					throw new ApplicationException("Unable to locate bin folder in path: " + Globals.ApplicationDirectoryBase);
				projectDirPath = new DirectoryInfo(binFolderPath).Parent.FullName;
				string path = Path.Combine(projectDirPath, "pingtracer-web");
				viteProxy = new ViteProxy(5173, path);
			}
#endif
		}
		private static void MvcErrorHandler(RequestContext Context, Exception ex)
		{
			if (!HttpProcessor.IsOrdinaryDisconnectException(ex))
				Logger.Debug(ex, "WebServer: " + Context.OriginalRequestPath);
		}

		/// <summary>File name of the https certificate in the data folder.</summary>
		public const string CertificateFileName = "PingTracer.pfx";

		/// <summary>
		/// The https certificate is <see cref="CertificateFileName"/> in the data folder.  If the file does not exist when the first
		/// https connection arrives, a self-signed certificate is generated and saved there.  The file is checked for changes every
		/// few seconds (and reloaded daily), so the user can replace it with their own certificate and keep it renewed.
		/// </summary>
		private static ICertificateSelector CreateCertificateSelector(Settings settings)
		{
			// This is called for every https connection.  It is cheap unless the file is missing.
			return new ReloadingCertificateSelector(() =>
			{
				string path = Globals.WritableDirectoryBase + CertificateFileName;
				CertificatePfxInfo info;
				try
				{
					// Generates and saves a certificate if the file does not exist; returns the generated certificate's password.
					info = SelfSignedCertificateSelector.GetCertificatePfxInfoForReloadingCertificateSelector(path);
				}
				catch (Exception ex)
				{
					Logger.Debug(ex, "Unable to create the https certificate " + path);
					return null;
				}
				string password = settings.httpsCertificatePassword;
				return password == null ? info : new CertificatePfxInfo(path, password);
			});
		}
		public override async Task handleRequest(HttpProcessor p, string method, CancellationToken cancellationToken = default)
		{
			// Handle WebSocket upgrade requests
			if (WebSocket.IsWebSocketRequest(p) && p.Request.Page.IEquals("ws"))
			{
				await PingWsHandler.HandleConnectionAsync(p).ConfigureAwait(false);
				return;
			}

			if (!await mvcMain.ProcessRequestAsync(p, cancellationToken: cancellationToken).ConfigureAwait(false))
			{
				if (viteProxy != null)
				{
					// Handle hot module reload provided by Vite dev server.
					await viteProxy.ProxyAsync(p, cancellationToken).ConfigureAwait(false);
					return;
				}
				else
				{
					await WebInterfaceFiles.ServeAsync(p, cancellationToken).ConfigureAwait(false);
				}
			}
		}

		protected override void stopServer()
		{
		}
	}
}
