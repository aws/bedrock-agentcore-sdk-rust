use std::{
    future::{Future, IntoFuture},
    net::{Ipv4Addr, SocketAddr},
    pin::Pin,
    task::{Context, Poll},
    time::Duration,
};

use axum::{
    body::{Body, Bytes, HttpBody},
    extract::Request,
    http::{HeaderValue, StatusCode, Version, header::CONNECTION},
    middleware::{self, Next},
    response::{IntoResponse, Response},
};
use http_body::{Frame, SizeHint};
use tokio::{
    net::TcpListener,
    sync::{oneshot, watch},
};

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

/// What `serve` needs for the shutdown.
pub(crate) struct Shutdown {
    pub(crate) grace: Duration,
    pub(crate) tasks: AsyncTasks,
}

/// How long the server waits for its connections to close after it has cancelled
/// the requests in flight.
const CLOSE_WAIT: Duration = Duration::from_millis(500);

pub(crate) async fn serve(
    listener: TcpListener,
    router: axum::Router,
    signal: impl Future<Output = ()> + Send + 'static,
    shutdown: Shutdown,
) -> Result<(), Error> {
    if let Ok(addr) = listener.local_addr() {
        tracing::info!(%addr, "AgentCore runtime server listening");
    }
    // Dropping the sender also cancels: a dropped server future ends its requests.
    let (cancel, cancelled) = watch::channel(false);
    let router = cancellable(router, cancelled);
    let (signalled, mut was_signalled) = oneshot::channel::<()>();
    let server = axum::serve(listener, router).with_graceful_shutdown(async move {
        signal.await;
        let _ = signalled.send(());
    });
    let mut server = std::pin::pin!(server.into_future());
    let mut closed = tokio::select! {
        _ = server.as_mut() => true,
        _ = &mut was_signalled => false,
    };

    // The grace period starts at the signal.
    let deadline = tokio::time::Instant::now().checked_add(shutdown.grace);
    let drained = async {
        if !closed {
            let _ = server.as_mut().await;
            closed = true;
        }
        while shutdown.tasks.active_count() > 0 {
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

    let _ = cancel.send(true);
    if !closed {
        closed = tokio::time::timeout(CLOSE_WAIT, server.as_mut()).await.is_ok();
    }
    let active_tasks = shutdown.tasks.active_count();
    tracing::warn!(connections_closed = closed, active_tasks, "shutdown did not finish within the grace period");
    Err(Error::new(
        ErrorKind::ShutdownTimeout,
        format!(
            "shutdown did not finish within {:?}: requests in flight were cancelled and \
             {active_tasks} tracked background tasks are still active",
            shutdown.grace
        ),
    ))
}

/// Makes every request of `router` end when `cancelled` becomes true or its sender
/// is dropped: a handler that still runs is dropped and the client gets a `503`, and
/// a response body that is still being sent fails and drops its source.
fn cancellable(router: axum::Router, cancelled: watch::Receiver<bool>) -> axum::Router {
    router.layer(middleware::from_fn(move |request: Request, next: Next| {
        end_at_deadline(cancelled.clone(), request, next)
    }))
}

async fn end_at_deadline(mut cancelled: watch::Receiver<bool>, request: Request, next: Next) -> Response {
    let (method, path, version) = (request.method().clone(), request.uri().path().to_owned(), request.version());
    let response = tokio::select! {
        response = next.run(request) => response,
        _ = cancelled.wait_for(|cancelled| *cancelled) => {
            tracing::warn!(%method, path, "request cancelled at the shutdown deadline");
            let mut response = StatusCode::SERVICE_UNAVAILABLE.into_response();
            // HTTP/2 has no `Connection` header. The graceful shutdown closes its connection.
            if version < Version::HTTP_2 {
                response.headers_mut().insert(CONNECTION, HeaderValue::from_static("close"));
            }
            return response;
        }
    };
    response.map(|inner| {
        let cancelled = Box::pin(async move {
            let _ = cancelled.wait_for(|cancelled| *cancelled).await;
            tracing::warn!(%method, path, "response body cancelled at the shutdown deadline");
        });
        Body::new(DeadlineBody { inner: Some(inner), cancelled })
    })
}

/// A response body that fails at the shutdown deadline and drops its source.
struct DeadlineBody {
    inner: Option<Body>,
    cancelled: Pin<Box<dyn Future<Output = ()> + Send>>,
}

impl HttpBody for DeadlineBody {
    type Data = Bytes;
    type Error = axum::Error;

    fn poll_frame(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Result<Frame<Bytes>, axum::Error>>> {
        let this = self.get_mut();
        let Some(inner) = this.inner.as_mut() else { return Poll::Ready(None) };
        if this.cancelled.as_mut().poll(cx).is_ready() {
            this.inner = None;
            return Poll::Ready(Some(Err(axum::Error::new("the shutdown deadline has passed"))));
        }
        Pin::new(inner).poll_frame(cx)
    }

    fn is_end_stream(&self) -> bool {
        self.inner.as_ref().is_none_or(Body::is_end_stream)
    }

    fn size_hint(&self) -> SizeHint {
        self.inner.as_ref().map_or_else(SizeHint::default, Body::size_hint)
    }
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

    use axum::routing::get;
    use tokio::sync::mpsc;
    use tower::ServiceExt;

    use super::*;

    /// Reports when it is dropped.
    struct Flag(mpsc::UnboundedSender<()>);

    impl Drop for Flag {
        fn drop(&mut self) {
            let _ = self.0.send(());
        }
    }

    #[tokio::test]
    async fn cancellation_ends_a_running_handler_and_a_body_that_is_being_sent() {
        let (dropped_tx, mut dropped) = mpsc::unbounded_channel();
        let (entered_tx, mut entered) = mpsc::unbounded_channel();
        let (handler_flag, stream_flag) = (dropped_tx.clone(), dropped_tx);
        let routes = axum::Router::new()
            .route(
                "/handler",
                get(move || {
                    let (flag, entered) = (Flag(handler_flag.clone()), entered_tx.clone());
                    async move {
                        let _flag = flag;
                        let _ = entered.send(());
                        std::future::pending::<()>().await;
                    }
                }),
            )
            .route(
                "/stream",
                get(move || {
                    let flag = Flag(stream_flag.clone());
                    async move {
                        Body::from_stream(futures_util::stream::poll_fn(move |_| {
                            let _held = &flag;
                            Poll::<Option<Result<Bytes, std::io::Error>>>::Pending
                        }))
                    }
                }),
            );
        let request = |path: &str, version| Request::get(path).version(version).body(Body::empty()).unwrap();

        // A handler that does not return. Only HTTP/1 has a `Connection` header.
        for (version, connection) in [(Version::HTTP_11, Some("close")), (Version::HTTP_2, None)] {
            let (cancel, cancelled) = watch::channel(false);
            let reply = tokio::spawn(cancellable(routes.clone(), cancelled).oneshot(request("/handler", version)));
            entered.recv().await.unwrap();
            assert!(dropped.try_recv().is_err());
            cancel.send(true).unwrap();
            let response = reply.await.unwrap().unwrap();
            assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
            assert_eq!(response.headers().get(CONNECTION).map(|value| value.to_str().unwrap()), connection);
            assert_eq!(dropped.recv().await, Some(()));
        }

        // A stream that does not end. A dropped sender cancels like a sent `true`.
        let (cancel, cancelled) = watch::channel(false);
        let response = cancellable(routes, cancelled).oneshot(request("/stream", Version::HTTP_11)).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let read = tokio::spawn(axum::body::to_bytes(response.into_body(), usize::MAX));
        tokio::task::yield_now().await;
        assert!(dropped.try_recv().is_err());
        drop(cancel);
        assert!(read.await.unwrap().is_err());
        assert_eq!(dropped.recv().await, Some(()));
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
