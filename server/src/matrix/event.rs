//! Matrix event construction and persistence.
//!
//! Locally-created events are built as canonical JSON PDUs with correct
//! `prev_events`/`auth_events` chains, signed with the server's ed25519 key,
//! assigned an event ID via the reference hash (room version 11), and stored
//! in `matrix_events` together with the current-state and membership caches.

use std::collections::BTreeMap;

use entities::{matrix_events, matrix_room_members, matrix_room_state, prelude::*};
use ruma::canonical_json::{CanonicalJsonObject, CanonicalJsonValue};
use ruma::events::{StateEventType, TimelineEventType};
use ruma::signatures::{hash_and_sign_event, reference_hash};
use ruma::{EventId, OwnedEventId, OwnedRoomId, RoomVersionId, ServerName, UserId};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, DatabaseConnection, DbErr, EntityTrait, QueryFilter, Set,
};

use crate::matrix::error::MatrixError;
use crate::matrix::keys::MATRIX_SIGNING_KEY;

/// Everything needed to create events in an existing room.
pub struct RoomContext {
    pub room_id: OwnedRoomId,
    pub room_version: RoomVersionId,
}

/// Build, sign and persist a state event; returns its event ID.
pub async fn create_state_event(
    db: &DatabaseConnection,
    room: &RoomContext,
    sender: &UserId,
    event_type: &StateEventType,
    state_key: &str,
    content: CanonicalJsonObject,
    server_name: &ServerName,
) -> Result<OwnedEventId, MatrixError> {
    create_event_inner(
        db,
        room,
        sender,
        &event_type.to_string().into(),
        Some(state_key.to_owned()),
        content,
        None,
        server_name,
    )
    .await
}

/// Build, sign and persist a message (non-state) event; returns its event ID.
pub async fn create_message_event(
    db: &DatabaseConnection,
    room: &RoomContext,
    sender: &UserId,
    event_type: &TimelineEventType,
    content: CanonicalJsonObject,
    redacts: Option<String>,
    server_name: &ServerName,
) -> Result<OwnedEventId, MatrixError> {
    create_event_inner(
        db,
        room,
        sender,
        event_type,
        None,
        content,
        redacts,
        server_name,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn create_event_inner(
    db: &DatabaseConnection,
    room: &RoomContext,
    sender: &UserId,
    event_type: &TimelineEventType,
    state_key: Option<String>,
    content: CanonicalJsonObject,
    redacts: Option<String>,
    server_name: &ServerName,
) -> Result<OwnedEventId, MatrixError> {
    let rules = room.room_version.rules().ok_or_else(|| {
        MatrixError::unknown(format!("unsupported room version {}", room.room_version))
    })?;

    // Forward extremities: events in the room that are nobody's prev_event.
    let extremities = forward_extremities(db, &room.room_id)
        .await
        .map_err(db_error)?;
    let depth = extremities
        .iter()
        .map(|(_, depth)| *depth)
        .max()
        .map_or(0, |d| d + 1);
    let ts = chrono::Utc::now().timestamp_millis();

    // Auth events: the current state the auth rules of this event refer to.
    let auth_event_ids =
        auth_event_ids_for(db, &room.room_id, event_type, state_key.as_deref(), sender)
            .await
            .map_err(db_error)?;

    let mut pdu: CanonicalJsonObject = BTreeMap::new();
    push_ids(
        &mut pdu,
        "auth_events",
        auth_event_ids.iter().map(String::as_str),
    );
    pdu.insert(
        "content".into(),
        CanonicalJsonValue::Object(content.clone()),
    );
    pdu.insert("depth".into(), int_value(depth));
    pdu.insert("origin_server_ts".into(), int_value(ts));
    push_ids(
        &mut pdu,
        "prev_events",
        extremities.iter().map(|(id, _)| id.as_str()),
    );
    pdu.insert(
        "room_id".into(),
        CanonicalJsonValue::String(room.room_id.to_string()),
    );
    pdu.insert(
        "sender".into(),
        CanonicalJsonValue::String(sender.to_string()),
    );
    if let Some(state_key) = &state_key {
        pdu.insert(
            "state_key".into(),
            CanonicalJsonValue::String(state_key.clone()),
        );
    }
    pdu.insert(
        "type".into(),
        CanonicalJsonValue::String(event_type.to_string()),
    );
    // Room v11+ carries `redacts` in the content instead of at the top level.
    if let Some(redacts) = &redacts
        && !matches!(room.room_version, RoomVersionId::V11 | RoomVersionId::V12)
    {
        pdu.insert(
            "redacts".into(),
            CanonicalJsonValue::String(redacts.clone()),
        );
    }

    // Sign (this also computes and adds the content hash), then derive the
    // event ID from the reference hash.
    hash_and_sign_event(
        server_name.as_str(),
        &*MATRIX_SIGNING_KEY,
        &mut pdu,
        &rules.redaction,
    )
    .map_err(|e| MatrixError::unknown(format!("failed to sign event: {e}")))?;
    let event_id_str = format!(
        "${}",
        reference_hash(&pdu, &rules)
            .map_err(|e| MatrixError::unknown(format!("failed to hash event: {e}")))?
    );
    let event_id = EventId::parse(&event_id_str)
        .map_err(|e| MatrixError::unknown(format!("invalid event id: {e}")))?;

    matrix_events::ActiveModel {
        stream_ordering: sea_orm::ActiveValue::NotSet,
        event_id: Set(event_id.to_string()),
        room_id: Set(room.room_id.to_string()),
        sender: Set(sender.to_string()),
        event_type: Set(event_type.to_string()),
        state_key: Set(state_key.clone()),
        content: Set(canonical_to_json(&content)),
        event_json: Set(canonical_to_json(&pdu)),
        origin_server_ts: Set(ts),
        depth: Set(depth),
        prev_events: Set(ids_to_json(extremities.iter().map(|(id, _)| id.as_str()))),
        auth_events: Set(ids_to_json(auth_event_ids.iter().map(String::as_str))),
        redacts: Set(redacts),
        soft_failed: Set(false),
        rejected: Set(false),
    }
    .insert(db)
    .await
    .map_err(|e| {
        tracing::error!("failed to persist matrix event: {e:?}");
        MatrixError::unknown("Database error")
    })?;

    // Maintain the state and membership caches.
    if let Some(state_key) = &state_key {
        upsert_room_state(
            db,
            &room.room_id,
            &event_type.to_string(),
            state_key,
            &event_id,
        )
        .await
        .map_err(db_error)?;
        if *event_type == TimelineEventType::RoomMember {
            let membership = content
                .get("membership")
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_owned();
            upsert_room_member(db, &room.room_id, state_key, &membership, &event_id)
                .await
                .map_err(db_error)?;
        }
    }

    tracing::debug!(event_id = %event_id, room_id = %room.room_id, r#type = %event_type, "created matrix event");
    Ok(event_id)
}

/// Events in the room that no other event references as a prev_event.
async fn forward_extremities(
    db: &DatabaseConnection,
    room_id: &ruma::RoomId,
) -> Result<Vec<(OwnedEventId, i64)>, DbErr> {
    let rows = MatrixEvents::find()
        .filter(matrix_events::Column::RoomId.eq(room_id.to_string()))
        .filter(matrix_events::Column::SoftFailed.eq(false))
        .filter(matrix_events::Column::Rejected.eq(false))
        .all(db)
        .await?;
    let referenced: std::collections::HashSet<String> = rows
        .iter()
        .filter_map(|r| r.prev_events.as_array().cloned())
        .flatten()
        .filter_map(|v| v.as_str().map(str::to_owned))
        .collect();
    let mut result = vec![];
    for row in rows {
        if !referenced.contains(&row.event_id)
            && let Ok(id) = EventId::parse(row.event_id.as_str())
        {
            result.push((id, row.depth));
        }
    }
    Ok(result)
}

/// The auth-relevant current state for the event being created (simplified
/// from the spec's auth rules): create, power levels, sender's membership
/// and, for membership events, the target's membership and join rules.
async fn auth_event_ids_for(
    db: &DatabaseConnection,
    room_id: &ruma::RoomId,
    event_type: &TimelineEventType,
    state_key: Option<&str>,
    sender: &UserId,
) -> Result<Vec<String>, DbErr> {
    let state = current_state_events(db, room_id).await?;
    let get = |t: &str, k: &str| -> Option<String> {
        state
            .iter()
            .find(|e| e.event_type == t && e.state_key.as_deref() == Some(k))
            .map(|e| e.event_id.clone())
    };

    if *event_type == TimelineEventType::RoomCreate {
        return Ok(vec![]);
    }
    let mut ids = vec![];
    if let Some(create) = get("m.room.create", "") {
        ids.push(create);
    }
    if let Some(power_levels) = get("m.room.power_levels", "") {
        ids.push(power_levels);
    }
    let target = state_key.unwrap_or_else(|| sender.as_str());
    if let Some(member) = get("m.room.member", target) {
        ids.push(member);
    }
    if *event_type == TimelineEventType::RoomMember
        && target != sender.as_str()
        && let Some(sender_member) = get("m.room.member", sender.as_str())
    {
        ids.push(sender_member);
    }
    if *event_type == TimelineEventType::RoomMember
        && let Some(join_rules) = get("m.room.join_rules", "")
    {
        ids.push(join_rules);
    }
    Ok(ids)
}

/// Events referenced by the room's current state cache.
pub struct StateEventRow {
    pub event_id: String,
    pub event_type: String,
    pub state_key: Option<String>,
    pub event_json: serde_json::Value,
}

pub async fn current_state_events(
    db: &DatabaseConnection,
    room_id: &ruma::RoomId,
) -> Result<Vec<StateEventRow>, DbErr> {
    let rows = MatrixRoomState::find()
        .filter(matrix_room_state::Column::RoomId.eq(room_id.to_string()))
        .find_also_related(MatrixEvents)
        .all(db)
        .await?;
    Ok(rows
        .into_iter()
        .filter_map(|(_, event)| {
            event.map(|e| StateEventRow {
                event_id: e.event_id,
                event_type: e.event_type,
                state_key: e.state_key,
                event_json: e.event_json,
            })
        })
        .collect())
}

/// Look up a room's version; `None` if the room does not exist.
pub async fn room_version(
    db: &DatabaseConnection,
    room_id: &ruma::RoomId,
) -> Result<Option<RoomVersionId>, DbErr> {
    let room = MatrixRooms::find()
        .filter(entities::matrix_rooms::Column::RoomId.eq(room_id.to_string()))
        .one(db)
        .await?;
    Ok(room.and_then(|r| r.room_version.parse().ok()))
}

pub async fn insert_room(
    db: &DatabaseConnection,
    room_id: &ruma::RoomId,
    room_version: &RoomVersionId,
    creator: i64,
) -> Result<(), DbErr> {
    entities::matrix_rooms::ActiveModel {
        room_id: Set(room_id.to_string()),
        room_version: Set(room_version.to_string()),
        creator: Set(creator),
        created_at: Set(chrono::Utc::now().fixed_offset()),
    }
    .insert(db)
    .await?;
    Ok(())
}

pub async fn upsert_room_state(
    db: &DatabaseConnection,
    room_id: &ruma::RoomId,
    event_type: &str,
    state_key: &str,
    event_id: &EventId,
) -> Result<(), DbErr> {
    let existing = MatrixRoomState::find()
        .filter(matrix_room_state::Column::RoomId.eq(room_id.to_string()))
        .filter(matrix_room_state::Column::EventType.eq(event_type))
        .filter(matrix_room_state::Column::StateKey.eq(state_key))
        .one(db)
        .await?;
    match existing {
        Some(model) => {
            let mut am: matrix_room_state::ActiveModel = model.into();
            am.event_id = Set(event_id.to_string());
            am.update(db).await?;
        }
        None => {
            matrix_room_state::ActiveModel {
                room_id: Set(room_id.to_string()),
                event_type: Set(event_type.to_owned()),
                state_key: Set(state_key.to_owned()),
                event_id: Set(event_id.to_string()),
            }
            .insert(db)
            .await?;
        }
    }
    Ok(())
}

pub async fn upsert_room_member(
    db: &DatabaseConnection,
    room_id: &ruma::RoomId,
    user_id: &str,
    membership: &str,
    event_id: &EventId,
) -> Result<(), DbErr> {
    let existing = MatrixRoomMembers::find()
        .filter(matrix_room_members::Column::RoomId.eq(room_id.to_string()))
        .filter(matrix_room_members::Column::UserId.eq(user_id))
        .one(db)
        .await?;
    match existing {
        Some(model) => {
            let mut am: matrix_room_members::ActiveModel = model.into();
            am.membership = Set(membership.to_owned());
            am.event_id = Set(event_id.to_string());
            am.updated_at = Set(chrono::Utc::now().fixed_offset());
            am.update(db).await?;
        }
        None => {
            matrix_room_members::ActiveModel {
                room_id: Set(room_id.to_string()),
                user_id: Set(user_id.to_owned()),
                membership: Set(membership.to_owned()),
                event_id: Set(event_id.to_string()),
                updated_at: Set(chrono::Utc::now().fixed_offset()),
            }
            .insert(db)
            .await?;
        }
    }
    Ok(())
}

/// The membership of a user in a room (e.g. "join", "invite"), if any.
pub async fn membership_of(
    db: &DatabaseConnection,
    room_id: &ruma::RoomId,
    user_id: &UserId,
) -> Option<String> {
    MatrixRoomMembers::find()
        .filter(matrix_room_members::Column::RoomId.eq(room_id.to_string()))
        .filter(matrix_room_members::Column::UserId.eq(user_id.to_string()))
        .one(db)
        .await
        .ok()
        .flatten()
        .map(|m| m.membership)
}

/// Room IDs the user is currently joined to.
pub async fn joined_room_ids(
    db: &DatabaseConnection,
    user_id: &UserId,
) -> Result<Vec<String>, DbErr> {
    let rows = MatrixRoomMembers::find()
        .filter(matrix_room_members::Column::UserId.eq(user_id.to_string()))
        .filter(matrix_room_members::Column::Membership.eq("join"))
        .all(db)
        .await?;
    Ok(rows.into_iter().map(|r| r.room_id).collect())
}

fn canonical_to_json(value: &CanonicalJsonObject) -> serde_json::Value {
    serde_json::to_value(value).unwrap_or(serde_json::Value::Null)
}

/// Convert an i64 to a canonical JSON integer (53-bit range enforced by ruma).
fn int_value(v: i64) -> CanonicalJsonValue {
    CanonicalJsonValue::Integer(v.try_into().unwrap_or_else(|_| 0i32.into()))
}

fn push_ids<'a>(pdu: &mut CanonicalJsonObject, key: &str, ids: impl Iterator<Item = &'a str>) {
    pdu.insert(
        key.to_owned(),
        CanonicalJsonValue::Array(
            ids.map(|id| CanonicalJsonValue::String(id.to_owned()))
                .collect(),
        ),
    );
}

fn ids_to_json<'a>(ids: impl Iterator<Item = &'a str>) -> serde_json::Value {
    serde_json::Value::Array(
        ids.map(|id| serde_json::Value::String(id.to_owned()))
            .collect(),
    )
}

fn db_error(e: DbErr) -> MatrixError {
    tracing::error!("matrix event db error: {e:?}");
    MatrixError::unknown("Database error")
}
