//! A Strands agent whose tools get credentials from AgentCore Identity.
//!
//! `partner_api_key` gets the key of an API key credential provider. `partner_token`
//! gets a machine-to-machine token of an OAuth2 credential provider. Name the
//! providers in `API_KEY_PROVIDER` and `OAUTH2_PROVIDER`, and a scope of the OAuth2
//! resource server in `OAUTH2_SCOPE`.
//!
//! Both requests use the workload access token of the invocation, which this SDK
//! keeps in the request context of the invocation's task. Strands runs each tool
//! call on a task of its own, so the tools carry the `RequestContext` and enter it
//! again with `context::scope`.
//!
//! Run it with
//! `API_KEY_PROVIDER=my-key OAUTH2_PROVIDER=my-oauth OAUTH2_SCOPE=orders/read cargo run --bin identity`,
//! then:
//!
//! ```text
//! curl -s localhost:8080/invocations \
//!   -H 'X-Amzn-Bedrock-AgentCore-Runtime-Session-Id: local-session' \
//!   -H "X-Amz-Bedrock-AgentCore-Identity-WAT: $TOKEN" \
//!   -d '{"prompt": "Get the partner API key and a partner token."}'
//! ```
//!
//! `$TOKEN` is a workload access token of your workload identity. On AgentCore
//! Runtime every invocation carries one. Without it the tools fail with the error for
//! a missing token, and the agent reports that.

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
    ctx: RequestContext,
}

#[tools]
impl Partner {
    /// Get the API key of the partner service.
    #[tool]
    async fn partner_api_key(&self) -> Result<Value, ToolError> {
        let provider = variable("API_KEY_PROVIDER")?;
        let key = context::scope(self.ctx.clone(), self.identity.api_key(provider).send())
            .await
            .map_err(|error| ToolError::msg(error.to_string()))?;
        // Give `key.expose()` to the client of the service that needs it. The key
        // stays out of the tool result, so the model and the logs never see it.
        Ok(json!({ "api_key_length": key.expose().len() }))
    }

    /// Get a machine-to-machine OAuth2 access token for the partner service.
    #[tool]
    async fn partner_token(&self) -> Result<Value, ToolError> {
        let request =
            self.identity.oauth2_token(variable("OAUTH2_PROVIDER")?, AuthFlow::M2m).scopes([variable("OAUTH2_SCOPE")?]);
        let token = context::scope(self.ctx.clone(), request.send())
            .await
            .map_err(|error| ToolError::msg(error.to_string()))?;
        Ok(json!({ "access_token_length": token.expose().len() }))
    }
}

fn variable(name: &str) -> Result<String, ToolError> {
    std::env::var(name).map_err(|_| ToolError::msg(format!("{name} is not set")))
}

#[tokio::main]
async fn main() -> Result<(), bedrock_agentcore::Error> {
    tracing_subscriber::fmt().with_ansi(false).init();
    // One client and one model for all invocations. The client holds no token.
    let config = aws_config::load_defaults(BehaviorVersion::latest()).await;
    let identity = IdentityClient::new(&config);
    let model = BedrockModel::builder().model_id("global.anthropic.claude-sonnet-4-6").max_tokens(4096).build();

    let handle = move |request: Request, ctx: RequestContext| {
        let partner = Arc::new(Partner { identity: identity.clone(), ctx });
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
    BedrockAgentCoreApp::builder().invocation(handle).build()?.run().await
}
