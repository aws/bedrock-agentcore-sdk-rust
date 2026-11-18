//! The server fixture that the socket tests share.
#![allow(dead_code)]

use std::time::Duration;

use bedrock_agentcore::runtime::Builder;
use reqwest::{Client, StatusCode, header::CONTENT_TYPE};
use serde_json::Value;
use tokio::{sync::oneshot, task::JoinHandle, time::timeout};

pub const SESSION: &str = "x-amzn-bedrock-agentcore-runtime-session-id";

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

    pub async fn ping(&self) -> Value {
        let response = client().get(format!("{}/ping", self.base)).send().await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()[CONTENT_TYPE], "application/json");
        response.json().await.unwrap()
    }
}
