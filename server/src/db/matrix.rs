//! Data access for the Matrix client-server API (devices and access tokens).

use chrono::Utc;
use entities::{matrix_access_tokens, matrix_devices, prelude::*, user};
use sea_orm::{ActiveModelTrait, ColumnTrait, Condition, DbErr, EntityTrait, QueryFilter, Set};
use sha3::{Digest, Sha3_256};

/// SHA-3-256 hex digest of a raw access token; this is what gets stored.
pub fn hash_token(token: &str) -> String {
    let mut hasher = Sha3_256::new();
    hasher.update(token.as_bytes());
    hex::encode(hasher.finalize())
}

pub async fn get_user_by_ocid(
    db: &impl sea_orm::ConnectionTrait,
    ocid: &str,
) -> Result<Option<user::Model>, DbErr> {
    User::find()
        .filter(user::Column::Ocid.eq(ocid))
        .one(db)
        .await
}

/// Case-insensitive OCID lookup, used as a fallback because Matrix clients
/// tend to downcase the localpart typed by the user.
pub async fn get_user_by_ocid_ignoring_case(
    db: &impl sea_orm::ConnectionTrait,
    ocid: &str,
) -> Result<Option<user::Model>, DbErr> {
    use sea_orm::sea_query::{Expr, ExprTrait, Func};
    User::find()
        .filter(Expr::expr(Func::lower(Expr::col(user::Column::Ocid))).eq(ocid.to_lowercase()))
        .one(db)
        .await
}

/// Insert the device or refresh its display name if it already exists.
pub async fn upsert_device(
    db: &impl sea_orm::ConnectionTrait,
    user_id: i64,
    device_id: &str,
    display_name: Option<&str>,
) -> Result<(), DbErr> {
    let existing = MatrixDevices::find_by_id((user_id, device_id.to_owned()))
        .one(db)
        .await?;
    match existing {
        Some(model) => {
            if let Some(name) = display_name {
                let mut am: matrix_devices::ActiveModel = model.into();
                am.display_name = Set(Some(name.to_owned()));
                am.update(db).await?;
            }
        }
        None => {
            matrix_devices::ActiveModel {
                user_id: Set(user_id),
                device_id: Set(device_id.to_owned()),
                display_name: Set(display_name.map(str::to_owned)),
                created_at: Set(Utc::now().fixed_offset()),
                last_seen_ts: Set(None),
                last_seen_ip: Set(None),
            }
            .insert(db)
            .await?;
        }
    }
    Ok(())
}

pub async fn insert_access_token(
    db: &impl sea_orm::ConnectionTrait,
    token_hash: &str,
    user_id: i64,
    device_id: &str,
) -> Result<(), DbErr> {
    matrix_access_tokens::ActiveModel {
        token_hash: Set(token_hash.to_owned()),
        user_id: Set(user_id),
        device_id: Set(device_id.to_owned()),
        created_at: Set(Utc::now().fixed_offset()),
        expires_at: Set(None),
        valid: Set(true),
    }
    .insert(db)
    .await?;
    Ok(())
}

/// Look up a valid (not revoked, not expired) access token, returning
/// `(user_id, device_id)`.
pub async fn find_valid_token(
    db: &impl sea_orm::ConnectionTrait,
    token_hash: &str,
) -> Result<Option<(i64, String)>, DbErr> {
    let row = MatrixAccessTokens::find()
        .filter(matrix_access_tokens::Column::TokenHash.eq(token_hash))
        .filter(matrix_access_tokens::Column::Valid.eq(true))
        .filter(
            Condition::any()
                .add(matrix_access_tokens::Column::ExpiresAt.is_null())
                .add(matrix_access_tokens::Column::ExpiresAt.gt(Utc::now().fixed_offset())),
        )
        .one(db)
        .await?;
    Ok(row.map(|r| (r.user_id, r.device_id)))
}

/// Invalidate every token of a device and remove the device itself, as
/// required by `POST /logout`.
pub async fn delete_device_with_tokens(
    db: &impl sea_orm::ConnectionTrait,
    user_id: i64,
    device_id: &str,
) -> Result<(), DbErr> {
    MatrixAccessTokens::delete_many()
        .filter(matrix_access_tokens::Column::UserId.eq(user_id))
        .filter(matrix_access_tokens::Column::DeviceId.eq(device_id))
        .exec(db)
        .await?;
    MatrixDevices::delete(matrix_devices::ActiveModel {
        user_id: Set(user_id),
        device_id: Set(device_id.to_owned()),
        ..Default::default()
    })
    .exec(db)
    .await?;
    Ok(())
}
