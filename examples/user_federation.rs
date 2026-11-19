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
//! AgentCore Runtime sends the URL of that endpoint with each invocation, and the
//! request below uses it. Locally, send it in the `OAuth2CallbackUrl` header.
//!
//! Run it with
//! `OAUTH2_PROVIDER=my-provider OAUTH2_SCOPE=profile cargo run --example user-federation`,
//! then:
//!
//! ```text
//! curl -N localhost:8080/invocations \
//!   -H 'X-Amzn-Bedrock-AgentCore-Runtime-Session-Id: local-session' \
//!   -H "X-Amz-Bedrock-AgentCore-Identity-WAT: $TOKEN" \
//!   -H 'OAuth2CallbackUrl: https://app.example/oauth2/callback' \
//!   -H 'Accept: text/event-stream' \
//!   -d '{}'
//! ```
//!
//! `$TOKEN` is a workload access token for the user, for example from
//! `GetWorkloadAccessTokenForUserId`.

use aws_config::BehaviorVersion;
use bedrock_agentcore::{
    identity::{AuthFlow, IdentityClient},
    runtime::{BedrockAgentCoreApp, Response},
};
use futures_util::stream;
use serde_json::{Value, json};
use tokio::sync::mpsc;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt().with_ansi(false).init();
    let provider = std::env::var("OAUTH2_PROVIDER")?;
    let scope = std::env::var("OAUTH2_SCOPE")?;

    let config = aws_config::load_defaults(BehaviorVersion::latest()).await;
    let identity = IdentityClient::new(&config);

    let handle = move |_payload: Value| {
        // The request hands the authorization URL to the stream through this channel.
        let (urls, received) = mpsc::channel(1);
        let token = identity
            .oauth2_token(&provider, AuthFlow::UserFederation)
            .scopes([&scope])
            .on_auth_url(move |url| {
                let urls = urls.clone();
                async move { urls.send(url).await.map_err(|_| "the caller is gone") }
            })
            .send();

        // The stream drives the request. It runs in the context of the invocation, so
        // the request finds the workload access token and the callback URL there.
        // When the caller disconnects, the stream is dropped and the polling stops.
        let events = stream::unfold((Box::pin(token), received, false), |(mut token, mut received, done)| async move {
            if done {
                return None;
            }
            tokio::select! {
                biased;
                Some(url) = received.recv() => {
                    // The URL goes to the caller that started this request and is not logged.
                    let event = json!({ "authorization_url": url.expose() });
                    Some((Ok(event), (token, received, false)))
                }
                result = &mut token => {
                    // Give `token.expose()` to the client of the service that needs it.
                    let event = result.map(|token| json!({ "authorized": true, "access_token_length": token.expose().len() }));
                    Some((event, (token, received, true)))
                }
            }
        });
        async move { Ok::<_, std::convert::Infallible>(Response::stream(events)) }
    };
    BedrockAgentCoreApp::builder().invocation(handle).build()?.run().await?;
    Ok(())
}
