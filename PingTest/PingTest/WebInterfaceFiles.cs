using BPUtil;
using BPUtil.SimpleHttp;
using System;
using System.Collections.Generic;
using System.IO;
using System.Reflection;
using System.Security.Cryptography;
using System.Threading;
using System.Threading.Tasks;

namespace PingTracer
{
	/// <summary>
	/// <para>Serves the web interface's static files, which the build embeds in PingTracer.exe as resources named "www/&lt;path&gt;"
	/// (see PingTracer.csproj), so that PingTracer needs no files beside it.</para>
	/// <para>For web development, set the environment variable PINGTRACER_WWW to a folder (such as pingtracer-web/dist) and the
	/// files are served from that folder instead, so a rebuilt web interface can be tried without rebuilding PingTracer.</para>
	/// </summary>
	public static class WebInterfaceFiles
	{
		private const string ResourcePrefix = "www/";

		private class EmbeddedFile
		{
			public byte[] Data;
			public string ContentType;
			public string ETag;
			public bool Immutable;
		}

		private static readonly Lazy<Dictionary<string, EmbeddedFile>> files = new Lazy<Dictionary<string, EmbeddedFile>>(LoadEmbeddedFiles);

		/// <summary>
		/// The folder set by the PINGTRACER_WWW environment variable (with a trailing '/'), or null.
		/// </summary>
		private static readonly string diskOverride = GetDiskOverride();

		private static string GetDiskOverride()
		{
			string dir = Environment.GetEnvironmentVariable("PINGTRACER_WWW");
			if (string.IsNullOrWhiteSpace(dir) || !Directory.Exists(dir))
				return null;
			return Path.GetFullPath(dir).Replace('\\', '/').TrimEnd('/') + '/';
		}

		/// <summary>
		/// The relative paths of the embedded files.
		/// </summary>
		public static IEnumerable<string> EmbeddedPaths => files.Value.Keys;

		private static Dictionary<string, EmbeddedFile> LoadEmbeddedFiles()
		{
			Dictionary<string, EmbeddedFile> result = new Dictionary<string, EmbeddedFile>(StringComparer.OrdinalIgnoreCase);
			Assembly asm = typeof(WebInterfaceFiles).Assembly;
			foreach (string name in asm.GetManifestResourceNames())
			{
				string path = name.Replace('\\', '/');
				if (!path.StartsWith(ResourcePrefix, StringComparison.Ordinal))
					continue;
				path = path.Substring(ResourcePrefix.Length);
				using (Stream s = asm.GetManifestResourceStream(name))
				using (MemoryStream ms = new MemoryStream())
				{
					s.CopyTo(ms);
					byte[] data = ms.ToArray();
					result[path] = new EmbeddedFile
					{
						Data = data,
						ContentType = Mime.GetMimeType(Path.GetExtension(path)),
						ETag = "\"" + Convert.ToHexString(SHA256.HashData(data), 0, 16) + "\"",
						// Vite puts a content hash in the names of the files in "assets", so they never change.
						Immutable = path.StartsWith("assets/", StringComparison.OrdinalIgnoreCase),
					};
				}
			}
			return result;
		}

		/// <summary>
		/// Responds with the requested file, index.html for the root, or 404 Not Found.
		/// </summary>
		public static async Task ServeAsync(HttpProcessor p, CancellationToken cancellationToken)
		{
			string page = p.Request.Page ?? "";
			if (page == "")
				page = "index.html";

			if (diskOverride != null)
			{
				FileInfo fi = new FileInfo(diskOverride + page);
				string target = fi.FullName.Replace('\\', '/');
				if (!target.StartsWith(diskOverride, StringComparison.OrdinalIgnoreCase))
				{
					p.Response.Simple("400 Bad Request");
					return;
				}
				await p.Response.StaticFileAsync(fi, cancellationToken: cancellationToken).ConfigureAwait(false);
				return;
			}

			if (!files.Value.TryGetValue(page, out EmbeddedFile file))
			{
				p.Response.Simple("404 Not Found");
				return;
			}
			if (p.Request.Headers.Get("If-None-Match") == file.ETag)
			{
				p.Response.Reset("304 Not Modified");
			}
			else
			{
				p.Response.FullResponseBytes(file.Data, file.ContentType);
				if (file.Data.Length > 200 && HttpCompressionHelper.FileTypeShouldBeCompressed(Path.GetExtension(page)))
					p.Response.CompressResponseIfCompatible();
			}
			p.Response.Headers["ETag"] = file.ETag;
			// index.html names the current assets, so it must be revalidated; the assets themselves never change.
			p.Response.Headers["Cache-Control"] = file.Immutable ? "max-age=31536000, public, immutable" : "no-cache";
		}
	}
}
