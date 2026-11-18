use std::fmt;

use axum::{
    http::{StatusCode, header},
    response::IntoResponse,
};
use serde::Serialize;

use super::invocations::error_response;

/// The reply of an invocation handler.
///
/// A handler can also return any [`Serialize`] value directly. Use `Response` when one
/// handler has to choose between several kinds of reply.
pub struct Response {
    body: Result<Vec<u8>, serde_json::Error>,
}

impl Response {
    /// A `200 application/json` reply holding `value`.
    ///
    /// If `value` fails to serialize, the client receives a `500` JSON error.
    pub fn json<T: Serialize>(value: T) -> Self {
        Self { body: serde_json::to_vec(&value) }
    }

    pub(crate) fn into_http(self) -> axum::response::Response {
        match self.body {
            Ok(body) => ([(header::CONTENT_TYPE, "application/json")], body).into_response(),
            Err(error) => {
                tracing::error!(%error, "failed to serialize the invocation response");
                error_response(StatusCode::INTERNAL_SERVER_ERROR, "Failed to serialize response", None)
            }
        }
    }
}

impl fmt::Debug for Response {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Response").finish_non_exhaustive()
    }
}

/// Conversion of a handler's return value into a [`Response`].
///
/// It is implemented for every [`Serialize`] type and for [`Response`].
pub trait IntoInvocationResponse {
    /// Converts `self` into a response.
    fn into_invocation_response(self) -> Response;
}

impl<T: Serialize> IntoInvocationResponse for T {
    fn into_invocation_response(self) -> Response {
        Response::json(self)
    }
}

impl IntoInvocationResponse for Response {
    fn into_invocation_response(self) -> Response {
        self
    }
}
