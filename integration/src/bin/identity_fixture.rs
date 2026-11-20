//! Creates the AgentCore Identity resources of one live test run.
//!
//! Settings: `FIXTURE_OWNER` (the run), `FIXTURE_REPOSITORY` (the tag of a new
//! shared user pool), `IDENTITY_MANIFEST` (where the created names are recorded)
//! and AWS credentials with a region. `fixture.sh cleanup` deletes the resources.

use std::path::PathBuf;

use agentcore_integration_tests::{identity_fixture, required_env};

#[tokio::main]
async fn main() {
    let aws = aws_config::load_from_env().await;
    let manifest = PathBuf::from(required_env("IDENTITY_MANIFEST"));
    let names = identity_fixture::create(&aws, &required_env("FIXTURE_OWNER"), &manifest).await;
    println!("created {}, {} and {}", names.api_key_provider, names.oauth2_provider, names.workload_identity);
}
