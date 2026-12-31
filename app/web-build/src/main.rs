//! Builds the browser interface (src/web/main.rs) into `web-dist`, for build.rs to embed in PingTracer.  In app/:
//!
//! ```text
//! cargo run -p web-build --profile tool
//! ```
//!
//! With `-- --quick` at the end, it compiles several times faster, for testing.
//!
//! - `web-dist/www`: the files as browsers get them.  PINGTRACER_WWW can point here to try them without rebuilding
//!   PingTracer.
//! - `web-dist/br`: the same files compressed with Brotli.
//! - `web-dist/build-id.txt`: identifies this build (see `reload_if_outdated` in src/web/main.rs).
//!
//! Nothing in `web-dist` is touched when nothing changed, so that PingTracer is not compiled again either.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

const TARGET: &str = "wasm32-unknown-unknown";
const NAME: &str = "pingtracer-web";

fn main() {
	if let Err(e) = build() {
		eprintln!("The browser interface could not be built: {e}");
		std::process::exit(1);
	}
}

fn build() -> Result<()> {
	let profile = match std::env::args().nth(1).as_deref() {
		None => "web",
		Some("--quick") => "web-quick",
		Some(a) => return Err(format!("unknown argument {a}").into()),
	};
	let app = Path::new(env!("CARGO_MANIFEST_DIR")).parent().ok_or("no parent folder")?;
	let cargo = std::env::var_os("CARGO").unwrap_or("cargo".into());
	let ok = Command::new(cargo).current_dir(app).args(["build", "--bin", NAME, "--features", "web", "--target", TARGET, "--profile", profile]).status()?.success();
	if !ok {
		return Err(format!("cargo failed (is the target installed? rustup target add {TARGET})").into());
	}
	let target = std::env::var_os("CARGO_TARGET_DIR").map(PathBuf::from).unwrap_or_else(|| app.join("target"));
	let wasm = target.join(TARGET).join(profile).join(format!("{NAME}.wasm"));
	let index = std::fs::read_to_string(app.join("src/web/index.html"))?;
	let icon = std::fs::read(app.join("icons/favicon.ico"))?;

	let dist = app.join("web-dist");
	let id_file = dist.join("build-id.txt");
	// This program's own code counts too: it decides what comes out.
	let id = hash(&[&std::fs::read(&wasm)?, index.as_bytes(), &icon, include_bytes!("main.rs")]);
	if std::fs::read_to_string(&id_file).is_ok_and(|old| old == id) {
		println!("The browser interface is up to date.");
		return Ok(());
	}

	let bindgen_out = target.join("web-bindgen");
	remove(&bindgen_out)?;
	wasm_bindgen_cli_support::Bindgen::new()
		.input_path(&wasm)
		.web(true)?
		.typescript(false)
		.remove_name_section(true)
		.remove_producers_section(true)
		.generate(&bindgen_out)?;
	if bindgen_out.join("snippets").exists() {
		return Err("a crate brings JavaScript files of its own (snippets), which are not copied yet".into());
	}
	let js = std::fs::read(bindgen_out.join(format!("{NAME}.js")))?;
	let wasm = std::fs::read(bindgen_out.join(format!("{NAME}_bg.wasm")))?;
	// A hash of the content in the names: browsers keep these files for good (see web_server.rs).
	let js_name = format!("assets/pingtracer-{}.js", hash(&[&js]));
	let wasm_name = format!("assets/pingtracer-{}.wasm", hash(&[&wasm]));
	let index = index.replace("{js}", &js_name).replace("{wasm}", &wasm_name).replace("{build}", &id);
	let files: [(&str, &[u8]); 4] = [("index.html", index.as_bytes()), ("favicon.ico", &icon), (&js_name, &js), (&wasm_name, &wasm)];

	// The id last, so that a build that did not finish is not taken for one that did.
	remove(&id_file)?;
	for folder in ["www", "br"] {
		remove(&dist.join(folder))?;
	}
	let mut total = 0;
	for (name, data) in files {
		let mut compressed = Vec::new();
		brotli::CompressorWriter::new(&mut compressed, 1 << 16, 11, 24).write_all(data)?;
		println!("{name}: {} KB, {} KB compressed", data.len().div_ceil(1024), compressed.len().div_ceil(1024));
		total += compressed.len();
		write(&dist.join("www").join(name), data)?;
		write(&dist.join("br").join(format!("{name}.br")), &compressed)?;
	}
	println!("The browser interface: {} KB compressed.", total.div_ceil(1024));
	write(&id_file, id.as_bytes())
}

fn write(path: &Path, data: &[u8]) -> Result<()> {
	std::fs::create_dir_all(path.parent().ok_or("no folder")?)?;
	Ok(std::fs::write(path, data)?)
}

/// Removes a file or folder this program made, if it is there.
fn remove(path: &Path) -> Result<()> {
	if path.is_dir() {
		std::fs::remove_dir_all(path)?;
	} else if path.exists() {
		std::fs::remove_file(path)?;
	}
	Ok(())
}

/// FNV-1a, 64 bits: enough to tell builds apart.
fn hash(parts: &[&[u8]]) -> String {
	let h = parts.iter().flat_map(|p| p.iter()).fold(0xcbf29ce484222325u64, |h, b| (h ^ *b as u64).wrapping_mul(0x100000001b3));
	format!("{h:016x}")
}
