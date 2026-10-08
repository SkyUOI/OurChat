//! Bridge between ruma's endpoint types and axum.
//!
//! ruma request/response types implement `IncomingRequest` /
//! `OutgoingResponse` instead of serde, so these wrappers convert between
//! them and axum's extractor/response model (the same approach Conduit
//! takes). Path parameters come from the router's matched route, in URI
//! order, which matches the order of placeholders in ruma's path templates.

use axum::extract::{FromRequest, FromRequestParts, Request};
use axum::response::{IntoResponse, Response};
use ruma::api::{IncomingRequest, IncomingRequestExt, OutgoingResponse, OutgoingResponseExt};

use crate::matrix::error::MatrixError;

/// Maximum accepted request body (matches typical homeserver limits).
const MAX_BODY_BYTES: usize = 4 * 1024 * 1024;

/// An axum extractor yielding a parsed ruma request body.
pub struct Ruma<T: IncomingRequest> {
    pub body: T,
}

impl<S, T> FromRequest<S> for Ruma<T>
where
    T: IncomingRequest,
    S: Send + Sync,
{
    type Rejection = MatrixError;

    async fn from_request(req: Request, _state: &S) -> Result<Self, Self::Rejection> {
        let (mut parts, body) = req.into_parts();

        // Path parameters of the matched route, in path order.
        let path_args: Vec<String> =
            match axum::extract::RawPathParams::from_request_parts(&mut parts, &()).await {
                Ok(params) => params.iter().map(|(_, v)| v.to_owned()).collect(),
                Err(e @ axum::extract::rejection::RawPathParamsRejection::MissingPathParams(_)) => {
                    // Routes without placeholders simply have no arguments.
                    let _ = e;
                    vec![]
                }
                Err(_) => return Err(MatrixError::unknown("Invalid path parameters")),
            };
        let path_refs: Vec<&str> = path_args.iter().map(String::as_str).collect();

        let bytes = axum::body::to_bytes(body, MAX_BODY_BYTES)
            .await
            .map_err(|_| MatrixError::too_large("Request body too large"))?;

        let mut builder = http::Request::builder()
            .method(parts.method.clone())
            .uri(parts.uri.clone())
            .version(parts.version);
        for (name, value) in parts.headers.iter() {
            builder = builder.header(name, value);
        }
        // ruma wants the body as &[u8]; `bytes` outlives the parsed request.
        let http_req = builder
            .body(bytes.as_ref())
            .map_err(|e| MatrixError::unknown(format!("invalid request: {e}")))?;

        let body = T::try_from_http_request(http_req, &path_refs)
            .map_err(|e| MatrixError::not_json(format!("Failed to parse request: {e}")))?;
        Ok(Self { body })
    }
}

/// An axum response wrapper around a ruma response.
pub struct RumaResponse<T: OutgoingResponse>(pub T);

impl<T: OutgoingResponse> IntoResponse for RumaResponse<T> {
    fn into_response(self) -> Response {
        match self.0.try_into_http_response::<Vec<u8>>() {
            Ok(resp) => {
                let (parts, body) = resp.into_parts();
                Response::from_parts(parts, axum::body::Body::from(body))
            }
            Err(e) => {
                tracing::error!("failed to convert ruma response: {e:?}");
                MatrixError::unknown("Response conversion failed").into_response()
            }
        }
    }
}
