//! Publishing our signing keys and fetching/caching remote servers' keys.

use std::collections::BTreeMap;

use ruma::api::federation::discovery::{ServerSigningKeys, VerifyKey};
use ruma::serde::Base64;
use ruma::signatures::{PublicKeyMap, sign_json, verify_json};
use ruma::{MilliSecondsSinceUnixEpoch, OwnedServerSigningKeyId, ServerName};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, DatabaseConnection, DbErr, EntityTrait, QueryFilter, Set,
};

use entities::matrix_remote_server_keys;
use entities::matrix_remote_server_keys::Entity as MatrixRemoteServerKeys;

use crate::matrix::error::MatrixError;
use crate::matrix::federation::resolve::federation_base_url;
use crate::matrix::keys::MATRIX_SIGNING_KEY;

/// Our key id, always version "0" for now (rotation comes later).
pub const KEY_ID: &str = "ed25519:0";

/// How long our published keys claim to be valid (refresh window).
const VALID_FOR: std::time::Duration = std::time::Duration::from_secs(24 * 60 * 60);

/// The signed `GET /_matrix/key/v2/server` document.
pub fn server_signing_keys(server_name: &ServerName) -> Result<ServerSigningKeys, MatrixError> {
    let mut keys = ServerSigningKeys::new(
        server_name.to_owned(),
        MilliSecondsSinceUnixEpoch::now()
            .checked_add(VALID_FOR)
            .unwrap_or_else(MilliSecondsSinceUnixEpoch::now),
    );
    keys.verify_keys.insert(
        key_id().map_err(|e| MatrixError::unknown(format!("invalid key id: {e}")))?,
        VerifyKey::new(Base64::new(MATRIX_SIGNING_KEY.public_key().to_vec())),
    );

    // Sign the key document with the very key it publishes.
    let mut value: ruma::canonical_json::CanonicalJsonObject = {
        let json = serde_json::to_value(&keys)
            .map_err(|e| MatrixError::unknown(format!("failed to serialize keys: {e}")))?;
        match ruma::canonical_json::CanonicalJsonValue::try_from(json) {
            Ok(ruma::canonical_json::CanonicalJsonValue::Object(o)) => o,
            _ => return Err(MatrixError::unknown("key document not an object")),
        }
    };
    sign_json(server_name.as_str(), &*MATRIX_SIGNING_KEY, &mut value)
        .map_err(|e| MatrixError::unknown(format!("failed to sign key document: {e}")))?;

    let json = serde_json::to_value(&value)
        .map_err(|e| MatrixError::unknown(format!("failed to serialize keys: {e}")))?;
    serde_json::from_value(json)
        .map_err(|e| MatrixError::unknown(format!("signed key document does not parse: {e}")))
}

fn key_id() -> Result<OwnedServerSigningKeyId, ruma::IdParseError> {
    KEY_ID.parse()
}

/// A key map for signature verification of one remote server.
pub async fn remote_public_key_map(
    db: &DatabaseConnection,
    server_name: &ServerName,
) -> Result<PublicKeyMap, MatrixError> {
    let keys = remote_server_signing_keys(db, server_name).await?;
    let mut set = BTreeMap::new();
    for (key_id, verify_key) in &keys.verify_keys {
        set.insert(key_id.to_string(), verify_key.key.clone());
    }
    let mut map = BTreeMap::new();
    map.insert(server_name.to_string(), set);
    Ok(map)
}

/// Fetch (with cache) another server's published signing keys.
pub async fn remote_server_signing_keys(
    db: &DatabaseConnection,
    server_name: &ServerName,
) -> Result<ServerSigningKeys, MatrixError> {
    if let Some(cached) = cached_keys(db, server_name).await.map_err(db_error)? {
        return Ok(cached);
    }
    fetch_and_cache_remote_keys(db, server_name).await
}

/// Cache-only lookup (used by the notary, which must not trigger fetches).
pub async fn cached_keys_only(
    db: &DatabaseConnection,
    server_name: &ServerName,
) -> Result<Option<ServerSigningKeys>, DbErr> {
    cached_keys(db, server_name).await
}

async fn cached_keys(
    db: &DatabaseConnection,
    server_name: &ServerName,
) -> Result<Option<ServerSigningKeys>, DbErr> {
    let rows = MatrixRemoteServerKeys::find()
        .filter(matrix_remote_server_keys::Column::ServerName.eq(server_name.to_string()))
        .all(db)
        .await?;
    if rows.is_empty() {
        return Ok(None);
    }
    // Refresh once any key passes its validity window.
    let now = chrono::Utc::now().timestamp_millis();
    if rows.iter().any(|r| r.valid_until_ts < now) {
        return Ok(None);
    }
    let mut keys = ServerSigningKeys::new(
        server_name.to_owned(),
        // Cache expiry is judged from the DB columns; this field is
        // informational for the reconstructed document.
        MilliSecondsSinceUnixEpoch::now(),
    );
    for row in rows {
        if let (Ok(id), Ok(key)) = (
            row.key_id.parse::<OwnedServerSigningKeyId>(),
            Base64::parse(row.public_key),
        ) {
            keys.verify_keys.insert(id, VerifyKey::new(key));
        }
    }
    Ok(Some(keys))
}

async fn fetch_and_cache_remote_keys(
    db: &DatabaseConnection,
    server_name: &ServerName,
) -> Result<ServerSigningKeys, MatrixError> {
    let base = federation_base_url(server_name).await;
    let response = reqwest::Client::new()
        .get(format!("{base}/_matrix/key/v2/server"))
        .timeout(std::time::Duration::from_secs(10))
        .send()
        .await
        .map_err(|e| {
            tracing::warn!("failed to fetch keys of {server_name}: {e:?}");
            MatrixError::unknown("Failed to fetch server keys")
        })?;
    if !response.status().is_success() {
        return Err(MatrixError::unknown("Failed to fetch server keys"));
    }
    let json: serde_json::Value = response
        .json()
        .await
        .map_err(|e| MatrixError::unknown(format!("invalid server key response: {e}")))?;
    let keys: ServerSigningKeys = serde_json::from_value(json)
        .map_err(|e| MatrixError::unknown(format!("invalid server key response: {e}")))?;

    // Verify the document's self-signature with the keys it publishes.
    let canonical = match ruma::canonical_json::CanonicalJsonValue::try_from(
        serde_json::to_value(&keys)
            .map_err(|e| MatrixError::unknown(format!("serialization error: {e}")))?,
    ) {
        Ok(ruma::canonical_json::CanonicalJsonValue::Object(o)) => o,
        _ => return Err(MatrixError::unknown("key document not an object")),
    };
    let mut set = BTreeMap::new();
    for (key_id, verify_key) in &keys.verify_keys {
        set.insert(key_id.to_string(), verify_key.key.clone());
    }
    let mut map = BTreeMap::new();
    map.insert(server_name.to_string(), set);
    verify_json(&map, &canonical).map_err(|e| {
        tracing::warn!("server keys of {server_name} fail self-verification: {e:?}");
        MatrixError::unknown("Server key verification failed")
    })?;

    // Cache for future verifications.
    for (key_id, verify_key) in &keys.verify_keys {
        matrix_remote_server_keys::ActiveModel {
            server_name: Set(server_name.to_string()),
            key_id: Set(key_id.to_string()),
            public_key: Set(verify_key.key.to_string()),
            valid_until_ts: Set(i64::from(keys.valid_until_ts.get())),
            fetched_at: Set(chrono::Utc::now().fixed_offset()),
        }
        .insert(db)
        .await
        .map_err(db_error)?;
    }

    Ok(keys)
}

fn db_error(e: DbErr) -> MatrixError {
    tracing::error!("matrix federation key db error: {e:?}");
    MatrixError::unknown("Database error")
}
