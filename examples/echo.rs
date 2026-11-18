//! An agent that returns its input.
//!
//! Run it with `cargo run --example echo`, then:
//!
//! ```text
//! curl -s localhost:8080/invocations \
//!   -H 'X-Amzn-Bedrock-AgentCore-Runtime-Session-Id: local-session' \
//!   -d '{"prompt": "hello"}'
//! ```

use bedrock_agentcore::{RequestContext, runtime::BedrockAgentCoreApp};
use serde_json::{Value, json};

async fn echo(payload: Value, ctx: RequestContext) -> Result<Value, std::convert::Infallible> {
    Ok(json!({
        "echo": payload,
        "session_id": ctx.session_id(),
        "request_id": ctx.request_id(),
        "revision": option_env!("AGENT_REVISION").unwrap_or("unknown"),
    }))
}

#[tokio::main]
async fn main() -> Result<(), bedrock_agentcore::Error> {
    // The SDK emits tracing events. The application chooses where they go.
    tracing_subscriber::fmt().with_ansi(false).init();
    BedrockAgentCoreApp::builder().invocation(echo).build()?.run().await
}
