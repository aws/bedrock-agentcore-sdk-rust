//! Per-invocation request context.

use std::{fmt, sync::Arc};

/// Metadata of one invocation.
///
/// The value is immutable and cheap to clone. Move a clone into any work that
/// continues after the handler returns.
#[derive(Clone)]
pub struct RequestContext {
    inner: Arc<Inner>,
}

struct Inner {
    session_id: String,
    request_id: String,
}

impl RequestContext {
    #[cfg(feature = "runtime")]
    pub(crate) fn new(session_id: String, request_id: String) -> Self {
        Self { inner: Arc::new(Inner { session_id, request_id }) }
    }

    /// The runtime session ID. It comes from the
    /// `X-Amzn-Bedrock-AgentCore-Runtime-Session-Id` header, or from the top-level
    /// `sessionId` string of the request body when the header is absent.
    pub fn session_id(&self) -> &str {
        &self.inner.session_id
    }

    /// The request ID. It comes from the `X-Amzn-Bedrock-AgentCore-Runtime-Request-Id`
    /// header. The SDK generates a UUID when the header is absent.
    pub fn request_id(&self) -> &str {
        &self.inner.request_id
    }
}

impl fmt::Debug for RequestContext {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RequestContext")
            .field("session_id", &self.inner.session_id)
            .field("request_id", &self.inner.request_id)
            .finish()
    }
}
