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
    ActiveModelTrait, ColumnTrait, DatabaseConnection, DbErr, EntityTrait, QueryFilter, QueryOrder,
    QuerySelect, Set,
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

    persist_event(
        db,
        &room.room_id,
        &event_id,
        sender,
        event_type,
        state_key.as_deref(),
        canonical_to_json(&content),
        canonical_to_json(&pdu),
        ts,
        depth,
        ids_to_json(extremities.iter().map(|(id, _)| id.as_str())),
        ids_to_json(auth_event_ids.iter().map(String::as_str)),
        redacts.as_deref(),
    )
    .await?;

    tracing::debug!(event_id = %event_id, room_id = %room.room_id, r#type = %event_type, "created matrix event");
    Ok(event_id)
}

/// Persist an event and maintain the state/membership caches.
#[allow(clippy::too_many_arguments)]
pub async fn persist_event(
    db: &DatabaseConnection,
    room_id: &ruma::RoomId,
    event_id: &EventId,
    sender: &UserId,
    event_type: &TimelineEventType,
    state_key: Option<&str>,
    content: serde_json::Value,
    event_json: serde_json::Value,
    origin_server_ts: i64,
    depth: i64,
    prev_events: serde_json::Value,
    auth_events: serde_json::Value,
    redacts: Option<&str>,
) -> Result<(), MatrixError> {
    // Extract membership before `content` is moved into the row.
    let membership = if *event_type == TimelineEventType::RoomMember {
        membership_of_content(&content)
    } else {
        None
    };
    matrix_events::ActiveModel {
        stream_ordering: sea_orm::ActiveValue::NotSet,
        event_id: Set(event_id.to_string()),
        room_id: Set(room_id.to_string()),
        sender: Set(sender.to_string()),
        event_type: Set(event_type.to_string()),
        state_key: Set(state_key.map(str::to_owned)),
        content: Set(content),
        event_json: Set(event_json),
        origin_server_ts: Set(origin_server_ts),
        depth: Set(depth),
        prev_events: Set(prev_events),
        auth_events: Set(auth_events),
        redacts: Set(redacts.map(str::to_owned)),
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
    if let Some(state_key) = state_key {
        upsert_room_state(db, room_id, &event_type.to_string(), state_key, event_id)
            .await
            .map_err(db_error)?;
        if let Some(membership) = &membership {
            upsert_room_member(db, room_id, state_key, membership, event_id)
                .await
                .map_err(db_error)?;
        }
    }
    Ok(())
}

fn membership_of_content(content: &serde_json::Value) -> Option<String> {
    content
        .get("membership")
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned)
}

// ---------------------------------------------------------------------------
// Foreign (federation) events
// ---------------------------------------------------------------------------

/// Validate and persist an already-signed event received over federation.
///
/// Checks the origin server's signature and the event's content hash,
/// derives the event id from the reference hash, and updates the state and
/// membership caches.
pub async fn persist_foreign_event(
    db: &DatabaseConnection,
    room: &RoomContext,
    origin: &ServerName,
    pdu: CanonicalJsonObject,
    // None skips cryptographic verification (already verified by the caller
    // or trusted from an authenticated response).
    origin_keys: Option<&ruma::signatures::PublicKeyMap>,
) -> Result<OwnedEventId, MatrixError> {
    let rules = room.room_version.rules().ok_or_else(|| {
        MatrixError::unknown(format!("unsupported room version {}", room.room_version))
    })?;

    let get_str = |key: &str| pdu.get(key).and_then(|v| v.as_str()).map(str::to_owned);
    let sender_str = get_str("sender")
        .ok_or_else(|| MatrixError::new_bad_request("M_BAD_JSON", "event is missing sender"))?;
    let sender = UserId::parse(&sender_str)
        .map_err(|e| MatrixError::new_bad_request("M_BAD_JSON", &format!("invalid sender: {e}")))?;
    if sender.server_name() != origin {
        return Err(MatrixError::forbidden(
            "Event sender does not match the request origin",
        ));
    }
    let room_id_str = get_str("room_id")
        .ok_or_else(|| MatrixError::new_bad_request("M_BAD_JSON", "event is missing room_id"))?;
    if room_id_str != room.room_id.as_str() {
        return Err(MatrixError::new_bad_request(
            "M_BAD_JSON",
            "event room_id mismatch",
        ));
    }
    let event_type_str = get_str("type")
        .ok_or_else(|| MatrixError::new_bad_request("M_BAD_JSON", "event is missing type"))?;
    let event_type = TimelineEventType::from(event_type_str.as_str());
    let state_key = get_str("state_key");
    let depth = pdu
        .get("depth")
        .and_then(|v| v.as_integer())
        .map(i64::from)
        .unwrap_or(0);
    let ts = pdu
        .get("origin_server_ts")
        .and_then(|v| v.as_integer())
        .map(i64::from)
        .unwrap_or_else(|| chrono::Utc::now().timestamp_millis());

    // Full cryptographic validation: content hash + origin signature.
    if let Some(origin_keys) = origin_keys {
        ruma::signatures::verify_event(origin_keys, &pdu, &rules).map_err(|e| {
            tracing::warn!("federation event verification failed: {e:?}");
            MatrixError::forbidden("Event failed signature or hash verification")
        })?;
    }

    let event_id_str = format!(
        "${}",
        reference_hash(&pdu, &rules)
            .map_err(|e| MatrixError::unknown(format!("failed to hash event: {e}")))?
    );
    let event_id = EventId::parse(&event_id_str)
        .map_err(|e| MatrixError::unknown(format!("invalid event id: {e}")))?;

    // Replayed federation events (e.g. a retried send_join) are idempotent.
    if MatrixEvents::find()
        .filter(matrix_events::Column::EventId.eq(event_id.to_string()))
        .one(db)
        .await
        .map_err(db_error)?
        .is_some()
    {
        return Ok(event_id);
    }

    let content = pdu
        .get("content")
        .cloned()
        .map(|v| serde_json::to_value(&v).unwrap_or(serde_json::Value::Null))
        .unwrap_or(serde_json::Value::Null);
    let prev_events = pdu
        .get("prev_events")
        .cloned()
        .map(|v| serde_json::to_value(&v).unwrap_or(serde_json::Value::Array(vec![])))
        .unwrap_or(serde_json::Value::Array(vec![]));
    let auth_events = pdu
        .get("auth_events")
        .cloned()
        .map(|v| serde_json::to_value(&v).unwrap_or(serde_json::Value::Array(vec![])))
        .unwrap_or(serde_json::Value::Array(vec![]));

    persist_event(
        db,
        &room.room_id,
        &event_id,
        &sender,
        &event_type,
        state_key.as_deref(),
        content,
        canonical_to_json(&pdu),
        ts,
        depth,
        prev_events,
        auth_events,
        get_str("redacts").as_deref(),
    )
    .await?;

    tracing::debug!(event_id = %event_id, room_id = %room.room_id, "persisted federation event");
    Ok(event_id)
}

/// All events reachable via `auth_events` from the room's current state
/// (excluding the state events themselves unless they are referenced).
pub async fn auth_chain_events(
    db: &DatabaseConnection,
    room_id: &ruma::RoomId,
) -> Result<Vec<serde_json::Value>, DbErr> {
    let state = current_state_events(db, room_id).await?;
    let mut queue: Vec<String> = state
        .iter()
        .flat_map(|e| auth_event_ids_of_json(&e.event_json))
        .collect();
    let mut seen: std::collections::HashSet<String> = queue.iter().cloned().collect();
    let mut chain: std::collections::BTreeMap<String, serde_json::Value> = Default::default();

    while let Some(event_id) = queue.pop() {
        let Ok(parsed) = EventId::parse(event_id.as_str()) else {
            continue;
        };
        let Some(row) = MatrixEvents::find()
            .filter(matrix_events::Column::RoomId.eq(room_id.to_string()))
            .filter(matrix_events::Column::EventId.eq(event_id.clone()))
            .one(db)
            .await?
        else {
            continue;
        };
        for id in auth_event_ids_of_json(&row.event_json) {
            if seen.insert(id.clone()) {
                queue.push(id);
            }
        }
        chain.insert(row.event_id, row.event_json);
        let _ = parsed;
    }

    Ok(chain.into_values().collect())
}

fn auth_event_ids_of_json(event_json: &serde_json::Value) -> Vec<String> {
    event_json
        .get("auth_events")
        .and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

/// Push a freshly persisted local event to the remote servers that have
/// joined members in the room (no-op when everyone is local).
pub async fn deliver_to_federation(
    db: &DatabaseConnection,
    our_name: &ServerName,
    room_id: &ruma::RoomId,
    event_id: &EventId,
) {
    let Ok(Some(row)) = MatrixEvents::find()
        .filter(matrix_events::Column::RoomId.eq(room_id.to_string()))
        .filter(matrix_events::Column::EventId.eq(event_id.to_string()))
        .one(db)
        .await
    else {
        return;
    };
    crate::matrix::federation::outbound::deliver_event_to_remotes(
        db,
        our_name,
        room_id,
        &row.event_json,
    )
    .await;
}

/// Best-effort resolution of a local MXID to the numeric OurChat user id.
pub async fn local_user_id_of(db: &DatabaseConnection, mxid: &UserId) -> Result<i64, DbErr> {
    let localpart = mxid.localpart().to_owned();
    let Some(ocid) =
        crate::matrix::defines::unescape_localpart(&localpart).or_else(|| Some(localpart.clone()))
    else {
        return Ok(0);
    };
    let fallback: Option<entities::user::Model> =
        crate::db::matrix::get_user_by_ocid_ignoring_case(db, &ocid)
            .await
            .unwrap_or_default();
    let user = crate::db::matrix::get_user_by_ocid(db, &ocid)
        .await?
        .or(fallback);
    Ok(user.map_or(0, |u| u.id))
}

/// Whether the room has a locally-known m.room.create event (false for
/// stub rooms created by inbound invites).
pub async fn room_has_local_create(db: &DatabaseConnection, room_id: &ruma::RoomId) -> bool {
    current_state_events(db, room_id)
        .await
        .map(|state| {
            state
                .iter()
                .any(|e| e.event_type == "m.room.create" && e.state_key.as_deref() == Some(""))
        })
        .unwrap_or(false)
}

/// The room's current join rule value, e.g. "public" / "invite".
pub async fn current_join_rule(db: &DatabaseConnection, room_id: &ruma::RoomId) -> Option<String> {
    let state = current_state_events(db, room_id).await.ok()?;
    state
        .into_iter()
        .find(|e| e.event_type == "m.room.join_rules" && e.state_key.as_deref() == Some(""))
        .and_then(|e| {
            e.event_json
                .get("content")?
                .get("join_rule")?
                .as_str()
                .map(str::to_owned)
        })
}

/// Look up one event by ID across all rooms (federation /event).
pub async fn find_room_event_any(
    db: &DatabaseConnection,
    event_id: &EventId,
) -> Result<Option<crate::matrix::event::RoomEventRow>, DbErr> {
    let row = MatrixEvents::find()
        .filter(matrix_events::Column::EventId.eq(event_id.to_string()))
        .one(db)
        .await?;
    Ok(row.map(|r| crate::matrix::event::RoomEventRow {
        event_id: r.event_id,
        sender: r.sender,
        event_json: r.event_json,
    }))
}

/// The event IDs of the room's auth chain (see [`auth_chain_events`]).
pub async fn auth_chain_ids(
    db: &DatabaseConnection,
    room_id: &ruma::RoomId,
) -> Result<Vec<String>, DbErr> {
    let state = current_state_events(db, room_id).await?;
    let mut queue: Vec<String> = state
        .iter()
        .flat_map(|e| auth_event_ids_of_json(&e.event_json))
        .collect();
    let mut seen: std::collections::HashSet<String> = queue.iter().cloned().collect();
    let mut chain = vec![];

    while let Some(event_id) = queue.pop() {
        let Some(row) = MatrixEvents::find()
            .filter(matrix_events::Column::RoomId.eq(room_id.to_string()))
            .filter(matrix_events::Column::EventId.eq(event_id.clone()))
            .one(db)
            .await?
        else {
            continue;
        };
        for id in auth_event_ids_of_json(&row.event_json) {
            if seen.insert(id.clone()) {
                queue.push(id);
            }
        }
        chain.push(row.event_id);
    }
    Ok(chain)
}

/// Events in the room that no other event references as a prev_event.
pub async fn forward_extremities(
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
pub async fn auth_event_ids_for(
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

/// Remove the user's membership-cache row (POST /forget).
pub async fn forget_room_member(
    db: &DatabaseConnection,
    room_id: &ruma::RoomId,
    user_id: &UserId,
) -> Result<(), DbErr> {
    MatrixRoomMembers::delete_many()
        .filter(matrix_room_members::Column::RoomId.eq(room_id.to_string()))
        .filter(matrix_room_members::Column::UserId.eq(user_id.to_string()))
        .exec(db)
        .await?;
    Ok(())
}

/// A stored room event.
pub struct RoomEventRow {
    pub event_id: String,
    pub sender: String,
    pub event_json: serde_json::Value,
}

/// Look up one event of a room by ID.
pub async fn find_room_event(
    db: &DatabaseConnection,
    room_id: &ruma::RoomId,
    event_id: &ruma::EventId,
) -> Result<Option<RoomEventRow>, DbErr> {
    let row = MatrixEvents::find()
        .filter(matrix_events::Column::RoomId.eq(room_id.to_string()))
        .filter(matrix_events::Column::EventId.eq(event_id.to_string()))
        .one(db)
        .await?;
    Ok(row.map(|r| RoomEventRow {
        event_id: r.event_id,
        sender: r.sender,
        event_json: r.event_json,
    }))
}

/// Apply the room version's redaction algorithm to a stored event, so the
/// redacted parts disappear from history.
pub async fn redact_stored_event(
    db: &DatabaseConnection,
    room_id: &ruma::RoomId,
    event_id: &ruma::EventId,
) -> Result<(), DbErr> {
    let Some(row) = MatrixEvents::find()
        .filter(matrix_events::Column::RoomId.eq(room_id.to_string()))
        .filter(matrix_events::Column::EventId.eq(event_id.to_string()))
        .one(db)
        .await?
    else {
        return Ok(());
    };
    let Some(version) = room_version(db, room_id).await? else {
        return Ok(());
    };
    let Some(rules) = version.rules() else {
        return Ok(());
    };

    let canonical_value =
        ruma::canonical_json::CanonicalJsonValue::try_from(row.event_json.clone());
    if let Ok(ruma::canonical_json::CanonicalJsonValue::Object(mut canonical)) = canonical_value {
        // Redacting invalidates the content hash; keep signatures as they
        // were (the redacted form is what gets re-signed on federation).
        let _ = ruma::canonical_json::redact_in_place(&mut canonical, &rules.redaction, None);
        let redacted = serde_json::to_value(&canonical).unwrap_or(row.event_json.clone());
        let mut am: matrix_events::ActiveModel = row.into();
        am.event_json = Set(redacted);
        am.update(db).await?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Timeline queries (sync + /messages pagination)
// ---------------------------------------------------------------------------

/// An event positioned in the global stream (timeline order).
pub struct TimelineEventRow {
    pub stream_ordering: i64,
    pub event_id: String,
    pub event_json: serde_json::Value,
}

/// The current maximum global stream position; the sync token anchor.
pub async fn max_stream_ordering(db: &DatabaseConnection) -> Result<i64, DbErr> {
    let max = matrix_events::Entity::find()
        .select_only()
        .column_as(matrix_events::Column::StreamOrdering.max(), "max")
        .into_tuple::<Option<i64>>()
        .one(db)
        .await?;
    Ok(max.flatten().unwrap_or(0))
}

/// Events of a room after the given stream position, oldest first.
pub async fn room_events_after(
    db: &DatabaseConnection,
    room_id: &ruma::RoomId,
    after: i64,
    limit: u64,
) -> Result<Vec<TimelineEventRow>, DbErr> {
    let mut query = MatrixEvents::find()
        .filter(matrix_events::Column::RoomId.eq(room_id.to_string()))
        .filter(matrix_events::Column::Rejected.eq(false))
        .filter(matrix_events::Column::StreamOrdering.gt(after))
        .order_by_asc(matrix_events::Column::StreamOrdering);
    if limit > 0 {
        query = query.limit(limit);
    }
    Ok(to_timeline_rows(query.all(db).await?))
}

/// The newest `limit` events of a room strictly before the given stream
/// position, newest first (as returned by `dir=b` pagination).
pub async fn room_events_before(
    db: &DatabaseConnection,
    room_id: &ruma::RoomId,
    before: i64,
    limit: u64,
) -> Result<Vec<TimelineEventRow>, DbErr> {
    let mut query = MatrixEvents::find()
        .filter(matrix_events::Column::RoomId.eq(room_id.to_string()))
        .filter(matrix_events::Column::Rejected.eq(false))
        .filter(matrix_events::Column::StreamOrdering.lt(before))
        .order_by_desc(matrix_events::Column::StreamOrdering);
    if limit > 0 {
        query = query.limit(limit);
    }
    Ok(to_timeline_rows(query.all(db).await?))
}

/// The stream position of one event in a room (0 if unknown).
pub async fn event_stream_ordering(
    db: &DatabaseConnection,
    room_id: &ruma::RoomId,
    event_id: &str,
) -> Result<i64, DbErr> {
    let row = MatrixEvents::find()
        .filter(matrix_events::Column::RoomId.eq(room_id.to_string()))
        .filter(matrix_events::Column::EventId.eq(event_id))
        .one(db)
        .await?;
    Ok(row.map(|r| r.stream_ordering).unwrap_or(0))
}

fn to_timeline_rows(rows: Vec<matrix_events::Model>) -> Vec<TimelineEventRow> {
    rows.into_iter()
        .map(|r| TimelineEventRow {
            stream_ordering: r.stream_ordering,
            event_id: r.event_id,
            event_json: r.event_json,
        })
        .collect()
}

/// Rooms where `user` got an invite at or after `since` (initial sync when
/// `since` is `None` uses the current membership cache).
pub async fn invited_room_ids(
    db: &DatabaseConnection,
    user_id: &UserId,
    since: Option<i64>,
) -> Result<Vec<String>, DbErr> {
    match since {
        None => {
            let rows = MatrixRoomMembers::find()
                .filter(matrix_room_members::Column::UserId.eq(user_id.to_string()))
                .filter(matrix_room_members::Column::Membership.eq("invite"))
                .all(db)
                .await?;
            Ok(rows.into_iter().map(|r| r.room_id).collect())
        }
        Some(since) => {
            let rows = MatrixEvents::find()
                .filter(matrix_events::Column::EventType.eq("m.room.member"))
                .filter(matrix_events::Column::StateKey.eq(user_id.to_string()))
                .filter(matrix_events::Column::StreamOrdering.gt(since))
                .all(db)
                .await?;
            Ok(rows
                .into_iter()
                .filter(|r| {
                    r.content
                        .get("membership")
                        .and_then(serde_json::Value::as_str)
                        == Some("invite")
                })
                .map(|r| r.room_id)
                .collect())
        }
    }
}

/// Rooms where the user's membership became leave/ban after `since`
/// (for the sync leave section).
pub async fn left_room_ids(
    db: &DatabaseConnection,
    user_id: &UserId,
    since: i64,
) -> Result<Vec<String>, DbErr> {
    let rows = MatrixEvents::find()
        .filter(matrix_events::Column::EventType.eq("m.room.member"))
        .filter(matrix_events::Column::StateKey.eq(user_id.to_string()))
        .filter(matrix_events::Column::StreamOrdering.gt(since))
        .all(db)
        .await?;
    Ok(rows
        .into_iter()
        .filter(|r| {
            matches!(
                r.content
                    .get("membership")
                    .and_then(serde_json::Value::as_str),
                Some("leave") | Some("ban")
            )
        })
        .map(|r| r.room_id)
        .collect())
}

// ---------------------------------------------------------------------------
// Client transaction id dedup
// ---------------------------------------------------------------------------

pub async fn find_txn_event(
    db: &DatabaseConnection,
    user_id: i64,
    device_id: &str,
    room_id: &ruma::RoomId,
    txn_id: &str,
) -> Result<Option<String>, DbErr> {
    find_txn_event_by_key(db, user_id, device_id, room_id.as_str(), txn_id).await
}

pub async fn find_txn_event_by_key(
    db: &DatabaseConnection,
    user_id: i64,
    device_id: &str,
    room_key: &str,
    txn_id: &str,
) -> Result<Option<String>, DbErr> {
    use entities::matrix_event_txns;
    let row = matrix_event_txns::Entity::find()
        .filter(matrix_event_txns::Column::UserId.eq(user_id))
        .filter(matrix_event_txns::Column::DeviceId.eq(device_id))
        .filter(matrix_event_txns::Column::RoomId.eq(room_key))
        .filter(matrix_event_txns::Column::TxnId.eq(txn_id))
        .one(db)
        .await?;
    Ok(row.map(|r| r.event_id))
}

pub async fn save_txn(
    db: &DatabaseConnection,
    user_id: i64,
    device_id: &str,
    room_id: &ruma::RoomId,
    txn_id: &str,
    event_id: &EventId,
) -> Result<(), DbErr> {
    save_txn_by_key(
        db,
        user_id,
        device_id,
        room_id.as_str(),
        txn_id,
        Some(event_id.as_str()),
    )
    .await
}

/// Record a txn; `event_id` may be absent for non-event transactions
/// (to-device messages).
pub async fn save_txn_by_key(
    db: &DatabaseConnection,
    user_id: i64,
    device_id: &str,
    room_key: &str,
    txn_id: &str,
    event_id: Option<&str>,
) -> Result<(), DbErr> {
    use entities::matrix_event_txns;
    matrix_event_txns::ActiveModel {
        user_id: Set(user_id),
        device_id: Set(device_id.to_owned()),
        room_id: Set(room_key.to_owned()),
        txn_id: Set(txn_id.to_owned()),
        event_id: Set(event_id.unwrap_or_default().to_owned()),
        created_at: Set(chrono::Utc::now().fixed_offset()),
    }
    .insert(db)
    .await?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Power levels (authorization)
// ---------------------------------------------------------------------------

/// The current m.room.power_levels content of a room, if any.
pub async fn power_levels_content(
    db: &DatabaseConnection,
    room_id: &ruma::RoomId,
) -> Result<Option<serde_json::Value>, DbErr> {
    let row = MatrixEvents::find()
        .filter(matrix_events::Column::RoomId.eq(room_id.to_string()))
        .filter(matrix_events::Column::EventType.eq("m.room.power_levels"))
        .filter(matrix_events::Column::StateKey.eq(""))
        .order_by_desc(matrix_events::Column::StreamOrdering)
        .one(db)
        .await?;
    Ok(row.map(|r| r.content))
}

/// Effective power level of a user given the room's power levels content.
pub fn effective_power_level(power_levels: Option<&serde_json::Value>, user: &UserId) -> i64 {
    let Some(pl) = power_levels else { return 0 };
    let default = pl
        .get("users_default")
        .and_then(serde_json::Value::as_i64)
        .unwrap_or(0);
    pl.get("users")
        .and_then(|u| u.get(user.as_str()))
        .and_then(serde_json::Value::as_i64)
        .unwrap_or(default)
}

/// Required power level for an action ("invite", "kick", "ban", …); the
/// invite default is 0 since room version 11.
pub fn required_power_level(power_levels: Option<&serde_json::Value>, action: &str) -> i64 {
    power_levels
        .and_then(|pl| pl.get(action))
        .and_then(serde_json::Value::as_i64)
        .unwrap_or(0)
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
