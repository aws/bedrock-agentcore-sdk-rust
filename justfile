image := "agentcore-rust-sdk-test-agent:local"
revision := `git rev-parse HEAD`
rust_version := `rustc --version | cut -d' ' -f2`

build:
    cargo build --all-targets --locked

test:
    cargo test --all-targets --locked
    cargo test --doc --locked
    cargo test --doc --no-default-features --locked
    cargo test --lib --no-default-features --locked

# Format, lint and documentation checks.
check:
    cargo fmt --check
    cargo clippy --all-targets --locked -- -D warnings
    cargo clippy --no-default-features --locked -- -D warnings
    RUSTDOCFLAGS="-D warnings" cargo doc --no-deps --locked
    RUSTDOCFLAGS="-D warnings" cargo doc --no-default-features --no-deps --locked
    cargo fmt --check --manifest-path integration/Cargo.toml
    cargo clippy --all-targets --all-features --locked --manifest-path integration/Cargo.toml -- -D warnings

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
    cargo llvm-cov --locked --test contract --test logging --lcov --output-path target/coverage/integration-local.info
    uv run --no-project python .github/scripts/coverage.py normalize integration-local

coverage-agent layer:
    uv run --no-project python .github/scripts/coverage.py agent {{layer}}

coverage-summary:
    uv run --no-project python .github/scripts/coverage.py summary

# Run the image with Docker and test it over HTTP.
test-container:
    AGENT_IMAGE={{image}} EXPECTED_REVISION={{revision}} \
        cargo test --locked --manifest-path integration/Cargo.toml --test container

# Compile the live tests. CI does this while the fixture deploys.
build-live:
    cargo test --locked --manifest-path integration/Cargo.toml --features live --test live --no-run

# Test the deployed agent. Needs AGENT_RUNTIME_ARN and AWS credentials.
test-live:
    EXPECTED_REVISION={{revision}} cargo test --locked --manifest-path integration/Cargo.toml --features live --test live
