use std::time::Instant;

use axum::{
    Json,
    body::Bytes,
    extract::{State, rejection::BytesRejection},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use serde_json::{Value, json};
use tracing::Instrument;

use super::{AppState, handler::HandlerError};
use crate::RequestContext;

const SESSION_ID_HEADER: &str = "x-amzn-bedrock-agentcore-runtime-session-id";
const REQUEST_ID_HEADER: &str = "x-amzn-bedrock-agentcore-runtime-request-id";
const MISSING_SESSION: &str =
    "Missing sessionId. Provide via x-amzn-bedrock-agentcore-runtime-session-id header or request body.";

pub(crate) fn error_response(status: StatusCode, error: &str, details: Option<String>) -> Response {
    let body = match details {
        Some(details) => json!({ "error": error, "details": details }),
        None => json!({ "error": error }),
    };
    (status, Json(body)).into_response()
}

fn nonempty_header(headers: &HeaderMap, name: &str) -> Option<String> {
    headers.get(name).and_then(|value| value.to_str().ok()).filter(|value| !value.is_empty()).map(str::to_owned)
}

pub(crate) async fn invocations(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Response {
    let started = Instant::now();
    let request_id = nonempty_header(&headers, REQUEST_ID_HEADER).unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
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
    let Some(session_id) = nonempty_header(headers, SESSION_ID_HEADER).or_else(body_session) else {
        return error_response(StatusCode::BAD_REQUEST, MISSING_SESSION, None);
    };
    drop(payload);
    tracing::Span::current().record("session_id", session_id.as_str());

    match state.handler.call(body, RequestContext::new(session_id, request_id)).await {
        Ok(response) => response.into_http(),
        Err(HandlerError::Decode(error)) => {
            error_response(StatusCode::BAD_REQUEST, "Invalid request body format", Some(error.to_string()))
        }
        Err(HandlerError::Failed(error)) => {
            // AgentCore Runtime does not relay this reply to the caller, who is sent
            // to the logs instead. The reason must therefore be in the logs.
            tracing::error!(error = %error, "invocation handler returned an error");
            error_response(StatusCode::INTERNAL_SERVER_ERROR, &error.to_string(), None)
        }
    }
}
