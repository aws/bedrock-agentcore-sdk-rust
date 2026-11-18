//! Invokes the deployed agent through the AgentCore InvokeAgentRuntime API.
//!
//! Settings: `AGENT_RUNTIME_ARN`, `EXPECTED_REVISION` and AWS credentials with
//! a region.

use agentcore_integration_tests::required_env;
use aws_sdk_bedrockagentcore::{Client, primitives::Blob};
use serde_json::{Value, json};

#[tokio::test]
async fn deployed_echo_agent_returns_payload_session_and_revision() {
    let arn = required_env("AGENT_RUNTIME_ARN");
    let revision = required_env("EXPECTED_REVISION");
    let client = Client::new(&aws_config::load_from_env().await);
    let session = format!("live-{}", uuid::Uuid::new_v4());
    let payload = json!({ "prompt": "hello", "nested": { "n": 1 } });

    let output = client
        .invoke_agent_runtime()
        .agent_runtime_arn(arn)
        .runtime_session_id(&session)
        .content_type("application/json")
        .accept("application/json")
        .payload(Blob::new(payload.to_string()))
        .send()
        .await
        .unwrap_or_else(|error| {
            panic!("InvokeAgentRuntime failed: {:?}", aws_sdk_bedrockagentcore::error::DisplayErrorContext(error))
        });
    assert_eq!(output.status_code, Some(200));
    assert_eq!(output.runtime_session_id.as_deref(), Some(session.as_str()));
    let body = output.response.collect().await.unwrap().into_bytes();
    let reply: Value = serde_json::from_slice(&body).unwrap_or_else(|error| panic!("{error}: {body:?}"));

    assert_eq!(reply["echo"], payload);
    assert_eq!(reply["session_id"], session.as_str());
    assert_eq!(reply["revision"], revision.as_str());
    assert!(reply["request_id"].as_str().is_some_and(|id| !id.is_empty()), "{reply}");
}
