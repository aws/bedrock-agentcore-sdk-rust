use std::fmt;

use axum::{
    body::Body,
    http::{self, StatusCode, header},
    response::IntoResponse,
};
use serde::Serialize;

use super::invocations::error_response;

/// The reply of an invocation handler.
///
/// A handler can also return any [`Serialize`] value directly, which is the same as
/// [`Response::json`]. Use `Response` to set the status, to send a raw HTTP response,
/// or when one handler has to choose between several kinds of reply.
///
/// # Encoding
///
/// A value from [`json`](Self::json) or [`with_status`](Self::with_status) is encoded
/// by the `Accept` header of the request:
///
/// | `Accept` allows | Reply |
/// | --- | --- |
/// | `application/json`, or the header is absent | `application/json` |
/// | otherwise `text/plain` | `text/plain`: a string value as it is, any other value as JSON text |
/// | otherwise `application/octet-stream` | `application/octet-stream`: the bytes of the JSON text |
/// | none of these | `application/json` |
///
/// A type is allowed by its own media range, by a wildcard for its kind such as
/// `application/*`, or by `*/*`. The most specific of these decides, and a range with
/// `q=0` refuses the type: `application/json;q=0, */*` does not allow JSON. Other `q`
/// values and parameters have no effect. Media types match without regard to case,
/// and several `Accept` fields count as one list.
///
/// # Status codes behind AgentCore Runtime
///
/// A direct HTTP caller receives the status and body that the agent sends. A caller of
/// the `InvokeAgentRuntime` API does not: the service documents that it reports a
/// `4xx` or `5xx` reply of the agent as a `RuntimeClientError` with HTTP status 424.
/// In tests against the service, a `201` reply was reported the same way. Use status
/// `200` for a reply that the API caller must receive, and put the outcome in the body.
///
/// `Response` also implements axum's [`IntoResponse`]. Returned from a route that is
/// not the invocation route, a value is always encoded as JSON.
pub struct Response {
    kind: Kind,
}

enum Kind {
    Value { status: StatusCode, json: Result<Vec<u8>, serde_json::Error> },
    Http(Box<http::Response<Body>>),
}

impl Response {
    /// A `200` reply holding `value`.
    ///
    /// If `value` fails to serialize, the client receives a `500` JSON error.
    pub fn json<T: Serialize>(value: T) -> Self {
        Self::with_status(StatusCode::OK, value)
    }

    /// A reply with the given status holding `value`.
    ///
    /// If `value` fails to serialize, the client receives a `500` JSON error.
    pub fn with_status<T: Serialize>(status: StatusCode, value: T) -> Self {
        Self { kind: Kind::Value { status, json: serde_json::to_vec(&value) } }
    }

    /// A raw HTTP response. The server sends its status, headers and body unchanged
    /// and does not look at the `Accept` header.
    ///
    /// The body can be a stream. The request context stays available through
    /// [`context::current`](crate::context::current) while the server reads it.
    pub fn from_http(response: http::Response<Body>) -> Self {
        Self { kind: Kind::Http(Box::new(response)) }
    }

    pub(crate) fn into_http(self, accept: &str) -> axum::response::Response {
        let (status, json) = match self.kind {
            Kind::Http(response) => return *response,
            Kind::Value { status, json: Ok(json) } => (status, json),
            Kind::Value { json: Err(error), .. } => {
                tracing::error!(%error, "failed to serialize the invocation response");
                return error_response(StatusCode::INTERNAL_SERVER_ERROR, "Failed to serialize response", None);
            }
        };
        let (content_type, body) = match negotiate(accept) {
            Encoding::Json => ("application/json", json),
            Encoding::Binary => ("application/octet-stream", json),
            // A JSON string is sent without its quotes and escapes.
            Encoding::Text => match json.first() {
                Some(b'"') => (
                    "text/plain; charset=utf-8",
                    serde_json::from_slice::<String>(&json).map_or(json, String::into_bytes),
                ),
                _ => ("text/plain; charset=utf-8", json),
            },
        };
        (status, [(header::CONTENT_TYPE, content_type)], body).into_response()
    }
}

impl IntoResponse for Response {
    fn into_response(self) -> axum::response::Response {
        self.into_http("")
    }
}

impl fmt::Debug for Response {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Response").finish_non_exhaustive()
    }
}

#[derive(Debug, PartialEq)]
enum Encoding {
    Json,
    Text,
    Binary,
}

/// The media ranges of an `Accept` value in lowercase, each with whether the client
/// allows it. A range with `q=0` is refused.
fn media_ranges(accept: &str) -> Vec<(String, bool)> {
    accept
        .split(',')
        .filter_map(|range| {
            let mut parts = range.split(';').map(str::trim);
            let media = parts.next().filter(|media| !media.is_empty())?.to_ascii_lowercase();
            let refused = parts.any(|parameter| {
                let quality = parameter.split_once('=').filter(|(name, _)| name.trim().eq_ignore_ascii_case("q"));
                quality.is_some_and(|(_, value)| value.trim().parse::<f32>() == Ok(0.0))
            });
            Some((media, !refused))
        })
        .collect()
}

/// Whether the client allows `media_type`. The most specific range that covers the
/// type decides, so `application/json;q=0` refuses JSON even next to `*/*`.
fn allows(ranges: &[(String, bool)], media_type: &str) -> bool {
    let kind = media_type.split('/').next().unwrap_or_default();
    [media_type.to_owned(), format!("{kind}/*"), "*/*".to_owned()]
        .iter()
        .find_map(|candidate| ranges.iter().find(|(range, _)| range == candidate).map(|(_, allowed)| *allowed))
        .unwrap_or(false)
}

fn negotiate(accept: &str) -> Encoding {
    let ranges = media_ranges(accept);
    if allows(&ranges, "application/json") {
        Encoding::Json
    } else if allows(&ranges, "text/plain") {
        Encoding::Text
    } else if allows(&ranges, "application/octet-stream") {
        Encoding::Binary
    } else {
        Encoding::Json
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

#[cfg(test)]
mod tests {
    use super::{Encoding::*, *};

    #[test]
    fn accept_negotiation() {
        let cases = [
            ("", Json),
            ("application/json", Json),
            ("*/*", Json),
            ("application/*", Json),
            ("text/plain", Text),
            ("text/*", Text),
            ("TEXT/Plain; charset=utf-8", Text),
            ("application/octet-stream", Binary),
            ("text/html", Json),
            ("text/event-stream", Json),
            ("text/plain, application/json", Json),
            ("application/octet-stream, text/plain", Text),
            ("text/plain;q=0.1, application/octet-stream;q=0.9", Text),
            ("application/json;q=0, text/plain", Text),
            ("*/*; Q=0.0, application/octet-stream", Binary),
            ("text/plain;q=0", Json),
            ("application/jsonx", Json),
            // An explicit refusal is kept next to a wildcard that would allow the type.
            ("application/json;q=0, */*;q=1, text/plain;q=0.5", Text),
            ("application/json;q=0, text/plain;q=0, */*", Binary),
            ("application/*;q=0, application/json", Json),
            ("application/json;q=0, application/*", Binary),
            // Two Accept fields reach the policy joined by a comma.
            ("text/plain,application/json", Json),
        ];
        for (accept, encoding) in cases {
            assert_eq!(negotiate(accept), encoding, "Accept: {accept:?}");
        }
    }

    #[test]
    fn response_returned_from_another_axum_route_is_json() {
        let response = Response::with_status(StatusCode::CREATED, "text").into_response();
        assert_eq!(response.status(), StatusCode::CREATED);
        assert_eq!(response.headers()[header::CONTENT_TYPE], "application/json");
    }
}
