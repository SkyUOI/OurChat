//! Standard Matrix error responses (`{errcode, error}` bodies).
//!
//! Every Matrix endpoint returns errors in the standard format defined by the
//! client-server API specification, so handlers share this one type.

use axum::{Json, http::StatusCode, response::IntoResponse};

pub struct MatrixError {
    status: StatusCode,
    errcode: &'static str,
    error: String,
    /// Extra fields merged into the JSON body (e.g. `soft_logout`,
    /// `retry_after_ms`).
    extra: Option<serde_json::Value>,
}

impl MatrixError {
    fn new(status: StatusCode, errcode: &'static str, error: impl Into<String>) -> Self {
        Self {
            status,
            errcode,
            error: error.into(),
            extra: None,
        }
    }
    /// 400: No access token was provided for the request.
    pub fn missing_token(msg: &str) -> Self {
        Self::new(StatusCode::UNAUTHORIZED, "M_MISSING_TOKEN", msg)
    }

    /// 401: The access token provided is not valid.
    pub fn unknown_token(msg: &str) -> Self {
        let mut e = Self::new(StatusCode::UNAUTHORIZED, "M_UNKNOWN_TOKEN", msg);
        // Spec: M_UNKNOWN_TOKEN responses carry a soft_logout flag; our
        // tokens can always be discarded by the client.
        e.extra = Some(serde_json::json!({ "soft_logout": false }));
        e
    }

    /// 403: Forbidden access, e.g. wrong password or banned user.
    pub fn forbidden(msg: &str) -> Self {
        Self::new(StatusCode::FORBIDDEN, "M_FORBIDDEN", msg)
    }

    /// 403: The user has been deactivated.
    pub fn user_deactivated(msg: &str) -> Self {
        Self::new(StatusCode::FORBIDDEN, "M_USER_DEACTIVATED", msg)
    }

    /// 404: The requested resource is unknown.
    pub fn not_found(msg: &str) -> Self {
        Self::new(StatusCode::NOT_FOUND, "M_NOT_FOUND", msg)
    }

    /// 400: The request body is not valid JSON for the endpoint.
    pub fn not_json(msg: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, "M_NOT_JSON", msg)
    }

    /// 400: The requested room version is not supported.
    pub fn unsupported_room_version(msg: &str) -> Self {
        Self::new(StatusCode::BAD_REQUEST, "M_UNSUPPORTED_ROOM_VERSION", msg)
    }

    /// 409: The resource already exists (e.g. a room alias).
    pub fn conflict(msg: &str) -> Self {
        Self::new(StatusCode::CONFLICT, "M_UNKNOWN", msg)
    }

    /// 400 with a custom errcode.
    pub fn new_bad_request(errcode: &'static str, msg: &str) -> Self {
        Self::new(StatusCode::BAD_REQUEST, errcode, msg)
    }

    /// 413: The request body is too large.
    pub fn too_large(msg: &str) -> Self {
        Self::new(StatusCode::PAYLOAD_TOO_LARGE, "M_TOO_LARGE", msg)
    }

    /// 429: Too many requests (e.g. the account is locked after too many
    /// failed logins). `retry_after_ms` is included when known.
    pub fn limit_exceeded(msg: &str, retry_after_ms: Option<u64>) -> Self {
        let mut e = Self::new(StatusCode::TOO_MANY_REQUESTS, "M_LIMIT_EXCEEDED", msg);
        if let Some(ms) = retry_after_ms {
            e.extra = Some(serde_json::json!({ "retry_after_ms": ms }));
        }
        e
    }

    /// 500: An unknown server error occurred.
    pub fn unknown(msg: impl Into<String>) -> Self {
        Self::new(StatusCode::INTERNAL_SERVER_ERROR, "M_UNKNOWN", msg)
    }
}

impl IntoResponse for MatrixError {
    fn into_response(self) -> axum::response::Response {
        let mut body = serde_json::json!({
            "errcode": self.errcode,
            "error": self.error,
        });
        if let (Some(dst), Some(serde_json::Value::Object(src))) =
            (body.as_object_mut(), self.extra)
        {
            for (k, v) in src {
                dst.insert(k, v);
            }
        }
        (self.status, Json(body)).into_response()
    }
}
