//! Tests that need a real socket: binding, serving and graceful shutdown.

mod common;

use std::{net::SocketAddr, sync::Arc, time::Duration};

use bedrock_agentcore::{ErrorKind, RequestContext, runtime::BedrockAgentCoreApp};
use common::*;
use reqwest::StatusCode;
use serde_json::{Value, json};
use tokio::{
    sync::{Notify, mpsc},
    time::timeout,
};

async fn echo(payload: Value, ctx: RequestContext) -> Result<Value, BoxError> {
    Ok(json!({ "echo": payload, "session_id": ctx.session_id(), "request_id": ctx.request_id() }))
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
