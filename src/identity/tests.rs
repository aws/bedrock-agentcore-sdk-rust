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

mod oauth2 {
    use std::{
        sync::{Arc, Mutex},
        time::Duration,
    };

    use aws_sdk_bedrockagentcore::{
        Config,
        config::{Region, retry::RetryConfig},
        operation::get_resource_oauth2_token::{
            GetResourceOauth2TokenError, GetResourceOauth2TokenInput, GetResourceOauth2TokenOutput,
        },
        types::{Oauth2FlowType, SessionStatus},
    };
    use aws_smithy_http_client::test_util::{ReplayEvent, StaticReplayClient};
    use aws_smithy_mocks::RuleBuilder;
    use tokio::time::Instant;

    use super::*;
    use crate::identity::poller;

    const URL: &str = "https://consent.example/SENTINEL-URL";
    type Oauth2SdkError = SdkError<GetResourceOauth2TokenError, HttpResponse>;

    /// The requests that a rule has seen, each with the time since the test started.
    #[derive(Clone)]
    struct Seen {
        start: Instant,
        requests: Arc<Mutex<Vec<(Duration, GetResourceOauth2TokenInput)>>>,
    }

    impl Seen {
        fn new() -> Self {
            Self { start: Instant::now(), requests: Arc::default() }
        }

        /// A rule builder that records every request.
        fn rule(
            &self,
        ) -> RuleBuilder<GetResourceOauth2TokenInput, GetResourceOauth2TokenOutput, GetResourceOauth2TokenError>
        {
            let seen = self.clone();
            mock!(Client::get_resource_oauth2_token).match_requests(move |request| {
                seen.requests.lock().unwrap().push((seen.start.elapsed(), request.clone()));
                true
            })
        }

        fn requests(&self) -> Vec<GetResourceOauth2TokenInput> {
            self.requests.lock().unwrap().iter().map(|(_, request)| request.clone()).collect()
        }

        fn seconds(&self) -> Vec<u64> {
            self.requests.lock().unwrap().iter().map(|(at, _)| at.as_secs()).collect()
        }
    }

    fn with_token() -> GetResourceOauth2TokenOutput {
        GetResourceOauth2TokenOutput::builder().access_token("TOKEN").build()
    }

    fn with_url() -> GetResourceOauth2TokenOutput {
        GetResourceOauth2TokenOutput::builder()
            .authorization_url(URL)
            .session_uri("urn:session:1")
            .session_status(SessionStatus::InProgress)
            .build()
    }

    fn wat(request: Oauth2TokenBuilder) -> Oauth2TokenBuilder {
        request.workload_access_token(token("WAT"))
    }

    #[tokio::test]
    async fn every_flow_returns_the_token_of_the_first_response() {
        let flows = [
            (AuthFlow::M2m, Oauth2FlowType::M2M),
            (AuthFlow::UserFederation, Oauth2FlowType::UserFederation),
            (AuthFlow::OnBehalfOfTokenExchange, Oauth2FlowType::OnBehalfOfTokenExchange),
        ];
        for (flow, expected) in flows {
            let seen = Seen::new();
            let rule = seen.rule().then_output(with_token);
            let access = wat(identity(&[&rule]).oauth2_token("orders", flow)).send().await.unwrap();
            assert_eq!(access.expose(), "TOKEN");

            // The defaults: an empty scope list, and no member for every other option.
            let [request] = &seen.requests()[..] else { panic!("one request for {flow:?}") };
            assert_eq!(request.resource_credential_provider_name(), Some("orders"));
            assert_eq!(request.workload_identity_token(), Some("WAT"));
            assert_eq!(request.oauth2_flow(), Some(&expected));
            assert_eq!(request.scopes, Some(vec![]));
            assert_eq!((&request.resources, &request.audiences), (&None, &None));
            assert_eq!((request.session_uri(), request.resource_oauth2_return_url()), (None, None));
            assert_eq!((request.force_authentication(), request.custom_state()), (None, None));
            assert_eq!(request.custom_parameters(), None);
        }
    }

    #[tokio::test]
    async fn options_are_sent_as_given_and_lists_are_replaced() {
        let seen = Seen::new();
        let rule = seen.rule().then_output(with_token);
        let identity = identity(&[&rule]);
        wat(identity.oauth2_token("orders", AuthFlow::UserFederation))
            .scopes(["dropped"])
            .scopes(["read", "write"])
            .resources(["https://orders.example"])
            .audiences(["orders"])
            .callback_url("https://app.example/callback")
            .force_authentication(true)
            .custom_state("STATE")
            .custom_parameters([("prompt", "consent")])
            .send()
            .await
            .unwrap();
        // Lists that were set to empty are sent as empty lists.
        wat(identity.oauth2_token("orders", AuthFlow::M2m))
            .resources(Vec::<String>::new())
            .audiences(Vec::<String>::new())
            .force_authentication(false)
            .send()
            .await
            .unwrap();

        let [full, empty] = &seen.requests()[..] else { panic!("two requests") };
        assert_eq!(full.scopes(), ["read", "write"]);
        assert_eq!(full.resources, Some(vec!["https://orders.example".to_owned()]));
        assert_eq!(full.audiences, Some(vec!["orders".to_owned()]));
        assert_eq!(full.resource_oauth2_return_url(), Some("https://app.example/callback"));
        assert_eq!((full.force_authentication(), full.custom_state()), (Some(true), Some("STATE")));
        assert_eq!(full.custom_parameters().unwrap().get("prompt").map(String::as_str), Some("consent"));
        assert_eq!((&empty.resources, &empty.audiences), (&Some(vec![]), &Some(vec![])));
        assert_eq!(empty.force_authentication(), Some(false));
    }

    #[tokio::test]
    async fn callback_url_is_the_explicit_one_before_the_one_of_the_context() {
        let seen = Seen::new();
        let rule = seen.rule().then_output(with_token);
        let identity = identity(&[&rule]);
        let ambient = RequestContext::builder("session")
            .workload_access_token(token("WAT"))
            .oauth2_callback_url("https://ambient.example/callback")
            .build();
        let request = || identity.oauth2_token("orders", AuthFlow::UserFederation);

        context::scope(ambient.clone(), request().callback_url("https://explicit.example/callback").send())
            .await
            .unwrap();
        context::scope(ambient, request().send()).await.unwrap();
        context::scope(ctx("WAT"), request().send()).await.unwrap();

        let urls: Vec<_> =
            seen.requests().iter().map(|request| request.resource_oauth2_return_url().map(str::to_owned)).collect();
        assert_eq!(
            urls,
            [
                Some("https://explicit.example/callback".to_owned()),
                Some("https://ambient.example/callback".to_owned()),
                None
            ]
        );
    }

    #[tokio::test]
    async fn token_wins_over_a_url_and_a_response_with_neither_is_an_error() {
        let both = mock!(Client::get_resource_oauth2_token).then_output(|| {
            GetResourceOauth2TokenOutput::builder().access_token("TOKEN").authorization_url(URL).build()
        });
        let called = Arc::new(Mutex::new(0));
        let count = called.clone();
        let access = wat(identity(&[&both]).oauth2_token("orders", AuthFlow::UserFederation))
            .on_auth_url(move |_| {
                *count.lock().unwrap() += 1;
                async { Ok::<_, std::io::Error>(()) }
            })
            .send()
            .await
            .unwrap();
        assert_eq!((access.expose(), *called.lock().unwrap(), both.num_calls()), ("TOKEN", 0, 1));

        let empty = || GetResourceOauth2TokenOutput::builder().access_token("").authorization_url("").build();
        for output in [GetResourceOauth2TokenOutput::builder().build(), empty()] {
            let rule = mock!(Client::get_resource_oauth2_token).then_output(move || output.clone());
            let error =
                wat(identity(&[&rule]).oauth2_token("orders", AuthFlow::UserFederation)).send().await.unwrap_err();
            assert_eq!(error.kind(), ErrorKind::NoTokenOrAuthUrl);
            assert_eq!(error.to_string(), "Identity service did not return a token or authorization URL");
            assert_eq!(rule.num_calls(), 1);
        }
    }

    /// A later URL, a failed session status and an empty token keep the polling going.
    #[tokio::test(start_paused = true)]
    async fn consent_notifies_once_then_polls_every_five_seconds_with_the_session_of_the_first_response() {
        let seen = Seen::new();
        let rule = seen
            .rule()
            .sequence()
            .output(with_url)
            .output(|| GetResourceOauth2TokenOutput::builder().authorization_url("https://other.example").build())
            .output(|| GetResourceOauth2TokenOutput::builder().session_status(SessionStatus::Failed).build())
            .output(|| GetResourceOauth2TokenOutput::builder().access_token("").session_uri("urn:other").build())
            .output(with_token)
            .build();
        let urls = Arc::new(Mutex::new(Vec::new()));
        let notified = urls.clone();

        let access = wat(identity(&[&rule]).oauth2_token("orders", AuthFlow::UserFederation))
            .scopes(["read"])
            .audiences(["orders"])
            .callback_url("https://app.example/callback")
            .custom_state("STATE")
            .custom_parameters([("prompt", "consent")])
            .force_authentication(true)
            .on_auth_url(move |url| {
                notified.lock().unwrap().push(url.expose().to_owned());
                async { Ok::<_, std::io::Error>(()) }
            })
            .send()
            .await
            .unwrap();
        assert_eq!(access.expose(), "TOKEN");
        assert_eq!(*urls.lock().unwrap(), [URL]);
        assert_eq!(seen.seconds(), [0, 5, 10, 15, 20]);

        let requests = seen.requests();
        assert_eq!((requests[0].session_uri(), requests[0].force_authentication()), (None, Some(true)));
        for poll in &requests[1..] {
            assert_eq!((poll.session_uri(), poll.force_authentication()), (Some("urn:session:1"), None));
            // Everything else repeats the first request.
            assert_eq!(poll.workload_identity_token(), Some("WAT"));
            assert_eq!(poll.resource_credential_provider_name(), Some("orders"));
            assert_eq!(poll.oauth2_flow(), Some(&Oauth2FlowType::UserFederation));
            assert_eq!(
                (poll.scopes(), poll.audiences(), &poll.resources),
                (&["read".to_owned()][..], &["orders".to_owned()][..], &None)
            );
            assert_eq!(poll.resource_oauth2_return_url(), Some("https://app.example/callback"));
            assert_eq!(poll.custom_state(), Some("STATE"));
            assert_eq!(poll.custom_parameters(), requests[0].custom_parameters());
        }
    }

    #[tokio::test(start_paused = true)]
    async fn consent_without_a_callback_or_a_session_uri_still_polls() {
        let seen = Seen::new();
        let rule = seen
            .rule()
            .sequence()
            .output(|| GetResourceOauth2TokenOutput::builder().authorization_url(URL).build())
            .output(with_token)
            .build();
        let access = wat(identity(&[&rule]).oauth2_token("orders", AuthFlow::UserFederation)).send().await.unwrap();
        assert_eq!(access.expose(), "TOKEN");
        assert_eq!(seen.seconds(), [0, 5]);
        assert_eq!(seen.requests()[1].session_uri(), None);
    }

    #[tokio::test(start_paused = true)]
    async fn polling_budget_starts_when_the_callback_has_completed() {
        let seen = Seen::new();
        let rule = seen.rule().sequence().output(with_url).repeatedly().build();
        let error = wat(identity(&[&rule]).oauth2_token("orders", AuthFlow::UserFederation))
            .on_auth_url(|_| async {
                tokio::time::sleep(Duration::from_secs(100)).await;
                Ok::<_, std::io::Error>(())
            })
            .send()
            .await
            .unwrap_err();
        assert_eq!(error.kind(), ErrorKind::AuthorizationTimedOut);
        assert_eq!(
            error.to_string(),
            "Polling timed out after 600 seconds. User may not have completed authorization."
        );
        // The first request, then one every five seconds from 105 to 700 seconds.
        let seconds = seen.seconds();
        assert_eq!((seconds.len(), seconds[1], seconds[120]), (121, 105, 700));
        assert_eq!(seen.start.elapsed(), Duration::from_secs(700));
    }

    #[tokio::test(start_paused = true)]
    async fn request_started_within_the_budget_may_finish_after_it() {
        let start = Instant::now();
        let mut calls = 0;
        let access = poller::poll(|| {
            calls += 1;
            let last = calls == 120;
            async move {
                if last {
                    tokio::time::sleep(Duration::from_secs(30)).await;
                }
                Ok(last.then(|| AccessToken::new("LATE")))
            }
        })
        .await
        .unwrap();
        assert_eq!((access.expose(), calls, start.elapsed()), ("LATE", 120, Duration::from_secs(630)));
    }

    #[tokio::test(start_paused = true)]
    async fn dropped_send_makes_no_further_request() {
        let seen = Seen::new();
        let rule = seen.rule().sequence().output(with_url).repeatedly().build();
        let send = wat(identity(&[&rule]).oauth2_token("orders", AuthFlow::UserFederation)).send();
        assert!(tokio::time::timeout(Duration::from_secs(12), send).await.is_err());
        tokio::time::sleep(Duration::from_secs(60)).await;
        assert_eq!(seen.seconds(), [0, 5, 10]);
    }

    /// The error of the application can contain the URL that it failed to deliver.
    #[derive(Debug)]
    struct DeliveryFailed(String);

    impl std::fmt::Display for DeliveryFailed {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(f, "could not deliver {}", self.0)
        }
    }

    impl std::error::Error for DeliveryFailed {}

    #[tokio::test(start_paused = true)]
    async fn failed_callback_ends_the_send_without_polling_and_without_printing_its_cause() {
        let seen = Seen::new();
        let rule = seen.rule().sequence().output(with_url).repeatedly().build();
        let error = wat(identity(&[&rule]).oauth2_token("orders", AuthFlow::UserFederation))
            .on_auth_url(|url| async move { Err(DeliveryFailed(url.expose().to_owned())) })
            .send()
            .await
            .unwrap_err();
        assert_eq!(error.kind(), ErrorKind::AuthorizationCallbackFailed);
        assert_eq!(error.to_string(), "Failed to deliver the authorization URL");
        assert_eq!(
            format!("{error:?}"),
            r#"Error { kind: AuthorizationCallbackFailed, message: "Failed to deliver the authorization URL", .. }"#
        );
        assert!(!format!("{error:#?}").contains("SENTINEL"), "{error:#?}");
        assert_eq!(error.source().unwrap().downcast_ref::<DeliveryFailed>().unwrap().0, URL);

        tokio::time::sleep(Duration::from_secs(60)).await;
        assert_eq!(seen.seconds(), [0]);
    }

    #[tokio::test(start_paused = true)]
    async fn failed_call_ends_the_send_with_the_sdk_error_as_its_source() {
        let denied = || {
            let body = SdkBody::from(r#"{"message":"SENTINEL-MESSAGE"}"#);
            let mut response = HttpResponse::new(403u16.try_into().unwrap(), body);
            response.headers_mut().insert("x-amzn-errortype", "AccessDeniedException");
            response.headers_mut().insert("x-amzn-requestid", "request-1");
            response
        };
        // The first call, and a call while polling.
        let first = mock!(Client::get_resource_oauth2_token).then_http_response(denied);
        let later = mock!(Client::get_resource_oauth2_token).sequence().output(with_url).http_response(denied).build();
        for (rule, calls) in [(first, 1), (later, 2)] {
            let error =
                wat(identity(&[&rule]).oauth2_token("orders", AuthFlow::UserFederation)).send().await.unwrap_err();
            assert_eq!(error.kind(), ErrorKind::Service);
            let text = "GetResourceOauth2Token failed: AccessDeniedException (request ID: request-1)";
            assert_eq!(error.to_string(), text);
            assert!(!format!("{error:?} {error:#?}").contains("SENTINEL"));
            let source = error.source().unwrap().downcast_ref::<Oauth2SdkError>().unwrap();
            assert!(source.as_service_error().is_some_and(GetResourceOauth2TokenError::is_access_denied_exception));
            assert_eq!(rule.num_calls(), calls);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn throttling_is_an_error_once_the_retries_of_the_sdk_are_used_up() {
        let throttled = || {
            let mut response =
                HttpResponse::new(429u16.try_into().unwrap(), SdkBody::from(r#"{"message":"slow down"}"#));
            response.headers_mut().insert("x-amzn-errortype", "ThrottlingException");
            response.headers_mut().insert("x-amzn-requestid", "request-3");
            response
        };
        let rule = mock!(Client::get_resource_oauth2_token).sequence().http_response(throttled).times(3).build();
        let client = mock_client!(aws_sdk_bedrockagentcore, RuleMode::Sequential, [&rule], |config| {
            config.retry_config(RetryConfig::standard().with_max_attempts(3))
        });
        let error =
            wat(IdentityClient::from_client(client).oauth2_token("orders", AuthFlow::M2m)).send().await.unwrap_err();
        assert_eq!(error.kind(), ErrorKind::Service);
        assert_eq!(error.to_string(), "GetResourceOauth2Token failed: ThrottlingException (request ID: request-3)");
        let source = error.source().unwrap().downcast_ref::<Oauth2SdkError>().unwrap();
        assert!(source.as_service_error().is_some_and(GetResourceOauth2TokenError::is_throttling_exception));
        assert_eq!(rule.num_calls(), 3);
    }

    /// Over the wire: a member that is not set is not serialized.
    #[tokio::test(start_paused = true)]
    async fn serialized_poll_request_has_the_session_uri_and_no_force_authentication() {
        let reply = |body: &'static str| {
            let request = http::Request::builder().body(SdkBody::empty()).unwrap();
            ReplayEvent::new(request, http::Response::builder().status(200).body(SdkBody::from(body)).unwrap())
        };
        let http_client = StaticReplayClient::new(vec![
            reply(r#"{"authorizationUrl":"https://consent.example","sessionUri":"urn:session:1"}"#),
            reply(r#"{"accessToken":"TOKEN"}"#),
        ]);
        let config = Config::builder()
            .with_test_defaults_v2()
            .region(Region::new("us-west-2"))
            .http_client(http_client.clone())
            .build();
        let access = wat(
            IdentityClient::from_client(Client::from_conf(config)).oauth2_token("orders", AuthFlow::UserFederation)
        )
        .force_authentication(true)
        .send()
        .await
        .unwrap();
        assert_eq!(access.expose(), "TOKEN");

        let bodies: Vec<serde_json::Value> = http_client
            .actual_requests()
            .map(|request| serde_json::from_slice(request.body().bytes().unwrap()).unwrap())
            .collect();
        let [first, poll] = &bodies[..] else { panic!("two requests") };
        assert_eq!(first["forceAuthentication"], true);
        assert_eq!(first["scopes"], serde_json::json!([]));
        assert!(first.get("sessionUri").is_none() && first.get("resources").is_none(), "{first}");
        assert_eq!(poll["sessionUri"], "urn:session:1");
        assert_eq!(poll["workloadIdentityToken"], "WAT");
        assert!(poll.get("forceAuthentication").is_none(), "{poll}");
    }

    #[tokio::test(start_paused = true)]
    async fn concurrent_consents_of_one_client_keep_their_own_token_across_polls() {
        let seen = Seen::new();
        // Each provider gets a URL first and its token on the second poll.
        let rules: Vec<_> = ["first", "second"]
            .into_iter()
            .map(|provider| {
                let seen = seen.clone();
                mock!(Client::get_resource_oauth2_token)
                    .match_requests(move |request| {
                        let matches = request.resource_credential_provider_name() == Some(provider);
                        if matches {
                            seen.requests.lock().unwrap().push((seen.start.elapsed(), request.clone()));
                        }
                        matches
                    })
                    .sequence()
                    .output(with_url)
                    .times(2)
                    .output(with_token)
                    .build()
            })
            .collect();
        let identity = identity(&[&rules[0], &rules[1]]);
        let send = |provider: &'static str, wat: &'static str| {
            context::scope(ctx(wat), identity.oauth2_token(provider, AuthFlow::UserFederation).send())
        };
        let (first, second) = tokio::join!(send("first", "WAT-1"), send("second", "WAT-2"));
        assert_eq!((first.unwrap().expose(), second.unwrap().expose()), ("TOKEN", "TOKEN"));

        let requests = seen.requests();
        assert_eq!(requests.len(), 6);
        for request in requests {
            let expected = if request.resource_credential_provider_name() == Some("first") { "WAT-1" } else { "WAT-2" };
            assert_eq!(request.workload_identity_token(), Some(expected));
        }
    }

    #[test]
    fn debug_output_shows_which_sensitive_options_are_set_and_not_their_values() {
        let rule = mock!(Client::get_resource_oauth2_token).then_output(with_token);
        let request = identity(&[&rule])
            .oauth2_token("orders", AuthFlow::UserFederation)
            .workload_access_token(token("SECRET-TOKEN"))
            .scopes(["read"])
            .callback_url("https://SECRET.example/callback")
            .custom_state("SECRET-STATE")
            .custom_parameters([("SECRET-NAME", "SECRET-VALUE")])
            .on_auth_url(|_| async { Ok::<_, std::io::Error>(()) });
        let debug = format!(
            "{request:?} {:?} {:?}",
            AccessToken::new("SECRET-ACCESS"),
            AuthorizationUrl::new("https://SECRET.example")
        );
        // No message with the text: a failure here must not print what the test guards.
        assert!(debug.contains(r#"provider: "orders", flow: UserFederation, scopes: ["read"]"#));
        assert!(debug.contains("custom_state: true") && debug.contains("on_auth_url: true"));
        assert!(!debug.contains("SECRET"));
    }
}
