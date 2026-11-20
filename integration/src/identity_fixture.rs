//! The AgentCore Identity resources of one live test run: an API key provider with
//! a known synthetic key, an OAuth2 provider for the machine-to-machine flow, and a
//! workload identity for the tests that call AgentCore Identity directly.
//!
//! The name of each resource is written to the manifest before the resource is
//! created, so `fixture.sh cleanup` removes what a failed or cancelled run left.
//! The Cognito user pool behind the OAuth2 provider is shared by all runs and stays.

use std::path::Path;

use aws_config::SdkConfig;
use aws_sdk_bedrockagentcorecontrol::{
    self as control,
    error::ProvideErrorMetadata,
    types::{
        CredentialProviderVendorType, CustomOauth2ProviderConfigInput, Oauth2Discovery, Oauth2ProviderConfigInput,
    },
};
use aws_sdk_cognitoidentityprovider::{
    self as cognito,
    types::{OAuthFlowType, ResourceServerScopeType},
};
use serde_json::{Map, Value};

use crate::required_env;

/// The name prefix of every resource of a test run. The CI role can act only on
/// resources with this prefix.
const PREFIX: &str = "rustsdk_ci_";
const POOL: &str = "AgentCoreRustSdkIntegrationTest";
const POOL_CLIENT: &str = "M2MTestClient";
const RESOURCE_SERVER: &str = "rustsdk-test";
/// The scope that the machine-to-machine client may request.
pub const SCOPE: &str = "rustsdk-test/read";
/// The user that the tests act for.
pub const USER_ID: &str = "rustsdk-test-user";

/// The names of the Identity resources of the run `owner`.
#[derive(Debug, Clone)]
pub struct Names {
    pub api_key_provider: String,
    pub oauth2_provider: String,
    pub workload_identity: String,
    /// The value of the API key. It is test data and no secret.
    pub synthetic_key: String,
}

impl Names {
    pub fn of(owner: &str) -> Self {
        Self {
            api_key_provider: format!("{PREFIX}{owner}_key"),
            oauth2_provider: format!("{PREFIX}{owner}_m2m"),
            workload_identity: format!("{PREFIX}{owner}_direct"),
            synthetic_key: format!("synthetic-key-{owner}"),
        }
    }

    /// The names of the run in `FIXTURE_OWNER`.
    pub fn from_env() -> Self {
        Self::of(&required_env("FIXTURE_OWNER"))
    }
}

/// Adds `key: value` to the JSON object in the manifest file, creating the file.
pub fn record(manifest: &Path, key: &str, value: &str) {
    let mut entries: Map<String, Value> = match std::fs::read(manifest) {
        Ok(bytes) => serde_json::from_slice(&bytes).expect("the Identity manifest is a JSON object"),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Map::new(),
        Err(error) => panic!("could not read the Identity manifest: {error}"),
    };
    entries.insert(key.to_owned(), Value::String(value.to_owned()));
    let temporary = manifest.with_added_extension("tmp");
    std::fs::write(&temporary, serde_json::to_vec_pretty(&entries).unwrap())
        .expect("the Identity manifest is writable");
    std::fs::rename(temporary, manifest).expect("could not replace the Identity manifest");
}

/// The Cognito client that the OAuth2 provider signs in with.
struct M2mClient {
    discovery_url: String,
    client_id: String,
    client_secret: String,
}

/// Finds or creates the shared user pool with its domain, resource server and
/// machine-to-machine client. Two first runs at the same time can each create a
/// pool or a client. Every run then uses the one with the smallest ID, so they
/// agree, and the other one stays unused.
async fn shared_m2m_client(aws: &SdkConfig) -> M2mClient {
    let cognito = cognito::Client::new(aws);
    let region = aws.region().expect("a region is configured");
    let pools = || async {
        let listed = cognito
            .list_user_pools()
            .into_paginator()
            .page_size(60)
            .items()
            .send()
            .collect::<Result<Vec<_>, _>>()
            .await
            .expect("ListUserPools");
        listed.into_iter().filter(|pool| pool.name() == Some(POOL)).filter_map(|pool| pool.id).min()
    };
    let pool = match pools().await {
        Some(pool) => pool,
        None => {
            let tag = required_env("FIXTURE_REPOSITORY");
            cognito
                .create_user_pool()
                .pool_name(POOL)
                .user_pool_tags("repository", tag)
                .send()
                .await
                .expect("CreateUserPool");
            pools().await.expect("the created user pool is listed")
        }
    };

    // The token endpoint of a user pool is on its domain. Domain prefixes are unique
    // in a Region across accounts, so the prefix carries the pool ID.
    let described = cognito.describe_user_pool().user_pool_id(&pool).send().await.expect("DescribeUserPool");
    if described.user_pool().and_then(|pool| pool.domain()).is_none() {
        let domain = format!("rustsdk-integ-{}", pool.to_lowercase().replace('_', "-"));
        let created = cognito.create_user_pool_domain().domain(domain).user_pool_id(&pool).send().await;
        // A concurrent run can have created it in the meantime.
        created_or_exists(created, "CreateUserPoolDomain");
        tokio::time::sleep(std::time::Duration::from_secs(5)).await;
    }
    let scope = ResourceServerScopeType::builder().scope_name("read").scope_description("Read access").build();
    let server = cognito
        .create_resource_server()
        .user_pool_id(&pool)
        .identifier(RESOURCE_SERVER)
        .name("Rust SDK integration test")
        .scopes(scope.expect("a scope with a name and a description"))
        .send()
        .await;
    created_or_exists(server, "CreateResourceServer");

    let clients = || async {
        let listed = cognito
            .list_user_pool_clients()
            .user_pool_id(&pool)
            .into_paginator()
            .page_size(60)
            .items()
            .send()
            .collect::<Result<Vec<_>, _>>()
            .await
            .expect("ListUserPoolClients");
        listed
            .into_iter()
            .filter(|client| client.client_name() == Some(POOL_CLIENT))
            .filter_map(|client| client.client_id)
            .min()
    };
    let client_id = match clients().await {
        Some(client) => client,
        None => {
            let created = cognito
                .create_user_pool_client()
                .user_pool_id(&pool)
                .client_name(POOL_CLIENT)
                .generate_secret(true)
                .allowed_o_auth_flows(OAuthFlowType::ClientCredentials)
                .allowed_o_auth_scopes(SCOPE)
                .allowed_o_auth_flows_user_pool_client(true);
            created.send().await.expect("CreateUserPoolClient");
            clients().await.expect("the created client is listed")
        }
    };
    // The secret is read into memory to configure the provider and is not stored.
    let client = cognito.describe_user_pool_client().user_pool_id(&pool).client_id(&client_id).send().await;
    let client_secret = client
        .expect("DescribeUserPoolClient")
        .user_pool_client()
        .and_then(|client| client.client_secret())
        .expect("the machine-to-machine client has a secret")
        .to_owned();
    let discovery_url = format!("https://cognito-idp.{region}.amazonaws.com/{pool}/.well-known/openid-configuration");
    M2mClient { discovery_url, client_id, client_secret }
}

/// Panics unless the call succeeded or failed because the resource already exists,
/// which a concurrent run or an earlier run can have caused.
fn created_or_exists<T, E: ProvideErrorMetadata>(result: Result<T, E>, operation: &str) {
    if let Err(error) = result {
        let exists = error.code().is_some_and(|code| code.contains("Exists"))
            || error.message().is_some_and(|message| message.contains("already exist"));
        assert!(exists, "{operation}: {}", describe(&error));
    }
}

/// Creates the Identity resources of the run `owner` and records them in `manifest`.
pub async fn create(aws: &SdkConfig, owner: &str, manifest: &Path) -> Names {
    let names = Names::of(owner);
    let control = control::Client::new(aws);
    record(manifest, "owner", owner);

    record(manifest, "api_key_provider", &names.api_key_provider);
    let provider =
        control.create_api_key_credential_provider().name(&names.api_key_provider).api_key(&names.synthetic_key);
    provider.send().await.unwrap_or_else(|error| panic!("CreateApiKeyCredentialProvider: {}", describe(&error)));

    let m2m = shared_m2m_client(aws).await;
    let config = CustomOauth2ProviderConfigInput::builder()
        .client_id(m2m.client_id)
        .client_secret(m2m.client_secret)
        .oauth_discovery(Oauth2Discovery::DiscoveryUrl(m2m.discovery_url))
        .build();
    record(manifest, "oauth2_provider", &names.oauth2_provider);
    let provider = control
        .create_oauth2_credential_provider()
        .name(&names.oauth2_provider)
        .credential_provider_vendor(CredentialProviderVendorType::CustomOauth2)
        .oauth2_provider_config_input(Oauth2ProviderConfigInput::CustomOauth2ProviderConfig(config));
    // The error is printed without its request, which holds the client secret.
    provider.send().await.unwrap_or_else(|error| panic!("CreateOauth2CredentialProvider: {}", describe(&error)));

    record(manifest, "workload_identity", &names.workload_identity);
    let identity = control.create_workload_identity().name(&names.workload_identity);
    identity.send().await.unwrap_or_else(|error| panic!("CreateWorkloadIdentity: {}", describe(&error)));
    names
}

/// The service error code for fixture diagnostics. Free-form text can contain credential material.
pub fn describe(error: &impl ProvideErrorMetadata) -> String {
    error.code().unwrap_or("no service error code").to_owned()
}
