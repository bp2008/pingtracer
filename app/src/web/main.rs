//! The browser interface: PingTracer's window (gui/), compiled to WebAssembly and drawn on a canvas with WebGL.  It uses
//! the hub through the web server's WebSocket, with the same messages as the program's own window.
//!
//! This is a second program of the same package: the modules it shares with PingTracer are the same files, and host.rs and
//! logger.rs here take the place of the program's.  It is built by web-build (see there), which also makes index.html.

#[path = "../clock.rs"]
#[allow(dead_code)]
mod clock;
#[path = "../gui/mod.rs"]
mod gui;
mod host;
mod logger;
#[path = "../shared.rs"]
#[allow(dead_code)]
mod shared;
#[path = "../window_args.rs"]
#[allow(dead_code)]
mod window_args;

use wasm_bindgen::prelude::*;

fn main() {
	let _ = eframe::WebLogger::init(log::LevelFilter::Warn);
	let runner = eframe::WebRunner::new();
	// After a panic nothing works anymore: say so on the page (eframe's own handler, called first, logs the details).
	let log_panic = std::panic::take_hook();
	std::panic::set_hook(Box::new(move |info| {
		log_panic(info);
		show_message(&format!("PingTracer's page stopped because of an error. Reload it to continue.\n\n{info}"));
	}));
	wasm_bindgen_futures::spawn_local(async move {
		let document = web_sys::window().and_then(|w| w.document()).expect("a document");
		let canvas = document.get_element_by_id("canvas").and_then(|c| c.dyn_into::<web_sys::HtmlCanvasElement>().ok()).expect("the canvas");
		let created = runner.start(canvas, eframe::WebOptions::default(), Box::new(|cc| Ok(Box::new(gui::App::for_page(cc, host::Host::new())))));
		match created.await {
			Ok(()) => {
				if let Some(e) = document.get_element_by_id("message") {
					e.remove();
				}
			}
			Err(e) => show_message(&format!("PingTracer's page needs WebGL, which this browser does not have or has turned off.\n\n{e:?}")),
		}
	});
}

/// Shows text over the page, with a button to reload it.
fn show_message(text: &str) {
	let _ = js_sys::Function::new_with_args("text", "window.showMessage(text, true)").call1(&JsValue::NULL, &text.into());
}

/// Loads the page again if the PingTracer it is now connected to serves another build of it (it was updated while the page
/// was open): their messages may differ.  Only once for a build, in case something between them keeps the old page.
fn reload_if_outdated(hello: &str) {
	let Ok(hello) = serde_json::from_str::<serde_json::Value>(hello) else { return };
	let Some(served) = hello.get("webBuild").and_then(|b| b.as_str()) else { return };
	let Some(window) = web_sys::window() else { return };
	let own = window.document().and_then(|d| d.query_selector("meta[name=build]").ok().flatten()).and_then(|m| m.get_attribute("content"));
	if own.is_none_or(|own| own == served) {
		return;
	}
	const KEY: &str = "pingtracer.reloadedFor";
	let Some(session) = window.session_storage().ok().flatten() else { return };
	if session.get_item(KEY).ok().flatten().as_deref() != Some(served) && session.set_item(KEY, served).is_ok() {
		logger::info("PingTracer was updated: loading the page again.");
		let _ = window.location().reload();
	}
}
