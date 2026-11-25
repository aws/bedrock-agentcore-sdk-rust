//! Invokes the deployed agent through the AgentCore InvokeAgentRuntime API.
//!
//! Settings: `AGENT_RUNTIME_ARN`, `EXPECTED_REVISION` and AWS credentials with
//! a region.

use std::time::{Duration, Instant};

use agentcore_integration_tests::required_env;
use aws_sdk_bedrockagentcore::{Client, primitives::Blob};
use serde_json::{Value, json};

/// Longer than the idle timeout of the fixture runtime (60 seconds) and the time the
/// service takes to act on it.
const IDLE_WAIT_SECONDS: u64 = 150;
const CUSTOM_HEADER: &str = "x-amzn-bedrock-agentcore-runtime-custom-test";

type InvokeError = aws_sdk_bedrockagentcore::error::SdkError<
    aws_sdk_bedrockagentcore::operation::invoke_agent_runtime::InvokeAgentRuntimeError,
    aws_sdk_bedrockagentcore::config::http::HttpResponse,
>;

async fn collect_coverage(client: &Client, session: &str, user: Option<&str>) {
    if agentcore_integration_tests::coverage_dir().is_none() {
        return;
    }
    let output = client
        .invoke_agent_runtime()
        .agent_runtime_arn(required_env("AGENT_RUNTIME_ARN"))
        .runtime_session_id(session)
        .set_runtime_user_id(user.map(str::to_owned))
        .content_type("application/json")
        .accept("application/json")
        .payload(Blob::new(br#"{"action":"coverage"}"#.to_vec()))
        .send()
        .await
        .expect("could not collect coverage from the tested agent session");
    let body = output.response.collect().await.unwrap().into_bytes();
    let snapshot = serde_json::from_slice(&body).expect("the agent did not return a coverage snapshot");
    agentcore_integration_tests::save_coverage(snapshot);
}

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
    let output = match request.send().await {
        Ok(output) => output,
        Err(error) => {
            collect_coverage(client, session, None).await;
            return Err(Box::new(error));
        }
    };
    assert_eq!(output.status_code, Some(200));
    assert_eq!(output.runtime_session_id.as_deref(), Some(session));
    let body = output.response.collect().await.unwrap().into_bytes().to_vec();
    collect_coverage(client, session, None).await;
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

/// A streaming reply read as SSE records. A chunk from the service can hold part of
/// a record or several records, so bytes are buffered until a record is complete.
struct Events {
    body: aws_sdk_bedrockagentcore::primitives::ByteStream,
    buffer: Vec<u8>,
    client: Client,
    session: String,
}

impl Events {
    /// Starts a streaming invocation of the agent's `stream` action.
    async fn open(client: &Client, session: &str, fields: Value) -> Self {
        let mut payload = json!({ "action": "stream" });
        payload.as_object_mut().unwrap().extend(fields.as_object().unwrap().clone());
        let output = client
            .invoke_agent_runtime()
            .agent_runtime_arn(required_env("AGENT_RUNTIME_ARN"))
            .runtime_session_id(session)
            .content_type("application/json")
            .accept("text/event-stream")
            .payload(Blob::new(payload.to_string()))
            .send()
            .await
            .unwrap_or_else(|error| {
                panic!("InvokeAgentRuntime failed: {}", aws_sdk_bedrockagentcore::error::DisplayErrorContext(error))
            });
        assert!(output.content_type.starts_with("text/event-stream"), "{}", output.content_type);
        Self { body: output.response, buffer: Vec::new(), client: client.clone(), session: session.to_owned() }
    }

    /// The next record without its final blank line, or `None` at the end of the stream.
    async fn next(&mut self) -> Option<String> {
        loop {
            if let Some(end) = self.buffer.windows(2).position(|window| window == b"\n\n") {
                let record: Vec<u8> = self.buffer.drain(..end + 2).take(end).collect();
                return Some(String::from_utf8(record).unwrap());
            }
            let chunk = tokio::time::timeout(Duration::from_secs(60), self.body.next()).await.expect("no data arrived");
            match chunk {
                Some(bytes) => self.buffer.extend_from_slice(&bytes.unwrap()),
                None => {
                    assert!(self.buffer.is_empty(), "the stream ended inside a record: {:?}", self.buffer);
                    collect_coverage(&self.client, &self.session, None).await;
                    return None;
                }
            }
        }
    }

    /// The next data event as JSON. Heartbeat comments before it are counted.
    async fn next_data(&mut self, heartbeats: &mut u32) -> Option<Value> {
        loop {
            let record = self.next().await?;
            match record.strip_prefix("data: ") {
                Some(data) => return Some(serde_json::from_str(data).unwrap()),
                None => {
                    assert_eq!(record, ":", "expected a data event or a heartbeat comment");
                    *heartbeats += 1;
                }
            }
        }
    }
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
/// The fixture runtime has the build warmup hook. AgentCore Runtime called it before
/// the runtime was ready, so a session that has never been warmed itself starts with
/// the state that the memory handler left.
#[tokio::test]
async fn new_session_starts_with_the_state_of_the_memory_warmup() {
    let client = Client::new(&aws_config::load_defaults(aws_config::BehaviorVersion::latest()).await);
    let reply = invoke(&client, &new_session(), None, json!({})).await;
    assert_eq!(reply["warmed"], json!(true), "{reply}");
}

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

/// The agent waits 2.5 seconds before each of 3 items and sends a heartbeat every second.
#[tokio::test]
async fn stream_arrives_one_event_at_a_time_with_heartbeats_in_quiet_intervals() {
    let client = Client::new(&aws_config::load_from_env().await);
    let session = new_session();
    let mut events = Events::open(&client, &session, json!({ "count": 3, "delay_ms": 2500 })).await;

    let (mut heartbeats, mut arrivals) = (0, Vec::new());
    for n in 0..3 {
        let item = events.next_data(&mut heartbeats).await.expect("the stream ended early");
        // The agent read the session from its ambient context while the stream ran.
        assert_eq!(item, json!({ "n": n, "session_id": session }));
        arrivals.push(Instant::now());
    }
    assert_eq!(events.next().await, None);

    // A reply that was buffered until its end would arrive at once.
    for pair in arrivals.windows(2) {
        let gap = pair[1] - pair[0];
        assert!(gap >= Duration::from_millis(1500), "two events arrived {gap:?} apart");
    }
    assert!(heartbeats >= 3, "{heartbeats} heartbeat comments arrived in 7.5 quiet seconds");
}

#[tokio::test]
async fn stream_failure_reaches_the_caller_as_the_final_error_event() {
    let client = Client::new(&aws_config::load_from_env().await);
    let mut events = Events::open(&client, &new_session(), json!({ "count": 5, "fail_at": 2 })).await;
    let mut records = Vec::new();
    while let Some(record) = events.next().await {
        records.push(record);
    }
    records.retain(|record| record != ":");
    let data = |n: u32| events_data(n, &records);
    assert_eq!(records.len(), 3, "{records:?}");
    assert_eq!((data(0), data(1)), (json!(0), json!(1)));
    assert_eq!(records[2], "event: error\ndata: {\"error\":\"deliberate stream failure\"}");
}

fn events_data(index: u32, records: &[String]) -> Value {
    let record = &records[index as usize];
    serde_json::from_str::<Value>(record.strip_prefix("data: ").unwrap()).unwrap()["n"].clone()
}

/// The agent counts the streams whose source is still alive. One session reaches
/// one agent process, so the count belongs to this test.
///
/// AgentCore Runtime does not close its connection to the agent when the caller of
/// InvokeAgentRuntime disconnects: observed on 2026-11-18, it read a 120 second
/// stream to its end. This test therefore does not expect the stream to stop early.
/// It checks that the stream ends by itself, leaves no source behind and leaves the
/// session usable. `tests/contract.rs` and the container test show that the agent
/// drops the source at once when its own connection closes.
#[tokio::test]
async fn stream_whose_caller_disconnects_ends_and_leaves_no_source_behind() {
    let client = Client::new(&aws_config::load_from_env().await);
    let session = new_session();
    let producers =
        || async { invoke(&client, &session, None, json!({ "action": "producers" })).await["active"].clone() };

    // The stream runs for 10 seconds.
    let mut events = Events::open(&client, &session, json!({ "count": 20, "delay_ms": 500 })).await;
    events.next_data(&mut 0).await.expect("the stream ended early");
    assert_eq!(producers().await, json!(1));
    drop(events);
    println!("active stream sources right after the caller disconnected: {}", producers().await);

    let deadline = Instant::now() + Duration::from_secs(60);
    while producers().await != json!(0) {
        assert!(Instant::now() < deadline, "a stream of 10 seconds still has a source after 60 seconds");
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
}

/// Invokes an Identity action of the agent for the test user. AgentCore Runtime then
/// sends the agent a workload access token for that user, which the action uses.
async fn invoke_for_user(client: &Client, payload: Value) -> Value {
    let session = new_session();
    let user = agentcore_integration_tests::identity_fixture::USER_ID;
    let output = client
        .invoke_agent_runtime()
        .agent_runtime_arn(required_env("AGENT_RUNTIME_ARN"))
        .runtime_session_id(&session)
        .runtime_user_id(user)
        .content_type("application/json")
        .accept("application/json")
        .payload(Blob::new(payload.to_string()))
        .send()
        .await
        .unwrap_or_else(|error| {
            panic!("InvokeAgentRuntime: {}", agentcore_integration_tests::identity_fixture::describe(&error))
        });
    assert_eq!(output.status_code, Some(200));
    assert_eq!(output.runtime_session_id.as_deref(), Some(session.as_str()));
    let body = output.response.collect().await.unwrap().into_bytes();
    collect_coverage(client, &session, Some(user)).await;
    serde_json::from_slice(&body).expect("expected a JSON reply from the Identity action")
}

/// E7: the deployed agent gets the API key of the run's provider with the token of
/// its invocation. The agent compares the key and replies with the outcome only.
#[tokio::test]
async fn deployed_agent_gets_the_api_key_with_the_token_of_its_invocation() {
    let client = Client::new(&aws_config::load_from_env().await);
    let names = agentcore_integration_tests::identity_fixture::Names::from_env();
    let action = json!({ "action": "api_key", "provider": names.api_key_provider, "expected": names.synthetic_key });
    assert_eq!(invoke_for_user(&client, action).await, json!({ "matches": true }));
}

/// E5: the deployed agent gets a machine-to-machine token from the run's provider.
#[tokio::test]
async fn deployed_agent_gets_a_machine_to_machine_token_with_the_token_of_its_invocation() {
    let client = Client::new(&aws_config::load_from_env().await);
    let names = agentcore_integration_tests::identity_fixture::Names::from_env();
    let scope = agentcore_integration_tests::identity_fixture::SCOPE;
    let action = json!({ "action": "oauth2_m2m", "provider": names.oauth2_provider, "scopes": [scope] });
    assert_eq!(invoke_for_user(&client, action).await, json!({ "has_token": true }));
}

/// The fixture runtime ends a session that has been idle for 60 seconds. Two sessions
/// wait that long without any invocation, because an invocation would itself keep a
/// session active. The session whose agent tracks a background job must still be the
/// same process afterwards. The session without a job is the control: it shows that
/// the wait was long enough for the service to end an idle session.
#[tokio::test]
async fn background_job_keeps_its_session_beyond_the_idle_timeout() {
    let client = Client::new(&aws_config::load_from_env().await);
    let (busy, idle) = (new_session(), new_session());

    let job = invoke(&client, &busy, None, json!({ "action": "job", "seconds": 600 })).await;
    let control = invoke(&client, &idle, None, json!({ "action": "mark" })).await;
    assert!(job["mark"].is_string() && control["mark"].is_string(), "{job} {control}");

    tokio::time::sleep(Duration::from_secs(IDLE_WAIT_SECONDS)).await;

    let (after_job, after_control) = tokio::join!(
        invoke(&client, &busy, None, json!({ "action": "jobs" })),
        invoke(&client, &idle, None, json!({ "action": "jobs" }))
    );
    assert_eq!(
        after_control["mark"],
        Value::Null,
        "the idle control session was not replaced, so the wait proves nothing"
    );
    assert_eq!(after_job, json!({ "mark": job["mark"], "active": 1, "completed": 0 }));
}

/// The handler blocks its thread for longer than the idle timeout of the fixture
/// runtime (60 seconds) while it tracks its work. The server answers the pings of
/// the service on a thread of its own, so the service reads `HealthyBusy`, keeps the
/// session and relays the reply. With pings that wait for the blocked thread, the
/// service ended such a session and the caller got an error.
#[tokio::test]
async fn handler_that_blocks_its_thread_beyond_the_idle_timeout_gets_its_reply() {
    let client = Client::new(&aws_config::load_from_env().await);
    let reply = invoke(&client, &new_session(), None, json!({ "action": "block", "seconds": 90 })).await;
    // One run: the service did not start the invocation again.
    assert_eq!(reply, json!({ "blocked": 90, "runs": 1 }));
}

/// An invocation that sends no reply data and tracks no work is idle for the
/// service. After the idle timeout of the fixture runtime (60 seconds) the service
/// sends SIGTERM and ends the process about 10 seconds later. The agent has the
/// default grace period, which must end before that: the server then cancels the
/// invocation and its caller gets the `503`.
#[tokio::test]
async fn invocation_that_the_service_ends_gets_the_503_of_the_shutdown_deadline() {
    let client = Client::new(&aws_config::load_from_env().await);
    let payload = json!({ "action": "wait", "seconds": IDLE_WAIT_SECONDS });
    let started = Instant::now();
    // No coverage is collected: the process of this session ends with the reply.
    let error = client
        .invoke_agent_runtime()
        .agent_runtime_arn(required_env("AGENT_RUNTIME_ARN"))
        .runtime_session_id(new_session())
        .content_type("application/json")
        .accept("application/json")
        .payload(Blob::new(payload.to_string()))
        .send()
        .await
        .expect_err("expected an error");
    let (took, service_error) = (started.elapsed(), error.into_service_error());
    assert!(service_error.is_runtime_client_error(), "{service_error:?}");
    assert!(service_error.to_string().contains("(503)"), "after {took:?}: {service_error}");
    assert!(took < Duration::from_secs(IDLE_WAIT_SECONDS), "the reply took {took:?}, as long as the handler");
}

/// StopRuntimeSession ends the process of a session. The next invocation of the
/// same session starts a new process of the composed agent, which works as before.
#[tokio::test]
async fn stopped_session_starts_again_with_a_new_process() {
    let client = Client::new(&aws_config::load_from_env().await);
    let session = new_session();
    let before = invoke(&client, &session, None, json!({ "action": "mark" })).await;
    assert!(before["mark"].is_string(), "{before}");

    client
        .stop_runtime_session()
        .agent_runtime_arn(required_env("AGENT_RUNTIME_ARN"))
        .runtime_session_id(&session)
        .send()
        .await
        .unwrap_or_else(|error| {
            panic!("StopRuntimeSession failed: {}", aws_sdk_bedrockagentcore::error::DisplayErrorContext(error))
        });

    let after = invoke(&client, &session, None, json!({ "action": "jobs" })).await;
    assert_eq!(after, json!({ "mark": null, "active": 0, "completed": 0 }), "the session kept its process");
    assert_eq!(invoke(&client, &session, Some("marker"), json!({ "n": 1 })).await["test_marker"], "marker");
}
