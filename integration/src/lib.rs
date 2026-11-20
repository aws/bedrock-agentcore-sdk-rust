//! Shared helpers for the integration tests.

#[cfg(feature = "live")]
pub mod identity_fixture;

/// Reads a required setting. A missing setting fails the test: a skipped
/// integration test must never look like a passing one.
pub fn required_env(name: &str) -> String {
    match std::env::var(name) {
        Ok(value) if !value.is_empty() => value,
        _ => panic!("{name} is not set. See integration/README.md for how to run these tests."),
    }
}

#[derive(serde::Serialize, serde::Deserialize)]
pub struct CoverageSnapshot {
    pub revision: String,
    pub profile: Vec<u8>,
}

pub fn coverage_dir() -> Option<std::path::PathBuf> {
    std::env::var_os("AGENT_COVERAGE_DIR").map(|path| {
        assert!(!path.is_empty(), "AGENT_COVERAGE_DIR must not be empty");
        std::path::PathBuf::from(path)
    })
}

pub fn save_coverage(snapshot: CoverageSnapshot) {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static SNAPSHOT: AtomicUsize = AtomicUsize::new(0);

    assert_eq!(snapshot.revision, required_env("EXPECTED_REVISION"), "coverage came from a different revision");
    assert!(!snapshot.profile.is_empty(), "the agent returned an empty profile");
    let directory = coverage_dir().expect("AGENT_COVERAGE_DIR must be set to save coverage");
    std::fs::create_dir_all(&directory).unwrap();
    let name = format!("agent-{}-{}.profraw", std::process::id(), SNAPSHOT.fetch_add(1, Ordering::Relaxed));
    std::fs::write(directory.join(name), snapshot.profile).expect("could not save the agent coverage profile");
}
