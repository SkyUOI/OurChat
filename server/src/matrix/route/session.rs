//! `GET /_matrix/client/v3/whoami` and `POST /_matrix/client/v3/logout`.

use axum::{Json, extract::State, routing};
use serde::Serialize;

use crate::db::matrix as matrix_db;
use crate::matrix::auth::{MatrixAuth, MatrixState};
use crate::matrix::error::MatrixError;

#[derive(Debug, Serialize)]
pub struct WhoamiResponse {
    user_id: String,
    device_id: String,
    is_guest: bool,
}

pub async fn whoami(auth: MatrixAuth) -> Json<WhoamiResponse> {
    Json(WhoamiResponse {
        user_id: auth.mxid.to_string(),
        device_id: auth.device_id.to_string(),
        is_guest: false,
    })
}

#[derive(Debug, Serialize)]
pub struct LogoutResponse {}

pub async fn logout(
    State((pool, _)): State<MatrixState>,
    auth: MatrixAuth,
) -> Result<Json<LogoutResponse>, MatrixError> {
    matrix_db::delete_device_with_tokens(&pool.db_pool, auth.user_id, auth.device_id.as_str())
        .await
        .map_err(|e| {
            tracing::error!("matrix logout db error: {e:?}");
            MatrixError::unknown("Database error")
        })?;
    Ok(Json(LogoutResponse {}))
}

pub fn configure_route() -> axum::Router<MatrixState> {
    axum::Router::new()
        .route("/whoami", routing::get(whoami))
        .route("/logout", routing::post(logout))
}
