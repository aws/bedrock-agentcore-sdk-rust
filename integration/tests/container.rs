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

/// Starts the agent image and waits until it answers. Returns the container and its base URL.
async fn start(client: &reqwest::Client) -> (Container, String) {
    let container =
        Container(docker(&["run", "--detach", "--publish", "127.0.0.1::8080", &required_env("AGENT_IMAGE")]));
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

/// The agent's grace period is 3 seconds. A stream that is still running then is
/// ended, and the agent exits by itself with an error instead of being killed.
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
    assert!(took >= Duration::from_secs(3) && took < Duration::from_secs(15), "the stop took {took:?}\n{logs}");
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
