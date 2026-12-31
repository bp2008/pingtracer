//! Embeds the browser interface (the files web-build makes in `web-dist`) in the executable, for the web server to serve.
//! Writes `web_files.rs` into Cargo's output folder: a table of each file's path, its contents compressed with Brotli and
//! its ETag, and the build's id.
//!
//! Without `web-dist` (the browser interface not built), the table is empty and browsers get a page that says so; the window
//! does not need these files.  On Windows, also embeds the icon and the manifest in the executable.

use std::path::{Path, PathBuf};

fn main() {
	println!("cargo:rerun-if-changed=build.rs");
	if std::env::var("CARGO_CFG_TARGET_ARCH").as_deref() == Ok("wasm32") {
		// The browser interface itself embeds nothing.
		return;
	}
	let out = PathBuf::from(std::env::var_os("OUT_DIR").expect("OUT_DIR"));
	embed_web_files(&out);
	if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
		windows_resources(&out);
	}
}

fn embed_web_files(out: &Path) {
	let dist = Path::new("web-dist");
	println!("cargo:rerun-if-changed=web-dist");
	let mut files = Vec::new();
	let build = std::fs::read_to_string(dist.join("build-id.txt")).unwrap_or_default();
	if build.is_empty() {
		println!("cargo:warning=The browser interface is not embedded: run `cargo run -p web-build --profile tool` in app/ first (the build scripts do).");
	} else {
		let compressed = dist.join("br");
		collect(&compressed, &compressed, &mut files);
		files.sort();
	}
	let mut code = String::from("pub static WEB_FILES: &[EmbeddedFile] = &[\n");
	for (rel, full) in &files {
		println!("cargo:rerun-if-changed={}", full.display());
		let data = std::fs::read(full).expect("reading a file of the browser interface");
		// FNV-1a: an ETag only needs to change when the content does.
		let hash = data.iter().fold(0xcbf29ce484222325u64, |h, b| (h ^ *b as u64).wrapping_mul(0x100000001b3));
		let path = rel.strip_suffix(".br").expect("a .br file");
		let full = std::path::absolute(full).expect("an absolute path");
		code.push_str(&format!("\tEmbeddedFile {{ path: {path:?}, brotli: include_bytes!({:?}), etag: \"W/\\\"{hash:016x}\\\"\" }},\n", full.display().to_string()));
	}
	code.push_str(&format!("];\npub static WEB_BUILD: &str = {:?};\n", build.trim()));
	std::fs::write(out.join("web_files.rs"), code).expect("writing web_files.rs");
}

fn collect(root: &Path, dir: &Path, files: &mut Vec<(String, PathBuf)>) {
	let Ok(entries) = std::fs::read_dir(dir) else { return };
	for e in entries.flatten() {
		let p = e.path();
		if p.is_dir() {
			collect(root, &p, files);
		} else {
			let rel = p.strip_prefix(root).unwrap().to_string_lossy().replace('\\', "/");
			files.push((rel, p));
		}
	}
}

/// The icon (shown by Explorer and the taskbar) and a manifest (per-monitor DPI awareness, Windows 10 and 11 behavior, and
/// the common controls 6 for message boxes), compiled with the Windows SDK's resource compiler when it can be found.
fn windows_resources(out: &Path) {
	println!("cargo:rerun-if-changed=icons/icon.ico");
	let Some(rc_exe) = find_rc() else {
		println!("cargo:warning=rc.exe (Windows SDK) not found: the executable has no icon.");
		return;
	};
	let icon = std::fs::canonicalize("icons/icon.ico").expect("icons/icon.ico");
	let manifest = out.join("app.manifest");
	std::fs::write(&manifest, MANIFEST).expect("writing the manifest");
	let rc = out.join("app.rc");
	let esc = |p: &Path| p.display().to_string().trim_start_matches(r"\\?\").replace('\\', "\\\\");
	std::fs::write(&rc, format!("1 ICON \"{}\"\n1 24 \"{}\"\n", esc(&icon), esc(&manifest))).expect("writing app.rc");
	let res = out.join("app.res");
	let ok = std::process::Command::new(&rc_exe).arg("/nologo").arg("/fo").arg(&res).arg(&rc).status().map(|s| s.success()).unwrap_or(false);
	if !ok {
		println!("cargo:warning=rc.exe failed: the executable has no icon.");
		return;
	}
	// A .res file is a COFF object to the MSVC linker.
	println!("cargo:rustc-link-arg-bins={}", res.display());
}

fn find_rc() -> Option<PathBuf> {
	let roots = [r"C:\Program Files (x86)\Windows Kits\10\bin", r"C:\Program Files\Windows Kits\10\bin"];
	let arch = if std::env::var("CARGO_CFG_TARGET_ARCH").as_deref() == Ok("aarch64") { "arm64" } else { "x64" };
	for root in roots {
		let Ok(entries) = std::fs::read_dir(root) else { continue };
		let mut versions: Vec<PathBuf> = entries.flatten().map(|e| e.path()).filter(|p| p.join(arch).join("rc.exe").is_file()).collect();
		versions.sort();
		if let Some(v) = versions.pop() {
			return Some(v.join(arch).join("rc.exe"));
		}
	}
	None
}

const MANIFEST: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
  <dependency>
    <dependentAssembly>
      <assemblyIdentity type="win32" name="Microsoft.Windows.Common-Controls" version="6.0.0.0" processorArchitecture="*" publicKeyToken="6595b64144ccf1df" language="*"/>
    </dependentAssembly>
  </dependency>
  <compatibility xmlns="urn:schemas-microsoft-com:compatibility.v1">
    <application>
      <supportedOS Id="{8e0f7a12-bfb3-4fe8-b9a5-48fd50a15a9a}"/>
    </application>
  </compatibility>
  <application xmlns="urn:schemas-microsoft-com:asm.v3">
    <windowsSettings>
      <dpiAware xmlns="http://schemas.microsoft.com/SMI/2005/WindowsSettings">true/pm</dpiAware>
      <dpiAwareness xmlns="http://schemas.microsoft.com/SMI/2016/WindowsSettings">PerMonitorV2</dpiAwareness>
      <activeCodePage xmlns="http://schemas.microsoft.com/SMI/2019/WindowsSettings">UTF-8</activeCodePage>
    </windowsSettings>
  </application>
</assembly>
"#;
