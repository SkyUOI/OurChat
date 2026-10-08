//! `GET/POST /_matrix/client/v3/login` — password login for OurChat accounts.
//!
//! The wire types are hand-rolled (spec-conformant) JSON structs because ruma
//! endpoint types implement its own `IncomingRequest`/`OutgoingResponse`
//! traits rather than serde; a full ruma request/response wrapper is planned
//! with the room endpoints, where the type coverage pays for it.

use axum::{Json, extract::State, routing};
use base::constants::OCID;
use ruma::{OwnedDeviceId, OwnedUserId, UserId};
use serde::{Deserialize, Serialize};

use crate::db::matrix as matrix_db;
use crate::helper;
use crate::matrix::auth::MatrixState;
use crate::matrix::defines::{self, MatrixUserId};
use crate::matrix::error::MatrixError;
use crate::process::auth::{
    check_account_locked, clear_failed_login, increment_failed_login, verify_password_hash,
};

#[derive(Debug, Serialize)]
pub struct LoginTypesResponse {
    flows: Vec<LoginFlow>,
}

#[derive(Debug, Serialize)]
struct LoginFlow {
    #[serde(rename = "type")]
    login_type: &'static str,
}

pub async fn login_types() -> Json<LoginTypesResponse> {
    Json(LoginTypesResponse {
        flows: vec![LoginFlow {
            login_type: "m.login.password",
        }],
    })
}

#[derive(Debug, Deserialize)]
pub struct LoginRequest {
    #[serde(rename = "type")]
    login_type: Option<String>,
    identifier: Option<Identifier>,
    password: Option<String>,
    /// Legacy field used by old clients instead of `identifier`.
    user: Option<String>,
    device_id: Option<String>,
    initial_device_display_name: Option<String>,
}

#[derive(Debug, Deserialize)]
struct Identifier {
    #[serde(rename = "type")]
    kind: Option<String>,
    user: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct LoginResponse {
    user_id: String,
    access_token: String,
    device_id: String,
}

pub async fn login(
    State((pool, shared)): State<MatrixState>,
    Json(request): Json<LoginRequest>,
) -> Result<Json<LoginResponse>, MatrixError> {
    if request.login_type.as_deref() != Some("m.login.password") {
        return Err(MatrixError::forbidden("Unsupported login type"));
    }
    let user_field = match request.identifier.as_ref() {
        Some(id) if id.kind.as_deref() != Some("m.id.user") => {
            return Err(MatrixError::forbidden("Unsupported user identifier"));
        }
        Some(id) => id
            .user
            .clone()
            .ok_or_else(|| MatrixError::forbidden("Missing user field in identifier"))?,
        None => request
            .user
            .clone()
            .ok_or_else(|| MatrixError::forbidden("Missing user identifier"))?,
    };
    let Some(password) = request.password else {
        return Err(MatrixError::forbidden("Missing password"));
    };

    let domain = shared.cfg().http_cfg.domain().to_owned();
    let ocid = defines::ocid_from_login_user(&user_field, &domain)
        .ok_or_else(|| MatrixError::forbidden("Invalid user identifier"))?;

    let (require_email_verification, max_attempts, lock_seconds) = {
        let cfg = shared.cfg();
        (
            cfg.main_cfg.require_email_verification,
            cfg.main_cfg.lock_account_after_failed_logins,
            cfg.main_cfg.lock_account_duration.as_secs(),
        )
    };

    let user = match matrix_db::get_user_by_ocid(&pool.db_pool, &ocid).await {
        Ok(Some(user)) => Some(user),
        Ok(None) => matrix_db::get_user_by_ocid_ignoring_case(&pool.db_pool, &ocid)
            .await
            .map_err(db_error)?,
        Err(e) => return Err(db_error(e)),
    }
    .ok_or_else(|| MatrixError::forbidden("Invalid username or password"))?;

    if require_email_verification && !user.email_verified {
        return Err(MatrixError::forbidden("Email not verified"));
    }
    let Some(passwd) = user.passwd.clone() else {
        return Err(MatrixError::forbidden("This account has no password"));
    };

    let mut redis_conn = pool.redis();
    check_account_locked(user.id.into(), &mut redis_conn, max_attempts)
        .await
        .map_err(|_| MatrixError::limit_exceeded("Account locked", Some(lock_seconds * 1000)))?;

    let verified =
        helper::spawn_blocking_with_tracing(move || verify_password_hash(&password, &passwd))
            .await
            .map_err(|e| {
                tracing::error!("password verify task failed: {e:?}");
                MatrixError::unknown("Password verification failed")
            })
            .is_ok_and(|r| r.is_ok());

    if !verified {
        if let Err(e) = increment_failed_login(user.id.into(), &mut redis_conn, lock_seconds).await
        {
            tracing::error!("failed to record failed login: {e:?}");
        }
        return Err(MatrixError::forbidden("Invalid username or password"));
    }
    if let Err(e) = clear_failed_login(user.id.into(), &mut redis_conn).await {
        tracing::error!("failed to clear failed-login counter: {e:?}");
    }

    let device_id: OwnedDeviceId = match request.device_id.as_deref() {
        Some(id) if !id.is_empty() => OwnedDeviceId::from(id),
        _ => generate_device_id(),
    };
    matrix_db::upsert_device(
        &pool.db_pool,
        user.id,
        device_id.as_str(),
        request.initial_device_display_name.as_deref(),
    )
    .await
    .map_err(db_error)?;

    let access_token = helper::generate_random_string(48);
    if let Err(e) = matrix_db::insert_access_token(
        &pool.db_pool,
        &matrix_db::hash_token(&access_token),
        user.id,
        device_id.as_str(),
    )
    .await
    {
        // Best effort: don't leave an orphan device behind.
        if let Err(cleanup) =
            matrix_db::delete_device_with_tokens(&pool.db_pool, user.id, device_id.as_str()).await
        {
            tracing::warn!("failed to clean up orphan device: {cleanup:?}");
        }
        return Err(db_error(e));
    }

    let user_id: OwnedUserId = UserId::parse(MatrixUserId::from_ocid(&OCID(user.ocid), &domain).0)
        .map_err(|e| {
            tracing::error!("failed to build MXID for user {}: {e}", user.id);
            MatrixError::unknown("Invalid user identifier")
        })?;

    Ok(Json(LoginResponse {
        user_id: user_id.to_string(),
        access_token,
        device_id: device_id.to_string(),
    }))
}

fn generate_device_id() -> OwnedDeviceId {
    // Convention (matching Synapse/Element) is uppercase alphanumeric IDs.
    OwnedDeviceId::from(helper::generate_random_string(13).to_uppercase().as_str())
}

fn db_error(e: sea_orm::DbErr) -> MatrixError {
    tracing::error!("matrix login db error: {e:?}");
    MatrixError::unknown("Database error")
}

pub fn configure_route() -> axum::Router<MatrixState> {
    axum::Router::new().route("/login", routing::get(login_types).post(login))
}
