//! The agent that the container and live tests deploy. It echoes the request and
//! reports the commit it was built from.

use bedrock_agentcore::{RequestContext, runtime::BedrockAgentCoreApp};
use serde_json::{Value, json};

async fn handle(payload: Value, ctx: RequestContext) -> Result<Value, std::convert::Infallible> {
    Ok(json!({
        "echo": payload,
        "session_id": ctx.session_id(),
        "request_id": ctx.request_id(),
        "revision": option_env!("AGENT_REVISION").unwrap_or("unknown"),
    }))
}

#[tokio::main]
async fn main() -> Result<(), bedrock_agentcore::Error> {
    tracing_subscriber::fmt().with_ansi(false).init();
    BedrockAgentCoreApp::builder().invocation(handle).build()?.run().await
}
