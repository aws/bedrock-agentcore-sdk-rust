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
