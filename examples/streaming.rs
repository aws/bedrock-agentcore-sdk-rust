//! An agent that streams its reply as Server-Sent Events.
//!
//! Run it with `cargo run --example streaming`, then:
//!
//! ```text
//! curl -N localhost:8080/invocations \
//!   -H 'X-Amzn-Bedrock-AgentCore-Runtime-Session-Id: local-session' \
//!   -H 'Accept: text/event-stream' \
//!   -d '{"prompt": "one two three"}'
//! ```

use std::time::Duration;

use bedrock_agentcore::runtime::{BedrockAgentCoreApp, Response};
use futures_util::stream;
use serde::{Deserialize, Serialize};

#[derive(Deserialize)]
struct Request {
    prompt: String,
}

#[derive(Serialize)]
struct Chunk {
    text: String,
}

async fn handle(request: Request) -> Result<Response, std::convert::Infallible> {
    // The stream runs after this function returns, so it owns the words.
    let words: Vec<String> = request.prompt.split_whitespace().map(str::to_owned).collect();
    let chunks = stream::unfold(words.into_iter(), |mut words| async move {
        let text = words.next()?;
        tokio::time::sleep(Duration::from_millis(200)).await;
        Some((Ok::<_, std::convert::Infallible>(Chunk { text }), words))
    });
    Ok(Response::stream(chunks))
}

#[tokio::main]
async fn main() -> Result<(), bedrock_agentcore::Error> {
    tracing_subscriber::fmt().with_ansi(false).init();
    BedrockAgentCoreApp::builder().invocation(handle).build()?.run().await
}
