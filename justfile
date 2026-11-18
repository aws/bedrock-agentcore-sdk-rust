image := "agentcore-rust-sdk-echo:local"
revision := `git rev-parse HEAD`

build:
    cargo build --all-targets --locked

test:
    cargo test --all-targets --locked
    cargo test --doc --locked

# Format, lint and documentation checks.
check:
    cargo fmt --check
    cargo clippy --all-targets --locked -- -D warnings
    cargo clippy --no-default-features --locked -- -D warnings
    RUSTDOCFLAGS="-D warnings" cargo doc --no-deps --locked
    cargo fmt --check --manifest-path integration/Cargo.toml
    cargo clippy --all-targets --locked --manifest-path integration/Cargo.toml -- -D warnings

# Build the echo agent image. AgentCore Runtime needs linux/arm64.
image platform="linux/arm64":
    docker buildx build --file integration/Dockerfile --platform {{platform}} \
        --build-arg AGENT_REVISION={{revision}} --tag {{image}} --load .

# Run the image with Docker and test it over HTTP.
test-container:
    AGENT_IMAGE={{image}} EXPECTED_REVISION={{revision}} \
        cargo test --locked --manifest-path integration/Cargo.toml --test container

# Test the deployed agent. Needs AGENT_RUNTIME_ARN and AWS credentials.
test-live:
    EXPECTED_REVISION={{revision}} cargo test --locked --manifest-path integration/Cargo.toml --test live

# Test the failure handling of the fixture script with a fake aws command.
test-fixture-script:
    integration/fixture-test.sh
