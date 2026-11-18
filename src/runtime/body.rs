use std::{
    pin::Pin,
    task::{Context, Poll},
    time::Instant,
};

use axum::{
    body::{Body, Bytes, HttpBody},
    http::StatusCode,
};
use http_body::{Frame, SizeHint};
use tracing::Span;

use crate::{RequestContext, context};

/// The body of an invocation response. It does two things for as long as the server
/// reads it, which for a stream is long after the handler's future has completed:
///
/// - It keeps the invocation's context and tracing span in place during each poll and
///   during the drop of the inner body.
/// - It logs the outcome of the invocation once, when the body ends, fails or is
///   dropped before its end.
pub(crate) struct ScopedBody {
    // `None` only while the body is being dropped.
    inner: Option<Body>,
    // `None` for a rejection that was sent before the context existed.
    ctx: Option<RequestContext>,
    span: Span,
    // `None` for a route of the customer, whose outcome the server does not log.
    outcome: Option<(StatusCode, Instant)>,
    logged: bool,
}

impl ScopedBody {
    /// The body of an invocation response.
    pub(crate) fn wrap(
        inner: Body,
        ctx: Option<RequestContext>,
        span: Span,
        status: StatusCode,
        started: Instant,
    ) -> Body {
        let mut body = Self { inner: Some(inner), ctx, span, outcome: Some((status, started)), logged: false };
        // The server does not poll a body that is already at its end.
        body.log_if_ended();
        Body::new(body)
    }

    /// The body of a response of a customer route. It keeps the context in place
    /// and logs nothing.
    pub(crate) fn wrap_route(inner: Body, ctx: RequestContext) -> Body {
        Body::new(Self { inner: Some(inner), ctx: Some(ctx), span: Span::current(), outcome: None, logged: true })
    }

    fn scoped<R>(ctx: &Option<RequestContext>, span: &Span, f: impl FnOnce() -> R) -> R {
        match ctx {
            Some(ctx) => context::sync_scope(ctx.clone(), || span.in_scope(f)),
            None => span.in_scope(f),
        }
    }

    fn log_if_ended(&mut self) {
        if self.inner.as_ref().is_none_or(Body::is_end_stream) {
            self.log(Outcome::Sent);
        }
    }

    fn log(&mut self, outcome: Outcome) {
        if std::mem::replace(&mut self.logged, true) {
            return;
        }
        let Some((status, started)) = self.outcome else { return };
        let (code, seconds) = (status.as_u16(), started.elapsed().as_secs_f64());
        self.span.in_scope(|| match outcome {
            Outcome::Failed => tracing::error!(status = code, seconds, "invocation response body failed"),
            Outcome::Dropped => tracing::warn!(status = code, seconds, "invocation response dropped before its end"),
            Outcome::Sent if status.is_server_error() => tracing::error!(status = code, seconds, "invocation failed"),
            Outcome::Sent if status.is_client_error() => tracing::warn!(status = code, seconds, "invocation rejected"),
            Outcome::Sent => tracing::info!(status = code, seconds, "invocation completed"),
        });
    }
}

enum Outcome {
    Sent,
    Failed,
    /// The client disconnected, or the server ended the connection at the shutdown deadline.
    Dropped,
}

impl HttpBody for ScopedBody {
    type Data = Bytes;
    type Error = axum::Error;

    fn poll_frame(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Result<Frame<Bytes>, axum::Error>>> {
        let this = self.get_mut();
        let Some(inner) = this.inner.as_mut() else { return Poll::Ready(None) };
        let frame = Self::scoped(&this.ctx, &this.span, || Pin::new(inner).poll_frame(cx));
        match &frame {
            Poll::Pending => {}
            Poll::Ready(None) => this.log(Outcome::Sent),
            Poll::Ready(Some(Err(_))) => this.log(Outcome::Failed),
            Poll::Ready(Some(Ok(_))) => this.log_if_ended(),
        }
        frame
    }

    fn is_end_stream(&self) -> bool {
        self.inner.as_ref().is_none_or(Body::is_end_stream)
    }

    fn size_hint(&self) -> SizeHint {
        self.inner.as_ref().map_or_else(SizeHint::default, Body::size_hint)
    }
}

/// The source of a streaming body can read the context in its destructor, for
/// example to release what it holds for the session.
impl Drop for ScopedBody {
    fn drop(&mut self) {
        self.log(Outcome::Dropped);
        let inner = self.inner.take();
        Self::scoped(&self.ctx, &self.span, || drop(inner));
    }
}
