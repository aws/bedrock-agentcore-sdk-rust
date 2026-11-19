# Integration tests

The tests in `tests/` of the crate serve an app on a real socket. The tests here drive the built image of the test agent as a black box.

| Test | What it runs | Needs |
| --- | --- | --- |
| `just test-container` | The image under Docker, over HTTP | Docker |
| `just test-live` | The image deployed to AgentCore Runtime, through `InvokeAgentRuntime` | AWS credentials, a deployed fixture |

The `Container Test` job builds and tests the image from the tested commit. `Live Integration Test` loads that same image, deploys it, invokes it and removes its fixture. The test agent (`src/bin/agent.rs`) echoes its request, and its reply carries the commit it was built from, and the test compares it with the tested commit.

## Identity

The test agent has two Identity actions. `api_key` gets the API key of a credential provider and replies whether it equals the expected synthetic key. `oauth2_m2m` gets a machine-to-machine token and replies whether one arrived. The request names the provider, and the reply is a boolean: no credential leaves the agent. A failed action replies with the error text and how the AWS SDK classifies the failure, for example `GetResourceApiKey failed: dispatch failure`.

The container test runs both actions without AgentCore. The agent gets a region and no AWS credentials, so it never calls a service: without a workload access token an action fails before the AWS SDK is used, and with one the SDK fails before it sends a request. The test also checks that the image carries the root certificates for TLS.

The image is static, and the TLS library of the AWS SDK has C sources. The `Dockerfile` compiles them with clang against the musl headers of the target, for `linux/amd64` and `linux/arm64` from either build host.

## Which pull requests run them

Every pull request, push to `main` and reviewed dispatch starts a validation matrix with independent `Build`, `Test`, `Check` and `MSRV` jobs. `MSRV` checks the minimum Rust version declared in `Cargo.toml`. One matrix failure does not cancel the other entries.

`Local Coverage` and `Container Test` run alongside the matrix. `Live Integration Test` starts only after every matrix entry and both of those jobs succeed. `Coverage Report` then collects the available coverage artifacts, including partial results when a job fails.

Coverage jobs install checksum-verified release binaries of `cargo-llvm-cov` 0.9.1 and `grcov` 0.10.8. The installer is pinned to a commit and configured to fail if a binary is unavailable, without compiling from source.

## Run locally

```sh
just image linux/amd64      # or linux/arm64 with QEMU installed
just test-container
```

To deploy by hand, build the `linux/arm64` image and use the fixture script with your own credentials:

```sh
just image
export AGENT_IMAGE=agentcore-rust-sdk-test-agent:local AGENT_REVISION=$(git rev-parse HEAD)
export FIXTURE_REPOSITORY=aws/bedrock-agentcore-sdk-rust FIXTURE_OWNER=local_$USER
export ECR_REPOSITORY_URI=<RepositoryUri output> RUNTIME_ROLE_ARN=<RuntimeRoleArn output>
integration/fixture.sh deploy
AGENT_RUNTIME_ARN=$(jq -r .runtime_arn fixture-manifest.json) just test-live
integration/fixture.sh cleanup
```

## Fixtures

Each run creates one runtime named `rustsdk_ci_pr<number>_<run id>_<attempt>` and one image tag of the same name. Both are written to a manifest file as soon as they exist, and the cleanup step deletes exactly what the manifest lists. Cleanup requests the deletion of the runtime and does not wait for it, because the service needs about three minutes. A deletion that fails afterwards is left to the sweeper. A new attempt therefore never removes the fixture of another attempt.

Every runtime carries the tags `repository`, `owner`, `revision` and `expires-at`. If a runner disappears before cleanup, the sweeper removes the runtime after `expires-at` (3 hours after creation). The sweeper is a Lambda function in the bootstrap stack that runs every hour. It deletes a runtime only when the name prefix, the `repository` tag and an expired `expires-at` tag all match. It deletes nothing else. A lost run therefore leaves the log group of its fixture behind, because a deleted runtime carries no tags that prove who owned the log group. Delete such a log group by hand. The function's report lists `delete_requested` runtimes: deletion is asynchronous, and a later run shows whether the runtime is gone. Images expire after one day through the ECR lifecycle policy.

## One-time setup

An administrator of the AWS account does this once. The CI role cannot change its own permissions or trust.

1. Deploy `bootstrap.yaml`. `GitHubSubject` is the OIDC subject of a job in the `integration-tests` environment. Read the repository's subject prefix with `gh api repos/<org>/<repo>/actions/oidc/customization/sub` and append `:environment:integration-tests`.

   ```sh
   aws cloudformation deploy --stack-name agentcore-rust-sdk-integration-bootstrap \
     --template-file integration/bootstrap.yaml --capabilities CAPABILITY_NAMED_IAM \
     --parameter-overrides GitHubSubject=<subject> GitHubOidcProviderArn=<provider arn>
   ```

2. Create the GitHub environment `integration-tests` and set three environment secrets from the stack outputs:

   | Secret | Stack output |
   | --- | --- |
   | `INTEGRATION_GITHUB_ROLE_ARN` | `GitHubRoleArn` |
   | `INTEGRATION_RUNTIME_ROLE_ARN` | `RuntimeRoleArn` |
   | `INTEGRATION_ECR_REPOSITORY_URI` | `RepositoryUri` |

The stack creates four things:

- The ECR repository for test images.
- The runtime execution role. Only AgentCore in this account can assume it. It can pull the test image and write the logs of test runtimes.
- The sweeper function with its own role and hourly schedule. Run it by hand with `aws lambda invoke --function-name <SweepFunctionName output> --payload '{"dry_run": true}' --cli-binary-format raw-in-base64-out /dev/stdout`.
- The GitHub role. Only a job in the `integration-tests` environment of this repository can assume it. It can push to the test repository, pass only the runtime execution role, create runtimes that carry this repository's tag, and invoke or delete only runtimes with the `rustsdk_ci_` name prefix.

## Who gets cloud access

The role trusts the GitHub environment, not a branch. A pull request from a branch of this repository runs the live test without approval, because only people with write access can push such a branch. Add required reviewers to the environment to require an approval for each run.

A pull request from a fork gets no credentials, and its `Live Integration Test` job fails. After reading the head commit, a maintainer runs the `CI` workflow with `workflow_dispatch` and that commit SHA. The run tests exactly that commit and reports a commit status on it.
