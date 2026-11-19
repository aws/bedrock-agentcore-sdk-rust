use std::error::Error as _;

use aws_sdk_bedrockagentcore::{
    Client,
    config::{BehaviorVersion, Credentials, SharedCredentialsProvider, http::HttpResponse},
    error::SdkError,
    operation::get_resource_api_key::{GetResourceApiKeyError, GetResourceApiKeyOutput},
    primitives::SdkBody,
    types::error::AccessDeniedException,
};
use aws_smithy_mocks::{Rule, RuleMode, mock, mock_client};

use super::*;
use crate::context::{self, WorkloadAccessToken};

const MISSING_TOKEN: &str = "A workload access token is required. Set .workload_access_token(..) to a nonempty token \
                             or omit the setter to use a token from the request context.";

fn token(value: &str) -> WorkloadAccessToken {
    WorkloadAccessToken::new(value)
}

fn ctx(value: &str) -> RequestContext {
    RequestContext::builder("session").workload_access_token(token(value)).build()
}

/// Answers a request for `provider` that carries `wat` with `key`.
fn key_rule(provider: &'static str, wat: &'static str, key: &'static str) -> Rule {
    mock!(Client::get_resource_api_key)
        .match_requests(move |request| {
            request.resource_credential_provider_name() == Some(provider)
                && request.workload_identity_token() == Some(wat)
        })
        .then_output(move || GetResourceApiKeyOutput::builder().api_key(key).build().unwrap())
}

/// Answers every request with a `200` response that has `body`.
fn body_rule(body: &'static str) -> Rule {
    mock!(Client::get_resource_api_key)
        .then_http_response(move || HttpResponse::new(200u16.try_into().unwrap(), SdkBody::from(body)))
}

fn identity(rules: &[&Rule]) -> IdentityClient {
    IdentityClient::from_client(mock_client!(aws_sdk_bedrockagentcore, RuleMode::MatchAny, rules))
}

type ApiKeySdkError = SdkError<GetResourceApiKeyError, HttpResponse>;

#[tokio::test]
async fn request_carries_the_provider_and_the_explicit_token_before_the_ambient_one() {
    // (explicit token, ambient token, token that the request must carry)
    let cases = [
        (Some("EXPLICIT"), Some("AMBIENT"), "EXPLICIT"),
        (Some("EXPLICIT"), None, "EXPLICIT"),
        (None, Some("AMBIENT"), "AMBIENT"),
    ];
    for (explicit, ambient, expected) in cases {
        let rule = key_rule("orders", expected, "KEY");
        let mut request = identity(&[&rule]).api_key("orders");
        if let Some(explicit) = explicit {
            request = request.workload_access_token(token(explicit));
        }
        let key = match ambient {
            Some(ambient) => context::scope(ctx(ambient), request.send()).await,
            None => request.send().await,
        };
        assert_eq!(key.unwrap().expose(), "KEY", "{explicit:?} {ambient:?}");
        assert_eq!(rule.num_calls(), 1, "{explicit:?} {ambient:?}");
    }
}

#[tokio::test]
async fn missing_or_empty_token_fails_before_any_request() {
    let rule = key_rule("orders", "AMBIENT", "KEY");
    let identity = identity(&[&rule]);
    let request = || identity.api_key("orders");
    let no_token = RequestContext::builder("session").build();

    let failures = [
        ("outside a context", request().send().await),
        ("context without a token", context::scope(no_token, request().send()).await),
        ("context with an empty token", context::scope(ctx(""), request().send()).await),
        // An explicit empty token is not replaced by the ambient one.
        (
            "explicit empty token",
            context::scope(ctx("AMBIENT"), request().workload_access_token(token("")).send()).await,
        ),
    ];
    for (case, result) in failures {
        let error = result.unwrap_err();
        assert_eq!(error.kind(), ErrorKind::MissingWorkloadToken, "{case}");
        assert_eq!(error.to_string(), MISSING_TOKEN, "{case}");
        assert!(error.source().is_none(), "{case}");
    }
    assert_eq!(rule.num_calls(), 0);
}

#[tokio::test]
async fn token_is_read_where_the_request_is_sent_and_not_where_it_was_built() {
    let (first, second) = (key_rule("orders", "FIRST", "KEY-1"), key_rule("orders", "SECOND", "KEY-2"));
    let identity = identity(&[&first, &second]);

    let request = context::scope(ctx("FIRST"), async { identity.api_key("orders") }).await;
    let copy = request.clone();
    assert_eq!(context::scope(ctx("SECOND"), request.send()).await.unwrap().expose(), "KEY-2");
    assert_eq!(context::scope(ctx("FIRST"), copy.send()).await.unwrap().expose(), "KEY-1");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_requests_of_one_client_use_the_token_of_their_own_context() {
    let (first, second) = (key_rule("orders", "FIRST", "KEY-1"), key_rule("orders", "SECOND", "KEY-2"));
    let identity = identity(&[&first, &second]);

    let tasks: Vec<_> = (0..32)
        .map(|i| {
            let (wat, key) = if i % 2 == 0 { ("FIRST", "KEY-1") } else { ("SECOND", "KEY-2") };
            let identity = identity.clone();
            tokio::spawn(context::scope(ctx(wat), async move {
                tokio::task::yield_now().await;
                assert_eq!(identity.api_key("orders").send().await.unwrap().expose(), key);
            }))
        })
        .collect();
    for task in tasks {
        task.await.unwrap();
    }
    assert_eq!((first.num_calls(), second.num_calls()), (16, 16));
}

#[tokio::test]
async fn spawned_task_needs_a_scope_or_an_explicit_token() {
    let rule = key_rule("orders", "AMBIENT", "KEY");
    let identity = identity(&[&rule]);
    let ambient = ctx("AMBIENT");

    context::scope(ambient.clone(), async {
        let unscoped = tokio::spawn(identity.api_key("orders").send());
        assert_eq!(unscoped.await.unwrap().unwrap_err().kind(), ErrorKind::MissingWorkloadToken);

        let scoped = tokio::spawn(context::scope(ambient.clone(), identity.api_key("orders").send()));
        assert_eq!(scoped.await.unwrap().unwrap().expose(), "KEY");

        let explicit = tokio::spawn(identity.api_key("orders").workload_access_token(token("AMBIENT")).send());
        assert_eq!(explicit.await.unwrap().unwrap().expose(), "KEY");
    })
    .await;
    assert_eq!(rule.num_calls(), 2);
}

/// The generated deserializer turns a missing `apiKey` member into an empty string.
#[tokio::test]
async fn successful_response_without_an_api_key_is_an_error() {
    for body in ["{}", r#"{"apiKey":""}"#] {
        let rule = body_rule(body);
        let error = identity(&[&rule]).api_key("orders").workload_access_token(token("WAT")).send().await.unwrap_err();
        assert_eq!(error.kind(), ErrorKind::NoApiKey, "{body}");
        assert_eq!(error.to_string(), "No API key returned for provider: orders", "{body}");
        assert!(error.source().is_none(), "{body}");
        assert_eq!(rule.num_calls(), 1, "{body}");
    }

    let rule = body_rule(r#"{"apiKey":"KEY"}"#);
    let key = identity(&[&rule]).api_key("orders").workload_access_token(token("WAT")).send().await.unwrap();
    assert_eq!(key.expose(), "KEY");
}

/// Answers every request with an error response of the service.
fn error_rule(status: u16, error_type: &'static str, request_id: &'static str) -> Rule {
    mock!(Client::get_resource_api_key).then_http_response(move || {
        let body = SdkBody::from(r#"{"message":"SENTINEL-MESSAGE"}"#);
        let mut response = HttpResponse::new(status.try_into().unwrap(), body);
        response.headers_mut().insert("x-amzn-errortype", error_type);
        response.headers_mut().insert("x-amzn-requestid", request_id);
        response
    })
}

/// A log line of the text alone tells a denied call from a wrong provider name.
#[tokio::test]
async fn failed_call_names_the_error_code_and_the_request_id_and_keeps_the_sdk_error_as_its_source() {
    let send = |rule: Rule| async move {
        identity(&[&rule]).api_key("orders").workload_access_token(token("WAT")).send().await.unwrap_err()
    };

    let denied = send(error_rule(403, "AccessDeniedException", "request-1")).await;
    assert_eq!(denied.kind(), ErrorKind::Service);
    assert_eq!(denied.to_string(), "GetResourceApiKey failed: AccessDeniedException (request ID: request-1)");
    let source = denied.source().unwrap().downcast_ref::<ApiKeySdkError>().unwrap();
    assert!(source.as_service_error().is_some_and(GetResourceApiKeyError::is_access_denied_exception), "{source}");

    let unknown = send(error_rule(404, "ResourceNotFoundException", "request-2")).await;
    assert_eq!(unknown.to_string(), "GetResourceApiKey failed: ResourceNotFoundException (request ID: request-2)");

    // The message of the service stays in the source.
    for error in [&denied, &unknown] {
        assert!(!format!("{error} {error:?} {error:#?}").contains("SENTINEL"));
    }

    // Values that are not identifiers are left out, whatever a response puts there.
    let odd = send(error_rule(400, "SENTINEL code", "SENTINEL id")).await;
    assert_eq!(odd.to_string(), "GetResourceApiKey failed: service error");

    // An error without a code, as a mocked one, has the classification of the AWS SDK.
    let modeled = mock!(Client::get_resource_api_key).then_error(|| {
        GetResourceApiKeyError::AccessDeniedException(AccessDeniedException::builder().message("denied").build())
    });
    assert_eq!(send(modeled).await.to_string(), "GetResourceApiKey failed: service error");
}

/// The SDK error of a response that cannot be decoded keeps the response body, and
/// its `Debug` output prints the body.
#[tokio::test]
async fn error_of_an_undecodable_response_does_not_print_the_api_key_in_the_body() {
    let rule = body_rule(r#"{"apiKey":"SENTINEL-KEY""#);
    let error = identity(&[&rule]).api_key("orders").workload_access_token(token("WAT")).send().await.unwrap_err();
    assert_eq!(error.kind(), ErrorKind::Service);
    assert_eq!(error.to_string(), "GetResourceApiKey failed: service error");
    let debug = r#"Error { kind: Service, message: "GetResourceApiKey failed: service error", .. }"#;
    assert_eq!(format!("{error:?}"), debug);
    assert!(!format!("{error:#?}").contains("SENTINEL"), "{error:#?}");

    // The typed source is still there for a caller that needs it.
    assert!(error.source().unwrap().is::<ApiKeySdkError>());
}

#[tokio::test]
async fn config_without_a_region_fails_when_the_request_is_sent() {
    let config = SdkConfig::builder()
        .behavior_version(BehaviorVersion::latest())
        .credentials_provider(SharedCredentialsProvider::new(Credentials::for_tests()))
        .http_client(aws_smithy_mocks::create_mock_http_client())
        .build();
    let identity = IdentityClient::new(&config);

    let error = identity.api_key("orders").workload_access_token(token("WAT")).send().await.unwrap_err();
    assert_eq!(error.kind(), ErrorKind::Service);
    assert_eq!(error.to_string(), "GetResourceApiKey failed: dispatch failure");
    assert!(error.source().unwrap().is::<ApiKeySdkError>());
}

#[test]
fn debug_output_shows_no_secret() {
    let rule = key_rule("orders", "WAT", "KEY");
    let identity = identity(&[&rule]);
    let request = identity.api_key("orders").workload_access_token(token("SECRET-TOKEN"));
    let debug = format!("{identity:?} {request:?} {:?} {:#?}", ApiKey::new("SECRET-KEY"), ApiKey::new("SECRET-KEY"));
    // No message with the text: a failure here must not print what the test guards.
    assert!(debug.contains(r#"provider: "orders""#) && debug.contains("*** Sensitive Data Redacted ***"));
    assert!(!debug.contains("SECRET"));
}
