//! An agent that starts work in the background and replies at once.
//!
//! While the work runs, `GET /ping` reports `HealthyBusy`, so AgentCore Runtime
//! keeps the session even though no invocation is in progress.
//!
//! Run it with `cargo run --example background`, then:
//!
//! ```text
//! curl -s localhost:8080/invocations \
//!   -H 'X-Amzn-Bedrock-AgentCore-Runtime-Session-Id: local-session' \
//!   -d '{"seconds": 20}'
//! curl -s localhost:8080/ping
//! ```

use std::time::Duration;

use bedrock_agentcore::{RequestContext, context, runtime::BedrockAgentCoreApp};
use serde::Deserialize;
use serde_json::{Value, json};
use tracing::Instrument;

#[derive(Deserialize)]
struct Request {
    seconds: u64,
}

async fn handle(request: Request, ctx: RequestContext) -> Result<Value, std::convert::Infallible> {
    // `tracked` registers the task here and ties it to the work. The task stays
    // tracked until the work ends, however it ends.
    let work = ctx.tasks().tracked("background work", async move {
        tokio::time::sleep(Duration::from_secs(request.seconds)).await;
        tracing::info!("background work finished");
    });
    // `context::scope` carries the request context. The tracing span is separate:
    // `in_current_span` keeps the request ID and session ID on the task's log lines.
    tokio::spawn(context::scope(ctx.clone(), work).in_current_span());
    Ok(json!({ "active_tasks": ctx.tasks().active_count() }))
}

#[tokio::main]
async fn main() -> Result<(), bedrock_agentcore::Error> {
    tracing_subscriber::fmt().with_ansi(false).init();
    BedrockAgentCoreApp::builder().invocation(handle).build()?.run().await
}
