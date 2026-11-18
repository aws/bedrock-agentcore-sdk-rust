//! Log output of an invocation. This test has its own binary: tracing caches whether
//! a log statement is enabled for the whole process, so a test on another thread
//! without a subscriber would disable the statements this test captures.

mod common;

use std::sync::{Arc, Mutex};

use bedrock_agentcore::runtime::BedrockAgentCoreApp;
use common::*;
use reqwest::StatusCode;
use serde_json::Value;

#[derive(Clone, Default)]
struct LogBuffer(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for LogBuffer {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// AgentCore Runtime does not relay a failed reply to its caller, who is sent to the
/// logs. This test runs on one thread, so the thread-default subscriber sees the
/// server's events.
#[tokio::test]
async fn handler_error_is_logged_with_its_reason_and_the_request_id() {
    let logs = LogBuffer::default();
    let writer = logs.clone();
    let subscriber = tracing_subscriber::fmt().with_ansi(false).with_writer(move || writer.clone()).finish();
    let _default = tracing::subscriber::set_default(subscriber);

    let handler = |_payload: Value| async { Err::<Value, BoxError>("the model is unavailable".into()) };
    let server = Server::start(BedrockAgentCoreApp::builder().invocation(handler)).await;
    let headers = [(SESSION, "session-123"), ("x-amzn-bedrock-agentcore-runtime-request-id", "request-456")];
    assert_eq!(server.invoke(&headers, "{}").await.0, StatusCode::INTERNAL_SERVER_ERROR);
    server.stop().await;

    let logs = String::from_utf8(logs.0.lock().unwrap().clone()).unwrap();
    let reason = logs.lines().find(|line| line.contains("the model is unavailable")).expect(&logs);
    assert!(reason.contains("ERROR") && reason.contains("request-456") && reason.contains("session-123"), "{reason}");
}
