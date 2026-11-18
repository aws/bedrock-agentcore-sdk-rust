//! Tests that need a real socket: binding, serving, graceful shutdown and raw HTTP.

mod common;

use std::{
    net::SocketAddr,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use bedrock_agentcore::{
    ErrorKind, RequestContext, context,
    runtime::{BedrockAgentCoreApp, Response},
};
use common::*;
use futures_util::stream;
use reqwest::StatusCode;
use serde_json::{Value, json};
use tokio::{
    sync::{Notify, mpsc},
    time::timeout,
};

async fn echo(payload: Value, ctx: RequestContext) -> Result<Value, BoxError> {
    Ok(json!({ "echo": payload, "session_id": ctx.session_id(), "request_id": ctx.request_id() }))
}

/// Reports what the handler sees in its context.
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

#[tokio::test]
async fn header_names_are_case_insensitive_and_non_text_values_count_as_absent() {
    let server = Server::start(BedrockAgentCoreApp::builder().invocation(context_report)).await;
    let body = r#"{"sessionId":"from-body"}"#;
    // The session header value is not text, so the body session is used.
    let mut request = format!(
        "POST /invocations HTTP/1.1\r\nHost: test\r\nConnection: close\r\nContent-Length: {}\r\n\
         X-AMZN-Bedrock-AgentCore-Runtime-Request-ID: Req-1\r\nAUTHORIZATION: Bearer abc\r\n\
         X-Amzn-Bedrock-AgentCore-Runtime-CUSTOM-Tenant: Acme\r\nX-Amzn-Bedrock-AgentCore-Runtime-Session-Id: ",
        body.len()
    )
    .into_bytes();
    request.extend_from_slice(b"\xff\xfe\r\n\r\n");
    request.extend_from_slice(body.as_bytes());

    let response = server.raw(&request).await;
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    let reply: Value = serde_json::from_str(&response[response.find("\r\n\r\n").unwrap()..]).unwrap();
    assert_eq!((reply["session_id"].as_str(), reply["request_id"].as_str()), (Some("from-body"), Some("Req-1")));
    assert_eq!(reply["headers"], json!({ "authorization": "Bearer abc", CUSTOM: "Acme" }));
    server.stop().await;
}

#[tokio::test]
async fn body_limit_applies_to_a_chunked_body_without_content_length() {
    let server = Server::start(BedrockAgentCoreApp::builder().invocation(echo).body_limit(32)).await;
    // No Content-Length: the limit applies to the bytes that arrive.
    let chunk = "x".repeat(40);
    let chunked = format!(
        "POST /invocations HTTP/1.1\r\nHost: test\r\nConnection: close\r\n{SESSION}: s\r\n\
         Transfer-Encoding: chunked\r\n\r\n{:x}\r\n{chunk}\r\n0\r\n\r\n",
        chunk.len()
    );
    let response = server.raw(chunked.as_bytes()).await;
    assert!(response.starts_with("HTTP/1.1 413") && response.contains("Request body is too large"), "{response}");
    server.stop().await;
}

#[tokio::test]
async fn interrupted_upload_does_not_reach_the_handler() {
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counter = calls.clone();
    let handler = move |payload: Value| {
        counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        async move { Ok::<_, BoxError>(payload) }
    };
    let server = Server::start(BedrockAgentCoreApp::builder().invocation(handler)).await;

    // The client declares 100 bytes, sends 9 and closes.
    let partial =
        format!("POST /invocations HTTP/1.1\r\nHost: test\r\n{SESSION}: s\r\nContent-Length: 100\r\n\r\n{{\"n\":1}}  ");
    server.raw(partial.as_bytes()).await;
    assert_eq!(server.invoke(&[(SESSION, "s")], r#"{"n":2}"#).await, (StatusCode::OK, json!({ "n": 2 })));
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
    server.stop().await;
}

/// Two Accept fields mean the same as one field that lists both media types.
#[tokio::test]
async fn repeated_accept_fields_are_one_list() {
    let handler = |_payload: Value| async { Ok::<_, BoxError>("text") };
    let server = Server::start(BedrockAgentCoreApp::builder().invocation(handler)).await;
    // (Accept fields, content type, body)
    let cases = [
        (vec!["text/plain", "application/json"], "application/json", "\"text\""),
        (vec!["application/json", "text/plain"], "application/json", "\"text\""),
        (vec!["text/plain", "application/octet-stream"], "text/plain; charset=utf-8", "text"),
    ];
    for (accept, content_type, body) in cases {
        let fields: String = accept.iter().map(|value| format!("Accept: {value}\r\n")).collect();
        let request = format!(
            "POST /invocations HTTP/1.1\r\nHost: test\r\nConnection: close\r\n{SESSION}: s\r\n{fields}Content-Length: 2\r\n\r\n{{}}"
        );
        let response = server.raw(request.as_bytes()).await;
        assert!(response.starts_with("HTTP/1.1 200"), "{response}");
        assert!(response.contains(&format!("content-type: {content_type}\r\n")), "{accept:?}: {response}");
        assert!(response.ends_with(&format!("\r\n\r\n{body}")), "{accept:?}: {response}");
    }
    server.stop().await;
}

/// Tells the test when the server drops the source of a stream.
struct SignalOnDrop(mpsc::Sender<()>);

impl Drop for SignalOnDrop {
    fn drop(&mut self) {
        let _ = self.0.try_send(());
    }
}

/// Opens a streaming invocation over the socket.
async fn open_stream(server: &Server) -> reqwest::Response {
    let response = server.send("POST", "/invocations", &[(SESSION, "s"), ("accept", "text/event-stream")], "{}").await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()["content-type"], "text/event-stream");
    response
}

/// Reads one transport chunk of a stream that has not ended.
async fn read_some(response: &mut reqwest::Response) {
    timeout(DEADLINE, response.chunk()).await.expect("no data arrived").unwrap().expect("the stream ended");
}

/// The record reader must not depend on how the transport cuts the bytes.
#[test]
fn sse_records_are_assembled_from_fragmented_and_coalesced_bytes() {
    let stream = "data: \"é\"\n\n:\n\nevent: error\ndata: {}\n\ndata: tail".as_bytes();
    let records = ["data: \"é\"", ":", "event: error\ndata: {}"];
    // Every way to cut the bytes in two, including inside "é" and inside a blank line.
    for cut in 0..=stream.len() {
        let (mut buffer, mut seen) = (Vec::new(), Vec::new());
        for fragment in [&stream[..cut], &stream[cut..]] {
            buffer.extend_from_slice(fragment);
            while let Some(record) = take_sse_record(&mut buffer) {
                seen.push(record);
            }
        }
        assert_eq!(seen, records, "cut at {cut}");
        assert_eq!(buffer, b"data: tail", "cut at {cut}");
    }
}

#[tokio::test]
async fn stream_reaches_the_client_before_the_source_continues_and_stops_on_disconnect() {
    let (items, receiver) = mpsc::channel::<u32>(1);
    let receiver = Arc::new(std::sync::Mutex::new(Some(receiver)));
    let (dropped, mut source_dropped) = mpsc::channel::<()>(1);
    let handler = move |_payload: Value| {
        let state = (receiver.lock().unwrap().take().expect("one invocation"), SignalOnDrop(dropped.clone()));
        let events = stream::unfold(state, |(mut receiver, dropped)| async move {
            receiver.recv().await.map(|n| (Ok::<_, BoxError>(json!({ "n": n })), (receiver, dropped)))
        });
        std::future::ready(Ok::<_, BoxError>(Response::stream(events)))
    };
    let server = Server::start(BedrockAgentCoreApp::builder().invocation(handler)).await;
    let mut events = SseReader::new(open_stream(&server).await);

    // The client holds event 1 while the source has not produced event 2 yet.
    for n in [1, 2] {
        items.send(n).await.unwrap();
        assert_eq!(events.next().await, Some(format!("data: {{\"n\":{n}}}")));
    }

    // The source now waits for an item that never comes. The client disconnects.
    drop(events);
    assert_eq!(timeout(DEADLINE, source_dropped.recv()).await.expect("the source was not dropped"), Some(()));
    server.stop().await;
}

/// The server pulls from the source only as fast as the connection takes data.
#[tokio::test]
async fn slow_reader_stops_the_producer_and_reading_resumes_it() {
    let produced = Arc::new(AtomicUsize::new(0));
    let counter = produced.clone();
    let handler = move |_payload: Value| {
        let counter = counter.clone();
        // An endless stream of 64 KiB items.
        let events = stream::repeat_with(move || {
            counter.fetch_add(1, Ordering::SeqCst);
            Ok::<_, BoxError>("x".repeat(64 * 1024))
        });
        std::future::ready(Ok::<_, BoxError>(Response::stream(events)))
    };
    let server = Server::start(BedrockAgentCoreApp::builder().invocation(handler)).await;
    let mut response = open_stream(&server).await;
    // This test counts production, not events, so it reads raw transport chunks.
    read_some(&mut response).await;

    // The client reads nothing. Production must stop once the transport buffers are full.
    let stalled_at = async {
        loop {
            let before = produced.load(Ordering::SeqCst);
            tokio::time::sleep(Duration::from_millis(200)).await;
            if produced.load(Ordering::SeqCst) == before {
                return before;
            }
        }
    };
    let stalled_at = timeout(DEADLINE, stalled_at).await.expect("the producer never stopped");
    assert!(stalled_at < 2_000, "{stalled_at} items of 64 KiB were produced for a client that reads nothing");

    // Reading again lets the producer continue.
    let resumed = async {
        while produced.load(Ordering::SeqCst) <= stalled_at {
            read_some(&mut response).await;
        }
    };
    timeout(DEADLINE, resumed).await.expect("the producer did not resume");
    drop(response);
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
    // The cause is kept as the source and is not repeated in the text.
    let cause = std::error::Error::source(&error).expect("the bind error has a source").to_string();
    assert!(!error.to_string().contains(&cause), "{error} repeats {cause}");

    // `run` stops only on a process signal, so this test aborts and awaits its task.
    drop(occupied);
    let task = tokio::spawn(BedrockAgentCoreApp::builder().invocation(echo).bind(addr).build().unwrap().run());
    let deadline = tokio::time::Instant::now() + DEADLINE;
    while client().get(format!("http://{addr}/ping")).send().await.is_err() {
        assert!(tokio::time::Instant::now() < deadline && !task.is_finished(), "server did not start on {addr}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let request = client().post(format!("http://{addr}/invocations")).header(SESSION, "s").body(r#"{"n":1}"#);
    let reply: Value = request.send().await.unwrap().json().await.unwrap();
    assert_eq!((&reply["echo"], &reply["session_id"]), (&json!({ "n": 1 }), &json!("s")));
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
}
