# Releasing `bedrock-agentcore`

## Configure publishing once

1. Install a GitHub App on this repository with **Contents** and **Pull requests** read/write. Set the Actions variable `APP_ID` and secret `APP_PRIVATE_KEY`. The release workflow uses its installation token to push the version branch and open a PR that triggers CI.
2. Create the GitHub environment `crates-io`, add the release reviewers under **Required reviewers**, and allow deployments only from the `main` branch. The verification job checks the reviewer rule before requesting approval.
3. A `bedrock-agentcore` owner must add a [crates.io trusted publisher](https://crates.io/docs/trusted-publishing) for GitHub owner `aws`, repository `bedrock-agentcore-sdk-rust`, workflow filename `ci.yaml` (the caller of the reusable release workflow), and environment `crates-io`. The publish job exchanges GitHub OIDC for a short-lived registry token.

## Cut a version

1. Run **Actions → Release → Run workflow** on `main`. From a stable version, choose `patch`, `minor`, or `major` and a channel. For example, `minor` with `beta` takes `0.0.1` to `0.1.0-beta.1`. Use `prerelease` to increment the current channel or advance to `rc`. Its default channel continues the existing series, or starts a beta for the next patch when the current version is stable. Use `promote` with `stable` to turn `0.1.0-beta.2` into `0.1.0`. The registry already lists `0.0.1`.
2. Review `Release v<version>`. It updates `Cargo.toml`, the SDK entry in both `Cargo.lock` and `integration/Cargo.lock`, and `CHANGELOG.md`. The notes come from the dispatch input or GitHub's generated release notes. Edit them in the PR to describe user-visible changes, migrations, and any change to the minimum Rust version. Keep the comparison link at the end of the entry. PR CI checks the branch, version, notes and Cargo publish dry run.
3. Once all main-push CI checks pass, the same run checks the merged release PR and verifies the source archive with the minimum Rust toolchain. The summary includes any commits merged into `main` between preparation and the release push. Check the commit, SHA-256, notes and file list in the run summary. Approving the `crates-io` deployment publishes **all files in that archive publicly**.
4. After the registry checksum matches, the workflow tags the same commit and creates a GitHub Release with the notes shown in the verification summary and links to crates.io and docs.rs. Prereleases are marked on GitHub.

## Recover a release

Open the **CI** run for the merge commit and choose **Re-run failed jobs**. If the version is already on crates.io, the workflow checks its checksum and continues. It stops on a checksum mismatch or a tag pointing to a different commit. Investigate either conflict before preparing another version. If preparation pushed a branch but failed to open the PR, review the branch and open the PR against `main` using that same `release/v<version>` branch.
