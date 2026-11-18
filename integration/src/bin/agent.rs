//! The agent that the container and live tests deploy. Without an `action` it
//! echoes the request and reports its context and the commit it was built from.
//! The other actions produce the replies that the tests need to observe through
//! AgentCore Runtime.

use std::{
    sync::atomic::{AtomicUsize, Ordering},
    time::Duration,
};

use bedrock_agentcore::{
    RequestContext, context,
    runtime::{BedrockAgentCoreApp, Response},
};
use futures_util::stream;
use http::StatusCode;
use serde::Deserialize;
use serde_json::{Map, Value, json};

/// The one request header whose value the agent returns. The tests send a value
/// that is not a secret. No other header value is returned.
const TEST_MARKER: &str = "x-amzn-bedrock-agentcore-runtime-custom-test";

#[derive(Deserialize, Default)]
#[serde(rename_all = "snake_case")]
enum Action {
    #[default]
    Echo,
    /// Reply with the status in `code`.
    Status,
    /// Reply with a string value.
    Text,
    /// Reply with a raw HTTP response.
    Raw,
    /// Reply with the length of the `data` string.
    Size,
    /// Stream `count` items, `delay_ms` apart. Item `fail_at` is an error instead.
    Stream,
    /// Reply with the number of streams that are still producing.
    Producers,
    Fail,
    Panic,
}

#[derive(Deserialize)]
struct Request {
    #[serde(default)]
    action: Action,
    #[serde(flatten)]
    fields: Map<String, Value>,
}

type BoxError = Box<dyn std::error::Error + Send + Sync>;

/// The number of streams whose source has not been dropped yet.
static PRODUCERS: AtomicUsize = AtomicUsize::new(0);

struct Producer;

impl Producer {
    fn start() -> Self {
        PRODUCERS.fetch_add(1, Ordering::SeqCst);
        Self
    }
}

impl Drop for Producer {
    fn drop(&mut self) {
        PRODUCERS.fetch_sub(1, Ordering::SeqCst);
    }
}

fn numbers(count: u64, delay: Duration, fail_at: Option<u64>) -> Response {
    let items = stream::unfold((0, Producer::start()), move |(n, producer)| async move {
        if n == count {
            return None;
        }
        tokio::time::sleep(delay).await;
        let item = match fail_at {
            Some(index) if index == n => Err(BoxError::from("deliberate stream failure")),
            // The session is read while the stream runs, after the handler returned.
            _ => Ok(json!({ "n": n, "session_id": context::current().map(|ctx| ctx.session_id().to_owned()) })),
        };
        Some((item, (n + 1, producer)))
    });
    Response::stream(items)
}

async fn handle(request: Request, ctx: RequestContext) -> Result<Response, BoxError> {
    let field = |name: &str| request.fields.get(name);
    Ok(match request.action {
        Action::Echo => Response::json(json!({
            "echo": request.fields,
            "session_id": ctx.session_id(),
            "request_id": ctx.request_id(),
            "test_marker": ctx.headers().get(TEST_MARKER).and_then(|value| value.to_str().ok()),
            "has_workload_access_token": ctx.workload_access_token().is_some(),
            "revision": option_env!("AGENT_REVISION").unwrap_or("unknown"),
        })),
        Action::Status => {
            let code = field("code").and_then(Value::as_u64).ok_or("code must be a number")?;
            Response::with_status(StatusCode::from_u16(code.try_into()?)?, json!({ "status": code }))
        }
        Action::Text => Response::json("plain text reply"),
        Action::Raw => Response::from_http(
            http::Response::builder()
                .status(StatusCode::OK)
                .header("content-type", "application/x-agent-test")
                .body("raw reply".into())?,
        ),
        Action::Size => Response::json(json!({ "size": field("data").and_then(Value::as_str).map(str::len) })),
        Action::Stream => {
            let number = |name: &str| field(name).and_then(Value::as_u64);
            let delay = Duration::from_millis(number("delay_ms").unwrap_or(0));
            numbers(number("count").unwrap_or(3), delay, number("fail_at"))
        }
        Action::Producers => Response::json(json!({ "active": PRODUCERS.load(Ordering::SeqCst) })),
        Action::Fail => return Err("deliberate failure".into()),
        Action::Panic => panic!("deliberate panic"),
    })
}

#[tokio::main]
async fn main() -> Result<(), bedrock_agentcore::Error> {
    tracing_subscriber::fmt().with_ansi(false).init();
    // The default limit is 1 MiB and the default heartbeat is 30 seconds. The tests
    // send a larger payload and wait for a heartbeat.
    BedrockAgentCoreApp::builder()
        .invocation(handle)
        .body_limit(8 * 1024 * 1024)
        .stream_heartbeat(Duration::from_secs(1))
        .build()?
        .run()
        .await
}
