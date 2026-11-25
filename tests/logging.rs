//! Log output of an invocation. This test has its own binary: tracing caches whether
//! a log statement is enabled for the whole process, so a test on another thread
//! without a subscriber would disable the statements this test captures.

mod common;

use std::sync::{Arc, Mutex};

use bedrock_agentcore::{
    ErrorKind, RequestContext,
    runtime::{BedrockAgentCoreApp, Response},
};
use common::*;
use futures_util::stream;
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

/// This test runs on one thread, so the thread-default subscriber sees the server's events.
#[tokio::test]
async fn logs_carry_ids_error_reasons_no_credentials_and_one_outcome_for_each_invocation() {
    let logs = LogBuffer::default();
    let buffer = logs.clone();
    let writer = logs.clone();
    let subscriber = tracing_subscriber::fmt().with_ansi(false).with_writer(move || writer.clone()).finish();
    let _default = tracing::subscriber::set_default(subscriber);

    let handler = |_payload: Value, ctx: RequestContext| async move {
        tracing::info!(?ctx, "handling");
        Ok::<_, BoxError>(format!("{ctx:?}"))
    };
    let server = Server::start(BedrockAgentCoreApp::builder().invocation(handler)).await;
    let headers = [
        (SESSION, "session-123"),
        (REQUEST_ID, "request-456"),
        (WAT, "SECRET-TOKEN"),
        ("authorization", "Bearer SECRET-AUTH"),
        (CUSTOM, "SECRET-CUSTOM"),
        ("oauth2callbackurl", "https://secret.example/callback"),
    ];
    let (status, debug) = server.invoke(&headers, r#"{"prompt":"SECRET-PAYLOAD"}"#).await;
    assert_eq!(status, StatusCode::OK);
    server.stop().await;
    let taken = |logs: &LogBuffer| String::from_utf8(std::mem::take(&mut *logs.0.lock().unwrap())).unwrap();
    let first = taken(&logs);

    // A stream logs one outcome for its whole lifetime: when it ends, when it fails
    // and when the client leaves before its end.
    let (release, gate) = tokio::sync::watch::channel(false);
    let streaming = move |payload: Value| {
        let gate = gate.clone();
        let events = stream::unfold(0, move |n| {
            let (payload, mut gate) = (payload.clone(), gate.clone());
            async move {
                match (n, payload.as_str()) {
                    (0, _) => Some((Ok(n), n + 1)),
                    (_, Some("ends")) => None,
                    (_, Some("fails")) => Some((Err(BoxError::from("the model stopped")), n + 1)),
                    // Waits until the test has disconnected, then ends.
                    _ => gate.wait_for(|released| *released).await.ok().and(None),
                }
            }
        });
        std::future::ready(Ok::<_, BoxError>(Response::stream(events)))
    };
    let server = Server::start(BedrockAgentCoreApp::builder().invocation(streaming)).await;
    let stream_headers = [(SESSION, "session-123"), ("accept", "text/event-stream")];
    // (payload, what the log must say once)
    let cases = [
        ("\"ends\"", "invocation completed"),
        // The status is 200 by then. The outcome line must still say that it failed.
        ("\"fails\"", "invocation failed: its stream ended with an error"),
        ("\"waits\"", "invocation response dropped before its end"),
    ];
    let mut stream_logs = Vec::new();
    for (payload, message) in cases {
        let mut events = SseReader::new(server.send("POST", "/invocations", &stream_headers, payload).await);
        assert_eq!(events.next().await.as_deref(), Some("data: 0"));
        if payload == "\"waits\"" {
            // The client leaves while the source waits.
            drop(events);
        } else {
            while events.next().await.is_some() {}
        }
        // The server logs the outcome after the client has seen the end of the body.
        let logged = async {
            while !String::from_utf8_lossy(&logs.0.lock().unwrap()).contains(message) {
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
        };
        tokio::time::timeout(DEADLINE, logged).await.unwrap_or_else(|_| panic!("{payload}: no log line: {message}"));
        stream_logs.push(taken(&logs));
    }
    release.send(true).unwrap();
    server.stop().await;
    for ((payload, message), log) in cases.iter().zip(&stream_logs) {
        assert_eq!(log.matches(message).count(), 1, "{payload}: {log}");
        let outcomes = ["invocation completed", "invocation failed", "dropped before its end", "body failed"];
        assert_eq!(outcomes.iter().map(|outcome| log.matches(outcome).count()).sum::<usize>(), 1, "{payload}: {log}");
        assert!(log.contains("session-123"), "{payload}: {log}");
        // The reason of a stream failure is logged next to its outcome.
        assert_eq!(log.contains("the model stopped"), *payload == "\"fails\"", "{payload}: {log}");
    }
    logs.0.lock().unwrap().extend_from_slice(first.as_bytes());

    let logs = String::from_utf8(logs.0.lock().unwrap().clone()).unwrap();
    for text in [debug.as_str().unwrap(), logs.as_str()] {
        assert!(text.contains("session-123") && text.contains("request-456"), "{text}");
        assert!(!text.to_lowercase().contains("secret"), "{text}");
    }
    assert!(logs.contains("invocation completed"), "{logs}");

    // AgentCore Runtime does not relay a failed reply to its caller, who is sent to
    // the logs. The reason of a handler error must therefore be there.
    let failing = |_payload: Value| async { Err::<Value, BoxError>("the model is unavailable".into()) };
    let server = Server::start(BedrockAgentCoreApp::builder().invocation(failing)).await;
    let headers = [(SESSION, "session-123"), (REQUEST_ID, "request-789")];
    assert_eq!(server.invoke(&headers, "{}").await.0, StatusCode::INTERNAL_SERVER_ERROR);
    server.stop().await;
    let logs = String::from_utf8(buffer.0.lock().unwrap().clone()).unwrap();
    let reason = logs.lines().find(|line| line.contains("the model is unavailable")).expect(&logs);
    assert!(reason.contains("ERROR") && reason.contains("request-789") && reason.contains("session-123"), "{reason}");

    // The same holds for a request that the server refuses. (body, what the log must
    // name, what it must not hold)
    #[derive(serde::Deserialize)]
    struct Typed {
        #[allow(dead_code, reason = "the test only decodes it")]
        count: u64,
    }
    let typed = |_request: Typed| async { Ok::<_, BoxError>("ok") };
    let server = Server::start(BedrockAgentCoreApp::builder().invocation(typed)).await;
    let cases = [
        // The session header is logged although the body cannot be parsed.
        (r#"{"count": "#, "Invalid JSON", "EOF while parsing"),
        ("{}", "Invalid request body format", "missing field `count`"),
        // Serde quotes the value that has the wrong type. It is payload.
        (r#"{"count":"SECRET-PAYLOAD"}"#, "Invalid request body format", "does not fit the request type at line 1"),
    ];
    for (n, (body, error, details)) in cases.into_iter().enumerate() {
        let request_id = format!("request-refused-{n}");
        let headers = [(SESSION, "session-123"), (REQUEST_ID, request_id.as_str())];
        assert_eq!(server.invoke(&headers, body).await.0, StatusCode::BAD_REQUEST, "{body}");
        let logs = String::from_utf8(buffer.0.lock().unwrap().clone()).unwrap();
        let lines: Vec<&str> = logs.lines().filter(|line| line.contains(&request_id)).collect();
        let reason = lines.iter().find(|line| line.contains("invocation request refused")).expect(&logs);
        assert!(reason.contains("WARN") && reason.contains(error) && reason.contains(details), "{reason}");
        assert!(lines.iter().all(|line| line.contains("session-123") && !line.contains("SECRET")), "{lines:?}");
    }
    server.stop().await;

    // A handler that the shutdown deadline cancels is logged with the IDs of its invocation.
    let (entered_tx, mut entered) = tokio::sync::mpsc::unbounded_channel();
    let stuck = move |_payload: Value| {
        let _ = entered_tx.send(());
        std::future::pending::<Result<Value, BoxError>>()
    };
    let grace = std::time::Duration::from_millis(100);
    let server = Server::start(BedrockAgentCoreApp::builder().invocation(stuck).shutdown_grace(grace)).await;
    let request = client().post(format!("{}/invocations", server.base)).body("{}");
    let reply = tokio::spawn(request.header(SESSION, "session-123").header(REQUEST_ID, "request-000").send());
    entered.recv().await.unwrap();
    assert_eq!(server.shut_down().await.0.unwrap_err().kind(), ErrorKind::ShutdownTimeout);
    assert_eq!(reply.await.unwrap().unwrap().status(), StatusCode::SERVICE_UNAVAILABLE);
    let logs = String::from_utf8(buffer.0.lock().unwrap().clone()).unwrap();
    let dropped = logs.lines().find(|line| line.contains("dropped before its handler returned")).expect(&logs);
    assert!(
        dropped.contains("WARN") && dropped.contains("request-000") && dropped.contains("session-123"),
        "{dropped}"
    );
    #[cfg(feature = "identity")]
    identity::logs_and_replies_hold_no_credential(&buffer).await;
}

/// Identity operations in a handler that logs everything it has at hand.
#[cfg(feature = "identity")]
mod identity {
    use aws_sdk_bedrockagentcore::{
        Client,
        config::http::HttpResponse,
        operation::{
            get_resource_api_key::GetResourceApiKeyOutput, get_resource_oauth2_token::GetResourceOauth2TokenOutput,
        },
        primitives::SdkBody,
    };
    use aws_smithy_mocks::{RuleMode, mock, mock_client};
    use bedrock_agentcore::identity::{AuthFlow, IdentityClient};

    use super::*;

    pub(super) async fn logs_and_replies_hold_no_credential(logs: &LogBuffer) {
        let key = mock!(Client::get_resource_api_key)
            .match_requests(|request| request.resource_credential_provider_name() == Some("orders"))
            .then_output(|| GetResourceApiKeyOutput::builder().api_key("SECRET-KEY").build().unwrap());
        // A reply that cannot be decoded. The SDK error keeps its body.
        let undecodable = mock!(Client::get_resource_api_key)
            .match_requests(|request| request.resource_credential_provider_name() == Some("broken"))
            .then_http_response(|| {
                HttpResponse::new(200u16.try_into().unwrap(), SdkBody::from(r#"{"apiKey":"SECRET-BODY""#))
            });
        let token = mock!(Client::get_resource_oauth2_token)
            .then_output(|| GetResourceOauth2TokenOutput::builder().access_token("SECRET-ACCESS").build());
        let identity = IdentityClient::from_client(mock_client!(
            aws_sdk_bedrockagentcore,
            RuleMode::MatchAny,
            [&key, &undecodable, &token]
        ));

        let handler = move |_payload: Value, ctx: RequestContext| {
            let identity = identity.clone();
            async move {
                let key_request = identity.api_key("orders");
                let token_request = identity
                    .oauth2_token("orders", AuthFlow::M2m)
                    .workload_access_token(ctx.workload_access_token().cloned().ok_or("no token")?)
                    .callback_url("https://secret.example/explicit")
                    .custom_state("SECRET-STATE")
                    .custom_parameters([("secret-name", "SECRET-VALUE")]);
                let requests = format!("{identity:?} {key_request:?} {token_request:?}");
                let key = key_request.send().await?;
                let token = token_request.send().await?;
                let error = identity.api_key("broken").send().await.unwrap_err();
                let seen = format!("{requests} {key:?} {token:?} {error:?} {error:#?} {error}");
                tracing::info!(?identity, ?key, ?token, ?error, %error, requests, "identity");
                if key.expose() != "SECRET-KEY" || token.expose() != "SECRET-ACCESS" {
                    return Err("the handler did not get the credentials".into());
                }
                Ok::<_, BoxError>(seen)
            }
        };
        let server = Server::start(BedrockAgentCoreApp::builder().invocation(handler)).await;
        let headers = [
            (SESSION, "session-123"),
            (REQUEST_ID, "request-identity"),
            (WAT, "SECRET-TOKEN"),
            ("oauth2callbackurl", "https://secret.example/callback"),
        ];
        let (status, seen) = server.invoke(&headers, "{}").await;
        assert_eq!(status, StatusCode::OK, "{seen}");

        // The runtime logs the error that a handler returns.
        let failing = |_payload: Value| async {
            let identity = IdentityClient::from_client(mock_client!(
                aws_sdk_bedrockagentcore,
                [&mock!(Client::get_resource_api_key).then_http_response(|| {
                    HttpResponse::new(200u16.try_into().unwrap(), SdkBody::from(r#"{"apiKey":"SECRET-BODY""#))
                })]
            ));
            Ok::<_, bedrock_agentcore::Error>(identity.api_key("broken").send().await?.expose().to_owned())
        };
        server.stop().await;
        let server = Server::start(BedrockAgentCoreApp::builder().invocation(failing)).await;
        let (status, reply) = server.invoke(&headers, "{}").await;
        assert_eq!(
            (status, &reply),
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                &serde_json::json!({ "error": "GetResourceApiKey failed: service error" })
            )
        );
        server.stop().await;

        let logs = String::from_utf8(logs.0.lock().unwrap().clone()).unwrap();
        let identity_logs: Vec<&str> = logs.lines().filter(|line| line.contains("request-identity")).collect();
        assert!(identity_logs.iter().any(|line| line.contains("Sensitive Data Redacted")), "{logs}");
        assert!(
            identity_logs.iter().any(|line| line.contains("ERROR") && line.contains("GetResourceApiKey failed")),
            "{logs}"
        );
        for text in [seen.as_str().unwrap(), &identity_logs.join("\n")] {
            assert!(text.contains("GetResourceApiKey failed") && text.contains("ApiKeyBuilder"), "{text}");
            assert!(!text.to_lowercase().contains("secret"), "a synthetic credential appeared in Identity output");
        }
        workload_identity_exchange_is_traced_without_its_body().await;
    }

    /// The AWS SDK prints the request that it sends at the TRACE level. The body of
    /// the exchange holds the context, and then the refresh token.
    async fn workload_identity_exchange_is_traced_without_its_body() {
        use aws_sdk_bedrockagentcore::config::{Credentials, ProvideCredentials, Region, SharedCredentialsProvider};
        use aws_smithy_http_client::test_util::infallible_client_fn;
        use bedrock_agentcore::identity::WorkloadIdentityCredentials;

        let logs = LogBuffer::default();
        let writer = logs.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_ansi(false)
            .with_max_level(tracing::Level::TRACE)
            .with_writer(move || writer.clone())
            .finish();
        let _trace = tracing::subscriber::set_default(subscriber);

        // The credentials expire in one minute, so the second call renews them.
        let http_client = infallible_client_fn(|_request: http::Request<SdkBody>| {
            let expiration = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() + 60;
            let credentials = serde_json::json!({
                "accessKeyId": "KEY",
                "secretAccessKey": "SECRET-ACCESS-KEY",
                "sessionToken": "SECRET-SESSION-TOKEN",
                "expiration": expiration,
            });
            let body = serde_json::json!({ "credentials": credentials, "refreshToken": "SECRET-REFRESH" });
            http::Response::builder().status(200).body(body.to_string()).unwrap()
        });
        let config = aws_types::SdkConfig::builder()
            .region(Region::new("us-west-2"))
            .credentials_provider(SharedCredentialsProvider::new(Credentials::for_tests()))
            .http_client(http_client)
            .build();
        let provider = WorkloadIdentityCredentials::new(&config);
        let ctx = RequestContext::builder("session-trace").workload_identity_context("SECRET-CONTEXT").build();
        for _ in 0..2 {
            let credentials = bedrock_agentcore::context::scope(ctx.clone(), provider.provide_credentials()).await;
            assert_eq!(credentials.unwrap().access_key_id(), "KEY");
        }

        let logs = String::from_utf8(logs.0.lock().unwrap().clone()).unwrap();
        let requests: Vec<&str> = logs.lines().filter(|line| line.contains("transmitting request")).collect();
        assert_eq!(requests.len(), 2, "{logs}");
        // The second request sends the refresh token. The reply of this test client is
        // in memory, unlike a reply from the network, so its trace line is not checked.
        assert!(requests.iter().all(|line| !line.contains("SECRET")), "{requests:?}");
        assert!(!logs.contains("SECRET-CONTEXT"), "{logs}");
    }
}
