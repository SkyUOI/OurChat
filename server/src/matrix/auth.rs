//! Bearer-token authentication for the Matrix client-server API.

use std::sync::Arc;

use axum::extract::FromRequestParts;
use axum::http::request::Parts;
use base::constants::{ID, OCID};
use base::database::DbPool;
use migration::predefined::AccountStatus;
use ruma::{OwnedDeviceId, OwnedUserId, UserId};

use crate::SharedData;
use crate::db::{matrix as matrix_db, user::get_account_info_db};
use crate::matrix::defines::MatrixUserId;
use crate::matrix::error::MatrixError;

/// Router state shared by all Matrix handlers, mirroring the `/v1` REST
/// routes' `(DbPool, Arc<SharedData>)` tuple.
pub type MatrixState = (DbPool, Arc<SharedData>);

/// An authenticated Matrix request: the resolved user, device and MXID.
pub struct MatrixAuth {
    pub user_id: i64,
    pub device_id: OwnedDeviceId,
    pub mxid: OwnedUserId,
}

impl FromRequestParts<MatrixState> for MatrixAuth {
    type Rejection = MatrixError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &MatrixState,
    ) -> Result<Self, Self::Rejection> {
        let (pool, shared) = state;
        let header = parts
            .headers
            .get(axum::http::header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .ok_or_else(|| MatrixError::missing_token("Missing access token"))?;
        let token = header
            .strip_prefix("Bearer ")
            .filter(|t| !t.is_empty())
            .ok_or_else(|| MatrixError::missing_token("Invalid Authorization header"))?;

        let row = matrix_db::find_valid_token(&pool.db_pool, &matrix_db::hash_token(token))
            .await
            .map_err(|e| {
                tracing::error!("matrix token lookup failed: {e:?}");
                MatrixError::unknown("Database error")
            })?
            .ok_or_else(|| MatrixError::unknown_token("Unrecognised access token"))?;
        let (user_id, device_id) = row;

        let account = get_account_info_db(ID(user_id as u64), &pool.db_pool)
            .await
            .map_err(|e| {
                tracing::error!("matrix account lookup failed: {e:?}");
                MatrixError::unknown("Database error")
            })?
            .ok_or_else(|| MatrixError::unknown_token("Unrecognised access token"))?;

        if account.account_status == AccountStatus::Deleted as i32 {
            return Err(MatrixError::user_deactivated(
                "This account has been deleted",
            ));
        }
        if server_banned(pool, user_id).await {
            return Err(MatrixError::forbidden(
                "The user has been banned from this server",
            ));
        }

        let domain = shared.cfg().http_cfg.domain().to_owned();
        let mxid = UserId::parse(MatrixUserId::from_ocid(&OCID(account.ocid), &domain).0).map_err(
            |e| {
                tracing::error!("failed to build MXID for user {user_id}: {e}");
                MatrixError::unknown("Invalid user identifier")
            },
        )?;

        Ok(Self {
            user_id,
            // Device IDs are opaque and always valid, so this cannot fail.
            device_id: OwnedDeviceId::from(device_id.as_str()),
            mxid,
        })
    }
}

/// Server-wide-ban enforcement via the Redis key written by `BanUser`,
/// mirroring `RpcServer::check_account_status`.
async fn server_banned(pool: &DbPool, user_id: i64) -> bool {
    use redis::AsyncCommands;
    let ban_key = crate::db::redis_mappings::map_server_ban_to_redis(ID(user_id as u64));
    let mut conn = pool.redis();
    conn.exists(&ban_key).await.unwrap_or_else(|e| {
        // Fail open like the gRPC path does; see RpcServer::check_account_status.
        tracing::warn!("failed to query server_ban for user {user_id}: {e:?}");
        false
    })
}
