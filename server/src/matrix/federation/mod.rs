//! Inbound federation: X-Matrix request authentication.

pub mod keys;
pub mod outbound;
pub mod resolve;

use axum::extract::{Request, State};
use axum::http::StatusCode;
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use ruma::OwnedServerName;
use ruma::api::federation::authentication::XMatrix;

use crate::matrix::auth::MatrixState;
use crate::matrix::error::MatrixError;

/// The origin of a federation request, parsed from the (already verified)
/// X-Matrix Authorization header.
#[derive(Clone)]
pub struct FederationOrigin(pub OwnedServerName);

impl axum::extract::FromRequestParts<MatrixState> for FederationOrigin {
    type Rejection = MatrixError;

    async fn from_request_parts(
        parts: &mut axum::http::request::Parts,
        _state: &MatrixState,
    ) -> Result<Self, Self::Rejection> {
        let xmatrix = XMatrix::extract_from_http_headers(&parts.headers)
            .map_err(|e| MatrixError::unknown(format!("missing X-Matrix header: {e:?}")))?;
        Ok(Self(xmatrix.origin))
    }
}

const MAX_FEDERATION_BODY: usize = 16 * 1024 * 1024;

/// Axum middleware guarding `/_matrix/federation/*`: verifies the X-Matrix
/// Authorization header (origin keys fetched and cached on demand) and that
/// the request was addressed to this server.
pub async fn middleware(
    State((pool, shared)): State<MatrixState>,
    request: Request,
    next: Next,
) -> Response {
    // Applied inside the /_matrix router (paths here have the /_matrix
    // prefix stripped); only the federation subtree needs authentication.
    let path = request.uri().path();
    if !(path.starts_with("/federation") || path.starts_with("/_matrix/federation")) {
        return next.run(request).await;
    }
    match verify(&pool.db_pool, &shared, request).await {
        Ok(request) => next.run(request).await,
        Err(response) => *response,
    }
}

async fn verify(
    db: &sea_orm::DatabaseConnection,
    shared: &std::sync::Arc<crate::SharedData>,
    request: Request,
) -> Result<Request, Box<Response>> {
    let our_name = {
        let domain = shared.cfg().http_cfg.domain();
        ruma::ServerName::parse(domain).map_err(|e| {
            MatrixError::unknown(format!("invalid server name: {e}")).into_response()
        })?
    };

    let xmatrix = XMatrix::extract_from_http_headers(request.headers()).map_err(|e| {
        Box::new(unauthorized(format!(
            "Missing or invalid X-Matrix authorization: {e:?}"
        )))
    })?;
    // Per spec, a missing destination is accepted for compatibility with
    // older servers; a mismatching one must be rejected.
    if xmatrix
        .destination
        .as_deref()
        .is_some_and(|destination| destination != &*our_name)
    {
        return Err(Box::new(unauthorized(
            "X-Matrix destination is not this server".to_owned(),
        )));
    }

    let key_map = crate::matrix::federation::keys::remote_public_key_map(db, &xmatrix.origin)
        .await
        .map_err(|_| {
            Box::new(unauthorized(
                "Could not fetch origin server keys".to_owned(),
            ))
        })?;

    // verify_http_request needs an http::Request over the body; consume the
    // body once and rebuild the axum request from the same bytes afterwards.
    // This middleware runs inside the /_matrix nest, so the request URI has
    // the /_matrix prefix stripped — X-Matrix signatures cover the FULL
    // request target, so put the prefix back for verification.
    let (parts, body) = request.into_parts();
    let bytes = axum::body::to_bytes(body, MAX_FEDERATION_BODY)
        .await
        .map_err(|_| Box::new(unauthorized("Could not read request body".to_owned())))?;

    let full_uri = if parts.uri.path().starts_with("/_matrix") {
        parts.uri.clone()
    } else {
        http::Uri::builder()
            .path_and_query(format!("/_matrix{}", parts.uri))
            .build()
            .map_err(|e| MatrixError::unknown(format!("invalid uri: {e}")).into_response())?
    };

    let mut builder = http::Request::builder()
        .method(parts.method.clone())
        .uri(full_uri)
        .version(parts.version);
    for (name, value) in parts.headers.iter() {
        builder = builder.header(name, value);
    }
    let http_request = builder.body(bytes.as_ref()).map_err(|e| {
        Box::new(MatrixError::unknown(format!("invalid request: {e}")).into_response())
    })?;

    xmatrix
        .verify_http_request(&http_request, &our_name, &key_map)
        .map_err(|e| {
            Box::new(unauthorized(format!(
                "X-Matrix signature verification failed: {e:?}"
            )))
        })?;

    Ok(Request::from_parts(parts, axum::body::Body::from(bytes)))
}

fn unauthorized(message: String) -> Response {
    (
        StatusCode::UNAUTHORIZED,
        axum::Json(serde_json::json!({
            "errcode": "M_UNAUTHORIZED",
            "error": message,
        })),
    )
        .into_response()
}
