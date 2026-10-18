//! `POST /v3/createRoom`, `POST /v3/joined_rooms` and room state reads.

use std::collections::BTreeMap;

use axum::{
    Json,
    extract::{Path, State},
    routing,
};
use ruma::api::client::{
    membership::joined_rooms,
    room::create_room::{self, v3::RoomPreset},
    state::{get_state_event_for_key, get_state_events},
};
use ruma::canonical_json::{CanonicalJsonObject, CanonicalJsonValue};
use ruma::events::{
    StateEventType,
    room::{
        create::RoomCreateEventContent,
        guest_access::RoomGuestAccessEventContent,
        history_visibility::RoomHistoryVisibilityEventContent,
        join_rules::RoomJoinRulesEventContent,
        member::{MembershipState, RoomMemberEventContent},
        name::RoomNameEventContent,
        power_levels::RoomPowerLevelsEventContent,
        topic::RoomTopicEventContent,
    },
};
use ruma::{RoomId, ServerName, UserId};
use serde_json::Value as JsonValue;

use crate::helper;
use crate::matrix::auth::{MatrixAuth, MatrixState};
use crate::matrix::error::MatrixError;
use crate::matrix::event::{self, RoomContext};
use crate::matrix::ruma_wrapper::{Ruma, RumaResponse};

/// Room versions this server creates and understands.
const SUPPORTED_ROOM_VERSIONS: [&str; 2] = ["10", "11"];
const DEFAULT_ROOM_VERSION: &str = "11";

pub async fn create_room(
    State((pool, shared)): State<MatrixState>,
    auth: MatrixAuth,
    Ruma { body: request }: Ruma<create_room::v3::Request>,
) -> Result<RumaResponse<create_room::v3::Response>, MatrixError> {
    let domain = shared.cfg().http_cfg.domain();
    let server_name = ServerName::parse(domain.clone())
        .map_err(|e| MatrixError::unknown(format!("invalid server name: {e}")))?;

    let room_version = request.room_version.clone().unwrap_or_else(|| {
        DEFAULT_ROOM_VERSION
            .parse()
            .expect("default room version is valid")
    });
    if !SUPPORTED_ROOM_VERSIONS.contains(&room_version.as_str()) {
        return Err(MatrixError::unsupported_room_version(
            "This server does not support that room version",
        ));
    }
    let version_rules = room_version
        .rules()
        .ok_or_else(|| MatrixError::unknown(format!("unsupported room version {room_version}")))?;

    // Only local users can be invited until federation lands (phase 8/9).
    for invitee in &request.invite {
        if invitee.server_name() != server_name {
            return Err(MatrixError::forbidden(
                "Inviting users on other homeservers requires federation support",
            ));
        }
    }

    let preset = request.preset.unwrap_or(match request.visibility {
        ruma::api::client::room::Visibility::Public => RoomPreset::PublicChat,
        _ => RoomPreset::PrivateChat,
    });

    let room_id = RoomId::parse(format!(
        "!{}:{domain}",
        helper::generate_random_string(18).to_uppercase()
    ))
    .map_err(|e| MatrixError::unknown(format!("failed to generate room id: {e}")))?;
    event::insert_room(&pool.db_pool, &room_id, &room_version, auth.user_id)
        .await
        .map_err(db_error)?;
    let room = RoomContext {
        room_id: room_id.clone(),
        room_version: room_version.clone(),
    };
    let creator = &auth.mxid;

    // 1. m.room.create
    let mut create_content = to_canonical(&RoomCreateEventContent::new_v11())?;
    if let Some(extra) = request.creation_content.as_ref() {
        merge_object(&mut create_content, extra, &["creator", "room_version"]);
    }
    create_content.insert(
        "room_version".into(),
        CanonicalJsonValue::String(room_version.to_string()),
    );
    event::create_state_event(
        &pool.db_pool,
        &room,
        creator,
        &StateEventType::RoomCreate,
        "",
        create_content,
        &server_name,
    )
    .await?;

    // 2. creator joins
    event::create_state_event(
        &pool.db_pool,
        &room,
        creator,
        &StateEventType::RoomMember,
        creator.as_str(),
        to_canonical(&RoomMemberEventContent::new(MembershipState::Join))?,
        &server_name,
    )
    .await?;

    // 3. power levels: creator at 100; trusted_private_chat elevates invitees
    let mut power_levels = RoomPowerLevelsEventContent::new(&version_rules.authorization);
    let mut users = BTreeMap::new();
    users.insert(creator.to_owned(), 100i32.into());
    if preset == RoomPreset::TrustedPrivateChat {
        for invitee in &request.invite {
            users.insert(invitee.clone(), 100i32.into());
        }
    }
    power_levels.users = users;
    for (event_type, level) in [
        ("m.room.name", 50),
        ("m.room.power_levels", 100),
        ("m.room.history_visibility", 100),
        ("m.room.canonical_alias", 50),
        ("m.room.avatar", 50),
        ("m.room.tombstone", 100),
        ("m.room.server_acl", 100),
        ("m.room.encryption", 100),
    ] {
        power_levels.events.insert(event_type.into(), level.into());
    }
    let mut power_levels_content = to_canonical(&power_levels)?;
    if let Some(overrides) = request.power_level_content_override.as_ref() {
        merge_object(&mut power_levels_content, overrides, &[]);
    }
    event::create_state_event(
        &pool.db_pool,
        &room,
        creator,
        &StateEventType::RoomPowerLevels,
        "",
        power_levels_content,
        &server_name,
    )
    .await?;

    // 4. preset: join rules, history visibility, guest access
    let (join_rule, guest_access) = match preset {
        RoomPreset::PublicChat => (
            ruma::events::room::join_rules::JoinRule::Public,
            ruma::events::room::guest_access::GuestAccess::Forbidden,
        ),
        _ => (
            ruma::events::room::join_rules::JoinRule::Invite,
            ruma::events::room::guest_access::GuestAccess::CanJoin,
        ),
    };
    event::create_state_event(
        &pool.db_pool,
        &room,
        creator,
        &StateEventType::RoomJoinRules,
        "",
        to_canonical(&RoomJoinRulesEventContent::new(join_rule))?,
        &server_name,
    )
    .await?;
    event::create_state_event(
        &pool.db_pool,
        &room,
        creator,
        &StateEventType::RoomHistoryVisibility,
        "",
        to_canonical(&RoomHistoryVisibilityEventContent::new(
            ruma::events::room::history_visibility::HistoryVisibility::Shared,
        ))?,
        &server_name,
    )
    .await?;
    event::create_state_event(
        &pool.db_pool,
        &room,
        creator,
        &StateEventType::RoomGuestAccess,
        "",
        to_canonical(&RoomGuestAccessEventContent::new(guest_access))?,
        &server_name,
    )
    .await?;

    // 5. initial state (m.room.create is already set and may not repeat)
    for initial in &request.initial_state {
        let Ok(value) = serde_json::to_value(initial) else {
            continue;
        };
        let Some(event_type) = value.get("type").and_then(JsonValue::as_str) else {
            continue;
        };
        if event_type == "m.room.create" {
            continue;
        }
        let Some(content) = value
            .get("content")
            .cloned()
            .and_then(|c| to_canonical_value(&c))
        else {
            continue;
        };
        let state_key = value
            .get("state_key")
            .and_then(JsonValue::as_str)
            .unwrap_or_default()
            .to_owned();
        let event_type = StateEventType::from(event_type);
        event::create_state_event(
            &pool.db_pool,
            &room,
            creator,
            &event_type,
            &state_key,
            content,
            &server_name,
        )
        .await?;
    }

    // 6. name / topic
    if let Some(name) = request.name.clone() {
        event::create_state_event(
            &pool.db_pool,
            &room,
            creator,
            &StateEventType::RoomName,
            "",
            to_canonical(&RoomNameEventContent::new(name))?,
            &server_name,
        )
        .await?;
    }
    if let Some(topic) = request.topic.clone() {
        event::create_state_event(
            &pool.db_pool,
            &room,
            creator,
            &StateEventType::RoomTopic,
            "",
            to_canonical(&RoomTopicEventContent::new(topic))?,
            &server_name,
        )
        .await?;
    }

    // 7. invites
    for invitee in &request.invite {
        let mut member_content = RoomMemberEventContent::new(MembershipState::Invite);
        if request.is_direct {
            member_content.is_direct = Some(true);
        }
        let event_id = event::create_state_event(
            &pool.db_pool,
            &room,
            creator,
            &StateEventType::RoomMember,
            invitee.as_str(),
            to_canonical(&member_content)?,
            &server_name,
        )
        .await?;
        if invitee.server_name() != server_name {
            super::membership::deliver_remote_invite(
                &pool.db_pool,
                &server_name,
                &room,
                &event_id,
                invitee,
            )
            .await?;
        }
    }

    Ok(RumaResponse(create_room::v3::Response::new(room_id)))
}

pub async fn joined_rooms(
    State((pool, _)): State<MatrixState>,
    auth: MatrixAuth,
) -> Result<RumaResponse<joined_rooms::v3::Response>, MatrixError> {
    let ids = event::joined_room_ids(&pool.db_pool, &auth.mxid)
        .await
        .map_err(db_error)?;
    let mut rooms = vec![];
    for id in ids {
        if let Ok(room_id) = RoomId::parse(id) {
            rooms.push(room_id);
        }
    }
    Ok(RumaResponse(joined_rooms::v3::Response::new(rooms)))
}

/// `GET /rooms/{room_id}/state` — the full current state as raw events.
pub async fn get_state_events(
    State((pool, _)): State<MatrixState>,
    auth: MatrixAuth,
    Ruma { body: request }: Ruma<get_state_events::v3::Request>,
) -> Result<RumaResponse<get_state_events::v3::Response>, MatrixError> {
    require_joined(&pool.db_pool, &request.room_id, &auth.mxid).await?;

    let state = event::current_state_events(&pool.db_pool, &request.room_id)
        .await
        .map_err(db_error)?;
    let raws: Vec<_> = state
        .iter()
        .filter_map(|e| {
            let mut json = e.event_json.clone();
            // Room v3+ PDUs do not carry their event ID (it is the reference
            // hash); client API responses must add it back.
            json["event_id"] = serde_json::Value::String(e.event_id.clone());
            serde_json::from_value::<ruma::serde::Raw<ruma::events::AnyStateEvent>>(json).ok()
        })
        .collect();
    Ok(RumaResponse(get_state_events::v3::Response::new(raws)))
}

/// `GET /rooms/{room_id}/state/{event_type}/{state_key}` — one state event.
pub async fn get_state_event_for_key(
    State((pool, _)): State<MatrixState>,
    auth: MatrixAuth,
    Ruma { body: request }: Ruma<get_state_event_for_key::v3::Request>,
) -> Result<RumaResponse<get_state_event_for_key::v3::Response>, MatrixError> {
    require_joined(&pool.db_pool, &request.room_id, &auth.mxid).await?;

    let state = event::current_state_events(&pool.db_pool, &request.room_id)
        .await
        .map_err(db_error)?;
    let found = state.into_iter().find(|e| {
        e.event_type == request.event_type.to_string()
            && e.state_key.as_deref() == Some(&request.state_key)
    });
    let raw = found
        .and_then(|e| {
            let mut json = e.event_json;
            json["event_id"] = serde_json::Value::String(e.event_id);
            serde_json::from_value::<ruma::serde::Raw<ruma::events::AnyStateEvent>>(json).ok()
        })
        .ok_or_else(|| MatrixError::not_found("State event not found"))?;
    Ok(RumaResponse(get_state_event_for_key::v3::Response::from(
        raw,
    )))
}

/// `GET /rooms/{room_id}/state/{event_type}` — state event with empty key.
/// (No ruma type exists for this route; serve the stored event JSON.)
pub async fn get_state_event_for_empty_key(
    State((pool, _)): State<MatrixState>,
    auth: MatrixAuth,
    Path((room_id, event_type)): Path<(String, String)>,
) -> Result<Json<JsonValue>, MatrixError> {
    let room_id = RoomId::parse(&room_id).map_err(|_| MatrixError::not_found("Room not found"))?;
    require_joined(&pool.db_pool, &room_id, &auth.mxid).await?;

    let state = event::current_state_events(&pool.db_pool, &room_id)
        .await
        .map_err(db_error)?;
    state
        .into_iter()
        .find(|e| e.event_type == event_type && e.state_key.as_deref() == Some(""))
        .map(|mut e| {
            e.event_json["event_id"] = serde_json::Value::String(e.event_id);
            Json(e.event_json)
        })
        .ok_or_else(|| MatrixError::not_found("State event not found"))
}

async fn require_joined(
    db: &sea_orm::DatabaseConnection,
    room_id: &RoomId,
    user: &UserId,
) -> Result<(), MatrixError> {
    if !matches!(event::room_version(db, room_id).await, Ok(Some(_))) {
        return Err(MatrixError::not_found("Unknown room"));
    }
    match event::membership_of(db, room_id, user).await.as_deref() {
        Some("join") => Ok(()),
        _ => Err(MatrixError::forbidden("You are not joined to this room")),
    }
}

fn to_canonical<T: serde::Serialize>(value: &T) -> Result<CanonicalJsonObject, MatrixError> {
    to_canonical_value(
        &serde_json::to_value(value)
            .map_err(|e| MatrixError::unknown(format!("failed to serialize event content: {e}")))?,
    )
    .ok_or_else(|| MatrixError::unknown("event content is not canonical-JSON compatible"))
}

fn to_canonical_value(value: &JsonValue) -> Option<CanonicalJsonObject> {
    CanonicalJsonValue::try_from(value.clone())
        .ok()
        .and_then(|v| match v {
            CanonicalJsonValue::Object(o) => Some(o),
            _ => None,
        })
}

/// Merge the JSON object of a raw value into `target`, skipping the given
/// protected keys (e.g. server-controlled `m.room.create` fields).
fn merge_object<C>(target: &mut CanonicalJsonObject, raw: &ruma::serde::Raw<C>, skip: &[&str]) {
    let Ok(JsonValue::Object(map)) = serde_json::to_value(raw) else {
        return;
    };
    for (k, v) in map {
        if skip.contains(&k.as_str()) {
            continue;
        }
        if let Ok(cv) = CanonicalJsonValue::try_from(v) {
            target.insert(k, cv);
        }
    }
}

fn db_error(e: sea_orm::DbErr) -> MatrixError {
    tracing::error!("matrix room db error: {e:?}");
    MatrixError::unknown("Database error")
}

pub fn configure_route() -> axum::Router<MatrixState> {
    axum::Router::new()
        .route("/createRoom", routing::post(create_room))
        .route("/joined_rooms", routing::post(joined_rooms))
        .route("/rooms/{room_id}/state", routing::get(get_state_events))
        .route(
            "/rooms/{room_id}/state/{event_type}",
            routing::get(get_state_event_for_empty_key),
        )
        .route(
            "/rooms/{room_id}/state/{event_type}/{state_key}",
            routing::get(get_state_event_for_key),
        )
}
