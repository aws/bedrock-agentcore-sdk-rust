//! Behavior of the routes, driven in process without a socket.

use std::{
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use axum::{
    Router,
    body::{Body, Bytes},
    http::{HeaderMap, Request, StatusCode, header::CONTENT_TYPE},
};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::Barrier;
use tower::ServiceExt;

use super::{BedrockAgentCoreApp, Builder, Response};
use crate::{ErrorKind, RequestContext, context};

const SESSION: &str = "x-amzn-bedrock-agentcore-runtime-session-id";
const REQUEST_ID: &str = "x-amzn-bedrock-agentcore-runtime-request-id";
const WAT: &str = "x-amz-bedrock-agentcore-identity-wat";
const LEGACY_WAT: &str = "workloadaccesstoken";
const CUSTOM: &str = "x-amzn-bedrock-agentcore-runtime-custom-tenant";
const MISSING_SESSION: &str =
    "Missing sessionId. Provide via x-amzn-bedrock-agentcore-runtime-session-id header or request body.";

type BoxError = Box<dyn std::error::Error + Send + Sync>;

/// The routes of a built app. Requests go straight to the router.
struct App(Router);

impl App {
    fn new(builder: Builder) -> Self {
        Self(builder.build().unwrap().router())
    }

    async fn send(
        &self,
        method: &str,
        path: &str,
        headers: &[(&str, &str)],
        body: impl Into<Body>,
    ) -> axum::response::Response {
        let mut request = Request::builder().method(method).uri(path);
        for (name, value) in headers {
            request = request.header(*name, *value);
        }
        self.0.clone().oneshot(request.body(body.into()).unwrap()).await.unwrap()
    }

    /// Sends a request and collects the reply.
    async fn fetch(
        &self,
        method: &str,
        path: &str,
        headers: &[(&str, &str)],
        body: impl Into<Body>,
    ) -> (u16, HeaderMap, Bytes) {
        let response = self.send(method, path, headers, body).await;
        let (parts, body) = response.into_parts();
        (parts.status.as_u16(), parts.headers, axum::body::to_bytes(body, usize::MAX).await.unwrap())
    }

    /// Posts an invocation and expects a JSON reply.
    async fn invoke(&self, headers: &[(&str, &str)], body: impl Into<Body>) -> (StatusCode, Value) {
        let response = self.send("POST", "/invocations", headers, body).await;
        let status = response.status();
        assert_eq!(response.headers()[CONTENT_TYPE], "application/json", "status {status}");
        let body = axum::body::to_bytes(response.into_body(), usize::MAX).await.unwrap();
        (status, serde_json::from_slice(&body).unwrap())
    }

    async fn ping(&self) -> Value {
        let (status, body) = {
            let response = self.send("GET", "/ping", &[], Body::empty()).await;
            assert_eq!(response.headers()[CONTENT_TYPE], "application/json");
            (response.status(), axum::body::to_bytes(response.into_body(), usize::MAX).await.unwrap())
        };
        assert_eq!(status, StatusCode::OK);
        serde_json::from_slice(&body).unwrap()
    }
}

async fn echo(payload: Value, ctx: RequestContext) -> Result<Value, BoxError> {
    Ok(json!({ "echo": payload, "session_id": ctx.session_id(), "request_id": ctx.request_id() }))
}

/// Reports the context from both sources: the handler argument and the ambient accessor.
fn describe(ctx: &RequestContext) -> Value {
    let headers: serde_json::Map<_, _> =
        ctx.headers().iter().map(|(name, value)| (name.to_string(), json!(value.to_str().unwrap()))).collect();
    json!({
        "session_id": ctx.session_id(),
        "request_id": ctx.request_id(),
        "workload_access_token": ctx.workload_access_token().map(|token| token.expose()),
        "oauth2_callback_url": ctx.oauth2_callback_url(),
        "headers": headers,
    })
}

async fn context_report(_payload: Value, ctx: RequestContext) -> Result<Value, BoxError> {
    let ambient = context::current().ok_or("no ambient context in the handler")?;
    assert_eq!(describe(&ambient), describe(&ctx));
    Ok(describe(&ctx))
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

#[tokio::test]
async fn session_and_request_id_reach_the_handler() {
    let app = App::new(BedrockAgentCoreApp::builder().invocation(echo));
    let both = r#"{"sessionId":"from-body","n":1}"#;
    let body_only = r#"{"sessionId":"from-body"}"#;
    // (session header, body, expected session)
    let cases = [
        (Some("from-header"), both, "from-header"),
        (None, body_only, "from-body"),
        (Some(""), body_only, "from-body"),
        // The value is used as given. The server does not trim it or check its length.
        (None, r#"{"sessionId":" "}"#, " "),
    ];
    for (header, body, session) in cases {
        let mut headers = vec![(REQUEST_ID, "req-1")];
        headers.extend(header.map(|value| (SESSION, value)));
        let (status, reply) = app.invoke(&headers, body).await;
        assert_eq!(status, StatusCode::OK);
        let echoed: Value = serde_json::from_str(body).unwrap();
        assert_eq!(reply, json!({ "echo": echoed, "session_id": session, "request_id": "req-1" }));
    }
}

#[tokio::test]
async fn missing_or_empty_request_id_is_generated_per_request() {
    let app = App::new(BedrockAgentCoreApp::builder().invocation(echo));
    let mut generated = Vec::new();
    for headers in [vec![(SESSION, "s")], vec![(SESSION, "s"), (REQUEST_ID, "")]] {
        let (_, reply) = app.invoke(&headers, "{}").await;
        let id: uuid::Uuid = reply["request_id"].as_str().unwrap().parse().unwrap();
        assert_eq!(id.get_version_num(), 4);
        generated.push(id);
    }
    assert_ne!(generated[0], generated[1]);
}

#[tokio::test]
async fn rejections_follow_the_documented_order() {
    let app = App::new(BedrockAgentCoreApp::builder().invocation(typed).body_limit(64));
    let session = [(SESSION, "s")];
    let at_limit = format!(r#"{{"prompt":"{}"}}"#, "a".repeat(64 - 13));
    let over_limit = format!(r#"{{"prompt":"{}"}}"#, "a".repeat(64 - 12));
    // (headers, body, status, error, has details)
    type Case<'a> = (&'a [(&'a str, &'a str)], &'a str, StatusCode, &'a str, bool);
    let cases: [Case; 13] = [
        (&[], "{not json", StatusCode::BAD_REQUEST, "Invalid JSON", true),
        (&session, "", StatusCode::BAD_REQUEST, "Invalid JSON", true),
        (&[], r#"{"wrong":"shape"}"#, StatusCode::BAD_REQUEST, MISSING_SESSION, false),
        (&[], r#"{"sessionId":""}"#, StatusCode::BAD_REQUEST, MISSING_SESSION, false),
        (&[], r#"{"sessionId":42}"#, StatusCode::BAD_REQUEST, MISSING_SESSION, false),
        (&[], r#"{"sessionId":true}"#, StatusCode::BAD_REQUEST, MISSING_SESSION, false),
        (&[], r#"{"sessionId":null}"#, StatusCode::BAD_REQUEST, MISSING_SESSION, false),
        (&[], r#"{"sessionId":{"id":"s"}}"#, StatusCode::BAD_REQUEST, MISSING_SESSION, false),
        (&[], r#"["sessionId"]"#, StatusCode::BAD_REQUEST, MISSING_SESSION, false),
        (&session, r#"{"wrong":"shape"}"#, StatusCode::BAD_REQUEST, "Invalid request body format", true),
        (&session, r#"{"prompt":"fail"}"#, StatusCode::INTERNAL_SERVER_ERROR, "the model is unavailable", false),
        (&session, &over_limit, StatusCode::PAYLOAD_TOO_LARGE, "Request body is too large", false),
        (&[], &over_limit, StatusCode::PAYLOAD_TOO_LARGE, "Request body is too large", false),
    ];
    for (headers, body, status, error, has_details) in cases {
        let (actual, reply) = app.invoke(headers, body.to_owned()).await;
        assert_eq!((actual, reply["error"].as_str()), (status, Some(error)), "body {body}");
        assert_eq!(reply.get("details").is_some_and(Value::is_string), has_details, "body {body}");
    }

    assert_eq!(at_limit.len(), 64);
    let (status, reply) = app.invoke(&session, at_limit).await;
    assert_eq!((status, reply), (StatusCode::OK, json!("A".repeat(64 - 13))));
}

#[tokio::test]
async fn context_holds_identity_fields_and_only_allowlisted_headers() {
    let app = App::new(BedrockAgentCoreApp::builder().invocation(context_report));
    let base = [(SESSION, "s"), (REQUEST_ID, "r")];
    // (identity headers, expected token, expected callback URL)
    type Case<'a> = (&'a [(&'a str, &'a str)], Option<&'a str>, Option<&'a str>);
    let cases: [Case; 5] = [
        (&[(WAT, "preferred"), (LEGACY_WAT, "legacy")], Some("preferred"), None),
        (&[(WAT, ""), (LEGACY_WAT, "legacy")], Some("legacy"), None),
        (
            &[(LEGACY_WAT, "legacy"), ("oauth2callbackurl", "https://example.com/cb")],
            Some("legacy"),
            Some("https://example.com/cb"),
        ),
        (&[(LEGACY_WAT, "")], None, None),
        (&[], None, None),
    ];
    for (identity, token, callback) in cases {
        let (status, reply) = app.invoke(&[&base[..], identity].concat(), "{}").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!((reply["workload_access_token"].as_str(), reply["oauth2_callback_url"].as_str()), (token, callback));
        // Of these headers, only a non-empty preferred token header is forwarded.
        let forwarded = identity.iter().filter(|(name, value)| *name == WAT && !value.is_empty());
        let expected: serde_json::Map<_, _> = forwarded.map(|(name, value)| (name.to_string(), json!(value))).collect();
        assert_eq!(reply["headers"], Value::Object(expected), "{identity:?}");
    }

    let headers = [
        (SESSION, "s"),
        ("authorization", "Bearer abc"),
        (CUSTOM, "a"),
        (CUSTOM, ""),
        (CUSTOM, "b"),
        ("x-amzn-bedrock-agentcore-runtime-other", "no"),
        ("x-amzn-trace-id", "no"),
        ("cookie", "no"),
        ("x-custom", "no"),
    ];
    let (_, reply) = app.invoke(&headers, "{}").await;
    assert_eq!(reply["headers"], json!({ "authorization": "Bearer abc", CUSTOM: "a, b" }));
}

/// Two invocations are inside their handlers at the same time, on one app or on two.
#[tokio::test]
async fn interleaved_invocations_keep_their_own_context() {
    for two_apps in [false, true] {
        let barrier = Arc::new(Barrier::new(2));
        let handler = move |_payload: Value| {
            let barrier = barrier.clone();
            async move {
                barrier.wait().await;
                // Each handler resumes after the other one has entered its own context.
                Ok::<_, BoxError>(describe(&context::current().ok_or("no ambient context")?))
            }
        };
        let first = App::new(BedrockAgentCoreApp::builder().invocation(handler.clone()));
        let second = if two_apps { Some(App::new(BedrockAgentCoreApp::builder().invocation(handler))) } else { None };

        let with_token = [(SESSION, "session-a"), (REQUEST_ID, "request-a"), (WAT, "token-a"), (CUSTOM, "a")];
        let without_token = [(SESSION, "session-b"), (REQUEST_ID, "request-b")];
        let (a, b) = tokio::join!(
            first.invoke(&with_token, "{}"),
            second.as_ref().unwrap_or(&first).invoke(&without_token, "{}")
        );
        let expected_a = json!({
            "session_id": "session-a", "request_id": "request-a", "workload_access_token": "token-a",
            "oauth2_callback_url": null, "headers": { WAT: "token-a", CUSTOM: "a" },
        });
        let expected_b = json!({
            "session_id": "session-b", "request_id": "request-b", "workload_access_token": null,
            "oauth2_callback_url": null, "headers": {},
        });
        assert_eq!((a, b), ((StatusCode::OK, expected_a), (StatusCode::OK, expected_b)), "two apps: {two_apps}");
    }
}

#[derive(Deserialize)]
struct Command {
    reply: String,
    #[serde(default)]
    big: u64,
}

/// One handler that produces each kind of reply.
async fn replies(command: Command) -> Result<Response, BoxError> {
    Ok(match command.reply.as_str() {
        "string" => Response::json("line 1\n\"quoted\""),
        "object" => Response::json(json!({ "a": [1, null] })),
        "null" => Response::json(()),
        "created" => Response::with_status(StatusCode::CREATED, json!({ "id": 7 })),
        "unprocessable" => Response::with_status(StatusCode::UNPROCESSABLE_ENTITY, "bad input"),
        "raw" => Response::from_http(
            axum::http::Response::builder()
                .status(StatusCode::ACCEPTED)
                .header("content-type", "application/x-custom")
                .header("x-agent", "raw")
                .body(vec![0u8, 159, 255].into())?,
        ),
        "no-content" => {
            Response::from_http(axum::http::Response::builder().status(StatusCode::NO_CONTENT).body(().into())?)
        }
        "big" => Response::json(command.big),
        "panic" => panic!("SECRET panic detail"),
        other => return Err(format!("unknown reply {other}").into()),
    })
}

#[tokio::test]
async fn replies_are_encoded_by_accept_and_raw_responses_are_not() {
    let app = App::new(BedrockAgentCoreApp::builder().invocation(replies));
    const JSON: &str = "application/json";
    const TEXT: &str = "text/plain; charset=utf-8";
    const BINARY: &str = "application/octet-stream";
    let string_json = r#""line 1\n\"quoted\"""#.as_bytes();
    // (reply, Accept, status, content type, body)
    type Case<'a> = (&'a str, Option<&'a str>, u16, &'a str, &'a [u8]);
    let cases: [Case; 14] = [
        ("string", None, 200, JSON, string_json),
        ("string", Some("text/plain"), 200, TEXT, b"line 1\n\"quoted\""),
        ("string", Some("application/octet-stream"), 200, BINARY, string_json),
        ("object", Some("*/*"), 200, JSON, br#"{"a":[1,null]}"#),
        ("object", Some("text/plain"), 200, TEXT, br#"{"a":[1,null]}"#),
        ("object", Some("application/octet-stream"), 200, BINARY, br#"{"a":[1,null]}"#),
        ("object", Some("text/html"), 200, JSON, br#"{"a":[1,null]}"#),
        ("object", Some("application/json;q=0, text/plain"), 200, TEXT, br#"{"a":[1,null]}"#),
        ("null", Some("text/plain"), 200, TEXT, b"null"),
        ("created", None, 201, JSON, br#"{"id":7}"#),
        ("unprocessable", Some("text/plain"), 422, TEXT, b"bad input"),
        ("raw", Some("text/plain"), 202, "application/x-custom", &[0, 159, 255]),
        ("raw", None, 202, "application/x-custom", &[0, 159, 255]),
        ("no-content", Some("application/json"), 204, "", b""),
    ];
    for (reply, accept, status, content_type, body) in cases {
        let mut headers = vec![(SESSION, "s")];
        headers.extend(accept.map(|accept| ("accept", accept)));
        let (actual, headers, bytes) =
            app.fetch("POST", "/invocations", &headers, json!({ "reply": reply }).to_string()).await;
        let actual_type = headers.get(CONTENT_TYPE).map_or("", |value| value.to_str().unwrap());
        assert_eq!((actual, actual_type, &*bytes), (status, content_type, body), "reply {reply}, Accept {accept:?}");
    }
    let (_, headers, _) = app.fetch("POST", "/invocations", &[(SESSION, "s")], r#"{"reply":"raw"}"#).await;
    assert_eq!(headers["x-agent"], "raw");
}

#[tokio::test]
async fn request_bodies_are_decoded_strictly_and_content_type_is_not_checked() {
    let app = App::new(BedrockAgentCoreApp::builder().invocation(replies));
    let nested = "[".repeat(200);
    // (headers besides the session, body, status, error)
    type Case<'a> = (&'a [(&'a str, &'a str)], &'a [u8], u16, Option<&'a str>);
    let cases: [Case; 15] = [
        (&[], br#"{"reply":"null"}"#, 200, None),
        (&[("content-type", "application/json; charset=utf-8")], br#"{"reply":"null"}"#, 200, None),
        (&[("content-type", "text/plain")], br#"{"reply":"null"}"#, 200, None),
        (&[("content-encoding", "identity")], br#"{"reply":"null"}"#, 200, None),
        (&[("content-encoding", "Identity")], br#"{"reply":"null"}"#, 200, None),
        (&[("content-encoding", "gzip")], br#"{"reply":"null"}"#, 415, Some("Unsupported Content-Encoding")),
        (&[("content-encoding", "identity, gzip")], br#"{"reply":"null"}"#, 415, Some("Unsupported Content-Encoding")),
        (
            &[("content-encoding", "identity"), ("content-encoding", "gzip")],
            br#"{"reply":"null"}"#,
            415,
            Some("Unsupported Content-Encoding"),
        ),
        // serde ignores unknown fields unless the type opts out.
        (&[], br#"{"reply":"null","extra":true}"#, 200, None),
        (&[], br#"{"big":1}"#, 400, Some("Invalid request body format")),
        (&[], br#"{"reply":"null","reply":"null"}"#, 400, Some("Invalid request body format")),
        (&[], br#"{"reply":"big","big":1.5}"#, 400, Some("Invalid request body format")),
        (&[], b"{\"reply\":\"\xff\"}", 400, Some("Invalid JSON")),
        (&[], nested.as_bytes(), 400, Some("Invalid JSON")),
        (&[], br#"{"reply":"nope"}"#, 500, Some("unknown reply nope")),
    ];
    for (extra, body, status, error) in cases {
        let headers = [&[(SESSION, "s")], extra].concat();
        let (actual, _, bytes) = app.fetch("POST", "/invocations", &headers, body.to_vec()).await;
        let reply: Value = serde_json::from_slice(&bytes).unwrap();
        let body = String::from_utf8_lossy(body);
        assert_eq!((actual, reply.get("error").and_then(Value::as_str)), (status, error), "{extra:?} {body}");
    }

    // The typed field decides the number range: a u64 above i64::MAX survives.
    let (_, big) = app.invoke(&[(SESSION, "s")], r#"{"reply":"big","big":18446744073709551615}"#).await;
    assert_eq!(big, json!(u64::MAX));
}

#[tokio::test]
async fn body_limit_counts_bytes_not_characters() {
    let app = App::new(BedrockAgentCoreApp::builder().invocation(echo).body_limit(32));
    let session = [(SESSION, "s")];
    // "é" is two bytes: 24 bytes of JSON syntax and ASCII, then four or five "é".
    let body = |count: usize| format!(r#"{{"text":"{}{}"}}"#, "a".repeat(13), "é".repeat(count));
    assert_eq!((body(4).len(), body(4).chars().count()), (32, 28));
    assert_eq!(app.invoke(&session, body(4)).await.0, StatusCode::OK);
    assert_eq!(app.invoke(&session, body(5)).await.0, StatusCode::PAYLOAD_TOO_LARGE);
}

/// A body that reports the ambient session each time the server polls it and once
/// more when it is dropped.
struct ContextProbe {
    frames: u8,
    seen_on_drop: Arc<std::sync::Mutex<Option<String>>>,
}

fn ambient_session() -> String {
    context::current().map_or("no context".to_owned(), |ctx| ctx.session_id().to_owned())
}

impl axum::body::HttpBody for ContextProbe {
    type Data = Bytes;
    type Error = std::convert::Infallible;

    fn poll_frame(
        mut self: std::pin::Pin<&mut Self>,
        _cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Result<http_body::Frame<Bytes>, Self::Error>>> {
        if self.frames == 0 {
            return std::task::Poll::Ready(None);
        }
        self.frames -= 1;
        std::task::Poll::Ready(Some(Ok(http_body::Frame::data(Bytes::from(format!("[{}]", ambient_session()))))))
    }
}

impl Drop for ContextProbe {
    fn drop(&mut self) {
        *self.seen_on_drop.lock().unwrap() = Some(ambient_session());
    }
}

#[tokio::test]
async fn raw_streaming_body_sees_the_request_context_while_it_is_read_and_dropped() {
    let seen_on_drop = Arc::new(std::sync::Mutex::new(None));
    let probe = seen_on_drop.clone();
    let handler = move |_payload: Value| {
        let body = Body::new(ContextProbe { frames: 2, seen_on_drop: probe.clone() });
        async move { Ok::<_, BoxError>(Response::from_http(axum::http::Response::new(body))) }
    };
    let app = App::new(BedrockAgentCoreApp::builder().invocation(handler));

    // The handler has returned before the test reads the body.
    let response = app.send("POST", "/invocations", &[(SESSION, "stream-session")], "{}").await;
    assert_eq!(ambient_session(), "no context");
    let body = axum::body::to_bytes(response.into_body(), usize::MAX).await.unwrap();
    assert_eq!(body, "[stream-session][stream-session]");
    assert_eq!(seen_on_drop.lock().unwrap().as_deref(), Some("stream-session"));
}

/// An error whose text cannot be produced.
#[derive(Debug)]
struct PanicsOnDisplay;

impl std::fmt::Display for PanicsOnDisplay {
    fn fmt(&self, _f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        panic!("SECRET display panic")
    }
}

impl std::error::Error for PanicsOnDisplay {}

#[tokio::test]
async fn panic_while_formatting_the_handler_error_is_a_sanitized_500() {
    let handler = |_payload: Value| async { Err::<Value, _>(PanicsOnDisplay) };
    let app = App::new(BedrockAgentCoreApp::builder().invocation(handler));
    let reply = app.invoke(&[(SESSION, "s")], "{}").await;
    assert_eq!(reply, (StatusCode::INTERNAL_SERVER_ERROR, json!({ "error": "Internal error" })));
}

#[tokio::test]
async fn panic_is_a_sanitized_500_and_the_server_keeps_working() {
    let app = App::new(BedrockAgentCoreApp::builder().invocation(replies));
    let session = [(SESSION, "s")];
    let panicked = app.invoke(&session, r#"{"reply":"panic"}"#).await;
    assert_eq!(panicked, (StatusCode::INTERNAL_SERVER_ERROR, json!({ "error": "Internal error" })));
    assert_eq!(app.invoke(&session, r#"{"reply":"object"}"#).await.0, StatusCode::OK);
}

#[tokio::test]
async fn routes_match_exact_paths_and_methods() {
    let app = App::new(BedrockAgentCoreApp::builder().invocation(echo));
    let not_found = Some(json!({ "error": "Not found" }));
    // (method, path, status, Allow header, JSON body)
    let cases = [
        ("GET", "/", 404, None, not_found.clone()),
        ("POST", "/invocations/", 404, None, not_found.clone()),
        ("GET", "/ping/", 404, None, not_found.clone()),
        ("POST", "/Invocations", 404, None, not_found),
        ("GET", "/invocations", 405, Some("POST"), None),
        ("OPTIONS", "/invocations", 405, Some("POST"), None),
        ("POST", "/ping", 405, Some("GET,HEAD"), None),
        ("HEAD", "/ping", 200, None, None),
        ("GET", "/ping?verbose=1", 200, None, Some(app.ping().await)),
        // A query parameter does not supply the session.
        ("POST", "/invocations?sessionId=s", 400, None, Some(json!({ "error": MISSING_SESSION }))),
    ];
    for (method, path, status, allow, body) in cases {
        let (actual, headers, bytes) = app.fetch(method, path, &[], "{}").await;
        let actual_allow = headers.get("allow").map(|value| value.to_str().unwrap());
        assert_eq!((actual, actual_allow), (status, allow), "{method} {path}");
        assert_eq!(serde_json::from_slice::<Value>(&bytes).ok(), body, "{method} {path}: {bytes:?}");
    }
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
        let app = App::new(builder);
        let (status, reply) = app.invoke(&[(SESSION, "s")], json!({ "prompt": prompt }).to_string()).await;
        assert_eq!((status, reply), (StatusCode::OK, expected));
    }
}

#[tokio::test]
async fn serialization_failure_is_a_json_500_and_the_server_keeps_working() {
    let app = App::new(BedrockAgentCoreApp::builder().invocation(value_or_response));
    let invoke = |prompt: &'static str| app.invoke(&[(SESSION, "s")], json!({ "prompt": prompt }).to_string());

    let failed = (StatusCode::INTERNAL_SERVER_ERROR, json!({ "error": "Failed to serialize response" }));
    assert_eq!(invoke("unserializable").await, failed);
    assert_eq!(invoke("hi").await, (StatusCode::OK, json!({ "text": "hi" })));
}

#[tokio::test]
async fn idle_ping_is_healthy_with_a_stable_timestamp() {
    let now = || SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs();
    let before = now();
    let app = App::new(BedrockAgentCoreApp::builder().invocation(echo));
    let first = app.ping().await;
    assert_eq!(first["status"], "Healthy");
    let time = first["time_of_last_update"].as_u64().unwrap();
    assert!((before..=now()).contains(&time), "{time} is not Unix seconds near {before}");

    // The clock must move to a new second to show that the timestamp does not follow it.
    tokio::time::sleep(Duration::from_millis(1100)).await;
    app.invoke(&[(SESSION, "s")], "{}").await;
    assert_eq!(app.ping().await, first);
}

#[test]
fn build_requires_an_invocation_handler() {
    let error = BedrockAgentCoreApp::builder().build().unwrap_err();
    assert_eq!(error.kind(), ErrorKind::InvalidConfig);
}
