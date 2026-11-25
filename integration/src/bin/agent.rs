//! The agent that the container and live tests deploy. Without an `action` it
//! echoes the request and reports its context and the commit it was built from.
//! The other actions produce the replies that the tests need to observe through
//! AgentCore Runtime. The Identity actions get a credential and reply with a boolean.
//! The agent serves the build warmup hook on `/warmup`, and the echo reports whether
//! the memory warmup has run in this process or in the snapshot that it started from.

use std::{
    sync::{
        Mutex, OnceLock,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use aws_config::{BehaviorVersion, timeout::TimeoutConfig};
use axum::{
    Router,
    extract::Request as HttpRequest,
    middleware::{self, Next},
    routing::get,
};
use bedrock_agentcore::{
    RequestContext, context,
    identity::{AuthFlow, IdentityClient},
    runtime::{BedrockAgentCoreApp, Response, WarmupHook},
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
    /// Mark this process, start a tracked background job of `seconds`, reply at once.
    Job,
    /// Track a task and block the thread for `seconds`. Reply with the number of
    /// times that this process has done so.
    Block,
    /// Wait `seconds` without blocking the thread and without tracking the work,
    /// then reply.
    Wait,
    /// Mark this process and reply with the mark.
    Mark,
    /// Reply with the mark of this process and its background jobs.
    Jobs,
    #[cfg(coverage)]
    Coverage,
    /// Get the API key of `provider` and reply whether it equals `expected`.
    ApiKey,
    /// Get a machine-to-machine token of `provider` for `scopes` and reply whether
    /// one arrived.
    Oauth2M2m,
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

/// One Identity client for all invocations. It holds no token: each action uses the
/// workload access token of its own invocation.
static IDENTITY: OnceLock<IdentityClient> = OnceLock::new();

fn identity() -> &'static IdentityClient {
    IDENTITY.get().expect("the Identity client is set before the server starts")
}

/// Set by the memory warmup. A session that starts from the snapshot of a warmed
/// agent sees it set without a warmup call of its own.
static WARMED: AtomicBool = AtomicBool::new(false);

async fn warm_memory() -> Result<(), BoxError> {
    WARMED.store(true, Ordering::SeqCst);
    Ok(())
}

/// Reads the file that every session reads when it starts: the agent itself.
async fn warm_disk() -> Result<(), BoxError> {
    tokio::task::spawn_blocking(|| std::fs::read(std::env::current_exe()?)).await??;
    Ok(())
}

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

/// A value that identifies this process. It is created by the first `job` or `mark`
/// invocation, not at startup: a process started from a snapshot would otherwise
/// carry the same value as the process it replaces.
static MARK: Mutex<Option<String>> = Mutex::new(None);
static COMPLETED_JOBS: AtomicUsize = AtomicUsize::new(0);
static BLOCKS: AtomicUsize = AtomicUsize::new(0);

fn mark() -> String {
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |elapsed| elapsed.as_nanos());
    MARK.lock().unwrap().get_or_insert_with(|| format!("{}-{nanos}", std::process::id())).clone()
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
            "warmed": WARMED.load(Ordering::SeqCst),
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
        Action::Job => {
            let seconds = field("seconds").and_then(Value::as_u64).ok_or("seconds must be a number")?;
            // The guard moves into the job, so the agent stays busy for the job's lifetime.
            let guard = ctx.tasks().track("test job");
            tokio::spawn(context::scope(ctx.clone(), async move {
                let _guard = guard;
                tokio::time::sleep(Duration::from_secs(seconds)).await;
                COMPLETED_JOBS.fetch_add(1, Ordering::SeqCst);
            }));
            Response::json(json!({ "mark": mark() }))
        }
        Action::Block => {
            let seconds = field("seconds").and_then(Value::as_u64).ok_or("seconds must be a number")?;
            // The tracked task makes the pings say `HealthyBusy` while the thread is blocked.
            let _guard = ctx.tasks().track("blocking work");
            std::thread::sleep(Duration::from_secs(seconds));
            Response::json(json!({ "blocked": seconds, "runs": BLOCKS.fetch_add(1, Ordering::SeqCst) + 1 }))
        }
        Action::Wait => {
            let seconds = field("seconds").and_then(Value::as_u64).ok_or("seconds must be a number")?;
            tokio::time::sleep(Duration::from_secs(seconds)).await;
            Response::json(json!({ "waited": seconds }))
        }
        Action::Mark => Response::json(json!({ "mark": mark() })),
        Action::Jobs => Response::json(json!({
            "mark": *MARK.lock().unwrap(),
            "active": ctx.tasks().active_count(),
            "completed": COMPLETED_JOBS.load(Ordering::SeqCst),
        })),
        #[cfg(coverage)]
        Action::Coverage => Response::json(coverage_snapshot()?),
        // The replies of the Identity actions are booleans. The credential stays in the agent.
        Action::ApiKey => {
            let text =
                |name: &'static str| field(name).and_then(Value::as_str).ok_or(format!("{name} must be a string"));
            let key = identity().api_key(text("provider")?).send().await?;
            Response::json(json!({ "matches": key.expose() == text("expected")? }))
        }
        Action::Oauth2M2m => {
            let provider = field("provider").and_then(Value::as_str).ok_or("provider must be a string")?;
            let scopes = field("scopes").and_then(Value::as_array).ok_or("scopes must be a list")?;
            let scopes = scopes.iter().filter_map(Value::as_str);
            let request = identity().oauth2_token(provider, AuthFlow::M2m).scopes(scopes);
            let token = request.send().await?;
            Response::json(json!({ "has_token": !token.expose().is_empty() }))
        }
        Action::Fail => return Err("deliberate failure".into()),
        Action::Panic => panic!("deliberate panic"),
    })
}

#[cfg(coverage)]
fn coverage_snapshot() -> Result<agentcore_integration_tests::CoverageSnapshot, BoxError> {
    unsafe extern "C" {
        fn __llvm_profile_get_size_for_buffer() -> u64;
        fn __llvm_profile_write_buffer(buffer: *mut std::ffi::c_char) -> std::ffi::c_int;
    }
    // The LLVM runtime provides the required size and writes into this owned buffer.
    let mut profile = vec![0_u8; usize::try_from(unsafe { __llvm_profile_get_size_for_buffer() })?];
    if unsafe { __llvm_profile_write_buffer(profile.as_mut_ptr().cast()) } != 0 {
        return Err("could not collect the LLVM coverage profile".into());
    }
    Ok(agentcore_integration_tests::CoverageSnapshot {
        revision: option_env!("AGENT_REVISION").unwrap_or("unknown").to_owned(),
        profile,
    })
}

/// A route of the agent itself. It reports the session when the request has one.
async fn version(ctx: Result<RequestContext, axum::response::Response>) -> String {
    let session = ctx.map_or("no session".to_owned(), |ctx| ctx.session_id().to_owned());
    format!("{} for {session}", option_env!("AGENT_REVISION").unwrap_or("unknown"))
}

/// A layer around the whole app. It marks every reply, `/ping` included.
async fn mark_reply(request: HttpRequest, next: Next) -> axum::response::Response {
    let mut response = next.run(request).await;
    response.headers_mut().insert("x-agent-layer", http::HeaderValue::from_static("applied"));
    response
}

#[tokio::main]
async fn main() -> Result<(), bedrock_agentcore::Error> {
    tracing_subscriber::fmt().with_ansi(false).init();
    // Region and credentials come from the environment of the runtime. A call that
    // cannot be made fails within this time instead of holding its invocation.
    let timeouts = TimeoutConfig::builder().operation_timeout(Duration::from_secs(20)).build();
    let aws = aws_config::defaults(BehaviorVersion::latest()).timeout_config(timeouts).load().await;
    IDENTITY.get_or_init(|| IdentityClient::new(&aws));
    // The app is composed: it has a route of its own next to the routes of the SDK.
    let routes = Router::new().route("/version", get(version));
    // The defaults are a 1 MiB body limit and a 30 second heartbeat. The tests send
    // a larger payload and wait for a heartbeat. The shutdown grace period is the
    // default: the live test checks that it leaves time for the 503 on AgentCore
    // Runtime.
    BedrockAgentCoreApp::builder()
        .invocation(handle)
        .routes(routes)
        .warmup_hook(WarmupHook::new("/warmup").memory(warm_memory).disk(warm_disk))
        .layer(middleware::from_fn(mark_reply))
        .body_limit(8 * 1024 * 1024)
        .stream_heartbeat(Duration::from_secs(1))
        .build()?
        .run()
        .await
}
