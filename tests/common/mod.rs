//! The server fixture that the socket tests share.
#![allow(dead_code)]

use std::time::Duration;

use bedrock_agentcore::runtime::Builder;
use reqwest::{Client, StatusCode, header::CONTENT_TYPE};
use serde_json::Value;
use tokio::{sync::oneshot, task::JoinHandle, time::timeout};

pub const SESSION: &str = "x-amzn-bedrock-agentcore-runtime-session-id";
pub const REQUEST_ID: &str = "x-amzn-bedrock-agentcore-runtime-request-id";
pub const WAT: &str = "x-amz-bedrock-agentcore-identity-wat";
pub const CUSTOM: &str = "x-amzn-bedrock-agentcore-runtime-custom-tenant";

pub type BoxError = Box<dyn std::error::Error + Send + Sync>;

pub const DEADLINE: Duration = Duration::from_secs(10);

pub fn client() -> Client {
    Client::builder().timeout(DEADLINE).build().unwrap()
}

/// A served app that the test owns. Every test ends with [`Server::stop`].
pub struct Server {
    pub base: String,
    pub shutdown: oneshot::Sender<()>,
    pub task: JoinHandle<Result<(), bedrock_agentcore::Error>>,
}

impl Server {
    pub async fn start(builder: Builder) -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let (shutdown, signal) = oneshot::channel();
        let app = builder.build().unwrap();
        let task = tokio::spawn(app.serve_with_shutdown(listener, async move {
            let _ = signal.await;
        }));
        Self { base, shutdown, task }
    }

    /// Sends the shutdown signal and returns what the server returned and how long
    /// it took from the signal.
    pub async fn shut_down(self) -> (Result<(), bedrock_agentcore::Error>, Duration) {
        let signalled = tokio::time::Instant::now();
        self.shutdown.send(()).unwrap();
        let result = timeout(DEADLINE, self.task).await.expect("server did not stop").unwrap();
        (result, signalled.elapsed())
    }

    pub async fn stop(self) {
        self.shutdown.send(()).unwrap();
        timeout(DEADLINE, self.task).await.expect("server did not stop").unwrap().unwrap();
    }

    pub async fn invoke(&self, headers: &[(&str, &str)], body: impl Into<reqwest::Body>) -> (StatusCode, Value) {
        let mut request = client().post(format!("{}/invocations", self.base)).body(body);
        for (name, value) in headers {
            request = request.header(*name, *value);
        }
        let response = request.send().await.unwrap();
        let status = response.status();
        assert_eq!(response.headers()[CONTENT_TYPE], "application/json", "status {status}");
        (status, response.json().await.unwrap())
    }

    /// A request with no expectation about the reply.
    pub async fn send(
        &self,
        method: &str,
        path: &str,
        headers: &[(&str, &str)],
        body: impl Into<reqwest::Body>,
    ) -> reqwest::Response {
        let method = reqwest::Method::from_bytes(method.as_bytes()).unwrap();
        let mut request = client().request(method, format!("{}{path}", self.base)).body(body);
        for (name, value) in headers {
            request = request.header(*name, *value);
        }
        request.send().await.unwrap()
    }

    /// Sends raw bytes on a new connection and returns the reply. The request must
    /// ask the server to close the connection: a client that closes its write side
    /// before the reply has left, and the server drops its request.
    pub async fn raw(&self, request: &[u8]) -> String {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let mut stream = tokio::net::TcpStream::connect(self.base.trim_start_matches("http://")).await.unwrap();
        stream.write_all(request).await.unwrap();
        let mut response = Vec::new();
        timeout(DEADLINE, stream.read_to_end(&mut response)).await.expect("no response").unwrap();
        String::from_utf8_lossy(&response).into_owned()
    }

    pub async fn ping(&self) -> Value {
        let response = client().get(format!("{}/ping", self.base)).send().await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()[CONTENT_TYPE], "application/json");
        response.json().await.unwrap()
    }
}

/// Removes the first complete SSE record from `buffer` and returns its text without
/// the blank line that ends it. Bytes of an incomplete record stay in the buffer.
pub fn take_sse_record(buffer: &mut Vec<u8>) -> Option<String> {
    let end = buffer.windows(2).position(|window| window == b"\n\n")?;
    let record: Vec<u8> = buffer.drain(..end + 2).take(end).collect();
    Some(String::from_utf8(record).expect("an SSE record is UTF-8"))
}

/// Reads a streaming reply as SSE records. A transport chunk can hold part of a
/// record or several records, so the bytes are buffered until a record is complete.
pub struct SseReader {
    response: reqwest::Response,
    buffer: Vec<u8>,
}

impl SseReader {
    pub fn new(response: reqwest::Response) -> Self {
        Self { response, buffer: Vec::new() }
    }

    /// The next record, or `None` when the stream has ended.
    pub async fn next(&mut self) -> Option<String> {
        loop {
            if let Some(record) = take_sse_record(&mut self.buffer) {
                return Some(record);
            }
            let chunk = timeout(DEADLINE, self.response.chunk()).await.expect("no data arrived").unwrap();
            match chunk {
                Some(bytes) => self.buffer.extend_from_slice(&bytes),
                None => {
                    assert!(self.buffer.is_empty(), "the stream ended inside a record: {:?}", self.buffer);
                    return None;
                }
            }
        }
    }
}
