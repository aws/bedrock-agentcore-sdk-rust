//! Invokes the deployed agent through the AgentCore InvokeAgentRuntime API.
//!
//! Settings: `AGENT_RUNTIME_ARN`, `EXPECTED_REVISION` and AWS credentials with
//! a region.

use agentcore_integration_tests::required_env;
use aws_sdk_bedrockagentcore::{Client, primitives::Blob};
use serde_json::{Value, json};

const CUSTOM_HEADER: &str = "x-amzn-bedrock-agentcore-runtime-custom-test";

/// Invokes the agent in `session`. `custom` is sent in the custom header that the
/// fixture runtime is configured to forward.
async fn invoke(client: &Client, session: &str, custom: Option<&'static str>, payload: Value) -> Value {
    let arn = required_env("AGENT_RUNTIME_ARN");
    let request = client
        .invoke_agent_runtime()
        .agent_runtime_arn(arn)
        .runtime_session_id(session)
        .content_type("application/json")
        .accept("application/json")
        .payload(Blob::new(payload.to_string()))
        .customize()
        .mutate_request(move |request| {
            if let Some(custom) = custom {
                request.headers_mut().insert(CUSTOM_HEADER, custom);
            }
        });
    let output = request.send().await.unwrap_or_else(|error| {
        panic!("InvokeAgentRuntime failed: {}", aws_sdk_bedrockagentcore::error::DisplayErrorContext(error))
    });
    assert_eq!(output.status_code, Some(200));
    assert_eq!(output.runtime_session_id.as_deref(), Some(session));
    let body = output.response.collect().await.unwrap().into_bytes();
    serde_json::from_slice(&body).unwrap_or_else(|error| panic!("{error}: {body:?}"))
}

fn new_session() -> String {
    format!("live-{}", uuid::Uuid::new_v4())
}

#[tokio::test]
async fn deployed_echo_agent_returns_payload_session_and_revision() {
    let revision = required_env("EXPECTED_REVISION");
    let client = Client::new(&aws_config::load_from_env().await);
    let session = new_session();
    let payload = json!({ "prompt": "hello", "nested": { "n": 1 } });

    let reply = invoke(&client, &session, None, payload.clone()).await;

    assert_eq!(reply["echo"], payload);
    assert_eq!(reply["session_id"], session.as_str());
    assert_eq!(reply["revision"], revision.as_str());
    assert!(reply["request_id"].as_str().is_some_and(|id| !id.is_empty()), "{reply}");
}

/// AgentCore routes one session to one agent process. These requests therefore show
/// that the process does not carry a header from one request into another.
#[tokio::test]
async fn one_session_keeps_each_request_separate() {
    let client = Client::new(&aws_config::load_from_env().await);
    let session = new_session();
    let mut request_ids = std::collections::HashSet::new();
    let mut check = |reply: Value, marker: Option<&str>, n: u32| {
        assert_eq!(reply["test_marker"].as_str(), marker, "request {n}: {reply}");
        assert_eq!((reply["session_id"].as_str(), &reply["echo"]), (Some(session.as_str()), &json!({ "n": n })));
        assert!(request_ids.insert(reply["request_id"].as_str().unwrap().to_owned()), "repeated request ID: {reply}");
    };

    // One after another: a marker, a different marker, then no header.
    for (n, marker) in [(0, Some("marker-a")), (1, Some("marker-b")), (2, None)] {
        check(invoke(&client, &session, marker, json!({ "n": n })).await, marker, n);
    }

    // At the same time in the same session.
    let (a, b, none) = tokio::join!(
        invoke(&client, &session, Some("marker-a"), json!({ "n": 3 })),
        invoke(&client, &session, Some("marker-b"), json!({ "n": 4 })),
        invoke(&client, &session, None, json!({ "n": 5 }))
    );
    check(a, Some("marker-a"), 3);
    check(b, Some("marker-b"), 4);
    check(none, None, 5);
}
