# Coverage and Codecov

Every pull request and push to `main` runs four coverage suites. The Coverage Report job publishes a table in the GitHub run summary, updates one coverage comment on the PR, and retains LCOV files in the `sdk-coverage-report` artifact. Codecov uploads are disabled until the repository has been onboarded and the repository variable `CODECOV_ENABLED` is set to `true`.

| Codecov flag | Code measured |
| --- | --- |
| `unit` | SDK code exercised by library unit tests |
| `integration-local` | SDK code exercised by the local HTTP contract and logging tests |
| `integration-container` | SDK code inside the ARM64 test agent, including graceful process exit |
| `integration-live` | SDK code inside the agent deployed to AgentCore |

The combined result counts each source line once. Once enabled, Codecov also shows each flag separately, coverage of changed lines, and PR comparisons. Thresholds start as informational while the project establishes a baseline. Missing expected reports fail the reporting job. Codecov upload failures also fail it when uploads are enabled.

Reports use [grcov](https://github.com/mozilla/grcov) for LLVM profile processing, LCOV parsing, path filtering, aggregation, and per-file Markdown. The small adapter under `.github/scripts` checks agent artifact provenance and formats the four-suite table. It does not implement a coverage parser.

## Onboard the repository

The initial setup defers Codecov onboarding until this repository becomes public. Changing repository visibility does not enable uploads automatically.

1. Once the repository is public, sign in to [Codecov](https://app.codecov.io/gh/aws) with the GitHub account that administers this repository.
2. Enable `aws/bedrock-agentcore-sdk-rust` and grant the Codecov GitHub App access to the repository.
3. Use GitHub OIDC for uploads. The reporting job already has `id-token: write` and requests Codecov's OIDC authentication. It has no AWS credentials or integration-test environment.
4. If the organization instead requires a repository upload token, add it as the GitHub Actions repository secret `CODECOV_TOKEN`. The workflow automatically chooses that token instead of OIDC. Store it in GitHub Secrets, never in a committed file or PR comment.
5. Set the GitHub Actions repository variable `CODECOV_ENABLED` to `true`. For example, run `gh variable set CODECOV_ENABLED --body true --repo aws/bedrock-agentcore-sdk-rust`. Organization administrators may need to approve the GitHub App installation.
6. Run CI and confirm that all four uploads appear on the tested commit, the Codecov checks appear on the PR, and the Codecov app adds its coverage comment.
7. A push to `main` or a dispatch for its commit establishes the default-branch baseline for later PR comparisons. Once the baseline is accepted, change the informational checks in `codecov.yml` to enforce the team's selected thresholds.

Fork PRs receive no cloud credentials or write-capable GitHub token. They still produce local reports in the run summary and artifacts, but cannot finish live coverage or post the GitHub comment automatically. After reviewing the fork's exact head commit, a maintainer runs the existing `CI` dispatch with that full SHA. The dispatch finds the matching open PR and updates its coverage comment. Reports use `TESTED_SHA`, and the deployed test agent verifies its compiled revision. A missing live report is shown as missing, never as passing or zero coverage.

## Local reports

Install the coverage tools once:

```sh
rustup component add llvm-tools-preview
cargo install cargo-llvm-cov --locked --version 0.9.1
cargo install grcov --locked --version 0.10.8
```

Run `just coverage-unit` or `just coverage-local`. Reports are written to `target/coverage`. Each recipe starts a fresh coverage collection so the local integration flag cannot contain unit execution.

## Agent profiles

CI builds the test image with `just image linux/arm64 1`. The final argument enables LLVM instrumentation and the test agent's coverage action. The normal `just image` build does neither. The published SDK has no profile endpoint or new coverage feature.

Docker writes its raw profile when the agent exits. The test copies that profile from the stopped container before removing it. This includes shutdown code that a snapshot taken before SIGTERM would miss.

Live tests request cumulative LLVM snapshots from the same sessions they exercise, using the existing authenticated `InvokeAgentRuntime` API. Snapshots are collected after ordinary requests and at stream completion. They are saved before sessions can be intentionally stopped or expire. No new S3 bucket, credential, IAM action, or externally reachable listener is needed.

The coverage request itself executes SDK routing and response code. Live coverage therefore includes those collection invocations. It does not capture execution after the last snapshot, such as final process teardown, and it cannot retrieve profiles from a process that has already been destroyed. Container exit profiles cover the process shutdown behavior separately. Repeated cumulative snapshots preserve line coverage but are not a source of precise invocation counts.

The image's exact agent binary and compiler metadata accompany the artifact used for deployment. `.github/scripts/coverage.py` checks the revision, binary hash, Rust release, and LLVM version before asking grcov to merge profiles and export LCOV. Reports include SDK source files and exclude the agent, test drivers, dependencies, and dedicated test source files. Inline test modules in other SDK source files can still contribute to unit coverage.

To produce an agent report manually after the corresponding tests have saved profiles:

```sh
uv run --no-project python .github/scripts/coverage.py extract agentcore-rust-sdk-test-agent:local
just coverage-agent integration-container
just coverage-agent integration-live
just coverage-summary
```

Set `AGENT_COVERAGE_DIR` to the absolute path of `target/coverage/profiles/integration-container` or `target/coverage/profiles/integration-live` under the repository when running the associated tests. Use the same compiler and tested commit for collection and reporting. The profile collection adds invocations around the live scenarios but leaves the idle-lifetime test's waiting interval free of requests.
