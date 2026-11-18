use std::{
    future::Future,
    net::{Ipv4Addr, SocketAddr},
    sync::{Arc, Mutex, MutexGuard, PoisonError, Weak},
    time::Duration,
};

use hyper_util::{rt::TokioIo, server::conn::auto, service::TowerToHyperService};
use tokio::{net::TcpListener, sync::watch, task::JoinSet};

use crate::{Error, ErrorKind, tasks::AsyncTasks};

const PORT: u16 = 8080;

/// Loopback by default. All interfaces inside a container, where the platform must
/// reach the server from outside the network namespace.
pub(crate) fn default_bind_addr() -> SocketAddr {
    let docker_container = std::env::var_os("DOCKER_CONTAINER");
    bind_addr(std::path::Path::new("/.dockerenv").exists(), docker_container.as_deref())
}

fn bind_addr(dockerenv_exists: bool, docker_container: Option<&std::ffi::OsStr>) -> SocketAddr {
    let in_container = dockerenv_exists || docker_container.is_some_and(|value| !value.is_empty());
    let ip = if in_container { Ipv4Addr::UNSPECIFIED } else { Ipv4Addr::LOCALHOST };
    SocketAddr::from((ip, PORT))
}

pub(crate) async fn bind(addr: SocketAddr) -> Result<TcpListener, Error> {
    TcpListener::bind(addr)
        .await
        .map_err(|source| Error::new(ErrorKind::Bind, format!("failed to bind {addr}")).with_source(source))
}

/// Every task that serves a connection, and every task that the HTTP protocol
/// code spawns for one, for example for an HTTP/2 stream. The server owns them, so
/// that it can end all of them at the shutdown deadline.
///
/// `serve` holds the only strong reference. When its future is dropped, the set is
/// dropped with it, and a dropped `JoinSet` aborts its tasks.
struct Owner(Arc<Mutex<Tasks>>);

#[derive(Default)]
struct Tasks {
    set: JoinSet<()>,
    /// After the shutdown has taken the set, no task may be added.
    closed: bool,
}

/// Adds tasks to the set of an [`Owner`]. The reference is weak: a task holds this
/// handle, and a strong reference would keep the set alive through its own tasks.
#[derive(Clone)]
struct Spawner(Weak<Mutex<Tasks>>);

impl Owner {
    fn new() -> Self {
        Self(Arc::default())
    }

    fn tasks(&self) -> MutexGuard<'_, Tasks> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn spawner(&self) -> Spawner {
        Spawner(Arc::downgrade(&self.0))
    }

    /// The number of tasks that have not finished.
    fn running(&self) -> usize {
        let mut tasks = self.tasks();
        while tasks.set.try_join_next().is_some() {}
        tasks.set.len()
    }

    /// Stops the registration of tasks and returns the set. Both happen under one
    /// lock, so no task can be added between them.
    fn close(&self) -> JoinSet<()> {
        let mut tasks = self.tasks();
        tasks.closed = true;
        std::mem::take(&mut tasks.set)
    }
}

impl Spawner {
    /// Runs `future` as a task of the owner. After the owner has closed or is gone,
    /// the future is dropped instead.
    fn spawn(&self, future: impl Future<Output = ()> + Send + 'static) {
        let Some(tasks) = self.0.upgrade() else { return };
        let mut tasks = tasks.lock().unwrap_or_else(PoisonError::into_inner);
        if tasks.closed {
            return;
        }
        // Finished tasks leave the set here, so a long connection does not collect them.
        while tasks.set.try_join_next().is_some() {}
        tasks.set.spawn(future);
    }
}

impl<F> hyper::rt::Executor<F> for Spawner
where
    F: Future + Send + 'static,
    F::Output: Send + 'static,
{
    fn execute(&self, future: F) {
        self.spawn(async move {
            future.await;
        });
    }
}

/// What `serve` needs for the shutdown.
pub(crate) struct Shutdown {
    pub(crate) grace: Duration,
    pub(crate) tasks: AsyncTasks,
}

pub(crate) async fn serve(
    listener: TcpListener,
    router: axum::Router,
    signal: impl Future<Output = ()> + Send + 'static,
    shutdown: Shutdown,
) -> Result<(), Error> {
    if let Ok(addr) = listener.local_addr() {
        tracing::info!(%addr, "AgentCore runtime server listening");
    }
    let owner = Owner::new();
    let spawner = owner.spawner();
    let connections = auto::Builder::new(spawner.clone());
    let (stop, stopping) = watch::channel(false);
    let mut signal = std::pin::pin!(signal);

    // Without a signal the server runs for as long as the process does.
    loop {
        let accepted = tokio::select! {
            () = &mut signal => break,
            accepted = listener.accept() => accepted,
        };
        let stream = match accepted {
            Ok((stream, _peer)) => stream,
            Err(error) => {
                // For example the process is out of file descriptors. Wait for some to be freed.
                tracing::error!(%error, "failed to accept a connection");
                // The shutdown signal ends the wait at once.
                tokio::select! {
                    () = &mut signal => break,
                    () = tokio::time::sleep(Duration::from_secs(1)) => continue,
                }
            }
        };
        let service = TowerToHyperService::new(router.clone());
        let (connections, mut stopping) = (connections.clone(), stopping.clone());
        spawner.spawn(async move {
            let connection = connections.serve_connection_with_upgrades(TokioIo::new(stream), service);
            let mut connection = std::pin::pin!(connection);
            tokio::select! {
                _ = connection.as_mut() => return,
                _ = stopping.wait_for(|stopping| *stopping) => {}
            }
            // The connection finishes its request in flight and takes no new one.
            connection.as_mut().graceful_shutdown();
            let _ = connection.await;
        });
    }

    // The grace period starts at the signal. The server accepts no new connections.
    // Requests in flight and tracked background tasks may finish.
    drop(listener);
    let _ = stop.send(true);
    // A grace period too long to add to the clock, such as `Duration::MAX`, means no deadline.
    let deadline = tokio::time::Instant::now().checked_add(shutdown.grace);
    let drained = async {
        while owner.running() > 0 || shutdown.tasks.active_count() > 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    let finished = match deadline {
        Some(deadline) => tokio::time::timeout_at(deadline, drained).await.is_ok(),
        None => {
            drained.await;
            true
        }
    };
    if finished {
        return Ok(());
    }

    // The deadline has passed. Ending the owned tasks drops the handlers that still
    // run and the response bodies that are still being sent, and closes every
    // connection, including one that is stuck in a read or a write.
    let open_connections = owner.running();
    owner.close().shutdown().await;
    let active_tasks = shutdown.tasks.active_count();
    tracing::warn!(open_connections, active_tasks, "shutdown did not finish within the grace period");
    Err(Error::new(
        ErrorKind::ShutdownTimeout,
        format!(
            "shutdown did not finish within {:?}: {open_connections} connection tasks were ended and \
             {active_tasks} tracked background tasks are still active",
            shutdown.grace
        ),
    ))
}

/// Registers the handlers now, so a failure is reported before the server starts.
/// The returned future completes on SIGTERM or Ctrl-C.
pub(crate) fn os_shutdown_signal() -> Result<impl Future<Output = ()> + Send + 'static, Error> {
    let setup_error = |source: std::io::Error| {
        Error::new(ErrorKind::Serve, "failed to install the shutdown signal handler").with_source(source)
    };
    #[cfg(unix)]
    let (mut interrupt, mut terminate) = {
        use tokio::signal::unix::{SignalKind, signal};
        (signal(SignalKind::interrupt()).map_err(setup_error)?, signal(SignalKind::terminate()).map_err(setup_error)?)
    };
    #[cfg(windows)]
    let (mut interrupt, mut terminate) = {
        use tokio::signal::windows::{ctrl_c, ctrl_close};
        (ctrl_c().map_err(setup_error)?, ctrl_close().map_err(setup_error)?)
    };
    Ok(async move {
        tokio::select! {
            _ = interrupt.recv() => {}
            _ = terminate.recv() => {}
        }
        tracing::info!("shutdown signal received");
    })
}

#[cfg(test)]
mod tests {
    use std::ffi::OsStr;

    use super::*;

    struct SetsOnDrop(Arc<std::sync::atomic::AtomicBool>);

    impl Drop for SetsOnDrop {
        fn drop(&mut self) {
            self.0.store(true, std::sync::atomic::Ordering::SeqCst);
        }
    }

    /// A task that never finishes and reports when it is dropped.
    fn pending_task() -> (impl Future<Output = ()> + Send + 'static, Arc<std::sync::atomic::AtomicBool>) {
        let dropped = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let on_drop = SetsOnDrop(dropped.clone());
        let task = async move {
            let _on_drop = on_drop;
            std::future::pending::<()>().await;
        };
        (task, dropped)
    }

    fn was_dropped(flag: &std::sync::atomic::AtomicBool) -> bool {
        flag.load(std::sync::atomic::Ordering::SeqCst)
    }

    #[tokio::test]
    async fn task_registered_after_the_set_closed_is_dropped_and_not_run() {
        let owner = Owner::new();
        let spawner = owner.spawner();
        let (early, early_dropped) = pending_task();
        spawner.spawn(early);
        assert_eq!(owner.running(), 1);

        let mut taken = owner.close();
        // For example an HTTP/2 stream that starts while the shutdown ends the tasks.
        let (late, late_dropped) = pending_task();
        spawner.spawn(late);
        assert!(was_dropped(&late_dropped), "the late task was kept");
        assert_eq!((owner.running(), taken.len()), (0, 1));

        taken.shutdown().await;
        assert!(was_dropped(&early_dropped));
    }

    #[tokio::test]
    async fn finished_tasks_leave_the_set_when_the_next_one_is_registered() {
        let owner = Owner::new();
        let spawner = owner.spawner();
        // Many requests on one connection: each child task finishes before the next starts.
        for _ in 0..1000 {
            spawner.spawn(async {});
            tokio::task::yield_now().await;
            assert!(owner.tasks().set.len() <= 2, "finished tasks are collected: {}", owner.tasks().set.len());
        }
    }

    #[tokio::test]
    async fn dropping_the_owner_ends_its_tasks_and_refuses_new_ones() {
        let owner = Owner::new();
        let spawner = owner.spawner();
        let (task, dropped) = pending_task();
        // The task holds a spawner, as a connection holds the executor of its protocol.
        let held = spawner.clone();
        spawner.spawn(async move {
            let _held = held;
            task.await;
        });
        tokio::task::yield_now().await;

        drop(owner);
        tokio::task::yield_now().await;
        assert!(was_dropped(&dropped), "a task outlived its owner");
        let (late, late_dropped) = pending_task();
        spawner.spawn(late);
        assert!(was_dropped(&late_dropped));
    }

    #[test]
    fn bind_rule() {
        let cases = [
            (false, None, Ipv4Addr::LOCALHOST),
            (false, Some(""), Ipv4Addr::LOCALHOST),
            (false, Some("1"), Ipv4Addr::UNSPECIFIED),
            (true, None, Ipv4Addr::UNSPECIFIED),
            (true, Some(""), Ipv4Addr::UNSPECIFIED),
        ];
        for (dockerenv, variable, ip) in cases {
            let addr = bind_addr(dockerenv, variable.map(OsStr::new));
            assert_eq!(addr, SocketAddr::from((ip, 8080)), "dockerenv={dockerenv} DOCKER_CONTAINER={variable:?}");
        }
    }
}
