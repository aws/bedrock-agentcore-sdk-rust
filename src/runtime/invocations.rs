use std::time::Instant;

use axum::{
    Json,
    body::Bytes,
    extract::{State, rejection::BytesRejection},
    http::{
        HeaderMap, StatusCode,
        header::{ACCEPT, CONTENT_ENCODING},
    },
    response::{IntoResponse, Response},
};
use serde_json::{Value, json};
use tracing::Instrument;

use super::{AppState, body::ScopedBody, handler::HandlerError, headers, response::StreamFailed};
use crate::{RequestContext, context};

const MISSING_SESSION: &str =
    "Missing sessionId. Provide via x-amzn-bedrock-agentcore-runtime-session-id header or request body.";

pub(crate) fn error_response(status: StatusCode, error: &str, details: Option<String>) -> Response {
    let body = match details {
        Some(details) => json!({ "error": error, "details": details }),
        None => json!({ "error": error }),
    };
    (status, Json(body)).into_response()
}

/// A reply that refuses the request. AgentCore Runtime does not relay it to the
/// caller, who is sent to the logs. The reason must therefore be in the logs.
fn refused(status: StatusCode, error: &str, details: Option<String>) -> Response {
    tracing::warn!(error, details, "invocation request refused");
    error_response(status, error, details)
}

/// The reason of a body that does not fit the request type of the handler. Serde
/// quotes the value that it did not expect, and the payload must stay out of the
/// logs. Only the text for a missing field is known to hold no value.
fn decode_reason(error: &serde_json::Error) -> String {
    let text = error.to_string();
    if error.classify() == serde_json::error::Category::Data && !text.starts_with("missing field") {
        return format!("the body does not fit the request type at line {} column {}", error.line(), error.column());
    }
    text
}

pub(crate) async fn not_found() -> Response {
    error_response(StatusCode::NOT_FOUND, "Not found", None)
}

pub(crate) async fn invocations(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Response {
    let started = Instant::now();
    let request_id = headers::request_id(&headers);
    let span = tracing::info_span!("invocation", %request_id, session_id = tracing::field::Empty);

    let mut unfinished = Unfinished { span: span.clone(), started, finished: false };
    let (response, ctx) = respond(state, &headers, body, request_id).instrument(span.clone()).await;
    unfinished.finished = true;
    // The outcome is logged when the body has been sent, which for a stream is long
    // after this function returns.
    let status = response.status();
    let stream_failed = response.extensions().get::<StreamFailed>().cloned();
    response.map(|body| ScopedBody::wrap(body, ctx, span, status, started, stream_failed))
}

/// Logs an invocation whose handler was dropped before it returned: the client
/// disconnected, or the shutdown deadline passed. The line carries the IDs of the span.
struct Unfinished {
    span: tracing::Span,
    started: Instant,
    finished: bool,
}

impl Drop for Unfinished {
    fn drop(&mut self) {
        if !self.finished {
            let seconds = self.started.elapsed().as_secs_f64();
            self.span.in_scope(|| tracing::warn!(seconds, "invocation dropped before its handler returned"));
        }
    }
}

async fn respond(
    state: AppState,
    headers: &HeaderMap,
    body: Result<Bytes, BytesRejection>,
    request_id: String,
) -> (Response, Option<RequestContext>) {
    let header_session = headers::session_id(headers);
    if let Some(session_id) = &header_session {
        tracing::Span::current().record("session_id", session_id.as_str());
    }
    // Every field value and every member of a list must be `identity`.
    let unsupported = headers.get_all(CONTENT_ENCODING).iter().any(|value| {
        let codings = value.to_str().unwrap_or("?").split(',').map(str::trim);
        codings.filter(|coding| !coding.is_empty()).any(|coding| !coding.eq_ignore_ascii_case("identity"))
    });
    if unsupported {
        return (refused(StatusCode::UNSUPPORTED_MEDIA_TYPE, "Unsupported Content-Encoding", None), None);
    }
    let body = match body {
        Ok(body) => body,
        Err(rejection) if rejection.status() == StatusCode::PAYLOAD_TOO_LARGE => {
            return (refused(StatusCode::PAYLOAD_TOO_LARGE, "Request body is too large", None), None);
        }
        Err(rejection) => {
            let details = Some(rejection.body_text());
            return (refused(StatusCode::BAD_REQUEST, "Failed to read request body", details), None);
        }
    };
    let payload: Value = match serde_json::from_slice(&body) {
        Ok(payload) => payload,
        Err(error) => {
            return (refused(StatusCode::BAD_REQUEST, "Invalid JSON", Some(error.to_string())), None);
        }
    };
    let body_session =
        || payload.get("sessionId").and_then(Value::as_str).filter(|id| !id.is_empty()).map(str::to_owned);
    let session_id = match header_session {
        Some(session_id) => session_id,
        None => {
            let Some(session_id) = body_session() else {
                return (refused(StatusCode::BAD_REQUEST, MISSING_SESSION, None), None);
            };
            tracing::Span::current().record("session_id", session_id.as_str());
            session_id
        }
    };
    drop(payload);

    let ctx = headers::context(
        headers,
        session_id,
        request_id,
        state.tasks.clone(),
        state.workload_identity_contexts.clone(),
    );
    let result = context::scope(ctx.clone(), state.handler.call(body, ctx.clone())).await;
    let response = match result {
        Ok(response) => {
            // Several Accept fields mean the same as one field with a comma-separated list.
            let accept: Vec<&str> = headers.get_all(ACCEPT).iter().filter_map(|value| value.to_str().ok()).collect();
            // The conversion can drop the handler's stream, whose destructors may read the context.
            context::sync_scope(ctx.clone(), || response.into_http(Some(&accept.join(",")), state.stream_heartbeat))
        }
        Err(HandlerError::Decode(error)) => {
            tracing::warn!(
                error = "Invalid request body format",
                details = decode_reason(&error),
                "invocation request refused"
            );
            error_response(StatusCode::BAD_REQUEST, "Invalid request body format", Some(error.to_string()))
        }
        Err(HandlerError::Failed(error)) => {
            // AgentCore Runtime does not relay this reply to the caller, who is sent
            // to the logs instead. The reason must therefore be in the logs.
            tracing::error!(error, "invocation handler returned an error");
            error_response(StatusCode::INTERNAL_SERVER_ERROR, &error, None)
        }
        Err(HandlerError::Panicked) => {
            tracing::error!("the invocation handler panicked");
            error_response(StatusCode::INTERNAL_SERVER_ERROR, "Internal error", None)
        }
    };
    (response, Some(ctx))
}
