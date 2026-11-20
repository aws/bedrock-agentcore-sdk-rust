//! An agent that serves the build warmup hook of AgentCore Runtime.
//!
//! AgentCore Runtime calls the hook twice while it prepares the agent: first with
//! the warmup type `memory`, then with `disk`. It takes a snapshot of the agent
//! between the two calls, and every new session starts from that snapshot. So the
//! value that the memory handler loads is there when an invocation arrives.
//!
//! Run it with `cargo run --example warmup`, then:
//!
//! ```text
//! curl -s -X POST localhost:8080/warmup -H 'X-Amzn-Bedrock-AgentCore-Runtime-Warmup-Type: memory'
//! curl -s -X POST localhost:8080/warmup -H 'X-Amzn-Bedrock-AgentCore-Runtime-Warmup-Type: disk'
//! curl -s localhost:8080/invocations \
//!   -H 'X-Amzn-Bedrock-AgentCore-Runtime-Session-Id: local-session' -d '{}'
//! ```
//!
//! On AgentCore Runtime, the agent runtime needs platform version V2 and this hook
//! configuration:
//!
//! ```json
//! { "build": { "warmup": { "action": { "httpPost": { "path": "/warmup" } } } } }
//! ```

use std::sync::OnceLock;

use bedrock_agentcore::runtime::{BedrockAgentCoreApp, WarmupHook};
use serde_json::{Value, json};

type BoxError = Box<dyn std::error::Error + Send + Sync>;

static MODEL: OnceLock<String> = OnceLock::new();

/// Stands for a slow, blocking load of a model.
fn load_model() -> String {
    std::thread::sleep(std::time::Duration::from_secs(1));
    "model-v1".to_owned()
}

/// Runs before the snapshot. What it leaves in memory is what sessions start with.
async fn warm_memory() -> Result<(), BoxError> {
    // Blocking work runs on the blocking thread pool, so `GET /ping` keeps answering.
    let model = tokio::task::spawn_blocking(load_model).await?;
    MODEL.get_or_init(|| model);
    Ok(())
}

/// Runs after the snapshot. The files that it reads become fast to read for sessions.
async fn warm_disk() -> Result<(), BoxError> {
    let bytes = tokio::task::spawn_blocking(|| std::fs::read(std::env::current_exe()?)).await??;
    tracing::info!(bytes = bytes.len(), "read the startup files");
    Ok(())
}

async fn invoke(payload: Value) -> Result<Value, std::convert::Infallible> {
    Ok(json!({ "echo": payload, "model": MODEL.get() }))
}

#[tokio::main]
async fn main() -> Result<(), bedrock_agentcore::Error> {
    tracing_subscriber::fmt().with_ansi(false).init();
    BedrockAgentCoreApp::builder()
        .invocation(invoke)
        .warmup_hook(WarmupHook::new("/warmup").memory(warm_memory).disk(warm_disk))
        .build()?
        .run()
        .await
}
