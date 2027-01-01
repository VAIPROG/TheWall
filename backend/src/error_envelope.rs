//! Structured error envelope (v6.1.3, Part B).
//!
//! Handlers across the codebase return `Result<T, (StatusCode, String)>`; axum
//! renders the `String` as a `text/plain` body. This outermost middleware
//! rewrites those plain-text error responses into a stable JSON shape:
//!
//! ```json
//! { "error": { "code": "not_found", "message": "template not found",
//!              "traceId": "b1f0…" } }
//! ```
//!
//! V3 also normalizes empty errors and masks JSON server errors. Existing
//! JSON client errors keep their fields. V1/V2 JSON remains unchanged.

use axum::{
    body::Body,
    extract::Request,
    http::{HeaderValue, StatusCode, header},
    middleware::Next,
    response::{IntoResponse, Response},
};
use serde_json::json;

/// Cap on how much of an error body we buffer before rewriting. Error strings
/// are tiny. Use a safe fallback on overflow or a broken stream.
const MAX_ERROR_BODY: usize = 64 * 1024;

/// Stable, machine-readable code for a status. Clients switch on these, so do
/// not rename existing entries.
fn error_code(status: StatusCode) -> &'static str {
    match status {
        StatusCode::BAD_REQUEST => "bad_request",
        StatusCode::UNAUTHORIZED => "unauthorized",
        StatusCode::FORBIDDEN => "forbidden",
        StatusCode::NOT_FOUND => "not_found",
        StatusCode::METHOD_NOT_ALLOWED => "method_not_allowed",
        StatusCode::CONFLICT => "conflict",
        StatusCode::GONE => "gone",
        StatusCode::PAYLOAD_TOO_LARGE => "payload_too_large",
        StatusCode::UNPROCESSABLE_ENTITY => "unprocessable",
        StatusCode::TOO_MANY_REQUESTS => "rate_limited",
        StatusCode::NOT_IMPLEMENTED => "not_implemented",
        StatusCode::SERVICE_UNAVAILABLE => "unavailable",
        StatusCode::INTERNAL_SERVER_ERROR => "internal",
        s if s.is_server_error() => "server_error",
        s if s.is_client_error() => "client_error",
        _ => "error",
    }
}

/// Derive `(client_message, trace_id)` from a raw error body.
///
/// If the body is a masked 500 (`… (ref: <uuid>)`), the embedded id is reused
/// and the ref suffix stripped from the message. Otherwise a fresh id is
/// minted; for 5xx the raw text is suppressed (`internal error`) so internal
/// detail never leaks, while 4xx keep their human-readable message.
fn message_and_trace(text: &str, status: StatusCode) -> (String, String) {
    if status == StatusCode::INTERNAL_SERVER_ERROR {
        if let Some(id) = text
            .strip_prefix("internal error (ref: ")
            .and_then(|s| s.strip_suffix(')'))
            .and_then(|s| uuid::Uuid::parse_str(s).ok())
        {
            return ("internal error".into(), id.to_string());
        }
    }

    let id = uuid::Uuid::new_v4().to_string();
    if status.is_server_error() {
        // A 5xx that did not go through `or_500` (e.g. a hand-written
        // `(500, String)`). Log it here so the detail isn't lost, but never
        // return it to the client.
        tracing::error!(trace_id = %id, error = %text, "unmasked server error");
        ("internal error".to_string(), id)
    } else {
        (text.to_string(), id)
    }
}

pub async fn error_envelope_middleware(request: Request, next: Next) -> Response {
    let path = request.uri().path();
    let v3 = path == "/api/v3" || path.starts_with("/api/v3/");
    let response = next.run(request).await;
    normalize(response, v3).await
}

pub async fn missing_route(uri: axum::http::Uri) -> Response {
    let v3 = uri.path() == "/api/v3" || uri.path().starts_with("/api/v3/");
    normalize(StatusCode::NOT_FOUND.into_response(), v3).await
}

async fn normalize(response: Response, v3: bool) -> Response {
    let status = response.status();
    if !status.is_client_error() && !status.is_server_error() {
        return response;
    }
    let mime = response
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .split(';')
        .next()
        .unwrap_or("")
        .trim();
    let json_body = mime.eq_ignore_ascii_case("application/json");
    if !mime.eq_ignore_ascii_case("text/plain")
        && !(v3 && (mime.is_empty() || json_body || status.is_server_error()))
    {
        return response;
    }

    let (mut parts, body) = response.into_parts();
    let bytes = axum::body::to_bytes(body, MAX_ERROR_BODY)
        .await
        .unwrap_or_default();
    let raw = String::from_utf8_lossy(&bytes);
    let fallback = status.canonical_reason().unwrap_or("request failed");
    let text = if raw.trim().is_empty() {
        fallback
    } else {
        raw.as_ref()
    };
    let (message, trace_id) = message_and_trace(text, status);
    let code = error_code(status);
    let mut envelope = json!({"error":{"code":code,"message":message,"traceId":trace_id}});
    if json_body && status.is_client_error() {
        if let Ok(serde_json::Value::Object(mut obj)) = serde_json::from_slice(&bytes) {
            if let Some(serde_json::Value::Object(error)) = obj.get_mut("error") {
                error.entry("code").or_insert(json!(code));
                error.entry("message").or_insert(json!(fallback));
                error.insert("traceId".into(), json!(trace_id));
            } else {
                // Existing callers compare error directly with a string, e.g.
                // MERGE_SITE_CONFLICT. Keep it and any endpoint-specific data.
                let legacy = obj
                    .get("error")
                    .and_then(|v| v.as_str())
                    .unwrap_or(code)
                    .to_owned();
                let symbolic = !legacy.is_empty()
                    && legacy
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'_');
                obj.entry("code")
                    .or_insert(json!(if symbolic { legacy.as_str() } else { code }));
                obj.entry("message").or_insert(json!(legacy));
                obj.insert("traceId".into(), json!(trace_id));
            }
            envelope = serde_json::Value::Object(obj);
        } else {
            envelope["error"]["message"] = json!(fallback);
        }
    }
    tracing::debug!(%trace_id, %status, "HTTP request failed");
    let new_body = envelope.to_string();
    parts.headers.remove(header::CONTENT_ENCODING);
    parts.headers.remove(header::ETAG);
    parts.headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );

    // Preserve any headers already set (Deprecation/Sunset from the legacy
    // middleware, etc.); just swap the body representation and add the trace id.
    parts.headers.remove(header::CONTENT_LENGTH);
    parts.headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    if let Ok(hv) = HeaderValue::from_str(&trace_id) {
        parts.headers.insert("x-trace-id", hv);
    }

    Response::from_parts(parts, Body::from(new_body))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn code_maps_common_statuses() {
        assert_eq!(error_code(StatusCode::NOT_FOUND), "not_found");
        assert_eq!(error_code(StatusCode::FORBIDDEN), "forbidden");
        assert_eq!(error_code(StatusCode::INTERNAL_SERVER_ERROR), "internal");
        assert_eq!(error_code(StatusCode::IM_A_TEAPOT), "client_error");
    }

    #[test]
    fn reuses_masked_500_trace_id() {
        let (msg, id) = message_and_trace(
            "internal error (ref: 123e4567-e89b-12d3-a456-426614174000)",
            StatusCode::INTERNAL_SERVER_ERROR,
        );
        assert_eq!(msg, "internal error");
        assert_eq!(id, "123e4567-e89b-12d3-a456-426614174000");
    }

    #[test]
    fn client_error_keeps_message_gets_fresh_id() {
        let (msg, id) = message_and_trace("template not found", StatusCode::NOT_FOUND);
        assert_eq!(msg, "template not found");
        assert!(!id.is_empty());
    }

    #[test]
    fn server_error_without_ref_is_suppressed() {
        let (msg, _id) = message_and_trace(
            "connection refused to db",
            StatusCode::INTERNAL_SERVER_ERROR,
        );
        assert_eq!(msg, "internal error");
    }

    #[tokio::test]
    async fn v3_masks_json_and_preserves_retry_headers() {
        let mut r = (
            StatusCode::SERVICE_UNAVAILABLE,
            axum::Json(json!({"error":"db detail (ref: fake)"})),
        )
            .into_response();
        r.headers_mut()
            .insert(header::RETRY_AFTER, HeaderValue::from_static("30"));
        let r = normalize(r, true).await;
        assert_eq!(r.headers()[header::RETRY_AFTER], "30");
        let trace = r.headers()["x-trace-id"].clone();
        let body = axum::body::to_bytes(r.into_body(), 2048).await.unwrap();
        let data: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(data["error"]["message"], "internal error");
        assert_eq!(data["error"]["traceId"], trace.to_str().unwrap());
        assert_eq!(data["error"]["code"], "unavailable");
    }

    #[tokio::test]
    async fn v3_keeps_legacy_client_fields_and_masks_oversize() {
        let r = (
            StatusCode::CONFLICT,
            axum::Json(json!({"error":"MERGE_SITE_CONFLICT","conflicting_sources":["site"]})),
        )
            .into_response();
        let r = normalize(r, true).await;
        let data: serde_json::Value =
            serde_json::from_slice(&axum::body::to_bytes(r.into_body(), 2048).await.unwrap())
                .unwrap();
        assert_eq!(data["code"], "MERGE_SITE_CONFLICT");
        assert_eq!(data["error"], data["code"]);
        assert_eq!(data["conflicting_sources"][0], "site");
        let r = normalize(
            (StatusCode::BAD_REQUEST, "a".repeat(MAX_ERROR_BODY + 1)).into_response(),
            true,
        )
        .await;
        assert!(r.headers().contains_key("x-trace-id"));
        let body = axum::body::to_bytes(r.into_body(), 2048).await.unwrap();
        assert!(body.len() < 512);
    }

    #[test]
    fn arbitrary_ref_does_not_override_trace_or_expose_server_details() {
        let (msg, id) = message_and_trace("secret (ref: fake)", StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(msg, "internal error");
        assert!(uuid::Uuid::parse_str(&id).is_ok());
    }
}
