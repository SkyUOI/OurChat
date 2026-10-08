//! E2EE plumbing: `/keys/upload|query|claim` and `sendToDevice`.
//!
//! The server only stores and relays; all cryptography happens on clients.

use std::collections::BTreeMap;

use axum::extract::State;
use ruma::OneTimeKeyAlgorithm;
use ruma::api::client::{
    keys::{claim_keys, get_keys, upload_keys},
    to_device::send_event_to_device,
};
use ruma::to_device::DeviceIdOrAllDevices;
use ruma::{DeviceId, UserId};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, DatabaseConnection, DbErr, EntityTrait, QueryFilter, Set,
};

use entities::matrix_device_keys::Entity as MatrixDeviceKeys;
use entities::matrix_one_time_keys::Entity as MatrixOneTimeKeys;
use entities::matrix_to_device_messages::Entity as MatrixToDeviceMessages;
use entities::{matrix_device_keys, matrix_one_time_keys, matrix_to_device_messages};

use crate::matrix::auth::{MatrixAuth, MatrixState};
use crate::matrix::error::MatrixError;
use crate::matrix::ruma_wrapper::{Ruma, RumaResponse};

fn db_error(e: DbErr) -> MatrixError {
    tracing::error!("matrix e2ee db error: {e:?}");
    MatrixError::unknown("Database error")
}

fn raw_to_json<T>(raw: &ruma::serde::Raw<T>) -> serde_json::Value {
    serde_json::to_value(raw).unwrap_or(serde_json::Value::Null)
}

// ---------------------------------------------------------------------------
// keys/upload
// ---------------------------------------------------------------------------

pub async fn upload_keys(
    State((pool, _)): State<MatrixState>,
    auth: MatrixAuth,
    Ruma { body: request }: Ruma<upload_keys::v3::Request>,
) -> Result<RumaResponse<upload_keys::v3::Response>, MatrixError> {
    if let Some(device_keys) = &request.device_keys {
        // Spec: the device_keys device_id must match the access token's.
        let json = raw_to_json(device_keys);
        if json.get("device_id").and_then(serde_json::Value::as_str)
            != Some(auth.device_id.as_str())
        {
            return Err(MatrixError::new_bad_request(
                "M_UNKNOWN",
                "device_keys device_id does not match the access token",
            ));
        }
        upsert_device_keys(
            &pool.db_pool,
            &auth.mxid,
            auth.device_id.as_str(),
            device_keys,
        )
        .await
        .map_err(db_error)?;
    }

    // Replace any previous fallback of the same id, like Synapse does.
    for (key_id, key) in &request.fallback_keys {
        remove_key(
            &pool.db_pool,
            &auth.mxid,
            auth.device_id.as_str(),
            key_id.as_str(),
        )
        .await
        .map_err(db_error)?;
        insert_key(
            &pool.db_pool,
            &auth.mxid,
            auth.device_id.as_str(),
            key_id.as_str(),
            raw_to_json(key).to_string(),
            true,
        )
        .await
        .map_err(db_error)?;
    }

    for (key_id, key) in &request.one_time_keys {
        insert_key(
            &pool.db_pool,
            &auth.mxid,
            auth.device_id.as_str(),
            key_id.as_str(),
            raw_to_json(key).to_string(),
            false,
        )
        .await
        .map_err(db_error)?;
    }

    let counts = one_time_key_counts(&pool.db_pool, &auth.mxid, auth.device_id.as_str())
        .await
        .map_err(db_error)?;
    Ok(RumaResponse(upload_keys::v3::Response::new(counts)))
}

async fn upsert_device_keys(
    db: &DatabaseConnection,
    mxid: &UserId,
    device_id: &str,
    keys: &ruma::serde::Raw<ruma::encryption::DeviceKeys>,
) -> Result<(), DbErr> {
    let existing = MatrixDeviceKeys::find()
        .filter(matrix_device_keys::Column::UserMxid.eq(mxid.to_string()))
        .filter(matrix_device_keys::Column::DeviceId.eq(device_id))
        .one(db)
        .await?;
    let json = raw_to_json(keys);
    let ts = chrono::Utc::now().timestamp_millis();
    match existing {
        Some(model) => {
            let mut am: matrix_device_keys::ActiveModel = model.into();
            am.keys_json = Set(json);
            am.uploaded_ts = Set(ts);
            am.update(db).await?;
        }
        None => {
            matrix_device_keys::ActiveModel {
                user_mxid: Set(mxid.to_string()),
                device_id: Set(device_id.to_owned()),
                keys_json: Set(json),
                uploaded_ts: Set(ts),
            }
            .insert(db)
            .await?;
        }
    }
    Ok(())
}

async fn insert_key(
    db: &DatabaseConnection,
    mxid: &UserId,
    device_id: &str,
    key_id: &str,
    key_json: String,
    is_fallback: bool,
) -> Result<(), DbErr> {
    matrix_one_time_keys::ActiveModel {
        user_mxid: Set(mxid.to_string()),
        device_id: Set(device_id.to_owned()),
        key_id: Set(key_id.to_owned()),
        key_json: Set(key_json),
        is_fallback: Set(is_fallback),
        created_at: Set(chrono::Utc::now().fixed_offset()),
    }
    .insert(db)
    .await?;
    Ok(())
}

async fn remove_key(
    db: &DatabaseConnection,
    mxid: &UserId,
    device_id: &str,
    key_id: &str,
) -> Result<(), DbErr> {
    MatrixOneTimeKeys::delete_many()
        .filter(matrix_one_time_keys::Column::UserMxid.eq(mxid.to_string()))
        .filter(matrix_one_time_keys::Column::DeviceId.eq(device_id))
        .filter(matrix_one_time_keys::Column::KeyId.eq(key_id))
        .exec(db)
        .await?;
    Ok(())
}

/// Unclaimed one-time key counts per algorithm for one device.
pub async fn one_time_key_counts(
    db: &DatabaseConnection,
    mxid: &UserId,
    device_id: &str,
) -> Result<BTreeMap<OneTimeKeyAlgorithm, ruma::UInt>, DbErr> {
    let rows = MatrixOneTimeKeys::find()
        .filter(matrix_one_time_keys::Column::UserMxid.eq(mxid.to_string()))
        .filter(matrix_one_time_keys::Column::DeviceId.eq(device_id))
        .filter(matrix_one_time_keys::Column::IsFallback.eq(false))
        .all(db)
        .await?;
    let mut counts = BTreeMap::new();
    for row in rows {
        let algorithm = row.key_id.split(':').next().unwrap_or_default().to_owned();
        let entry = counts
            .entry(algorithm)
            .or_insert_with(|| ruma::UInt::from(0u32));
        *entry = entry.saturating_add(ruma::UInt::from(1u32));
    }
    // The map key is the algorithm string; convert to the typed enum.
    Ok(counts
        .into_iter()
        .map(|(alg, count)| {
            let alg: OneTimeKeyAlgorithm = alg.as_str().into();
            (alg, count)
        })
        .collect())
}

// ---------------------------------------------------------------------------
// keys/query
// ---------------------------------------------------------------------------

pub async fn get_keys(
    State((pool, _)): State<MatrixState>,
    _auth: MatrixAuth,
    Ruma { body: request }: Ruma<get_keys::v3::Request>,
) -> Result<RumaResponse<get_keys::v3::Response>, MatrixError> {
    let mut response = get_keys::v3::Response::new();
    for (user, devices) in &request.device_keys {
        let rows = MatrixDeviceKeys::find()
            .filter(matrix_device_keys::Column::UserMxid.eq(user.to_string()))
            .all(&pool.db_pool)
            .await
            .map_err(db_error)?;
        let mut device_keys = BTreeMap::new();
        for row in rows {
            if !devices.is_empty() && !devices.iter().any(|d| d.as_str() == row.device_id) {
                continue;
            }
            if let Ok(raw) = serde_json::from_value::<ruma::serde::Raw<ruma::encryption::DeviceKeys>>(
                row.keys_json,
            ) && let device_id = ruma::OwnedDeviceId::from(row.device_id.as_str())
            {
                device_keys.insert(device_id, raw);
            }
        }
        response.device_keys.insert(user.clone(), device_keys);
    }
    Ok(RumaResponse(response))
}

// ---------------------------------------------------------------------------
// keys/claim
// ---------------------------------------------------------------------------

pub async fn claim_keys(
    State((pool, _)): State<MatrixState>,
    _auth: MatrixAuth,
    Ruma { body: request }: Ruma<claim_keys::v3::Request>,
) -> Result<RumaResponse<claim_keys::v3::Response>, MatrixError> {
    let mut response = claim_keys::v3::Response::new(Default::default());
    for (user, devices) in &request.one_time_keys {
        let mut per_device = BTreeMap::new();
        for (device_id, algorithm) in devices {
            if let Some((key_id, key_json)) =
                claim_one_key(&pool.db_pool, user, device_id, algorithm)
                    .await
                    .map_err(db_error)?
            {
                let raw: ruma::serde::Raw<ruma::encryption::OneTimeKey> =
                    serde_json::from_str(&key_json)
                        .map_err(|e| MatrixError::unknown(format!("stored otk invalid: {e}")))?;
                let mut map = BTreeMap::new();
                if let Ok(id) = ruma::OneTimeKeyId::parse(key_id.as_str()) {
                    map.insert(id, raw);
                }
                per_device.insert(device_id.to_owned(), map);
            }
        }
        if !per_device.is_empty() {
            response.one_time_keys.insert(user.clone(), per_device);
        }
    }
    Ok(RumaResponse(response))
}

/// Atomically take one one-time key (deleting it), falling back to the
/// device's reusable fallback key without deleting it.
async fn claim_one_key(
    db: &DatabaseConnection,
    user: &UserId,
    device_id: &DeviceId,
    algorithm: &OneTimeKeyAlgorithm,
) -> Result<Option<(String, String)>, DbErr> {
    let prefix = format!("{}:", algorithm.as_str());
    let rows = MatrixOneTimeKeys::find()
        .filter(matrix_one_time_keys::Column::UserMxid.eq(user.to_string()))
        .filter(matrix_one_time_keys::Column::DeviceId.eq(device_id.to_string()))
        .filter(matrix_one_time_keys::Column::KeyId.starts_with(&prefix))
        .filter(matrix_one_time_keys::Column::IsFallback.eq(false))
        .one(db)
        .await?;
    if let Some(row) = rows {
        let key_id = row.key_id.clone();
        let key_json = row.key_json.clone();
        let _ = MatrixOneTimeKeys::delete_by_id((row.user_mxid, row.device_id, row.key_id))
            .exec(db)
            .await?;
        return Ok(Some((key_id, key_json)));
    }
    // No OTK left: hand out the fallback key (which stays claimable).
    let fallback = MatrixOneTimeKeys::find()
        .filter(matrix_one_time_keys::Column::UserMxid.eq(user.to_string()))
        .filter(matrix_one_time_keys::Column::DeviceId.eq(device_id.to_string()))
        .filter(matrix_one_time_keys::Column::KeyId.starts_with(&prefix))
        .filter(matrix_one_time_keys::Column::IsFallback.eq(true))
        .one(db)
        .await?;
    Ok(fallback.map(|r| (r.key_id, r.key_json)))
}

// ---------------------------------------------------------------------------
// sendToDevice
// ---------------------------------------------------------------------------

pub async fn send_event_to_device(
    State((pool, _)): State<MatrixState>,
    auth: MatrixAuth,
    Ruma { body: request }: Ruma<send_event_to_device::v3::Request>,
) -> Result<RumaResponse<send_event_to_device::v3::Response>, MatrixError> {
    // Txn replay protection; to-device transactions use a reserved room key.
    const TO_DEVICE_TXN_ROOM: &str = "!to-device";
    if crate::matrix::event::find_txn_event_by_key(
        &pool.db_pool,
        auth.user_id,
        auth.device_id.as_str(),
        TO_DEVICE_TXN_ROOM,
        request.txn_id.as_str(),
    )
    .await
    .map_err(db_error)?
    .is_some()
    {
        return Ok(RumaResponse(send_event_to_device::v3::Response::new()));
    }

    for (user, devices) in &request.messages {
        for (target, content) in devices {
            let content_json = raw_to_json(content);
            match target {
                DeviceIdOrAllDevices::AllDevices => {
                    let device_rows = MatrixDeviceKeys::find()
                        .filter(matrix_device_keys::Column::UserMxid.eq(user.to_string()))
                        .all(&pool.db_pool)
                        .await
                        .map_err(db_error)?;
                    for row in device_rows {
                        enqueue_to_device(
                            &pool.db_pool,
                            user,
                            &row.device_id,
                            request.event_type.to_string().as_str(),
                            &auth.mxid,
                            &content_json,
                        )
                        .await
                        .map_err(db_error)?;
                    }
                }
                DeviceIdOrAllDevices::DeviceId(device_id) => {
                    enqueue_to_device(
                        &pool.db_pool,
                        user,
                        device_id.as_str(),
                        request.event_type.to_string().as_str(),
                        &auth.mxid,
                        &content_json,
                    )
                    .await
                    .map_err(db_error)?;
                }
            }
        }
    }

    crate::matrix::event::save_txn_by_key(
        &pool.db_pool,
        auth.user_id,
        auth.device_id.as_str(),
        TO_DEVICE_TXN_ROOM,
        request.txn_id.as_str(),
        None,
    )
    .await
    .map_err(db_error)?;

    Ok(RumaResponse(send_event_to_device::v3::Response::new()))
}

async fn enqueue_to_device(
    db: &DatabaseConnection,
    user: &UserId,
    device_id: &str,
    event_type: &str,
    sender: &UserId,
    content_json: &serde_json::Value,
) -> Result<(), DbErr> {
    matrix_to_device_messages::ActiveModel {
        user_mxid: Set(user.to_string()),
        device_id: Set(device_id.to_owned()),
        event_type: Set(event_type.to_owned()),
        sender: Set(sender.to_string()),
        content_json: Set(content_json.clone()),
        created_at: Set(chrono::Utc::now().fixed_offset()),
        id: sea_orm::ActiveValue::NotSet,
    }
    .insert(db)
    .await?;
    Ok(())
}

/// Drain queued to-device messages for one device (delivered = deleted).
pub async fn drain_to_device_messages(
    db: &DatabaseConnection,
    mxid: &UserId,
    device_id: &str,
) -> Result<Vec<serde_json::Value>, DbErr> {
    let rows = MatrixToDeviceMessages::find()
        .filter(matrix_to_device_messages::Column::UserMxid.eq(mxid.to_string()))
        .filter(matrix_to_device_messages::Column::DeviceId.eq(device_id))
        .all(db)
        .await?;
    let mut events = vec![];
    let mut ids = vec![];
    for row in rows {
        ids.push(row.id);
        events.push(serde_json::json!({
            "type": row.event_type,
            "sender": row.sender,
            "content": row.content_json,
        }));
    }
    if !ids.is_empty() {
        MatrixToDeviceMessages::delete_many()
            .filter(matrix_to_device_messages::Column::Id.is_in(ids))
            .exec(db)
            .await?;
    }
    Ok(events)
}

pub fn configure_route() -> axum::Router<MatrixState> {
    axum::Router::new()
        .route("/keys/upload", axum::routing::post(upload_keys))
        .route("/keys/query", axum::routing::post(get_keys))
        .route("/keys/claim", axum::routing::post(claim_keys))
        .route(
            "/sendToDevice/{event_type}/{txn_id}",
            axum::routing::put(send_event_to_device),
        )
}
