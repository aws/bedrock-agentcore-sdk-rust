//! Invokes the deployed agent through the AgentCore InvokeAgentRuntime API.
//!
//! Settings: `AGENT_RUNTIME_ARN`, `EXPECTED_REVISION` and AWS credentials with
//! a region.

use agentcore_integration_tests::required_env;
use aws_sdk_bedrockagentcore::{Client, primitives::Blob};
use serde_json::{Value, json};

const CUSTOM_HEADER: &str = "x-amzn-bedrock-agentcore-runtime-custom-test";

type InvokeError = aws_sdk_bedrockagentcore::error::SdkError<
    aws_sdk_bedrockagentcore::operation::invoke_agent_runtime::InvokeAgentRuntimeError,
    aws_sdk_bedrockagentcore::config::http::HttpResponse,
>;

/// Calls the agent in `session` and returns the content type and body of the reply.
/// `custom` is sent in the custom header that the fixture runtime forwards.
async fn call(
    client: &Client,
    session: &str,
    accept: &str,
    custom: Option<&'static str>,
    payload: Value,
) -> Result<(String, Vec<u8>), Box<InvokeError>> {
    let arn = required_env("AGENT_RUNTIME_ARN");
    let request = client
        .invoke_agent_runtime()
        .agent_runtime_arn(arn)
        .runtime_session_id(session)
        .content_type("application/json")
        .accept(accept)
        .payload(Blob::new(payload.to_string()))
        .customize()
        .mutate_request(move |request| {
            if let Some(custom) = custom {
                request.headers_mut().insert(CUSTOM_HEADER, custom);
            }
        });
    let output = request.send().await.map_err(Box::new)?;
    assert_eq!(output.status_code, Some(200));
    assert_eq!(output.runtime_session_id.as_deref(), Some(session));
    let body = output.response.collect().await.unwrap().into_bytes().to_vec();
    Ok((output.content_type, body))
}

/// Calls the agent and expects a JSON reply.
async fn invoke(client: &Client, session: &str, custom: Option<&'static str>, payload: Value) -> Value {
    let (content_type, body) =
        call(client, session, "application/json", custom, payload).await.unwrap_or_else(|error| {
            panic!("InvokeAgentRuntime failed: {}", aws_sdk_bedrockagentcore::error::DisplayErrorContext(*error))
        });
    assert_eq!(content_type, "application/json");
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

/// AgentCore Runtime does not relay a container reply whose status is not 200. The
/// caller gets HTTP 424 with the container status in the message.
#[tokio::test]
async fn container_statuses_other_than_200_reach_the_caller_as_runtime_client_error() {
    let client = Client::new(&aws_config::load_from_env().await);
    let session = new_session();
    // (request, status that the agent replies with)
    let cases = [
        (json!({ "action": "status", "code": 422 }), 422),
        (json!({ "action": "status", "code": 201 }), 201),
        (json!({ "action": "fail" }), 500),
        (json!({ "action": "panic" }), 500),
        (json!({ "action": "not an action" }), 400),
    ];
    for (payload, status) in cases {
        let error =
            call(&client, &session, "application/json", None, payload.clone()).await.expect_err("expected an error");
        let http_status = error.raw_response().map(|response| response.status().as_u16());
        let service_error = error.into_service_error();
        assert!(service_error.is_runtime_client_error(), "{payload}: {service_error:?}");
        let message = service_error.to_string();
        assert_eq!(http_status, Some(424), "{payload}: {message}");
        assert!(message.contains(&format!("({status})")), "{payload}: {message}");
    }
    // The same session still works after the failures, including the panic.
    assert_eq!(invoke(&client, &session, None, json!({ "n": 1 })).await["echo"], json!({ "n": 1 }));
}

#[tokio::test]
async fn reply_encodings_and_raw_responses_pass_through() {
    let client = Client::new(&aws_config::load_from_env().await);
    let session = new_session();
    // (action, Accept, content type, body)
    let cases = [
        ("text", "text/plain", "text/plain; charset=utf-8", "plain text reply"),
        ("text", "application/json", "application/json", "\"plain text reply\""),
        ("text", "application/octet-stream", "application/octet-stream", "\"plain text reply\""),
        ("raw", "application/json", "application/x-agent-test", "raw reply"),
    ];
    for (action, accept, content_type, body) in cases {
        let reply = call(&client, &session, accept, None, json!({ "action": action })).await.unwrap();
        assert_eq!(reply, (content_type.to_owned(), body.as_bytes().to_vec()), "{action} with Accept {accept}");
    }
}

/// The SDK default limit is 1 MiB. The test agent raises it.
#[tokio::test]
async fn payload_above_the_default_body_limit_is_accepted_when_the_limit_is_raised() {
    let client = Client::new(&aws_config::load_from_env().await);
    let size = 2 * 1024 * 1024;
    let reply = invoke(&client, &new_session(), None, json!({ "action": "size", "data": "x".repeat(size) })).await;
    assert_eq!(reply, json!({ "size": size }));
}
