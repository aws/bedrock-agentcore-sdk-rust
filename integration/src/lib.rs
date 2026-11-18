//! Shared helpers for the integration tests.

/// Reads a required setting. A missing setting fails the test: a skipped
/// integration test must never look like a passing one.
pub fn required_env(name: &str) -> String {
    match std::env::var(name) {
        Ok(value) if !value.is_empty() => value,
        _ => panic!("{name} is not set. See integration/README.md for how to run these tests."),
    }
}
