# Contributing Guidelines

Thank you for your interest in contributing to our project. Whether it's a bug report, new feature, correction, or additional
documentation, we greatly value feedback and contributions from our community.

Please read through this document before submitting any issues or pull requests to ensure we have all the necessary
information to effectively respond to your bug report or contribution.


## Reporting Bugs/Feature Requests

We welcome you to use the GitHub issue tracker to report bugs or suggest features.

When filing an issue, please check existing open, or recently closed, issues to make sure somebody else hasn't already
reported the issue. Please try to include as much information as you can. Details like these are incredibly useful:

* A reproducible test case or series of steps
* The version of our code being used
* Any modifications you've made relevant to the bug
* Anything unusual about your environment or deployment


## Contributing via Pull Requests
Contributions via pull requests are much appreciated. Before sending us a pull request, please ensure that:

1. You are working against the latest source on the *main* branch.
2. You check existing open, and recently merged, pull requests to make sure someone else hasn't addressed the problem already.
3. You open an issue to discuss any significant work - we would hate for your time to be wasted.

To send us a pull request, please:

1. Fork the repository.
2. Modify the source; please focus on the specific change you are contributing. If you also reformat all the code, it will be hard for us to focus on your change.
3. Ensure local tests pass.
4. Commit to your fork using clear commit messages.
5. Send us a pull request, answering any default questions in the pull request interface.
6. Pay attention to any automated CI failures reported in the pull request, and stay involved in the conversation.

GitHub provides additional document on [forking a repository](https://help.github.com/articles/fork-a-repo/) and
[creating a pull request](https://help.github.com/articles/creating-a-pull-request/).


## Finding contributions to work on
Looking at the existing issues is a great way to find something to contribute on. As our projects, by default, use the default GitHub issue labels (enhancement/bug/duplicate/help wanted/invalid/question/wontfix), looking at any 'help wanted' issues is a great place to start.


## Code of Conduct
This project has adopted the [Amazon Open Source Code of Conduct](https://aws.github.io/code-of-conduct).
For more information see the [Code of Conduct FAQ](https://aws.github.io/code-of-conduct-faq) or contact
opensource-codeofconduct@amazon.com with any additional questions or comments.


## Security issue notifications
If you discover a potential security issue in this project we ask that you notify AWS/Amazon Security via our [vulnerability reporting page](http://aws.amazon.com/security/vulnerability-reporting/). Please do **not** create a public github issue.


## Licensing

See the [LICENSE](LICENSE) file for our project's licensing. We will ask you to confirm the licensing of your contribution.

## Releasing `bedrock-agentcore`

### Configure publishing once

1. Install a GitHub App on this repository with **Contents** and **Pull requests** read/write. Set the Actions variable `RELEASE_APP_ID` and secret `RELEASE_APP_PRIVATE_KEY`. The release workflow uses its installation token to push the version branch and open a PR that triggers CI.
2. Create the GitHub environment `crates-io`, add the release reviewers under **Required reviewers**, and restrict deployment branches to `main`. The verification job checks the reviewer rule before requesting approval.
3. A `bedrock-agentcore` owner must add a [crates.io trusted publisher](https://crates.io/docs/trusted-publishing) for GitHub owner `aws`, repository `bedrock-agentcore-sdk-rust`, workflow filename `release.yml`, and environment `crates-io`. The publish job exchanges GitHub OIDC for a short-lived registry token.

### Cut a version

1. Run **Actions → Release → Run workflow** on `main`. Choose `patch`, `minor`, or `major` and a channel. For example, `minor` with `beta` takes `0.0.1` to `0.1.0-beta.1`. Use `prerelease` to increment the current channel or advance to `rc`. Its default channel continues the existing series, or starts a beta for the next patch when the current version is stable. Use `promote` with `stable` to turn `0.1.0-beta.2` into `0.1.0`. The registry already lists `0.0.1`.
2. Review `Release v<version>`. It updates `Cargo.toml`, the SDK entry in both `Cargo.lock` and `integration/Cargo.lock`, and `CHANGELOG.md`. The notes come from the dispatch input or GitHub's generated release notes. Edit them in the PR to describe user-visible changes, migrations, and any change to the minimum Rust version. Merge after PR CI passes.
3. The push to `main` starts **CI** and **Release**. Release checks that the push SHA merged the release PR and waits for **CI** to succeed on that exact SHA before verifying the source archive with the minimum Rust toolchain. Check the commit, SHA-256, notes and file list in the run summary. Approving the `crates-io` deployment publishes **all files in that archive publicly**.
4. After the registry checksum matches, the workflow tags the same commit and creates a GitHub Release with the reviewed notes and crate and docs.rs links. Prereleases are marked on GitHub.

### Recover a release

Open the **Release** run for the merge commit and choose **Re-run failed jobs**. If **CI** on that commit failed or was cancelled, rerun it successfully first. If the version is already on crates.io, the workflow checks its checksum and continues. It stops on a checksum mismatch or a tag pointing to a different commit. Investigate either conflict before preparing another version. If preparation pushed a branch but failed to open the PR, review the branch and open the PR against `main` using that same `release/v<version>` branch.
