//! Calls AgentCore Identity directly, with a workload access token that the test
//! obtains for its own workload identity.
//!
//! Settings: `FIXTURE_OWNER` (the run whose Identity resources `identity-fixture`
//! created), `IDENTITY_MANIFEST` and AWS credentials with a region.

use std::{error::Error as _, path::PathBuf};

use agentcore_integration_tests::{
    identity_fixture::{self, Names, SCOPE, USER_ID},
    required_env,
};
use aws_sdk_bedrockagentcore::{
    config::http::HttpResponse,
    error::{ProvideErrorMetadata, SdkError},
    operation::RequestId,
    operation::{get_resource_api_key::GetResourceApiKeyError, get_resource_oauth2_token::GetResourceOauth2TokenError},
};
use aws_sdk_bedrockagentcorecontrol as control;
use bedrock_agentcore::{
    ErrorKind,
    context::WorkloadAccessToken,
    identity::{AuthFlow, IdentityClient},
};

/// The client under test, and a workload access token for the test user.
async fn setup() -> (IdentityClient, WorkloadAccessToken, Names) {
    let aws = aws_config::load_from_env().await;
    let names = Names::from_env();
    let identity = IdentityClient::new(&aws);
    let issued = identity
        .data_plane()
        .get_workload_access_token_for_user_id()
        .workload_name(&names.workload_identity)
        .user_id(USER_ID)
        .send()
        .await
        .unwrap_or_else(|error| panic!("GetWorkloadAccessTokenForUserId: {}", identity_fixture::describe(&error)));
    (identity, WorkloadAccessToken::new(issued.workload_access_token), names)
}

#[tokio::test]
async fn api_key_of_the_provider_is_returned_to_concurrent_requests() {
    let (identity, token, names) = setup().await;
    let key = identity.api_key(&names.api_key_provider).workload_access_token(token.clone()).send().await;
    assert!(key.unwrap().expose() == names.synthetic_key, "the provider returned another key");

    let requests: Vec<_> = (0..8)
        .map(|_| tokio::spawn(identity.api_key(&names.api_key_provider).workload_access_token(token.clone()).send()))
        .collect();
    for request in requests {
        assert!(request.await.unwrap().unwrap().expose() == names.synthetic_key);
    }
}

#[tokio::test]
async fn machine_to_machine_token_is_returned_at_once() {
    let (identity, token, names) = setup().await;
    let request = identity.oauth2_token(&names.oauth2_provider, AuthFlow::M2m).scopes([SCOPE]);
    let access = request.workload_access_token(token).send().await.unwrap();
    assert!(!access.expose().is_empty());
}

#[tokio::test]
async fn service_failures_keep_the_typed_error_as_their_source() {
    let (identity, token, names) = setup().await;
    let missing = format!("{}_missing", names.api_key_provider);

    let unknown_provider = identity.api_key(&missing).workload_access_token(token.clone()).send().await.unwrap_err();
    let invalid_token = identity
        .api_key(&names.api_key_provider)
        .workload_access_token(WorkloadAccessToken::new("not-a-workload-access-token"))
        .send()
        .await
        .unwrap_err();
    for (provider, error) in [(&missing, unknown_provider), (&names.api_key_provider, invalid_token)] {
        check_service_error::<GetResourceApiKeyError>("GetResourceApiKey", provider, &error);
    }

    let request = identity.oauth2_token(&missing, AuthFlow::M2m).scopes([SCOPE]).workload_access_token(token);
    let error = request.send().await.unwrap_err();
    check_service_error::<GetResourceOauth2TokenError>("GetResourceOauth2Token", &missing, &error);
}

fn check_service_error<E>(operation: &str, provider: &str, error: &bedrock_agentcore::Error)
where
    E: std::error::Error + ProvideErrorMetadata + RequestId + Send + Sync + 'static,
{
    assert_eq!(error.kind(), ErrorKind::Service);
    let source =
        error.source().unwrap().downcast_ref::<SdkError<E, HttpResponse>>().expect("expected the typed SDK error");
    let code = source.as_service_error().and_then(ProvideErrorMetadata::code).expect("expected an AWS error code");
    let id = source.request_id().expect("expected an AWS request ID");
    let status = source.raw_response().expect("expected the response of the service").status().as_u16();
    let text = format!("{operation} for provider {provider} failed: {code} (HTTP {status}, request ID: {id})");
    assert_eq!(error.to_string(), text);
}

/// The resources that this test creates are recorded first, like the ones of the run.
#[tokio::test]
async fn workload_identity_and_provider_can_be_created_read_and_deleted() {
    let aws = aws_config::load_from_env().await;
    let control = control::Client::new(&aws);
    let manifest = PathBuf::from(required_env("IDENTITY_MANIFEST"));
    let owner = required_env("FIXTURE_OWNER");
    let (workload, provider) = (format!("rustsdk_ci_{owner}_life"), format!("rustsdk_ci_{owner}_lifekey"));

    identity_fixture::record(&manifest, "lifecycle_workload_identity", &workload);
    control.create_workload_identity().name(&workload).send().await.unwrap();
    assert_eq!(control.get_workload_identity().name(&workload).send().await.unwrap().name(), workload);

    identity_fixture::record(&manifest, "lifecycle_api_key_provider", &provider);
    control.create_api_key_credential_provider().name(&provider).api_key("synthetic").send().await.unwrap();
    assert_eq!(control.get_api_key_credential_provider().name(&provider).send().await.unwrap().name(), provider);

    control.delete_api_key_credential_provider().name(&provider).send().await.unwrap();
    control.delete_workload_identity().name(&workload).send().await.unwrap();
    assert!(
        control
            .get_api_key_credential_provider()
            .name(&provider)
            .send()
            .await
            .unwrap_err()
            .into_service_error()
            .is_resource_not_found_exception()
    );
    assert!(
        control
            .get_workload_identity()
            .name(&workload)
            .send()
            .await
            .unwrap_err()
            .into_service_error()
            .is_resource_not_found_exception()
    );
}
