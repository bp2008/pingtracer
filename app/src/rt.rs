//! The asynchronous runtime (tokio) that runs PingTracer's background work: ping cycles, saving, the web server and the
//! local link.  The window runs on the main thread, outside of it.
//!
//! Tauri used to provide this as `tauri::async_runtime`; these functions keep its shape so the rest of the code reads the
//! same.  A few worker threads are plenty: the work is mostly waiting, and anything that blocks (reading files, resolving
//! names) goes to `spawn_blocking`, which has its own pool of threads that come and go as needed.

use std::future::Future;
use std::sync::OnceLock;

pub use tokio::task::JoinHandle;

fn runtime() -> &'static tokio::runtime::Runtime {
	static RT: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
	RT.get_or_init(|| {
		let workers = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(2).clamp(2, 4);
		tokio::runtime::Builder::new_multi_thread()
			.worker_threads(workers)
			.thread_name("PingTracer worker")
			.enable_all()
			.build()
			.expect("failed to start the asynchronous runtime")
	})
}

/// Runs a future in the background.
pub fn spawn<F>(future: F) -> JoinHandle<F::Output>
where
	F: Future + Send + 'static,
	F::Output: Send + 'static,
{
	runtime().spawn(future)
}

/// Runs a function that blocks (reads files, waits) on a thread meant for that.
pub fn spawn_blocking<F, R>(f: F) -> JoinHandle<R>
where
	F: FnOnce() -> R + Send + 'static,
	R: Send + 'static,
{
	runtime().spawn_blocking(f)
}

/// Runs a future to completion on the calling thread, which must not be one of the runtime's own.
pub fn block_on<F: Future>(future: F) -> F::Output {
	runtime().block_on(future)
}
