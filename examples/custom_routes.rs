//! An agent with routes of its own next to `/invocations` and `/ping`.
//!
//! Run it with `cargo run --example custom-routes`, then:
//!
//! ```text
//! curl -s localhost:8080/version
//! curl -s localhost:8080/session \
//!   -H 'X-Amzn-Bedrock-AgentCore-Runtime-Session-Id: local-session'
//! curl -si localhost:8080/ping | grep -i x-agent-version
//! ```

use axum::{
    Json, Router,
    extract::{Request, State},
    http::HeaderValue,
    middleware::{self, Next},
    response::Response,
    routing::get,
};
use bedrock_agentcore::{RequestContext, runtime::BedrockAgentCoreApp};
use serde_json::{Value, json};

#[derive(Clone)]
struct Settings {
    version: &'static str,
}

async fn version(State(settings): State<Settings>) -> &'static str {
    settings.version
}

/// A route of the app can take the request context when the request has the
/// session header.
async fn session(ctx: RequestContext) -> Json<Value> {
    Json(json!({ "session_id": ctx.session_id(), "active_tasks": ctx.tasks().active_count() }))
}

async fn invoke(payload: Value) -> Result<Value, std::convert::Infallible> {
    Ok(json!({ "echo": payload }))
}

/// A layer wraps every reply of the app, `/invocations` and `/ping` included.
async fn version_header(request: Request, next: Next) -> Response {
    let mut response = next.run(request).await;
    response.headers_mut().insert("x-agent-version", HeaderValue::from_static(env!("CARGO_PKG_VERSION")));
    response
}

#[tokio::main]
async fn main() -> Result<(), bedrock_agentcore::Error> {
    tracing_subscriber::fmt().with_ansi(false).init();
    // The routes get their own state before they are given to the app.
    let routes = Router::new()
        .route("/version", get(version))
        .route("/session", get(session))
        .with_state(Settings { version: env!("CARGO_PKG_VERSION") });
    BedrockAgentCoreApp::builder()
        .invocation(invoke)
        .routes(routes)
        .layer(middleware::from_fn(version_header))
        .build()?
        .run()
        .await
}
