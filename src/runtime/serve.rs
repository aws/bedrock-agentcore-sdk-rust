use std::{
    future::Future,
    net::{Ipv4Addr, SocketAddr},
};

use tokio::net::TcpListener;

use crate::{Error, ErrorKind};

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
        .map_err(|source| Error::new(ErrorKind::Bind, format!("failed to bind {addr}: {source}")).with_source(source))
}

pub(crate) async fn serve(
    listener: TcpListener,
    router: axum::Router,
    shutdown: impl Future<Output = ()> + Send + 'static,
) -> Result<(), Error> {
    if let Ok(addr) = listener.local_addr() {
        tracing::info!(%addr, "AgentCore runtime server listening");
    }
    axum::serve(listener, router)
        .with_graceful_shutdown(shutdown)
        .await
        .map_err(|source| Error::new(ErrorKind::Serve, format!("server stopped: {source}")).with_source(source))
}

/// Registers the handlers now, so a failure is reported before the server starts.
/// The returned future completes on SIGTERM or Ctrl-C.
pub(crate) fn os_shutdown_signal() -> Result<impl Future<Output = ()> + Send + 'static, Error> {
    let setup_error = |source: std::io::Error| {
        Error::new(ErrorKind::Serve, format!("failed to install the shutdown signal handler: {source}"))
            .with_source(source)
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
