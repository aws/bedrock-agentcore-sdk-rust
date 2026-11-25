//! Runs the built agent image with Docker and checks it over HTTP.
//!
//! Settings: `AGENT_IMAGE` (image reference) and `EXPECTED_REVISION` (the
//! revision the image was built from).

use std::{
    process::Command,
    time::{Duration, Instant},
};

use agentcore_integration_tests::required_env;
use serde_json::{Value, json};

const SESSION: &str = "x-amzn-bedrock-agentcore-runtime-session-id";

fn docker(args: &[&str]) -> String {
    let output = Command::new("docker").args(args).output().expect("docker is not installed");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "docker {args:?} failed: {stderr}");
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

/// Removes the container when the test ends, including on a failed assertion.
struct Container(String);

impl Drop for Container {
    fn drop(&mut self) {
        let _ = Command::new("docker").args(["rm", "--force", &self.0]).output();
    }
}

/// The AWS settings of every container. The agent loads its AWS configuration before
/// it listens. With a region, and with the instance metadata service turned off, that
/// needs no network: the agent would otherwise wait for a metadata endpoint that a
/// container does not have.
const AWS_ENVIRONMENT: [&str; 2] = ["AWS_REGION=us-west-2", "AWS_EC2_METADATA_DISABLED=true"];

/// Starts the agent image and waits until it answers. Returns the container and its base URL.
async fn start(client: &reqwest::Client) -> (Container, String) {
    let image = required_env("AGENT_IMAGE");
    let mut run = vec!["run", "--detach", "--publish", "127.0.0.1::8080"];
    run.extend(AWS_ENVIRONMENT.iter().flat_map(|variable| ["--env", variable]));
    run.push(&image);
    let container = Container(docker(&run));
    let id = container.0.as_str();
    let base = format!("http://{}", docker(&["port", id, "8080/tcp"]));
    // The published port reaches the server only when it listens on all interfaces.
    let deadline = Instant::now() + Duration::from_secs(30);
    let ping = loop {
        match client.get(format!("{base}/ping")).send().await {
            Ok(response) => break response,
            Err(error) => assert!(Instant::now() < deadline, "container not ready: {error}\n{}", docker(&["logs", id])),
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    assert_eq!(ping.status(), 200);
    assert_eq!(ping.json::<Value>().await.unwrap()["status"], "Healthy");
    (container, base)
}

/// Sends SIGTERM as Docker does at `docker stop`, with SIGKILL after 20 seconds.
/// Returns the exit code of the agent and how long the stop took.
fn stop(container: &Container) -> (String, Duration) {
    let started = Instant::now();
    docker(&["stop", "--time", "20", &container.0]);
    let took = started.elapsed();
    if let Some(directory) = agentcore_integration_tests::coverage_dir() {
        std::fs::create_dir_all(&directory).unwrap();
        let profile = directory.join(format!("{}.profraw", container.0));
        docker(&["cp", &format!("{}:/profiles/agent.profraw", container.0), profile.to_str().unwrap()]);
        assert!(std::fs::metadata(profile).unwrap().len() > 0, "the container wrote an empty coverage profile");
    }
    (docker(&["inspect", "--format", "{{.State.ExitCode}}", &container.0]), took)
}

/// The agent has the default grace period of 8 seconds. A stream that is still
/// running then is ended, and the agent exits by itself with an error instead of
/// being killed.
#[tokio::test]
async fn sigterm_during_an_endless_stream_ends_the_agent_at_the_grace_deadline() {
    let client = reqwest::Client::builder().timeout(Duration::from_secs(60)).build().unwrap();
    let (container, base) = start(&client).await;
    let stream = client
        .post(format!("{base}/invocations"))
        .header(SESSION, "s")
        .header("accept", "text/event-stream")
        .body(r#"{"action":"stream","count":100000,"delay_ms":200}"#);
    let mut stream = stream.send().await.unwrap();
    assert!(stream.chunk().await.unwrap().is_some());

    let (exit_code, took) = stop(&container);
    let logs = docker(&["logs", &container.0]);
    assert_eq!(exit_code, "1", "{logs}");
    assert!(took >= Duration::from_secs(8) && took < Duration::from_secs(15), "the stop took {took:?}\n{logs}");
    assert!(logs.contains("shutdown did not finish within the grace period"), "{logs}");
    // The stream ends for the client: the server closed the connection.
    while let Ok(Some(_)) = stream.chunk().await {}
}

#[tokio::test]
async fn container_serves_the_runtime_contract_and_stops_on_sigterm() {
    let revision = required_env("EXPECTED_REVISION");
    let client = reqwest::Client::builder().timeout(Duration::from_secs(10)).build().unwrap();
    let (container, base) = start(&client).await;
    let id = container.0.as_str();

    // The agent has a route of its own. It gets the request context when the
    // request carries the session header.
    let version = |session: Option<&'static str>| {
        let request = client.get(format!("{base}/version"));
        let request = session.map_or(request.try_clone().unwrap(), |session| request.header(SESSION, session));
        async move { request.send().await.unwrap().text().await.unwrap() }
    };
    assert_eq!(version(Some("route-session")).await, format!("{revision} for route-session"));
    assert_eq!(version(None).await, format!("{revision} for no session"));

    let payload = json!({ "prompt": "hello" });
    let response = client
        .post(format!("{base}/invocations"))
        .header(SESSION, "container-session")
        .header("x-amzn-bedrock-agentcore-runtime-custom-test", "marker")
        .header("x-amzn-bedrock-agentcore-runtime-custom-api-key", "SECRET-KEY")
        .header("authorization", "Bearer SECRET-AUTH")
        .header("x-amz-bedrock-agentcore-identity-wat", "SECRET-TOKEN")
        .json(&payload)
        .send()
        .await
        .unwrap();
    // The agent's layer wraps the routes of the SDK.
    assert_eq!(response.headers()["x-agent-layer"], "applied");
    let body = response.text().await.unwrap();
    // The agent returns the test marker and no other header value.
    assert!(!body.contains("SECRET"), "{body}");
    let reply: Value = serde_json::from_str(&body).unwrap();
    assert_eq!((&reply["test_marker"], &reply["has_workload_access_token"]), (&json!("marker"), &json!(true)));
    assert_eq!(reply["echo"], payload);
    assert_eq!(reply["session_id"], "container-session");
    assert_eq!(reply["revision"], revision.as_str());

    // A direct caller sees the status that the agent chose. Through AgentCore Runtime
    // the same reply is an error: see the live tests.
    let status =
        client.post(format!("{base}/invocations")).header(SESSION, "s").body(r#"{"action":"status","code":422}"#);
    let status = status.send().await.unwrap();
    assert_eq!((status.status().as_u16(), status.json::<Value>().await.unwrap()), (422, json!({ "status": 422 })));

    // The client reads the start of a 10 minute stream and disconnects. The agent
    // must drop the source of the stream when its connection closes.
    let active = || async {
        let request = client.post(format!("{base}/invocations")).header(SESSION, "s").body(r#"{"action":"producers"}"#);
        request.send().await.unwrap().json::<Value>().await.unwrap()["active"].clone()
    };
    let stream = client
        .post(format!("{base}/invocations"))
        .header(SESSION, "s")
        .header("accept", "text/event-stream")
        .body(r#"{"action":"stream","count":1200,"delay_ms":500}"#);
    let mut stream = stream.send().await.unwrap();
    assert!(stream.chunk().await.unwrap().is_some());
    assert_eq!(active().await, json!(1));
    drop(stream);
    let deadline = Instant::now() + Duration::from_secs(10);
    while active().await != json!(0) {
        assert!(Instant::now() < deadline, "the agent still streams after the client disconnected");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    // A background job keeps the agent busy after its invocation returned. The ping
    // time changes with the status and not between two pings of the same status.
    let ping = || async {
        let ping = client.get(format!("{base}/ping")).send().await.unwrap();
        assert_eq!(ping.headers()["x-agent-layer"], "applied");
        ping.json::<Value>().await.unwrap()
    };
    let job = client.post(format!("{base}/invocations")).header(SESSION, "s").body(r#"{"action":"job","seconds":2}"#);
    assert!(job.send().await.unwrap().json::<Value>().await.unwrap()["mark"].is_string());
    let busy = ping().await;
    assert_eq!(busy["status"], "HealthyBusy");
    assert_eq!(ping().await, busy);
    let deadline = Instant::now() + Duration::from_secs(20);
    let idle = loop {
        let ping = ping().await;
        if ping["status"] == "Healthy" {
            break ping;
        }
        assert!(Instant::now() < deadline, "the agent is still busy 20 seconds after a 2 second job: {ping}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    assert!(idle["time_of_last_update"].as_u64() >= busy["time_of_last_update"].as_u64(), "{busy} then {idle}");

    // Exit code 0 shows that the idle server stopped by itself on SIGTERM.
    let (exit_code, _) = stop(&container);
    assert_eq!(exit_code, "0", "{}", docker(&["logs", id]));
}

/// The build warmup hook as AgentCore Runtime calls it: no body, and the warmup type
/// in a header. The memory call changes what the next invocation reports.
#[tokio::test]
async fn warmup_hook_runs_the_memory_handler_and_rejects_an_unknown_type() {
    const WARMUP_TYPE: &str = "x-amzn-bedrock-agentcore-runtime-warmup-type";
    let client = reqwest::Client::builder().timeout(Duration::from_secs(10)).build().unwrap();
    let (container, base) = start(&client).await;
    let warmed = || async {
        let request = client.post(format!("{base}/invocations")).header(SESSION, "warmup-session").body("{}");
        request.send().await.unwrap().json::<Value>().await.unwrap()["warmed"].clone()
    };
    let warm = |warmup_type: &'static str| {
        let request = client.post(format!("{base}/warmup")).header(WARMUP_TYPE, warmup_type);
        async move {
            let response = request.send().await.unwrap();
            (response.status().as_u16(), response.json::<Value>().await.unwrap())
        }
    };
    let completed = |warmup_type: &str| (200, json!({ "status": "ok", "type": warmup_type, "result": "completed" }));
    let unknown = "X-Amzn-Bedrock-AgentCore-Runtime-Warmup-Type must be 'memory' or 'disk', got \"cpu\"";

    assert_eq!(warmed().await, json!(false));
    // The disk call and a rejected call leave the memory state as it is.
    assert_eq!(warm("disk").await, completed("disk"));
    assert_eq!(warm("cpu").await, (400, json!({ "error": unknown })));
    assert_eq!(warmed().await, json!(false));
    assert_eq!(warm("memory").await, completed("memory"));
    assert_eq!(warmed().await, json!(true));

    let logs = docker(&["logs", &container.0]);
    assert!(logs.contains("warmup completed") && logs.contains("invalid warmup type header"), "{logs}");
    assert_eq!(stop(&container).0, "0", "{logs}");
}

/// The Identity actions without AgentCore: the agent has a region and no AWS
/// credentials, so it never calls a service. Each action must fail in a known way
/// within the time limit of the agent, and the token must stay out of its logs.
#[tokio::test]
async fn identity_actions_fail_without_a_token_and_without_credentials() {
    const WAT: &str = "x-amz-bedrock-agentcore-identity-wat";
    let client = reqwest::Client::builder().timeout(Duration::from_secs(30)).build().unwrap();
    let (container, base) = start(&client).await;
    let invoke = |token: Option<&'static str>, body: Value| {
        let request = client.post(format!("{base}/invocations")).header(SESSION, "identity-session").json(&body);
        let request = token.map_or(request.try_clone().unwrap(), |token| request.header(WAT, token));
        async move {
            let response = request.send().await.unwrap();
            (response.status().as_u16(), response.json::<Value>().await.unwrap())
        }
    };
    let api_key = json!({ "action": "api_key", "provider": "rustsdk-test-key", "expected": "synthetic" });
    let m2m = json!({ "action": "oauth2_m2m", "provider": "rustsdk-test-m2m", "scopes": ["test/read"] });
    for (action, operation) in [(api_key, "GetResourceApiKey"), (m2m, "GetResourceOauth2Token")] {
        // No token: the action fails before the AWS SDK is used.
        let (status, reply) = invoke(None, action.clone()).await;
        let names_the_cause =
            reply["error"].as_str().is_some_and(|error| error.contains("the invocation carried none"));
        assert!(status == 500 && names_the_cause, "{operation}: {status} {reply}");
        // A token and no credentials: the AWS SDK fails before it sends a request.
        let started = Instant::now();
        let (status, reply) = invoke(Some("SYNTHETIC-WAT"), action.clone()).await;
        let provider = action["provider"].as_str().unwrap();
        let expected = format!("{operation} for provider {provider} failed: dispatch failure");
        assert_eq!((status, &reply), (500, &json!({ "error": expected })), "{operation}");
        assert!(started.elapsed() < Duration::from_secs(25), "{operation} took {:?}", started.elapsed());
    }
    // The echo action still works next to the Identity client.
    let (status, reply) = invoke(Some("SYNTHETIC-WAT"), json!({ "prompt": "hello" })).await;
    assert_eq!((status, &reply["has_workload_access_token"]), (200, &json!(true)));

    let logs = docker(&["logs", &container.0]);
    let logged = logs.contains("GetResourceApiKey for provider rustsdk-test-key failed");
    assert!(logged && !logs.contains("SYNTHETIC-WAT"), "{logs}");
    // The image carries the root certificates that the TLS client of the AWS SDK reads.
    let roots = docker(&["cp", &format!("{}:/etc/ssl/certs/ca-certificates.crt", container.0), "-"]);
    assert!(roots.contains("-----BEGIN CERTIFICATE-----"), "no root certificates in the image");
    let variables = docker(&["inspect", "--format", "{{.Config.Env}}", &container.0]);
    assert!(variables.contains("SSL_CERT_FILE=/etc/ssl/certs/ca-certificates.crt"), "{variables}");
    assert_eq!(stop(&container).0, "0", "{}", docker(&["logs", &container.0]));
}
