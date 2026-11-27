# Instructions for coding agents

This repository is the Amazon Bedrock AgentCore SDK for Rust, the crate `bedrock-agentcore`. It has two modules, each behind a Cargo feature of the same name. `runtime` hosts an agent on AgentCore Runtime. `identity` gets credentials from AgentCore Identity.

## Layout

| Path | Contents |
| --- | --- |
| `src/runtime/`, `src/identity/` | The two modules. Unit tests are in `tests.rs` of each module. |
| `tests/` | Tests that serve an app on a real socket: `contract`, `logging`, `identity`. |
| `examples/` | One runnable agent for each capability. The agents that call a model are written with the Strands Agents SDK for Rust, a dev-dependency from a git revision until it is published. |
| `integration/` | A separate crate that is not published. It holds the test agent, its `Dockerfile`, the container and live tests, the fixture script and the bootstrap stack. |
| `justfile` | Every command that CI runs. |
| `.github/workflows/ci.yaml` | The CI jobs. Each job calls `just` recipes. |

## The Python and TypeScript SDKs

The Rust SDK follows the behavior of the two existing SDKs. Read the matching module before you design or change a capability, and keep the wire behavior the same: paths, headers, status codes, payload shapes and error text.

| SDK | Repository | Runtime | Identity |
| --- | --- | --- | --- |
| Python | https://github.com/aws/bedrock-agentcore-sdk-python | `src/bedrock_agentcore/runtime/` | `src/bedrock_agentcore/identity/` |
| TypeScript | https://github.com/aws/bedrock-agentcore-sdk-typescript | `src/runtime/` | `src/identity/` |

Use Rust idioms for the API shape, such as builders, typed errors and extractors. Do not copy an API that exists only because of the other language.

## Make a change

1. Branch from the latest `origin/main`. Name the branch `<area>/<topic>`, for example `runtime/warmup-tests` or `ci/local-recipes`.
2. Keep one concern in each pull request. Put the implementation and its unit and socket tests in one pull request. Container and live tests for the same capability can follow in a second one.
3. Change `Cargo.lock` only when a dependency changes. Every command uses `--locked`.

## Conventions

- **Features.** The crate must build with the default features, with neither feature, and with each feature alone. `runtime` must not depend on any `aws-` crate. `identity` must not depend on `axum`. With neither feature the crate has no networking dependency. `just check` enforces these rules.
- **Minimum Rust version.** `rust-version` in `Cargo.toml` is the minimum of the library. Do not use a newer language or library feature in `src/`. `just msrv` builds the library with it. The tests and the examples build with the stable toolchain only, because the examples use the Strands Agents SDK, which needs a newer Rust.
- **Errors.** Public functions return `bedrock_agentcore::Error`. Keep the AWS error code, the request ID and the typed SDK source on errors from a service. Add an `ErrorKind` variant only when a caller can handle it differently.
- **Secrets.** Never log or return a credential, a token, an authorization URL or a session URI. The test agent replies with a boolean, not with the value. `just secrets` scans every commit with [Rusty Hog](https://github.com/newrelic/rusty-hog). When it reports text that is not a secret, add the text to `.github/rusty-hog-allowlist.json`.
- **Workflows.** Pin every action in `.github/workflows/` to a full commit SHA and write its release in a comment. `just check-workflows` audits the workflows with [zizmor](https://docs.zizmor.sh). CI runs it in the `Check` job.
- **Tests.** Test each capability at the lowest level that can show the behavior, and add one test at each higher level that the capability touches. The levels are unit, socket (`tests/`), container (`integration/tests/container.rs`) and live (`integration/tests/live.rs`, `integration/tests/identity.rs`). Cover the success path and the failure path. Do not repeat a test that a lower level already has.
- **Live fixtures.** Every cloud resource that a test creates has the name prefix `rustsdk_ci_` and is written to a manifest file before it is created. `integration/fixture.sh cleanup` deletes what the manifest lists. A new resource type also needs permissions in `integration/bootstrap.yaml`, and an administrator must deploy the stack before the test can pass.
- **Comments.** Write documentation comments for public items. Add another comment only when the code cannot show the reason.
- **Lints.** Clippy and rustdoc warnings are errors. Do not add `#[allow]` without a reason next to it.

## Test locally before you open a pull request

Commit first. The test agent reports the commit that it was built from, and the container and live tests compare it with `HEAD`.

```sh
just ci-local      # Secrets Scan, Build, Test, Check, MSRV, Local Coverage and Container Test
just live-local    # Live Integration Test
```

`just ci-local` needs Docker with arm64 emulation (QEMU), `uv`, `cargo-llvm-cov` and `grcov`.

`just live-local` needs `aws`, `jq` and credentials for the account that has the bootstrap stack `agentcore-rust-sdk-integration-bootstrap`. The default Region is `us-west-2`. Set `AWS_PROFILE` or the credential environment variables before you run it. The recipe deploys a fixture, runs the live tests and removes the fixture, also after a failure. It takes about ten minutes.

Both commands must pass. If you cannot run `just live-local`, say so in the pull request. Do not report a skipped test as a passed test.

While you work, run the narrow command for the code that you changed, for example `cargo test --locked --test contract` or `just test-container`.

[integration/README.md](integration/README.md) describes the fixtures, the Identity resources and the manual check of the user consent flow.

## Open a pull request

- **Title and commits.** Use `<type>(<scope>): <summary>` in the imperative mood. The types in use so far are `feat`, `test` and `ci`. The scopes are `runtime` and `identity`. `ci` has no scope.
- **Description.** Write three short parts: what changed, why, and how you tested it. Name the commands that you ran and their results.
- **Base.** Target `main`. For a stack of pull requests, set the base of each one to the branch below it.
- **CI.** A pull request from a branch of this repository runs all jobs, including `Live Integration Test`. A pull request from a fork gets no cloud credentials. A maintainer then runs the `CI` workflow with `workflow_dispatch` and the head commit SHA.
- **Merge.** Do not merge with administrator rights and do not force-push to `main`.
