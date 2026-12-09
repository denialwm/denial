//! Shared async executor for low-traffic D-Bus and watcher services.
//!
//! One background thread (`denial-services`) drives independent async tasks
//! (sleep monitoring, logind session lock, lock capability watching, haptics,
//! session power commands, notifications, stored shortcuts watching, and
//! startup OOM protection). Tasks spawned here must never perform blocking
//! synchronous I/O; rare blocking operations use [`spawn_blocking`].

use std::future::Future;
use std::io;
use std::sync::{Arc, OnceLock};
use std::thread;

pub use async_executor::Task;

struct ServiceRuntime {
    executor: Arc<async_executor::Executor<'static>>,
}

static RUNTIME: OnceLock<Result<ServiceRuntime, String>> = OnceLock::new();

fn runtime() -> io::Result<&'static ServiceRuntime> {
    match RUNTIME.get_or_init(|| {
        let executor = Arc::new(async_executor::Executor::new());
        let worker_executor = Arc::clone(&executor);
        thread::Builder::new()
            .name("denial-services".into())
            .spawn(move || {
                crate::cpu_scheduling::normalize_current_worker("services");
                async_io::block_on(worker_executor.run(std::future::pending::<()>()));
            })
            .map_err(|error| error.to_string())?;
        Ok(ServiceRuntime { executor })
    }) {
        Ok(runtime) => Ok(runtime),
        Err(message) => Err(io::Error::other(message.clone())),
    }
}

/// Spawns a non-blocking async task onto the shared `denial-services` worker.
pub fn spawn<T: Send + 'static>(
    future: impl Future<Output = T> + Send + 'static,
) -> io::Result<Task<T>> {
    Ok(runtime()?.executor.spawn(future))
}

/// Runs a rare blocking closure on a short-lived helper thread so the shared
/// `denial-services` executor is never stalled.
pub async fn spawn_blocking<T: Send + 'static>(
    name: &'static str,
    work: impl FnOnce() -> T + Send + 'static,
) -> io::Result<T> {
    let (sender, receiver) = async_channel::bounded(1);
    thread::Builder::new()
        .name(name.into())
        .spawn(move || {
            crate::cpu_scheduling::normalize_current_worker(name);
            let _ = sender.send_blocking(work());
        })?;
    receiver
        .recv()
        .await
        .map_err(|_| io::Error::other("blocking helper thread exited without a result"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_executor_runs_concurrent_async_and_blocking_tasks() {
        let first = spawn(async { 21 + 21 }).unwrap();
        let second = spawn(async {
            spawn_blocking("denial-test-block", || "ok")
                .await
                .unwrap()
        })
        .unwrap();
        assert_eq!(async_io::block_on(first), 42);
        assert_eq!(async_io::block_on(second), "ok");
    }
}
