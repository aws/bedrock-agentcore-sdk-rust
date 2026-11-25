//! An agent with a tool that gets a machine-to-machine OAuth2 token from AgentCore Identity.
//!
//! The token belongs to an OAuth2 credential provider of AgentCore Identity with the
//! client credentials grant. Name the provider in `OAUTH2_PROVIDER` and a scope of
//! its resource server in `OAUTH2_SCOPE`. AgentCore Runtime sends a workload access
//! token with an invocation whose caller names a user: a `runtimeUserId` with IAM
//! authorization, or a JWT. The request for the token uses it.
//!
//! The Strands Agents SDK writes the agent. It runs each tool call on a task of its
//! own, and the request context of this SDK belongs to the task of the invocation.
//! So the tool carries the `RequestContext` and enters it again with `context::scope`.
//!
//! Run it with
//! `OAUTH2_PROVIDER=my-provider OAUTH2_SCOPE=orders/read cargo run --example oauth2-m2m`,
//! then:
//!
//! ```text
//! curl -s localhost:8080/invocations \
//!   -H 'X-Amzn-Bedrock-AgentCore-Runtime-Session-Id: local-session' \
//!   -H "X-Amz-Bedrock-AgentCore-Identity-WAT: $TOKEN" \
//!   -d '{"prompt": "Get a token for the partner service."}'
//! ```
//!
//! `$TOKEN` is a workload access token of a workload identity. The documentation of
//! the `identity` module shows how to create one for local tests. Without the header
//! the tool fails with the error for a missing token, and the agent reports that.

use std::sync::Arc;

use aws_config::BehaviorVersion;
use bedrock_agentcore::{
    RequestContext, context,
    identity::{AuthFlow, IdentityClient},
    runtime::BedrockAgentCoreApp,
};
use serde::Deserialize;
use serde_json::{Value, json};
use strands::{Agent, ToolError, models::bedrock::BedrockModel, tools};

#[derive(Deserialize)]
struct Request {
    prompt: String,
}

/// The tools of one invocation.
struct Partner {
    identity: IdentityClient,
    provider: String,
    scope: String,
    ctx: RequestContext,
}

#[tools]
impl Partner {
    /// Get a machine-to-machine OAuth2 access token for the partner service.
    #[tool]
    async fn partner_token(&self) -> Result<Value, ToolError> {
        let request = self.identity.oauth2_token(&self.provider, AuthFlow::M2m).scopes([&self.scope]);
        // `send` reads the workload access token of the invocation from the context.
        let token = context::scope(self.ctx.clone(), request.send())
            .await
            .map_err(|error| ToolError::msg(error.to_string()))?;
        // Give `token.expose()` to the client of the service that needs it. The token
        // stays out of the tool result, so the model and the logs never see it.
        Ok(json!({ "access_token_length": token.expose().len() }))
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt().with_ansi(false).init();
    let provider = std::env::var("OAUTH2_PROVIDER")
        .map_err(|_| "set OAUTH2_PROVIDER to the name of an OAuth2 credential provider")?;
    let scope = std::env::var("OAUTH2_SCOPE").map_err(|_| "set OAUTH2_SCOPE to a scope of its resource server")?;

    // One client and one model for all invocations. The client holds no token.
    let config = aws_config::load_defaults(BehaviorVersion::latest()).await;
    let identity = IdentityClient::new(&config);
    let model = BedrockModel::builder().model_id("global.anthropic.claude-sonnet-4-6").max_tokens(4096).build();

    let handle = move |request: Request, ctx: RequestContext| {
        let partner =
            Arc::new(Partner { identity: identity.clone(), provider: provider.clone(), scope: scope.clone(), ctx });
        let model = model.clone();
        async move {
            let mut agent = Agent::builder()
                .model(model)
                .system_prompt(
                    "You get credentials for the partner service with your tools. Report what each tool returned.",
                )
                .tools(partner.tools())
                .printer(false)
                .build()?;
            let result = agent.invoke(request.prompt).await?;
            agent.shutdown().await?;
            Ok::<Value, strands::Error>(json!({ "result": result.to_string() }))
        }
    };
    BedrockAgentCoreApp::builder().invocation(handle).build()?.run().await?;
    Ok(())
}
