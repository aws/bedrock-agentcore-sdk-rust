//! An agent that gets an API key from AgentCore Identity for each invocation.
//!
//! The key belongs to an API key credential provider of AgentCore Identity. Name the
//! provider in `API_KEY_PROVIDER`. AgentCore Runtime sends a workload access token
//! with an invocation whose caller names a user: a `runtimeUserId` with IAM
//! authorization, or a JWT. The request for the key uses it without further code.
//!
//! Run it with `API_KEY_PROVIDER=my-provider cargo run --example api-key`. A local
//! request has no token unless it sends one, so this one fails with the error for a
//! missing token:
//!
//! ```text
//! curl -s localhost:8080/invocations \
//!   -H 'X-Amzn-Bedrock-AgentCore-Runtime-Session-Id: local-session' \
//!   -d '{}'
//! ```
//!
//! Add `-H "X-Amz-Bedrock-AgentCore-Identity-WAT: $TOKEN"` with a workload access
//! token of a workload identity to get a key locally. The documentation of the
//! `identity` module shows how to create one for local tests.

use aws_config::BehaviorVersion;
use bedrock_agentcore::{identity::IdentityClient, runtime::BedrockAgentCoreApp};
use serde_json::{Value, json};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt().with_ansi(false).init();
    let provider = std::env::var("API_KEY_PROVIDER")
        .map_err(|_| "set API_KEY_PROVIDER to the name of an API key credential provider")?;

    // One client for all invocations. It holds no token.
    let config = aws_config::load_defaults(BehaviorVersion::latest()).await;
    let identity = IdentityClient::new(&config);

    let handle = move |_payload: Value| {
        let request = identity.api_key(&provider);
        async move {
            // `send` reads the workload access token of this invocation.
            let key = request.send().await?;
            // Give `key.expose()` to the client of the service that needs it. The key
            // stays out of the reply and out of the logs.
            Ok::<_, bedrock_agentcore::Error>(json!({ "api_key_length": key.expose().len() }))
        }
    };
    BedrockAgentCoreApp::builder().invocation(handle).build()?.run().await?;
    Ok(())
}
