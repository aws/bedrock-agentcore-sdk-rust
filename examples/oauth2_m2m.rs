//! An agent that gets a machine-to-machine OAuth2 token from AgentCore Identity.
//!
//! The token belongs to an OAuth2 credential provider of AgentCore Identity with the
//! client credentials grant. Name the provider in `OAUTH2_PROVIDER` and a scope of
//! its resource server in `OAUTH2_SCOPE`. On AgentCore Runtime every invocation
//! carries a workload access token, and the request for the token uses it without
//! further code.
//!
//! Run it with
//! `OAUTH2_PROVIDER=my-provider OAUTH2_SCOPE=orders/read cargo run --example oauth2-m2m`,
//! then:
//!
//! ```text
//! curl -s localhost:8080/invocations \
//!   -H 'X-Amzn-Bedrock-AgentCore-Runtime-Session-Id: local-session' \
//!   -H "X-Amz-Bedrock-AgentCore-Identity-WAT: $TOKEN" \
//!   -d '{}'
//! ```
//!
//! `$TOKEN` is a workload access token of your workload identity. Without the header
//! the request fails with the error for a missing token.

use aws_config::BehaviorVersion;
use bedrock_agentcore::{
    identity::{AuthFlow, IdentityClient},
    runtime::BedrockAgentCoreApp,
};
use serde_json::{Value, json};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt().with_ansi(false).init();
    let provider = std::env::var("OAUTH2_PROVIDER")?;
    let scope = std::env::var("OAUTH2_SCOPE")?;

    // One client for all invocations. It holds no token.
    let config = aws_config::load_defaults(BehaviorVersion::latest()).await;
    let identity = IdentityClient::new(&config);

    let handle = move |_payload: Value| {
        let request = identity.oauth2_token(&provider, AuthFlow::M2m).scopes([&scope]);
        async move {
            // `send` reads the workload access token of this invocation.
            let token = request.send().await?;
            // Give `token.expose()` to the client of the service that needs it. The
            // token stays out of the reply and out of the logs.
            Ok::<_, bedrock_agentcore::Error>(json!({ "access_token_length": token.expose().len() }))
        }
    };
    BedrockAgentCoreApp::builder().invocation(handle).build()?.run().await?;
    Ok(())
}
