//! Identity operations inside a served app: the workload access token and the
//! callback URL come from the headers of a real request.

mod common;

use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

use aws_sdk_bedrockagentcore::{
    Client, Config,
    config::{Region, http::HttpResponse},
    operation::{
        get_resource_api_key::GetResourceApiKeyOutput, get_resource_oauth2_token::GetResourceOauth2TokenOutput,
    },
    primitives::{Blob, SdkBody},
};
use aws_smithy_http_client::test_util::infallible_client_fn;
use aws_smithy_mocks::{Rule, RuleMode, mock, mock_client};
use axum::{Router, extract::State, http::HeaderMap, routing::get};
use bedrock_agentcore::{
    ErrorKind, RequestContext, context,
    context::WorkloadAccessToken,
    identity::{AuthFlow, IdentityClient},
    runtime::{BedrockAgentCoreApp, Response},
};
use common::*;
use futures_util::stream;
use reqwest::StatusCode;
use serde_json::{Value, json};
use tokio::sync::mpsc;

const LEGACY_WAT: &str = "WorkloadAccessToken";
const CALLBACK: &str = "OAuth2CallbackUrl";
const MISSING_TOKEN: &str = "A workload access token is required. Set .workload_access_token(..) to a nonempty token \
                             or omit the setter to use a token from the request context.";

/// Answers every request for an API key with a key that names the token it carried.
fn key_rule() -> Rule {
    mock!(Client::get_resource_api_key).then_compute_output(|request| {
        let key = format!("key-for-{}", request.workload_identity_token().unwrap());
        GetResourceApiKeyOutput::builder().api_key(key).build().unwrap()
    })
}

fn identity(rules: &[&Rule]) -> IdentityClient {
    IdentityClient::from_client(mock_client!(aws_sdk_bedrockagentcore, RuleMode::MatchAny, rules))
}

/// A handler that replies with the API key for the token of its invocation.
fn key_handler(
    identity: IdentityClient,
) -> impl Fn(Value) -> std::pin::Pin<Box<dyn Future<Output = Result<Value, bedrock_agentcore::Error>> + Send>>
+ Send
+ Sync
+ 'static {
    move |_payload| {
        let request = identity.api_key("orders");
        Box::pin(async move { Ok(json!({ "key": request.send().await?.expose() })) })
    }
}

#[tokio::test]
async fn handler_uses_the_canonical_token_header_then_the_legacy_one_and_fails_without_a_token() {
    let rule = key_rule();
    let server = Server::start(BedrockAgentCoreApp::builder().invocation(key_handler(identity(&[&rule])))).await;

    let both = [(SESSION, "s"), (LEGACY_WAT, "LEGACY"), (WAT, "CANONICAL")];
    assert_eq!(server.invoke(&both, "{}").await, (StatusCode::OK, json!({ "key": "key-for-CANONICAL" })));
    let legacy = [(SESSION, "s"), (LEGACY_WAT, "LEGACY")];
    assert_eq!(server.invoke(&legacy, "{}").await, (StatusCode::OK, json!({ "key": "key-for-LEGACY" })));
    assert_eq!(rule.num_calls(), 2);

    // The error of the SDK is the reply of the runtime, and no request was made.
    for headers in [&[(SESSION, "s")][..], &[(SESSION, "s"), (WAT, "")]] {
        let reply = server.invoke(headers, "{}").await;
        assert_eq!(reply, (StatusCode::INTERNAL_SERVER_ERROR, json!({ "error": MISSING_TOKEN })));
    }
    assert_eq!(rule.num_calls(), 2);
    server.stop().await;
}

#[tokio::test]
async fn failed_call_is_reported_without_the_token_or_the_cause() {
    let rule = mock!(Client::get_resource_api_key).then_http_response(|| {
        let mut response =
            HttpResponse::new(403u16.try_into().unwrap(), SdkBody::from(r#"{"message":"denied for SECRET-CAUSE"}"#));
        response.headers_mut().insert("x-amzn-errortype", "AccessDeniedException");
        response.headers_mut().insert("x-amzn-requestid", "request-1");
        response
    });
    let server = Server::start(BedrockAgentCoreApp::builder().invocation(key_handler(identity(&[&rule])))).await;
    let reply = server.invoke(&[(SESSION, "s"), (WAT, "SECRET-TOKEN")], "{}").await;
    assert_eq!(
        reply,
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            json!({ "error": "GetResourceApiKey failed: AccessDeniedException (request ID: request-1)" })
        )
    );
    server.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn parallel_invocations_get_the_key_for_their_own_token() {
    let rule = key_rule();
    let server =
        Arc::new(Server::start(BedrockAgentCoreApp::builder().invocation(key_handler(identity(&[&rule])))).await);
    let callers: Vec<_> = (0..32)
        .map(|i| {
            let server = server.clone();
            tokio::spawn(async move {
                let token = format!("TOKEN-{i}");
                let reply = server.invoke(&[(SESSION, "s"), (WAT, &token)], "{}").await;
                assert_eq!(reply, (StatusCode::OK, json!({ "key": format!("key-for-{token}") })));
            })
        })
        .collect();
    for caller in callers {
        caller.await.unwrap();
    }
    assert_eq!(rule.num_calls(), 32);
    Arc::into_inner(server).unwrap().stop().await;
}

#[tokio::test]
async fn stream_items_and_scoped_tasks_have_the_token_and_unscoped_tasks_do_not() {
    let rule = key_rule();
    let identity = identity(&[&rule]);

    let streaming = {
        let identity = identity.clone();
        move |_payload: Value| {
            let identity = identity.clone();
            // The item is produced after the handler has returned.
            let items = stream::once(async move {
                let key = identity.api_key("orders").send().await?;
                Ok::<_, bedrock_agentcore::Error>(json!({ "key": key.expose() }))
            });
            async move { Ok::<_, BoxError>(Response::stream(items)) }
        }
    };
    let server = Server::start(BedrockAgentCoreApp::builder().invocation(streaming)).await;
    let headers = [(SESSION, "s"), (WAT, "STREAM"), ("accept", "text/event-stream")];
    let mut events = SseReader::new(server.send("POST", "/invocations", &headers, "{}").await);
    assert_eq!(events.next().await.as_deref(), Some(r#"data: {"key":"key-for-STREAM"}"#));
    assert_eq!(events.next().await, None);
    server.stop().await;

    let spawning = move |_payload: Value, ctx: RequestContext| {
        let identity = identity.clone();
        async move {
            let key = |request: bedrock_agentcore::identity::ApiKeyBuilder| async move {
                match request.send().await {
                    Ok(key) => key.expose().to_owned(),
                    Err(error) => format!("{:?}", error.kind()),
                }
            };
            let unscoped = tokio::spawn(key(identity.api_key("orders")));
            let scoped = tokio::spawn(context::scope(ctx.clone(), key(identity.api_key("orders"))));
            let token = ctx.workload_access_token().cloned().ok_or("no token")?;
            let explicit = tokio::spawn(key(identity.api_key("orders").workload_access_token(token)));
            Ok::<_, BoxError>(json!({
                "unscoped": unscoped.await?,
                "scoped": scoped.await?,
                "explicit": explicit.await?,
            }))
        }
    };
    let server = Server::start(BedrockAgentCoreApp::builder().invocation(spawning)).await;
    let (status, reply) = server.invoke(&[(SESSION, "s"), (WAT, "TASK")], "{}").await;
    assert_eq!(status, StatusCode::OK);
    let expected = json!({ "unscoped": "MissingWorkloadToken", "scoped": "key-for-TASK", "explicit": "key-for-TASK" });
    assert_eq!(reply, expected);
    server.stop().await;
}

/// Replies with the key, or with `401` and the kind of the error.
async fn key_or_kind(request: bedrock_agentcore::identity::ApiKeyBuilder) -> (StatusCode, String) {
    match request.send().await {
        Ok(key) => (StatusCode::OK, key.expose().to_owned()),
        Err(error) => (StatusCode::UNAUTHORIZED, format!("{:?}", error.kind())),
    }
}

async fn ambient_route(State(identity): State<IdentityClient>) -> (StatusCode, String) {
    key_or_kind(identity.api_key("orders")).await
}

async fn extractor_route(State(identity): State<IdentityClient>, _ctx: RequestContext) -> (StatusCode, String) {
    key_or_kind(identity.api_key("orders")).await
}

async fn explicit_route(State(identity): State<IdentityClient>, headers: HeaderMap) -> (StatusCode, String) {
    let token = headers.get(WAT).and_then(|value| value.to_str().ok()).unwrap_or_default();
    key_or_kind(identity.api_key("orders").workload_access_token(WorkloadAccessToken::new(token))).await
}

/// A route of the customer has a request context only when the request has the
/// session header.
#[tokio::test]
async fn customer_route_has_the_token_with_the_session_header_and_needs_an_explicit_one_without_it() {
    let rule = key_rule();
    let routes = Router::new()
        .route("/ambient", get(ambient_route))
        .route("/extractor", get(extractor_route))
        .route("/explicit", get(explicit_route))
        .with_state(identity(&[&rule]));
    let echo = |payload: Value| async move { Ok::<_, BoxError>(payload) };
    let server = Server::start(BedrockAgentCoreApp::builder().invocation(echo).routes(routes)).await;
    let get = |path: &'static str, headers: &'static [(&'static str, &'static str)]| {
        let server = &server;
        async move {
            let response = server.send("GET", path, headers, "").await;
            (response.status(), response.text().await.unwrap())
        }
    };
    let with_session = &[(SESSION, "s"), (WAT, "ROUTE")][..];
    let without_session = &[(WAT, "ROUTE")][..];
    let key = (StatusCode::OK, "key-for-ROUTE".to_owned());

    assert_eq!(get("/ambient", with_session).await, key);
    assert_eq!(get("/extractor", with_session).await, key);
    assert_eq!(get("/explicit", with_session).await, key);

    // Without the session header the extractor rejects the request. A handler without
    // the extractor runs, and finds no token unless it passes one itself.
    assert_eq!(get("/extractor", without_session).await.0, StatusCode::BAD_REQUEST);
    assert_eq!(get("/ambient", without_session).await, (StatusCode::UNAUTHORIZED, "MissingWorkloadToken".to_owned()));
    assert_eq!(get("/explicit", without_session).await, key);
    assert_eq!(rule.num_calls(), 4);
    server.stop().await;
}

#[tokio::test]
async fn invocation_through_the_data_plane_client_carries_the_token_of_the_request() {
    let forwarded = Arc::new(Mutex::new(Vec::new()));
    let seen = forwarded.clone();
    let http_client = infallible_client_fn(move |request| {
        let token = request.headers().get(WAT).map(|value| value.to_str().unwrap().to_owned());
        seen.lock().unwrap().push(token);
        http::Response::builder().status(200).body("{}").unwrap()
    });
    let config = Config::builder().with_test_defaults_v2().region(Region::new("us-west-2")).http_client(http_client);
    let identity = IdentityClient::from_client(Client::from_conf(config.build()));
    let handler = move |_payload: Value| {
        let invoke = identity
            .data_plane()
            .invoke_agent_runtime()
            .agent_runtime_arn("arn:aws:bedrock-agentcore:us-west-2:111122223333:runtime/other-agent")
            .payload(Blob::new("{}"));
        async move {
            // The reply of the test HTTP client is not a valid one. Only the request matters.
            let _ = invoke.send().await;
            Ok::<_, BoxError>(json!({}))
        }
    };
    let server = Server::start(BedrockAgentCoreApp::builder().invocation(handler)).await;
    for headers in [&[(SESSION, "s"), (WAT, "FORWARDED")][..], &[(SESSION, "s")]] {
        assert_eq!(server.invoke(headers, "{}").await.0, StatusCode::OK);
    }
    assert_eq!(*forwarded.lock().unwrap(), [Some("FORWARDED".to_owned()), None]);
    server.stop().await;
}

fn with_url() -> GetResourceOauth2TokenOutput {
    GetResourceOauth2TokenOutput::builder()
        .authorization_url("https://consent.example/authorize")
        .session_uri("urn:session:1")
        .build()
}

/// A handler that streams the authorization URL and then the outcome, as the tool of
/// `examples/user_federation.rs` does. This test waits for one poll, which takes five seconds.
#[tokio::test]
async fn consent_url_is_streamed_and_the_poll_uses_the_callback_url_of_the_request() {
    let callbacks = Arc::new(Mutex::new(Vec::new()));
    let seen = callbacks.clone();
    let rule = mock!(Client::get_resource_oauth2_token)
        .match_requests(move |request| {
            let session = request.session_uri().map(str::to_owned);
            seen.lock().unwrap().push((request.resource_oauth2_return_url().map(str::to_owned), session));
            true
        })
        .sequence()
        .output(with_url)
        .output(|| GetResourceOauth2TokenOutput::builder().access_token("ACCESS").build())
        .build();
    let identity = identity(&[&rule]);
    let handler = move |_payload: Value| {
        let (urls, received) = mpsc::channel(1);
        let token = identity
            .oauth2_token("calendar", AuthFlow::UserFederation)
            .on_auth_url(move |url| {
                let urls = urls.clone();
                async move { urls.send(url).await.map_err(|_| "the caller is gone") }
            })
            .send();
        let events = stream::unfold((Box::pin(token), received, false), |(mut token, mut received, done)| async move {
            if done {
                return None;
            }
            tokio::select! {
                biased;
                Some(url) = received.recv() => {
                    Some((Ok(json!({ "authorization_url": url.expose() })), (token, received, false)))
                }
                result = &mut token => {
                    Some((result.map(|token| json!({ "token": token.expose() })), (token, received, true)))
                }
            }
        });
        async move { Ok::<_, BoxError>(Response::stream(events)) }
    };
    let server = Server::start(BedrockAgentCoreApp::builder().invocation(handler)).await;
    let headers =
        [(SESSION, "s"), (WAT, "TOKEN"), (CALLBACK, "https://app.example/callback"), ("accept", "text/event-stream")];
    let started = tokio::time::Instant::now();
    let mut events = SseReader::new(server.send("POST", "/invocations", &headers, "{}").await);
    let url = events.next().await.unwrap();
    assert_eq!(url, r#"data: {"authorization_url":"https://consent.example/authorize"}"#);
    assert!(started.elapsed() < Duration::from_secs(4), "the URL arrives before the first poll");
    // The poll is five seconds after the first response. Heartbeat comments may come first.
    let outcome = loop {
        let record = events.next().await.unwrap();
        if !record.starts_with(':') {
            break record;
        }
    };
    assert_eq!(outcome, r#"data: {"token":"ACCESS"}"#);
    assert_eq!(events.next().await, None);

    let callback = Some("https://app.example/callback".to_owned());
    let expected = [(callback.clone(), None), (callback, Some("urn:session:1".to_owned()))];
    assert_eq!(*callbacks.lock().unwrap(), expected);
    server.stop().await;
}

/// A handler that waits for a consent is dropped at the shutdown deadline, and its
/// polling ends with it. This test waits past the time of the next poll.
#[tokio::test]
async fn handler_dropped_at_the_shutdown_deadline_stops_polling() {
    let rule = mock!(Client::get_resource_oauth2_token).sequence().output(with_url).repeatedly().build();
    let identity = identity(&[&rule]);
    let handler = move |_payload: Value| {
        let request = identity.oauth2_token("calendar", AuthFlow::UserFederation);
        async move { Ok::<_, bedrock_agentcore::Error>(json!({ "token": request.send().await?.expose() })) }
    };
    let builder = BedrockAgentCoreApp::builder().invocation(handler).shutdown_grace(Duration::from_millis(100));
    let server = Server::start(builder).await;
    let request = client().post(format!("{}/invocations", server.base)).header(SESSION, "s").header(WAT, "TOKEN");
    let mut reply = tokio::spawn(request.body("{}").send());
    // The handler is waiting for the consent once it has made its first call. A
    // handler that fails before that call replies instead, and never makes one.
    let first_call = async {
        while rule.num_calls() == 0 && !reply.is_finished() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    let waited = tokio::time::timeout(DEADLINE, first_call).await;
    if waited.is_err() || rule.num_calls() == 0 {
        // The server is stopped before the test fails, whatever state it is in.
        let stopped = server.shut_down().await.0;
        let replied = tokio::time::timeout(DEADLINE, &mut reply).await;
        let status = replied.map(|reply| reply.unwrap().map(|reply| reply.status()));
        panic!("the handler made no call to AgentCore Identity. Its reply: {status:?}. The server: {stopped:?}");
    }

    let (result, _) = server.shut_down().await;
    assert_eq!(result.unwrap_err().kind(), ErrorKind::ShutdownTimeout);
    assert_eq!(reply.await.unwrap().unwrap().status(), StatusCode::SERVICE_UNAVAILABLE);
    tokio::time::sleep(Duration::from_millis(5500)).await;
    assert_eq!(rule.num_calls(), 1);
}

/// The encrypted workload identity context of a real request decides which
/// credentials sign the AWS call of the handler.
#[tokio::test]
async fn workload_identity_context_header_decides_the_credentials_of_an_aws_call() {
    use aws_sdk_bedrockagentcore::{
        config::{BehaviorVersion, Credentials, SharedCredentialsProvider},
        primitives::ByteStream,
    };
    use bedrock_agentcore::identity::WorkloadIdentityCredentials;
    use futures_util::FutureExt;

    const CONTEXT: &str = "x-amzn-bedrock-agentcore-runtime-encrypted-workload-identity-context";
    // The access key that signed each call of the handler, and the status of the next exchange.
    let signed_by = Arc::new(Mutex::new(Vec::new()));
    let exchange_status = Arc::new(Mutex::new(200u16));
    let (calls, status) = (signed_by.clone(), exchange_status.clone());
    let http_client = infallible_client_fn(move |request: http::Request<SdkBody>| {
        let authorization = request.headers()["authorization"].to_str().unwrap();
        let access_key = authorization.split_once("Credential=").unwrap().1.split('/').next().unwrap().to_owned();
        let reply = |status: u16, body: Value| http::Response::builder().status(status).body(body.to_string()).unwrap();
        if request.uri().path() != "/identities/GetIAMWorkloadIdentityCredentials" {
            calls.lock().unwrap().push(access_key);
            return reply(200, json!({ "workloadAccessToken": "token" }));
        }
        assert_eq!(access_key, "ANOTREAL", "the exchange is signed with the execution role credentials");
        let body = ByteStream::new(request.into_body()).collect().now_or_never().unwrap().unwrap();
        let body: Value = serde_json::from_slice(&body.into_bytes()).unwrap();
        let context = body["mode"]["issue"]["encryptedContext"].as_str().unwrap();
        let credentials = json!({
            "accessKeyId": format!("KEY-FOR-{context}"),
            "secretAccessKey": "secret",
            "sessionToken": "session",
            "expiration": "2099-01-01T00:00:00Z",
        });
        reply(*status.lock().unwrap(), json!({ "credentials": credentials }))
    });
    let config = aws_types::SdkConfig::builder()
        .behavior_version(BehaviorVersion::latest())
        .region(Region::new("us-west-2"))
        .credentials_provider(SharedCredentialsProvider::new(Credentials::for_tests()))
        .http_client(http_client)
        .build();
    let client = Client::new(&WorkloadIdentityCredentials::configure(&config));
    // The handler makes its AWS call only when the payload asks for it.
    let handler = move |calls_aws: bool| {
        let call = client.get_workload_access_token().workload_name("agent").send();
        async move {
            if calls_aws {
                call.await.map_err(|error| BoxError::from(error.to_string()))?;
            }
            Ok::<_, BoxError>("done")
        }
    };
    let server = Server::start(BedrockAgentCoreApp::builder().invocation(handler)).await;

    // (session, context header, whether the handler calls AWS, status of the exchange,
    // status of the invocation, access key of the call)
    let cases = [
        ("session-1", None, true, 200, StatusCode::OK, Some("ANOTREAL")),
        // The session keeps a context that arrives with an invocation that makes no AWS call.
        ("session-1", Some("CONTEXT-1"), false, 200, StatusCode::OK, None),
        ("session-1", None, true, 200, StatusCode::OK, Some("KEY-FOR-CONTEXT-1")),
        // The exchange fails for the next session. The handler's call is not sent.
        ("session-2", Some("CONTEXT-2"), true, 403, StatusCode::INTERNAL_SERVER_ERROR, None),
        ("session-2", Some("CONTEXT-2"), true, 200, StatusCode::OK, Some("KEY-FOR-CONTEXT-2")),
        // Back in the first session, an invocation without the header has the identity of that session.
        ("session-1", None, true, 200, StatusCode::OK, Some("KEY-FOR-CONTEXT-1")),
        // A session that sent no context gets no identity of another session.
        ("session-3", None, true, 200, StatusCode::INTERNAL_SERVER_ERROR, None),
    ];
    for (session, context, calls_aws, exchange, expected, access_key) in cases {
        *exchange_status.lock().unwrap() = exchange;
        let mut headers = vec![(SESSION, session)];
        headers.extend(context.map(|context| (CONTEXT, context)));
        let (status, reply) = server.invoke(&headers, calls_aws.to_string()).await;
        assert_eq!(status, expected, "{session} {context:?}: {reply}");
        assert_eq!(
            std::mem::take(&mut *signed_by.lock().unwrap()),
            Vec::from_iter(access_key),
            "{session} {context:?}"
        );
    }
    server.stop().await;
}
