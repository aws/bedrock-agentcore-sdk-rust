use std::fmt;

type BoxError = Box<dyn std::error::Error + Send + Sync>;

/// The reason an SDK operation failed. Read it with [`Error::kind`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum ErrorKind {
    /// The server could not bind its listen address, for example because the port is in use.
    Bind,
    /// The server could not install its shutdown signal handlers, or it stopped
    /// because of an I/O error.
    Serve,
    /// The builder configuration is incomplete or invalid.
    InvalidConfig,
    /// The server received its shutdown signal, and requests or tracked background
    /// tasks were still running when the grace period ended. The server has cancelled
    /// its requests by then. Tracked background tasks may still be running.
    ShutdownTimeout,
}

/// Error returned by this crate.
///
/// Its `Display` text describes this error only. The underlying cause, when there is
/// one, is available from [`source`](std::error::Error::source) and is not repeated
/// in the text.
#[derive(Debug)]
pub struct Error {
    kind: ErrorKind,
    message: String,
    source: Option<BoxError>,
}

impl Error {
    #[cfg(feature = "runtime")]
    pub(crate) fn new(kind: ErrorKind, message: impl Into<String>) -> Self {
        Self { kind, message: message.into(), source: None }
    }

    #[cfg(feature = "runtime")]
    pub(crate) fn with_source(mut self, source: impl Into<BoxError>) -> Self {
        self.source = Some(source.into());
        self
    }

    /// The category of this error.
    pub fn kind(&self) -> ErrorKind {
        self.kind
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.source.as_deref().map(|source| source as _)
    }
}

#[cfg(all(test, feature = "runtime"))]
mod tests {
    use std::error::Error as _;

    use super::*;

    /// A reporter that prints an error and then its sources must not print the cause twice.
    #[test]
    fn display_text_does_not_repeat_the_source() {
        let cause = std::io::Error::other("address in use");
        let error = Error::new(ErrorKind::Bind, "failed to bind 127.0.0.1:8080").with_source(cause);
        assert_eq!(error.to_string(), "failed to bind 127.0.0.1:8080");
        assert_eq!(error.source().map(ToString::to_string).as_deref(), Some("address in use"));
    }
}
