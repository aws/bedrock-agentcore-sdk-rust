//! The agent that the container and live tests deploy. It echoes the request and
//! reports its context and the commit it was built from.

use bedrock_agentcore::{RequestContext, runtime::BedrockAgentCoreApp};
use serde_json::{Value, json};

/// The one request header whose value the agent returns. The tests send a value
/// that is not a secret. No other header value is returned.
const TEST_MARKER: &str = "x-amzn-bedrock-agentcore-runtime-custom-test";

async fn handle(payload: Value, ctx: RequestContext) -> Result<Value, std::convert::Infallible> {
    Ok(json!({
        "echo": payload,
        "session_id": ctx.session_id(),
        "request_id": ctx.request_id(),
        "test_marker": ctx.headers().get(TEST_MARKER).and_then(|value| value.to_str().ok()),
        "has_workload_access_token": ctx.workload_access_token().is_some(),
        "revision": option_env!("AGENT_REVISION").unwrap_or("unknown"),
    }))
}

#[tokio::main]
async fn main() -> Result<(), bedrock_agentcore::Error> {
    tracing_subscriber::fmt().with_ansi(false).init();
    BedrockAgentCoreApp::builder().invocation(handle).build()?.run().await
}
