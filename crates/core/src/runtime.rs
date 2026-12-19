//! The shared async runtime for disk, network and process work.
//!
//! The UI runs its own executor. Work that needs tokio (files, SSH, language
//! servers, HTTP) is spawned here, and the UI awaits the returned future,
//! which works from any executor.
use std::future::Future;
use std::sync::OnceLock;

use crate::fs::BoxFuture;

static RUNTIME: OnceLock<tokio::runtime::Runtime> = OnceLock::new();

/// The process-wide runtime, started on first use.
pub fn handle() -> tokio::runtime::Handle {
	RUNTIME
		.get_or_init(|| {
			tokio::runtime::Builder::new_multi_thread()
				.worker_threads(4)
				.thread_name("rubric-io")
				.enable_all()
				.build()
				.expect("start the async runtime")
		})
		.handle()
		.clone()
}

/// Runs `future` on the shared runtime and returns a future for its result
/// that can be awaited from any executor.
pub fn spawn<T, F>(future: F) -> BoxFuture<T>
where
	T: Send + 'static,
	F: Future<Output = anyhow::Result<T>> + Send + 'static,
{
	let task = handle().spawn(future);
	Box::pin(async move {
		match task.await {
			Ok(result) => result,
			Err(error) => Err(anyhow::anyhow!("background task failed: {error}")),
		}
	})
}

/// Runs blocking work on the runtime's blocking pool.
pub fn spawn_blocking<T, F>(work: F) -> BoxFuture<T>
where
	T: Send + 'static,
	F: FnOnce() -> anyhow::Result<T> + Send + 'static,
{
	let task = handle().spawn_blocking(work);
	Box::pin(async move {
		match task.await {
			Ok(result) => result,
			Err(error) => Err(anyhow::anyhow!("background task failed: {error}")),
		}
	})
}
