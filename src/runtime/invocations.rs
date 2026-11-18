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

use super::{AppState, body::ScopedBody, handler::HandlerError, headers};
use crate::context;

const MISSING_SESSION: &str =
    "Missing sessionId. Provide via x-amzn-bedrock-agentcore-runtime-session-id header or request body.";

pub(crate) fn error_response(status: StatusCode, error: &str, details: Option<String>) -> Response {
    let body = match details {
        Some(details) => json!({ "error": error, "details": details }),
        None => json!({ "error": error }),
    };
    (status, Json(body)).into_response()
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

    async move {
        let response = respond(state, &headers, body, request_id).await;
        let status = response.status();
        let seconds = started.elapsed().as_secs_f64();
        if status.is_server_error() {
            tracing::error!(status = status.as_u16(), seconds, "invocation failed");
        } else if status.is_client_error() {
            tracing::warn!(status = status.as_u16(), seconds, "invocation rejected");
        } else {
            tracing::info!(status = status.as_u16(), seconds, "invocation completed");
        }
        response
    }
    .instrument(span)
    .await
}

async fn respond(
    state: AppState,
    headers: &HeaderMap,
    body: Result<Bytes, BytesRejection>,
    request_id: String,
) -> Response {
    // Every field value and every member of a list must be `identity`.
    let unsupported = headers.get_all(CONTENT_ENCODING).iter().any(|value| {
        let codings = value.to_str().unwrap_or("?").split(',').map(str::trim);
        codings.filter(|coding| !coding.is_empty()).any(|coding| !coding.eq_ignore_ascii_case("identity"))
    });
    if unsupported {
        return error_response(StatusCode::UNSUPPORTED_MEDIA_TYPE, "Unsupported Content-Encoding", None);
    }
    let body = match body {
        Ok(body) => body,
        Err(rejection) if rejection.status() == StatusCode::PAYLOAD_TOO_LARGE => {
            return error_response(StatusCode::PAYLOAD_TOO_LARGE, "Request body is too large", None);
        }
        Err(rejection) => {
            return error_response(StatusCode::BAD_REQUEST, "Failed to read request body", Some(rejection.body_text()));
        }
    };
    let payload: Value = match serde_json::from_slice(&body) {
        Ok(payload) => payload,
        Err(error) => return error_response(StatusCode::BAD_REQUEST, "Invalid JSON", Some(error.to_string())),
    };
    let body_session =
        || payload.get("sessionId").and_then(Value::as_str).filter(|id| !id.is_empty()).map(str::to_owned);
    let Some(session_id) = headers::session_id(headers).or_else(body_session) else {
        return error_response(StatusCode::BAD_REQUEST, MISSING_SESSION, None);
    };
    drop(payload);
    tracing::Span::current().record("session_id", session_id.as_str());

    let ctx = headers::context(headers, session_id, request_id);
    match context::scope(ctx.clone(), state.handler.call(body, ctx.clone())).await {
        Ok(response) => {
            // Several Accept fields mean the same as one field with a comma-separated list.
            let accept: Vec<&str> = headers.get_all(ACCEPT).iter().filter_map(|value| value.to_str().ok()).collect();
            // The body can be a stream that is read after this function returns.
            response.into_http(&accept.join(",")).map(|body| ScopedBody::wrap(body, ctx, tracing::Span::current()))
        }
        Err(HandlerError::Decode(error)) => {
            error_response(StatusCode::BAD_REQUEST, "Invalid request body format", Some(error.to_string()))
        }
        Err(HandlerError::Failed(error)) => {
            // AgentCore Runtime does not relay this reply to the caller, who is sent
            // to the logs instead. The reason must therefore be in the logs.
            tracing::error!(error = %error, "invocation handler returned an error");
            error_response(StatusCode::INTERNAL_SERVER_ERROR, &error.to_string(), None)
        }
        Err(HandlerError::Panicked) => {
            tracing::error!("the invocation handler panicked");
            error_response(StatusCode::INTERNAL_SERVER_ERROR, "Internal error", None)
        }
    }
}
