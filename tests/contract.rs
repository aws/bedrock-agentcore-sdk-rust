//! Contract tests over a real socket.

use std::{
    net::SocketAddr,
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use bedrock_agentcore::{
    ErrorKind, RequestContext,
    runtime::{BedrockAgentCoreApp, Builder, Response},
};
use reqwest::{Client, StatusCode, header::CONTENT_TYPE};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::{
    sync::{Notify, mpsc, oneshot},
    task::JoinHandle,
    time::timeout,
};

const SESSION: &str = "x-amzn-bedrock-agentcore-runtime-session-id";
const REQUEST_ID: &str = "x-amzn-bedrock-agentcore-runtime-request-id";
const MISSING_SESSION: &str =
    "Missing sessionId. Provide via x-amzn-bedrock-agentcore-runtime-session-id header or request body.";

type BoxError = Box<dyn std::error::Error + Send + Sync>;

async fn echo(payload: Value, ctx: RequestContext) -> Result<Value, BoxError> {
    Ok(json!({ "echo": payload, "session_id": ctx.session_id(), "request_id": ctx.request_id() }))
}

#[derive(Deserialize)]
struct Prompt {
    prompt: String,
}

async fn typed(request: Prompt) -> Result<String, BoxError> {
    match request.prompt.as_str() {
        "fail" => Err("the model is unavailable".into()),
        prompt => Ok(prompt.to_uppercase()),
    }
}

async fn value_or_response(request: Prompt) -> Result<Response, BoxError> {
    Ok(match request.prompt.as_str() {
        "number" => Response::json(7),
        // JSON object keys must be strings, so this map fails to serialize.
        "unserializable" => Response::json(std::collections::BTreeMap::from([((1u8, 2u8), 3u8)])),
        prompt => Response::json(json!({ "text": prompt })),
    })
}

const DEADLINE: Duration = Duration::from_secs(10);

fn client() -> Client {
    Client::builder().timeout(DEADLINE).build().unwrap()
}

/// A served app that the test owns. Every test ends with [`Server::stop`].
struct Server {
    base: String,
    shutdown: oneshot::Sender<()>,
    task: JoinHandle<Result<(), bedrock_agentcore::Error>>,
}

impl Server {
    async fn start(builder: Builder) -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let (shutdown, signal) = oneshot::channel();
        let app = builder.build().unwrap();
        let task = tokio::spawn(app.serve_with_shutdown(listener, async move {
            let _ = signal.await;
        }));
        Self { base, shutdown, task }
    }

    async fn stop(self) {
        self.shutdown.send(()).unwrap();
        timeout(DEADLINE, self.task).await.expect("server did not stop").unwrap().unwrap();
    }

    async fn invoke(&self, headers: &[(&str, &str)], body: impl Into<reqwest::Body>) -> (StatusCode, Value) {
        let mut request = client().post(format!("{}/invocations", self.base)).body(body);
        for (name, value) in headers {
            request = request.header(*name, *value);
        }
        let response = request.send().await.unwrap();
        let status = response.status();
        assert_eq!(response.headers()[CONTENT_TYPE], "application/json", "status {status}");
        (status, response.json().await.unwrap())
    }

    async fn ping(&self) -> Value {
        let response = client().get(format!("{}/ping", self.base)).send().await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()[CONTENT_TYPE], "application/json");
        response.json().await.unwrap()
    }
}

#[tokio::test]
async fn session_and_request_id_reach_the_handler() {
    let server = Server::start(BedrockAgentCoreApp::builder().invocation(echo)).await;
    let both = r#"{"sessionId":"from-body","n":1}"#;
    let body_only = r#"{"sessionId":"from-body"}"#;
    // (session header, body, expected session)
    let cases = [
        (Some("from-header"), both, "from-header"),
        (None, body_only, "from-body"),
        (Some(""), body_only, "from-body"),
    ];
    for (header, body, session) in cases {
        let mut headers = vec![(REQUEST_ID, "req-1")];
        headers.extend(header.map(|value| (SESSION, value)));
        let (status, reply) = server.invoke(&headers, body).await;
        assert_eq!(status, StatusCode::OK);
        let echoed: Value = serde_json::from_str(body).unwrap();
        assert_eq!(reply, json!({ "echo": echoed, "session_id": session, "request_id": "req-1" }));
    }
    server.stop().await;
}

#[tokio::test]
async fn missing_or_empty_request_id_is_generated_per_request() {
    let server = Server::start(BedrockAgentCoreApp::builder().invocation(echo)).await;
    let mut generated = Vec::new();
    for headers in [vec![(SESSION, "s")], vec![(SESSION, "s"), (REQUEST_ID, "")]] {
        let (_, reply) = server.invoke(&headers, "{}").await;
        let id: uuid::Uuid = reply["request_id"].as_str().unwrap().parse().unwrap();
        assert_eq!(id.get_version_num(), 4);
        generated.push(id);
    }
    assert_ne!(generated[0], generated[1]);
    server.stop().await;
}

#[tokio::test]
async fn rejections_follow_the_documented_order() {
    let server = Server::start(BedrockAgentCoreApp::builder().invocation(typed).body_limit(64)).await;
    let session = [(SESSION, "s")];
    let at_limit = format!(r#"{{"prompt":"{}"}}"#, "a".repeat(64 - 13));
    let over_limit = format!(r#"{{"prompt":"{}"}}"#, "a".repeat(64 - 12));
    // (headers, body, status, error, has details)
    type Case<'a> = (&'a [(&'a str, &'a str)], &'a str, StatusCode, &'a str, bool);
    let cases: [Case; 10] = [
        (&[], "{not json", StatusCode::BAD_REQUEST, "Invalid JSON", true),
        (&session, "", StatusCode::BAD_REQUEST, "Invalid JSON", true),
        (&[], r#"{"wrong":"shape"}"#, StatusCode::BAD_REQUEST, MISSING_SESSION, false),
        (&[], r#"{"sessionId":""}"#, StatusCode::BAD_REQUEST, MISSING_SESSION, false),
        (&[], r#"{"sessionId":42}"#, StatusCode::BAD_REQUEST, MISSING_SESSION, false),
        (&[], r#"["sessionId"]"#, StatusCode::BAD_REQUEST, MISSING_SESSION, false),
        (&session, r#"{"wrong":"shape"}"#, StatusCode::BAD_REQUEST, "Invalid request body format", true),
        (&session, r#"{"prompt":"fail"}"#, StatusCode::INTERNAL_SERVER_ERROR, "the model is unavailable", false),
        (&session, &over_limit, StatusCode::PAYLOAD_TOO_LARGE, "Request body is too large", false),
        (&[], &over_limit, StatusCode::PAYLOAD_TOO_LARGE, "Request body is too large", false),
    ];
    for (headers, body, status, error, has_details) in cases {
        let (actual, reply) = server.invoke(headers, body.to_owned()).await;
        assert_eq!((actual, reply["error"].as_str()), (status, Some(error)), "body {body}");
        assert_eq!(reply.get("details").is_some_and(Value::is_string), has_details, "body {body}");
    }

    assert_eq!(at_limit.len(), 64);
    let (status, reply) = server.invoke(&session, at_limit).await;
    assert_eq!((status, reply), (StatusCode::OK, json!("A".repeat(64 - 13))));
    server.stop().await;
}

#[tokio::test]
async fn handler_signatures() {
    let closure = |request: Prompt, ctx: RequestContext| async move {
        Ok::<_, std::convert::Infallible>(format!("{} in {}", request.prompt, ctx.session_id()))
    };
    let cases = [
        (BedrockAgentCoreApp::builder().invocation(typed), "hi", json!("HI")),
        (BedrockAgentCoreApp::builder().invocation(closure), "hi", json!("hi in s")),
        (BedrockAgentCoreApp::builder().invocation(value_or_response), "hi", json!({ "text": "hi" })),
        (BedrockAgentCoreApp::builder().invocation(value_or_response), "number", json!(7)),
    ];
    for (builder, prompt, expected) in cases {
        let server = Server::start(builder).await;
        let (status, reply) = server.invoke(&[(SESSION, "s")], json!({ "prompt": prompt }).to_string()).await;
        assert_eq!((status, reply), (StatusCode::OK, expected));
        server.stop().await;
    }
}

#[tokio::test]
async fn serialization_failure_is_a_json_500_and_the_server_keeps_working() {
    let server = Server::start(BedrockAgentCoreApp::builder().invocation(value_or_response)).await;
    let invoke = |prompt: &'static str| server.invoke(&[(SESSION, "s")], json!({ "prompt": prompt }).to_string());

    let failed = (StatusCode::INTERNAL_SERVER_ERROR, json!({ "error": "Failed to serialize response" }));
    assert_eq!(invoke("unserializable").await, failed);
    assert_eq!(invoke("hi").await, (StatusCode::OK, json!({ "text": "hi" })));
    server.stop().await;
}

#[tokio::test]
async fn idle_ping_is_healthy_with_a_stable_timestamp() {
    let now = || SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs();
    let before = now();
    let server = Server::start(BedrockAgentCoreApp::builder().invocation(echo)).await;
    let first = server.ping().await;
    assert_eq!(first["status"], "Healthy");
    let time = first["time_of_last_update"].as_u64().unwrap();
    assert!((before..=now()).contains(&time), "{time} is not Unix seconds near {before}");

    // The clock must move to a new second to show that the timestamp does not follow it.
    tokio::time::sleep(Duration::from_millis(1100)).await;
    server.invoke(&[(SESSION, "s")], "{}").await;
    assert_eq!(server.ping().await, first);
    server.stop().await;
}

#[tokio::test]
async fn shutdown_waits_for_an_in_flight_invocation() {
    let (entered_tx, mut entered) = mpsc::channel::<()>(1);
    let release = Arc::new(Notify::new());
    let handler = {
        let release = release.clone();
        move |payload: Value| {
            let (entered_tx, release) = (entered_tx.clone(), release.clone());
            async move {
                entered_tx.send(()).await?;
                release.notified().await;
                Ok::<_, BoxError>(payload)
            }
        }
    };
    let Server { base, shutdown, mut task } = Server::start(BedrockAgentCoreApp::builder().invocation(handler)).await;
    let request = client().post(format!("{base}/invocations")).header(SESSION, "s").body(r#"{"n":1}"#);
    let in_flight = tokio::spawn(request.send());
    timeout(DEADLINE, entered.recv()).await.expect("handler did not start").unwrap();

    shutdown.send(()).unwrap();
    // The server must still be draining. This interval is the behavior under test.
    assert!(timeout(Duration::from_millis(200), &mut task).await.is_err(), "server stopped during a request");

    release.notify_one();
    let response = in_flight.await.unwrap().unwrap();
    assert_eq!((response.status(), response.json::<Value>().await.unwrap()), (StatusCode::OK, json!({ "n": 1 })));
    timeout(DEADLINE, task).await.expect("server did not stop").unwrap().unwrap();
    assert!(client().get(format!("{base}/ping")).send().await.is_err(), "server still accepts connections");
}

#[tokio::test]
async fn run_binds_the_configured_address_and_reports_an_occupied_one() {
    let occupied = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr: SocketAddr = occupied.local_addr().unwrap();

    let error = BedrockAgentCoreApp::builder().invocation(echo).bind(addr).build().unwrap().run().await.unwrap_err();
    assert_eq!(error.kind(), ErrorKind::Bind);
    assert!(error.to_string().contains(&addr.to_string()), "{error}");

    // `run` stops only on a process signal, so this test aborts and awaits its task.
    drop(occupied);
    let task = tokio::spawn(BedrockAgentCoreApp::builder().invocation(echo).bind(addr).build().unwrap().run());
    let deadline = tokio::time::Instant::now() + DEADLINE;
    while client().get(format!("http://{addr}/ping")).send().await.is_err() {
        assert!(tokio::time::Instant::now() < deadline && !task.is_finished(), "server did not start on {addr}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
}

#[test]
fn build_requires_an_invocation_handler() {
    let error = BedrockAgentCoreApp::builder().build().unwrap_err();
    assert_eq!(error.kind(), ErrorKind::InvalidConfig);
}
