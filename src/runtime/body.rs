use std::{
    pin::Pin,
    task::{Context, Poll},
};

use axum::body::{Body, Bytes, HttpBody};
use http_body::{Frame, SizeHint};
use tracing::Span;

use crate::{RequestContext, context};

/// A response body that keeps the invocation's context and tracing span in place
/// while it is read. The server reads a streaming body after the handler's future
/// has completed, so the scope around that future does not cover it.
pub(crate) struct ScopedBody {
    // `None` only while the body is being dropped.
    inner: Option<Body>,
    ctx: RequestContext,
    span: Span,
}

impl ScopedBody {
    pub(crate) fn wrap(inner: Body, ctx: RequestContext, span: Span) -> Body {
        Body::new(Self { inner: Some(inner), ctx, span })
    }
}

impl HttpBody for ScopedBody {
    type Data = Bytes;
    type Error = axum::Error;

    fn poll_frame(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Result<Frame<Bytes>, axum::Error>>> {
        let this = self.get_mut();
        let Some(inner) = this.inner.as_mut() else { return Poll::Ready(None) };
        context::sync_scope(this.ctx.clone(), || this.span.in_scope(|| Pin::new(inner).poll_frame(cx)))
    }

    fn is_end_stream(&self) -> bool {
        self.inner.as_ref().is_none_or(Body::is_end_stream)
    }

    fn size_hint(&self) -> SizeHint {
        self.inner.as_ref().map_or_else(SizeHint::default, Body::size_hint)
    }
}

/// The source of a streaming body can read the context in its destructor, for
/// example to log that the client disconnected.
impl Drop for ScopedBody {
    fn drop(&mut self) {
        let inner = self.inner.take();
        context::sync_scope(self.ctx.clone(), || self.span.in_scope(|| drop(inner)));
    }
}
