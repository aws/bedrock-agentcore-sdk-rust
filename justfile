# The feature sets that must build on their own: the default (runtime and
# identity), neither, and each one alone.
runtime := "--no-default-features --features runtime"
identity := "--no-default-features --features identity"
image := "agentcore-rust-sdk-test-agent:local"
revision := `git rev-parse HEAD`
rust_version := `rustc --version | cut -d' ' -f2`
rusty_hog := "1.0.11"
zizmor := "1.33.1"

build:
    cargo build --all-targets --locked
    cargo build --all-targets --no-default-features --locked
    cargo build --all-targets {{runtime}} --locked
    cargo build --all-targets {{identity}} --locked

test:
    cargo test --all-targets --locked
    cargo test --doc --locked
    cargo test --doc --no-default-features --locked
    cargo test --lib --no-default-features --locked
    cargo test --doc {{runtime}} --locked
    cargo test --lib {{runtime}} --locked
    cargo test --doc {{identity}} --locked
    cargo test --lib {{identity}} --locked

# Format, lint, documentation and dependency checks.
check:
    cargo fmt --check
    cargo clippy --all-targets --locked -- -D warnings
    cargo clippy --all-targets --no-default-features --locked -- -D warnings
    cargo clippy --all-targets {{runtime}} --locked -- -D warnings
    cargo clippy --all-targets {{identity}} --locked -- -D warnings
    RUSTDOCFLAGS="-D warnings" cargo doc --no-deps --locked
    RUSTDOCFLAGS="-D warnings" cargo doc --no-default-features --no-deps --locked
    RUSTDOCFLAGS="-D warnings" cargo doc {{runtime}} --no-deps --locked
    RUSTDOCFLAGS="-D warnings" cargo doc {{identity}} --no-deps --locked
    just no-dependency 'aws-' {{runtime}}
    just no-dependency 'axum' {{identity}}
    just no-dependency 'aws-|axum|hyper' --no-default-features
    cargo fmt --check --manifest-path integration/Cargo.toml
    cargo clippy --all-targets --all-features --locked --manifest-path integration/Cargo.toml -- -D warnings

# Exercise release tooling locally with uv and jq.
test-release:
    uv run --isolated --no-project --python '>=3.11' python -m unittest discover -s .github/scripts -p 'test_release.py'

check-release branch before:
    uv run --no-project --python '>=3.11' python .github/scripts/release.py notes {{quote(branch)}} --before {{quote(before)}}
    cargo publish --dry-run --locked --registry crates-io -p bedrock-agentcore

# Audit the GitHub Actions workflows with zizmor. With GH_TOKEN set, zizmor
# also checks each pinned commit against GitHub.
check-workflows:
    uvx zizmor@{{zizmor}} .github

# Scan every commit that HEAD contains for secrets with Rusty Hog. A finding
# that is not a secret goes in .github/rusty-hog-allowlist.json.
secrets:
    #!/usr/bin/env bash
    set -euo pipefail
    if [ "$(uname -s)" = Darwin ]; then
        build=darwin sha=6a580bde38e15a61ce904888c842f8bdc79a39c1b5a39dbd4a357ea291101bc2
    else
        build=musl sha=93813b9265d5351555aa907fd0d1d5b1758bc3d7dc9cffb7989bc9668e5ad5cb
    fi
    dir=target/rusty-hog/{{rusty_hog}}
    hog=$dir/${build}_releases/choctaw_hog
    if [ ! -x "$hog" ]; then
        mkdir -p "$dir"
        curl -fsSL --output "$dir/hog.zip" \
            "https://github.com/newrelic/rusty-hog/releases/download/v{{rusty_hog}}/rustyhogs-$build-choctaw_hog-{{rusty_hog}}.zip"
        echo "$sha  $dir/hog.zip" | shasum -a 256 --check --quiet
        unzip -q -o "$dir/hog.zip" -d "$dir"
    fi
    # Rusty Hog scans every ref of a repository. This copy has one ref, HEAD.
    scan=$(mktemp -d)
    trap 'rm -rf "$scan"' EXIT
    git init --quiet --bare "$scan/repo"
    git -C "$scan/repo" fetch --quiet "$PWD" HEAD:refs/heads/scan
    "$hog" --allowlist .github/rusty-hog-allowlist.json --outputfile "$scan/findings.json" "$scan/repo"
    # Rusty Hog exits with 0 when it finds a secret. The matched text is not printed.
    jq -r '.[] | "\(.commitHash) \(.path):\(.new_line_num) \(.reason)"' "$scan/findings.json"
    jq -e 'length == 0' "$scan/findings.json" >/dev/null

# Fail when a dependency of the library, built with the given features, matches
# `pattern`, and when the dependency tree cannot be read.
[private]
no-dependency pattern *features:
    @tree=$(cargo tree --locked --edges normal --prefix none {{features}}) \
        && ! echo "$tree" | grep -E '^({{pattern}})'

# Build the test agent image. AgentCore Runtime needs linux/arm64.
image platform="linux/arm64" coverage="0":
    docker buildx build --file integration/Dockerfile --platform {{platform}} \
        --build-arg AGENT_REVISION={{revision}} --build-arg RUST_VERSION={{rust_version}} \
        --build-arg COVERAGE={{coverage}} --tag {{image}} --load .

coverage-unit:
    mkdir -p target/coverage
    cargo llvm-cov --locked --lib --lcov --output-path target/coverage/unit.info
    uv run --no-project python .github/scripts/coverage.py normalize unit

coverage-local:
    mkdir -p target/coverage
    cargo llvm-cov --locked --test contract --test logging --test identity --lcov --output-path target/coverage/integration-local.info
    uv run --no-project python .github/scripts/coverage.py normalize integration-local

coverage-agent layer:
    uv run --no-project python .github/scripts/coverage.py agent {{layer}}

coverage-summary:
    uv run --no-project python .github/scripts/coverage.py summary

# Run the image with Docker and test it over HTTP.
test-container:
    AGENT_IMAGE={{image}} EXPECTED_REVISION={{revision}} \
        cargo test --locked --manifest-path integration/Cargo.toml --test container

# Compile the live tests and the Identity fixture. CI does this while the fixture deploys.
build-live:
    cargo test --locked --manifest-path integration/Cargo.toml --features live --test live --test identity --no-run
    cargo build --locked --manifest-path integration/Cargo.toml --features live --bin identity-fixture

# Create the Identity resources of this run. Needs FIXTURE_OWNER, FIXTURE_REPOSITORY,
# IDENTITY_MANIFEST and AWS credentials. `integration/fixture.sh cleanup` removes them.
identity-fixture:
    cargo run --locked --manifest-path integration/Cargo.toml --features live --bin identity-fixture

# Test AgentCore Identity directly. Needs the Identity resources of this run.
test-identity-live:
    cargo test --locked --manifest-path integration/Cargo.toml --features live --test identity

# Test the deployed agent. Needs AGENT_RUNTIME_ARN and AWS credentials.
test-live:
    EXPECTED_REVISION={{revision}} cargo test --locked --manifest-path integration/Cargo.toml --features live --test live

# Build the library with the minimum Rust version declared in Cargo.toml. The tests
# and the examples need a newer Rust, because Strands does.
msrv:
    #!/usr/bin/env bash
    set -euo pipefail
    msrv=$(sed -n 's/^rust-version = "\(.*\)"/\1/p' Cargo.toml)
    rustup toolchain install "$msrv" --profile minimal
    rustup run "$msrv" cargo build --lib --locked
    rustup run "$msrv" cargo build --lib --no-default-features --locked
    rustup run "$msrv" cargo build --lib {{runtime}} --locked
    rustup run "$msrv" cargo build --lib {{identity}} --locked

# Every CI job that needs no cloud access. Needs Docker with arm64 emulation.
ci-local: secrets build test check check-workflows test-release msrv coverage-unit coverage-local image test-container

# The Live Integration Test job: deploy the image of this commit to AgentCore
# Runtime, test it and remove the fixture. Needs AWS credentials for the account
# of the bootstrap stack.
live-local: image
    #!/usr/bin/env bash
    set -euo pipefail
    export AWS_REGION=${AWS_REGION:-us-west-2}
    output() {
        aws cloudformation describe-stacks --stack-name agentcore-rust-sdk-integration-bootstrap \
            --query "Stacks[0].Outputs[?OutputKey=='$1'].OutputValue" --output text
    }
    ECR_REPOSITORY_URI=$(output RepositoryUri)
    RUNTIME_ROLE_ARN=$(output RuntimeRoleArn)
    export ECR_REPOSITORY_URI RUNTIME_ROLE_ARN
    export AGENT_IMAGE={{image}} AGENT_REVISION={{revision}}
    export FIXTURE_REPOSITORY=aws/bedrock-agentcore-sdk-rust FIXTURE_OWNER=local_$(date +%s)_$$
    export FIXTURE_MANIFEST=$PWD/target/fixture-manifest.json IDENTITY_MANIFEST=$PWD/target/identity-manifest.json
    mkdir -p target
    finish() {
        status=$?
        [ "$status" = 0 ] || integration/fixture.sh logs
        integration/fixture.sh cleanup
    }
    trap finish EXIT
    # The runtime needs about three minutes to become ready. The tests compile meanwhile.
    integration/fixture.sh deploy &
    deploy=$!
    built=0
    { just build-live && just identity-fixture; } || built=$?
    wait "$deploy"
    [ "$built" = 0 ]
    just test-identity-live
    AGENT_RUNTIME_ARN=$(jq -r .runtime_arn "$FIXTURE_MANIFEST") just test-live
    HOOK_EVIDENCE=$PWD/target/hook-evidence.json integration/fixture.sh evidence
