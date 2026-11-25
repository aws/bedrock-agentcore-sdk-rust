//! An agent that acts for a user, who gives consent in a browser when needed.
//!
//! The agent asks AgentCore Identity for a token of an OAuth2 credential provider
//! with the authorization code grant. Name the provider in `OAUTH2_PROVIDER` and a
//! scope in `OAUTH2_SCOPE`. When AgentCore Identity has no token for the user yet,
//! the agent streams the authorization URL to its caller and keeps waiting. The
//! stream ends with the outcome once the user has given consent.
//!
//! The consent completes at the callback endpoint of your application, which checks
//! that the browser belongs to the user who started the request and then calls
//! `CompleteResourceTokenAuth`. This example does not include that endpoint. See
//! <https://docs.aws.amazon.com/bedrock-agentcore/latest/devguide/oauth2-authorization-url-session-binding.html>.
//! Name the URL of that endpoint in `OAUTH2_CALLBACK_URL`. It must be one of the
//! allowed return URLs of the workload identity. AgentCore Runtime does not send
//! this URL to the agent.
//!
//! Run it with
//! `OAUTH2_PROVIDER=my-provider OAUTH2_SCOPE=profile OAUTH2_CALLBACK_URL=https://app.example/oauth2/callback cargo run --example user-federation`,
//! then:
//!
//! ```text
//! curl -N localhost:8080/invocations \
//!   -H 'X-Amzn-Bedrock-AgentCore-Runtime-Session-Id: local-session' \
//!   -H "X-Amz-Bedrock-AgentCore-Identity-WAT: $TOKEN" \
//!   -d '{}'
//! ```
//!
//! `$TOKEN` is a workload access token for the user, for example from
//! `GetWorkloadAccessTokenForUserId`.

use std::time::Duration;

use aws_config::BehaviorVersion;
use bedrock_agentcore::{
    identity::{AuthFlow, IdentityClient, Oauth2Event},
    runtime::{BedrockAgentCoreApp, Response},
};
use futures_util::StreamExt;
use serde_json::{Value, json};

fn variable(name: &str) -> Result<String, String> {
    std::env::var(name).map_err(|_| format!("set the environment variable {name}"))
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt().with_ansi(false).init();
    let provider = variable("OAUTH2_PROVIDER")?;
    let scope = variable("OAUTH2_SCOPE")?;
    let callback_url = variable("OAUTH2_CALLBACK_URL")?;

    let config = aws_config::load_defaults(BehaviorVersion::latest()).await;
    let identity = IdentityClient::new(&config);

    let handle = move |_payload: Value| {
        // The stream drives the request. It runs in the context of the invocation, so
        // the request finds the workload access token there.
        let events = identity
            .oauth2_token(&provider, AuthFlow::UserFederation)
            .scopes([&scope])
            .callback_url(&callback_url)
            // A direct caller that disconnects drops the stream, and the request
            // stops. Behind AgentCore Runtime the agent does not learn that its
            // caller has left: the request then asks for the token until this time
            // has passed.
            .timeout(Duration::from_secs(300))
            .into_stream()
            .map(|event| {
                event.map(|event| match event {
                    // The URL goes to the caller that started this request and is not logged.
                    Oauth2Event::AuthorizationUrl(url) => json!({ "authorization_url": url.expose() }),
                    // Give `token.expose()` to the client of the service that needs it.
                    Oauth2Event::Token(token) => {
                        json!({ "authorized": true, "access_token_length": token.expose().len() })
                    }
                })
            });
        async move { Ok::<_, std::convert::Infallible>(Response::stream(events)) }
    };
    BedrockAgentCoreApp::builder().invocation(handle).build()?.run().await?;
    Ok(())
}
