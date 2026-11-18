//! HTTP server for hosting an agent on AgentCore Runtime.
//!
//! [`BedrockAgentCoreApp`] serves the two routes of the
//! [Runtime HTTP contract](https://docs.aws.amazon.com/bedrock-agentcore/latest/devguide/runtime-http-protocol-contract.html):
//!
//! - `POST /invocations` parses the JSON body and calls the invocation handler.
//! - `GET /ping` reports health: `Healthy`, or `HealthyBusy` while background work
//!   is tracked. See [`crate::tasks`] and [`Builder::ping`].
//!
//! # Invocation requests
//!
//! The server takes these steps in order. The first failure decides the reply.
//!
//! 1. Read the body. A body over the limit gets `413`. A `Content-Encoding` other than
//!    `identity` gets `415`. The `Content-Type` header is not checked.
//! 2. Parse the body as JSON. A failure gets `400 {"error": "Invalid JSON", "details": ..}`.
//! 3. Find the session ID in the `X-Amzn-Bedrock-AgentCore-Runtime-Session-Id` header,
//!    then in a top-level `sessionId` string of the body. Empty values do not count.
//!    A request without one gets `400`.
//! 4. Decode the body into the handler's request type. A failure gets
//!    `400 {"error": "Invalid request body format", "details": ..}`.
//! 5. Call the handler. An `Err` gets `500 {"error": <Display text of the error>}` and
//!    a panic gets `500 {"error": "Internal error"}`.
//! 6. Encode the handler's value by the `Accept` header, or send its stream as
//!    Server-Sent Events. See [`Response`].
//!
//! Every error reply of the steps above is a JSON object with an `error` string, and
//! so is the `404` for an unknown path. A known path with another method gets `405`
//! with an `Allow` header and an empty body.

mod body;
mod handler;
mod headers;
mod invocations;
mod ping;
mod response;
mod serve;
#[cfg(test)]
mod tests;

use std::{fmt, net::SocketAddr, time::Duration};

use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, State},
    routing::{get, post},
};
use serde_json::{Value, json};

pub use self::{
    handler::InvocationHandler,
    ping::PingStatus,
    response::{IntoInvocationResponse, Response},
};
use crate::{Error, ErrorKind, tasks::AsyncTasks};

const DEFAULT_BODY_LIMIT: usize = 1024 * 1024;

#[derive(Clone)]
struct AppState {
    handler: handler::Erased,
    ping: ping::PingState,
    tasks: AsyncTasks,
    stream_heartbeat: Duration,
}

/// Configures a [`BedrockAgentCoreApp`]. Create one with [`BedrockAgentCoreApp::builder`].
#[must_use]
pub struct Builder {
    handler: Option<handler::Erased>,
    ping: Option<ping::PingHandler>,
    bind: Option<SocketAddr>,
    body_limit: usize,
    stream_heartbeat: Duration,
}

impl Builder {
    /// Sets the handler for `POST /invocations`. This setting is required.
    ///
    /// See [`InvocationHandler`] for the accepted function signatures.
    pub fn invocation<H, M>(mut self, handler: H) -> Self
    where
        H: InvocationHandler<M>,
    {
        self.handler = Some(handler.erase());
        self
    }

    /// Sets a function that decides the status of `GET /ping`.
    ///
    /// Without it the status is automatic: `HealthyBusy` while the app's
    /// [`AsyncTasks`] registry has an active task, otherwise `Healthy`. With it, the
    /// function's result is used and the registry is not consulted.
    ///
    /// The function runs for every ping, so it must return at once and must not
    /// block. If it panics, the server logs a warning and uses the automatic status.
    pub fn ping<F>(mut self, handler: F) -> Self
    where
        F: Fn() -> PingStatus + Send + Sync + 'static,
    {
        self.ping = Some(std::sync::Arc::new(handler));
        self
    }

    /// Sets the address that [`BedrockAgentCoreApp::run`] listens on.
    ///
    /// The default is port 8080 on `0.0.0.0` inside a container and on `127.0.0.1`
    /// elsewhere. The server treats the process as running in a container when the file
    /// `/.dockerenv` exists or the `DOCKER_CONTAINER` environment variable is not empty.
    pub fn bind(mut self, addr: SocketAddr) -> Self {
        self.bind = Some(addr);
        self
    }

    /// Sets the largest accepted invocation body in bytes. The default is 1 MiB.
    ///
    /// AgentCore Runtime accepts larger payloads than this default.
    pub fn body_limit(mut self, bytes: usize) -> Self {
        self.body_limit = bytes;
        self
    }

    /// Sets how often a quiet [`Response::stream`] sends an SSE comment line to keep
    /// the connection open. The default is 30 seconds. The interval must be greater
    /// than zero.
    pub fn stream_heartbeat(mut self, interval: Duration) -> Self {
        self.stream_heartbeat = interval;
        self
    }

    /// Builds the app.
    ///
    /// # Errors
    ///
    /// Returns [`ErrorKind::InvalidConfig`] when no invocation handler is set or the
    /// stream heartbeat interval is zero.
    pub fn build(self) -> Result<BedrockAgentCoreApp, Error> {
        let handler = self.handler.ok_or_else(|| {
            Error::new(ErrorKind::InvalidConfig, "an invocation handler is required: call Builder::invocation")
        })?;
        if self.stream_heartbeat.is_zero() {
            return Err(Error::new(
                ErrorKind::InvalidConfig,
                "the stream heartbeat interval must be greater than zero",
            ));
        }
        let tasks = AsyncTasks::new();
        Ok(BedrockAgentCoreApp {
            state: AppState {
                handler,
                ping: ping::PingState::new(self.ping, tasks.clone()),
                tasks,
                stream_heartbeat: self.stream_heartbeat,
            },
            bind: self.bind,
            body_limit: self.body_limit,
        })
    }
}

impl fmt::Debug for Builder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Builder")
            .field("handler_set", &self.handler.is_some())
            .field("bind", &self.bind)
            .field("body_limit", &self.body_limit)
            .finish()
    }
}

/// An HTTP server that implements the AgentCore Runtime contract.
///
/// See the [module documentation](self) for the request handling rules.
pub struct BedrockAgentCoreApp {
    state: AppState,
    bind: Option<SocketAddr>,
    body_limit: usize,
}

impl BedrockAgentCoreApp {
    /// Starts the configuration of an app.
    pub fn builder() -> Builder {
        Builder {
            handler: None,
            ping: None,
            bind: None,
            body_limit: DEFAULT_BODY_LIMIT,
            stream_heartbeat: response::DEFAULT_STREAM_HEARTBEAT,
        }
    }

    /// Binds the configured address and serves until the process receives SIGTERM or
    /// Ctrl-C. In-flight requests finish before this method returns.
    ///
    /// # Errors
    ///
    /// Returns [`ErrorKind::Bind`] when the address cannot be bound. Returns
    /// [`ErrorKind::Serve`] when the signal handlers cannot be installed or the server
    /// stops with an I/O error.
    pub async fn run(self) -> Result<(), Error> {
        let shutdown = serve::os_shutdown_signal()?;
        let listener = serve::bind(self.bind.unwrap_or_else(serve::default_bind_addr)).await?;
        serve::serve(listener, self.router(), shutdown).await
    }

    /// Serves on a listener that the caller has bound, until the process receives
    /// SIGTERM or Ctrl-C. In-flight requests finish before this method returns.
    ///
    /// Use it to listen on an ephemeral port: bind port 0 and read the address from
    /// the listener before calling this method.
    ///
    /// # Errors
    ///
    /// Returns [`ErrorKind::Serve`] when the signal handlers cannot be installed or
    /// the server stops with an I/O error.
    pub async fn serve(self, listener: tokio::net::TcpListener) -> Result<(), Error> {
        let shutdown = serve::os_shutdown_signal()?;
        serve::serve(listener, self.router(), shutdown).await
    }

    /// Serves on a listener that the caller has bound, until `shutdown` completes.
    /// The server then stops accepting connections, and in-flight requests finish
    /// before this method returns. It installs no signal handlers.
    ///
    /// # Errors
    ///
    /// Returns [`ErrorKind::Serve`] when the server stops with an I/O error.
    pub async fn serve_with_shutdown(
        self,
        listener: tokio::net::TcpListener,
        shutdown: impl Future<Output = ()> + Send + 'static,
    ) -> Result<(), Error> {
        serve::serve(listener, self.router(), shutdown).await
    }

    /// The registry of background work of this app. Every invocation's
    /// [`RequestContext::tasks`](crate::RequestContext::tasks) returns the same registry.
    pub fn tasks(&self) -> &AsyncTasks {
        &self.state.tasks
    }

    fn router(&self) -> Router {
        Router::new()
            .route("/invocations", post(invocations::invocations))
            .layer(DefaultBodyLimit::max(self.body_limit))
            .route("/ping", get(ping))
            .fallback(invocations::not_found)
            .with_state(self.state.clone())
    }
}

impl fmt::Debug for BedrockAgentCoreApp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BedrockAgentCoreApp")
            .field("bind", &self.bind)
            .field("body_limit", &self.body_limit)
            .finish_non_exhaustive()
    }
}

async fn ping(State(state): State<AppState>) -> Json<Value> {
    let (status, changed) = state.ping.current();
    Json(json!({ "status": status.as_str(), "time_of_last_update": changed }))
}
