# Integration tests

The tests in `tests/` of the crate serve an app on a real socket. The tests here drive the built image of the test agent as a black box.

| Test | What it runs | Needs |
| --- | --- | --- |
| `just test-container` | The image under Docker, over HTTP | Docker |
| `just test-live` | The image deployed to AgentCore Runtime, through `InvokeAgentRuntime` | AWS credentials, a deployed fixture |
| `just test-identity-live` | AgentCore Identity, called directly with the SDK | AWS credentials, the Identity resources of the run |

The `Container Test` job builds and tests the image from the tested commit. `Live Integration Test` loads that same image, deploys it, invokes it and removes its fixture. The test agent (`src/bin/agent.rs`) echoes its request, and its reply carries the commit it was built from, and the test compares it with the tested commit.

## Identity

The test agent has two Identity actions. `api_key` gets the API key of a credential provider and replies whether it equals the expected synthetic key. `oauth2_m2m` gets a machine-to-machine token and replies whether one arrived. The request names the provider, and the reply is a boolean: no credential leaves the agent. A failed action replies with the error text and how the AWS SDK classifies the failure, for example `GetResourceApiKey failed: dispatch failure`.

The container test runs both actions without AgentCore. The agent gets a region and no AWS credentials, so it never calls a service: without a workload access token an action fails before the AWS SDK is used, and with one the SDK fails before it sends a request. The test also checks that the image carries the root certificates for TLS.

The image is static, and the TLS library of the AWS SDK has C sources. The `Dockerfile` compiles them with clang against the musl headers of the target, for `linux/amd64` and `linux/arm64` from either build host.

## Build warmup hook

The test agent serves the build warmup hook on `/warmup`. Its memory handler sets a flag that the echo reply reports as `warmed`, and its disk handler reads the agent binary. The container test calls the hook over HTTP as the service does and sees the flag change.

The fixture runtime uses platform version V2 with `hooksConfiguration` for that path, so AgentCore Runtime calls the hook before the runtime is `READY`. The live test then finds `warmed` set in a new session. After the tests, `fixture.sh evidence` reads the hook records from the `build-logs-` streams of the runtime's log group. It fails the job unless both `warmup hook (memory) succeeded` and `warmup hook (disk) succeeded` are there, and the job uploads the records with the tested commit and the image digest in the `fixture-manifest` artifact. `--hooks-configuration` needs AWS CLI 2.40.0 or later.

## Which pull requests run them

Every pull request, push to `main` and reviewed dispatch starts a validation matrix with independent `Build`, `Test`, `Check` and `MSRV` jobs. `MSRV` checks the minimum Rust version declared in `Cargo.toml`. One matrix failure does not cancel the other entries.

`Local Coverage` and `Container Test` run alongside the matrix. `Live Integration Test` starts only after every matrix entry and both of those jobs succeed. `Coverage Report` then collects the available coverage artifacts, including partial results when a job fails.

Coverage jobs install checksum-verified release binaries of `cargo-llvm-cov` 0.9.1 and `grcov` 0.10.8. The installer is pinned to a commit and configured to fail if a binary is unavailable, without compiling from source.

## Run locally

```sh
just ci-local      # every job that needs no cloud access
just live-local    # Live Integration Test, with credentials for the fixture account
```

`ci-local` runs the secrets scan, the validation matrix, both local coverage collections and the container test. It needs Docker with arm64 emulation (QEMU), `uv`, `cargo-llvm-cov` and `grcov`.

`live-local` builds the `linux/arm64` image of the current commit, reads the repository and the runtime role from the outputs of the bootstrap stack, deploys a fixture owned by `local_<time>_<pid>`, runs both live tests and removes the fixture, also after a failure. It needs `aws`, `jq` and credentials that can do what the GitHub role can. Commit your change first: the agent reports the commit it was built from, and the test compares it with `HEAD`.

## Identity resources of a run

`just identity-fixture` creates three resources for the run in `FIXTURE_OWNER`, with the AWS SDK:

| Resource | Name | Used by |
| --- | --- | --- |
| API key credential provider with the key `synthetic-key-<owner>` | `rustsdk_ci_<owner>_key` | direct test, deployed agent (E7) |
| OAuth2 credential provider for the machine-to-machine flow | `rustsdk_ci_<owner>_m2m` | direct test, deployed agent (E5) |
| Workload identity | `rustsdk_ci_<owner>_direct` | direct test |

Each name is written to `IDENTITY_MANIFEST` before the resource is created. `integration/fixture.sh cleanup` deletes what that file lists, also after a failed or cancelled run, and counts a resource that does not exist as deleted. The API key is test data: the agent compares it and replies with a boolean.

The OAuth2 provider signs in to a Cognito user pool named `AgentCoreRustSdkIntegrationTest`, with a resource server and a client for the client credentials grant. All runs in an account and Region share it. The first run creates it with the `repository` tag, and it is not deleted. Its client secret is read into memory to configure the provider of the run. Two first runs at the same time can each create a pool: every run then uses the pool with the smallest ID, and the other one stays unused.

The direct tests get a workload access token for the user `rustsdk-test-user` with `GetWorkloadAccessTokenForUserId`. The deployed agent is invoked for the same user, so AgentCore Runtime sends it a workload access token for the workload identity of the runtime.

## User consent (E6), by hand

The flow in which a user gives consent in a browser is not automated. Run it before a release and record the outcome.

You need:

- An OAuth2 credential provider whose identity provider supports the authorization code grant, and a user of that identity provider.
- An application with a signed-in browser session, and a callback endpoint at an HTTPS URL that is registered as an allowed return URL of the workload identity. The endpoint checks that the browser session belongs to the user who started the request and that the state matches, and then calls `CompleteResourceTokenAuth` with the session URI. See [OAuth2 authorization URL session binding](https://docs.aws.amazon.com/bedrock-agentcore/latest/devguide/oauth2-authorization-url-session-binding.html).
- `examples/user_federation.rs` deployed to AgentCore Runtime, or run locally with a workload access token for the user.

Steps:

1. Invoke the agent for the user with `Accept: text/event-stream`, from the application that holds the user's session. The first event carries the authorization URL.
2. Open the URL in the browser of that user and give consent. The identity provider returns to the callback endpoint, which completes the authorization.
3. Once a poll returns the token, the stream ends with `{"authorized": true, ...}`. This is the pass for consent.
4. Invoke again with a provider or user that has no token, and do not open the URL. When the ten-minute polling budget expires, the stream ends with an error event whose text is `Polling timed out after 600 seconds. User may not have completed authorization.` This is the pass for withheld consent.

Deliver the URL only to the user who started the request, and do not log it, the session URI or the token. Record the outcomes, not the values:

| Check | Revision | Outcome |
| --- | --- | --- |
| E5: deployed agent gets a machine-to-machine token | | |
| E6: consent ends the pending request | | |
| E6: withheld consent times out | | |
| E7: deployed agent gets the API key | | |

## Fixtures

Each run creates one runtime named `rustsdk_ci_pr<number>_<run id>_<attempt>` and one image tag of the same name. Both are written to a manifest file as soon as they exist, and the cleanup step deletes exactly what the manifest lists. Cleanup requests the deletion of the runtime and does not wait for it, because the service needs about three minutes. A deletion that fails afterwards is left to the sweeper. A new attempt therefore never removes the fixture of another attempt.

Every runtime carries the tags `repository`, `owner`, `revision` and `expires-at`. If a runner disappears before cleanup, the sweeper removes the runtime after `expires-at` (3 hours after creation). The sweeper is a Lambda function in the bootstrap stack that runs every hour. It deletes a runtime only when the name prefix, the `repository` tag and an expired `expires-at` tag all match. It deletes nothing else. A lost run therefore leaves the log group of its fixture behind, because a deleted runtime carries no tags that prove who owned the log group. Delete such a log group by hand. The function's report lists `delete_requested` runtimes: deletion is asynchronous, and a later run shows whether the runtime is gone. Images expire after one day through the ECR lifecycle policy.

## One-time setup

An administrator deploys the updated bootstrap policy to the fixture account before the first Identity live run. The CI role cannot change its own permissions or trust.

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
- The runtime execution role. Only AgentCore in this account can assume it. It can pull the test image, write the logs of test runtimes, and read the credentials of providers with the `rustsdk_ci_` name prefix.
- The sweeper function with its own role and hourly schedule. Run it by hand with `aws lambda invoke --function-name <SweepFunctionName output> --payload '{"dry_run": true}' --cli-binary-format raw-in-base64-out /dev/stdout`.
- The GitHub role. Only a job in the `integration-tests` environment of this repository can assume it. It can push to the test repository, pass only the runtime execution role, create runtimes that carry this repository's tag, and invoke or delete only runtimes with the `rustsdk_ci_` name prefix. For Identity it can create, read and delete credential providers and workload identities with that prefix, get workload access tokens for them, and set up the shared Cognito user pool, which carries this repository's tag.

## Who gets cloud access

The role trusts the GitHub environment, not a branch. A pull request from a branch of this repository runs the live test without approval, because only people with write access can push such a branch. Add required reviewers to the environment to require an approval for each run.

A pull request from a fork gets no credentials, and its `Live Integration Test` job fails. After reading the head commit, a maintainer runs the `CI` workflow with `workflow_dispatch` and that commit SHA. The run tests exactly that commit and reports a commit status on it.
