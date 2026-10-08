//! Phase 4 room operations: kick/ban/unban/forget, sending state events,
//! redactions, member/event lookups, and the alias directory.

use axum::extract::State;
use ruma::api::client::{
    alias, membership,
    membership::{get_member_events, kick_user},
    redact::redact_event,
    room::{aliases, get_room_event},
    state::send_state_event,
};
use ruma::canonical_json::{CanonicalJsonObject, CanonicalJsonValue};
use ruma::events::{
    StateEventType,
    room::member::{MembershipState, RoomMemberEventContent},
};
use ruma::{EventId, OwnedRoomAliasId, RoomAliasId, RoomId};
use sea_orm::{ActiveModelTrait, ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter, Set};

use entities::matrix_room_aliases;
use entities::matrix_room_aliases::Entity as MatrixRoomAliases;

use crate::matrix::auth::{MatrixAuth, MatrixState};
use crate::matrix::authz;
use crate::matrix::error::MatrixError;
use crate::matrix::event::{self, RoomContext};
use crate::matrix::ruma_wrapper::{Ruma, RumaResponse};

fn db_error(e: sea_orm::DbErr) -> MatrixError {
    tracing::error!("matrix room ops db error: {e:?}");
    MatrixError::unknown("Database error")
}

async fn room_context(
    db: &DatabaseConnection,
    room_id: &RoomId,
) -> Result<RoomContext, MatrixError> {
    let version = event::room_version(db, room_id)
        .await
        .map_err(db_error)?
        .ok_or_else(|| MatrixError::not_found("Unknown room"))?;
    Ok(RoomContext {
        room_id: room_id.to_owned(),
        room_version: version,
    })
}

fn server_name(shared: &crate::SharedData) -> Result<ruma::OwnedServerName, MatrixError> {
    ruma::ServerName::parse(shared.cfg().http_cfg.domain())
        .map_err(|e| MatrixError::unknown(format!("invalid server name: {e}")))
}

fn member_content(
    membership: MembershipState,
    reason: Option<String>,
) -> Result<CanonicalJsonObject, MatrixError> {
    let mut content = RoomMemberEventContent::new(membership);
    content.reason = reason;
    to_canonical(&content)
}

fn to_canonical<T: serde::Serialize>(value: &T) -> Result<CanonicalJsonObject, MatrixError> {
    let json = serde_json::to_value(value)
        .map_err(|e| MatrixError::unknown(format!("failed to serialize content: {e}")))?;
    match CanonicalJsonValue::try_from(json) {
        Ok(CanonicalJsonValue::Object(o)) => Ok(o),
        _ => Err(MatrixError::unknown(
            "content is not canonical-JSON compatible",
        )),
    }
}

// ---------------------------------------------------------------------------
// Membership operations
// ---------------------------------------------------------------------------

pub async fn kick_user(
    State((pool, shared)): State<MatrixState>,
    auth: MatrixAuth,
    Ruma { body: request }: Ruma<kick_user::v3::Request>,
) -> Result<RumaResponse<kick_user::v3::Response>, MatrixError> {
    let room = room_context(&pool.db_pool, &request.room_id).await?;
    authz::require_power_over_user(
        &pool.db_pool,
        &request.room_id,
        &auth.mxid,
        &request.user_id,
        "kick",
    )
    .await?;
    let content = member_content(MembershipState::Leave, request.reason.clone())?;
    event::create_state_event(
        &pool.db_pool,
        &room,
        &auth.mxid,
        &StateEventType::RoomMember,
        request.user_id.as_str(),
        content,
        &server_name(&shared)?,
    )
    .await?;
    Ok(RumaResponse(kick_user::v3::Response::new()))
}

pub async fn ban_user(
    State((pool, shared)): State<MatrixState>,
    auth: MatrixAuth,
    Ruma { body: request }: Ruma<membership::ban_user::v3::Request>,
) -> Result<RumaResponse<membership::ban_user::v3::Response>, MatrixError> {
    let room = room_context(&pool.db_pool, &request.room_id).await?;
    authz::require_power_over_user(
        &pool.db_pool,
        &request.room_id,
        &auth.mxid,
        &request.user_id,
        "ban",
    )
    .await?;
    let content = member_content(MembershipState::Ban, request.reason.clone())?;
    event::create_state_event(
        &pool.db_pool,
        &room,
        &auth.mxid,
        &StateEventType::RoomMember,
        request.user_id.as_str(),
        content,
        &server_name(&shared)?,
    )
    .await?;
    Ok(RumaResponse(membership::ban_user::v3::Response::new()))
}

pub async fn unban_user(
    State((pool, shared)): State<MatrixState>,
    auth: MatrixAuth,
    Ruma { body: request }: Ruma<membership::unban_user::v3::Request>,
) -> Result<RumaResponse<membership::unban_user::v3::Response>, MatrixError> {
    let room = room_context(&pool.db_pool, &request.room_id).await?;
    authz::require_power_over_user(
        &pool.db_pool,
        &request.room_id,
        &auth.mxid,
        &request.user_id,
        "ban",
    )
    .await?;
    match event::membership_of(&pool.db_pool, &request.room_id, &request.user_id)
        .await
        .as_deref()
    {
        Some("ban") => {}
        _ => return Err(MatrixError::forbidden("User is not banned from this room")),
    }
    let content = member_content(MembershipState::Leave, request.reason.clone())?;
    event::create_state_event(
        &pool.db_pool,
        &room,
        &auth.mxid,
        &StateEventType::RoomMember,
        request.user_id.as_str(),
        content,
        &server_name(&shared)?,
    )
    .await?;
    Ok(RumaResponse(membership::unban_user::v3::Response::new()))
}

pub async fn forget_room(
    State((pool, _)): State<MatrixState>,
    auth: MatrixAuth,
    Ruma { body: request }: Ruma<membership::forget_room::v3::Request>,
) -> Result<RumaResponse<membership::forget_room::v3::Response>, MatrixError> {
    if !matches!(
        event::room_version(&pool.db_pool, &request.room_id).await,
        Ok(Some(_))
    ) {
        return Err(MatrixError::not_found("Unknown room"));
    }
    match event::membership_of(&pool.db_pool, &request.room_id, &auth.mxid)
        .await
        .as_deref()
    {
        Some("leave") | Some("ban") => {}
        _ => {
            return Err(MatrixError::forbidden(
                "You must leave the room before forgetting it",
            ));
        }
    }
    event::forget_room_member(&pool.db_pool, &request.room_id, &auth.mxid)
        .await
        .map_err(db_error)?;
    Ok(RumaResponse(membership::forget_room::v3::Response::new()))
}

// ---------------------------------------------------------------------------
// State events
// ---------------------------------------------------------------------------

async fn send_state(
    pool: &base::database::DbPool,
    shared: &crate::SharedData,
    auth: &MatrixAuth,
    room_id: &RoomId,
    event_type: StateEventType,
    state_key: String,
    body: &ruma::serde::Raw<ruma::events::AnyStateEventContent>,
) -> Result<ruma::OwnedEventId, MatrixError> {
    // Membership must go through the dedicated endpoints.
    if event_type == StateEventType::RoomMember {
        return Err(MatrixError::forbidden(
            "Use the membership endpoints to change membership",
        ));
    }
    let room = room_context(&pool.db_pool, room_id).await?;
    authz::require_state_power(&pool.db_pool, room_id, &auth.mxid, &event_type.to_string()).await?;

    let value = serde_json::to_value(body)
        .map_err(|e| MatrixError::not_json(format!("event content does not serialize: {e}")))?;
    let content = match CanonicalJsonValue::try_from(value) {
        Ok(CanonicalJsonValue::Object(o)) => o,
        _ => return Err(MatrixError::not_json("event content must be a JSON object")),
    };

    event::create_state_event(
        &pool.db_pool,
        &room,
        &auth.mxid,
        &event_type,
        &state_key,
        content,
        &server_name(shared)?,
    )
    .await
}

pub async fn send_state_event_for_key(
    State((pool, shared)): State<MatrixState>,
    auth: MatrixAuth,
    Ruma { body: request }: Ruma<send_state_event::v3::Request>,
) -> Result<RumaResponse<send_state_event::v3::Response>, MatrixError> {
    let event_id = send_state(
        &pool,
        &shared,
        &auth,
        &request.room_id,
        request.event_type.clone(),
        request.state_key.clone(),
        &request.body,
    )
    .await?;
    Ok(RumaResponse(send_state_event::v3::Response::new(event_id)))
}

/// `PUT /rooms/{room_id}/state/{event_type}` — state key defaults to "".
/// There is no ruma type for this route shape; parse the pieces by hand.
pub async fn send_state_event_for_empty_key(
    State((pool, shared)): State<MatrixState>,
    auth: MatrixAuth,
    axum::extract::Path((room_id, event_type)): axum::extract::Path<(String, String)>,
    axum::Json(body): axum::Json<serde_json::Value>,
) -> Result<axum::Json<serde_json::Value>, MatrixError> {
    let room_id = RoomId::parse(&room_id).map_err(|_| MatrixError::not_found("Room not found"))?;
    let event_type = StateEventType::from(event_type);
    let raw: ruma::serde::Raw<ruma::events::AnyStateEventContent> =
        serde_json::from_value(body).map_err(|e| MatrixError::not_json(format!("{e}")))?;
    let event_id = send_state(
        &pool,
        &shared,
        &auth,
        &room_id,
        event_type,
        String::new(),
        &raw,
    )
    .await?;
    Ok(axum::Json(
        serde_json::json!({ "event_id": event_id.to_string() }),
    ))
}

// ---------------------------------------------------------------------------
// Redactions
// ---------------------------------------------------------------------------

pub async fn redact_event(
    State((pool, shared)): State<MatrixState>,
    auth: MatrixAuth,
    Ruma { body: request }: Ruma<redact_event::v3::Request>,
) -> Result<RumaResponse<redact_event::v3::Response>, MatrixError> {
    let room = room_context(&pool.db_pool, &request.room_id).await?;

    let target = event::find_room_event(&pool.db_pool, &request.room_id, &request.event_id)
        .await
        .map_err(db_error)?
        .ok_or_else(|| MatrixError::not_found("Unknown event"))?;

    // Senders may redact their own events; otherwise the redact power level
    // is required.
    if target.sender != auth.mxid {
        authz::require_state_power(
            &pool.db_pool,
            &request.room_id,
            &auth.mxid,
            "m.room.redaction",
        )
        .await?;
        let ctx = authz::joined_power_context(&pool.db_pool, &request.room_id, &auth.mxid).await?;
        if ctx.user_level() < ctx.required_for_action("redact") {
            return Err(MatrixError::forbidden("Insufficient power level to redact"));
        }
    }

    // Room v11+ carries `redacts` in the content; older versions at the top
    // level and keep nothing else in the content.
    let redacts_in_content = matches!(
        room.room_version,
        ruma::RoomVersionId::V11 | ruma::RoomVersionId::V12
    );
    let mut content_json = CanonicalJsonObject::new();
    if redacts_in_content {
        content_json.insert(
            "redacts".into(),
            CanonicalJsonValue::String(request.event_id.to_string()),
        );
        if let Some(reason) = &request.reason {
            content_json.insert("reason".into(), CanonicalJsonValue::String(reason.clone()));
        }
    }

    // Replay protection for the redaction txn.
    if let Some(event_id) = event::find_txn_event(
        &pool.db_pool,
        auth.user_id,
        auth.device_id.as_str(),
        &request.room_id,
        request.txn_id.as_str(),
    )
    .await
    .map_err(db_error)?
    {
        let event_id = EventId::parse(event_id)
            .map_err(|e| MatrixError::unknown(format!("stored txn event id invalid: {e}")))?;
        return Ok(RumaResponse(redact_event::v3::Response::new(event_id)));
    }

    let redaction_id = event::create_message_event(
        &pool.db_pool,
        &room,
        &auth.mxid,
        &ruma::events::TimelineEventType::from("m.room.redaction"),
        content_json,
        Some(request.event_id.to_string()),
        &server_name(&shared)?,
    )
    .await?;
    event::save_txn(
        &pool.db_pool,
        auth.user_id,
        auth.device_id.as_str(),
        &request.room_id,
        request.txn_id.as_str(),
        &redaction_id,
    )
    .await
    .map_err(db_error)?;

    // Strip the target event's content per the room version's redaction
    // algorithm, so history no longer serves the redacted parts.
    event::redact_stored_event(&pool.db_pool, &request.room_id, &request.event_id)
        .await
        .map_err(db_error)?;

    Ok(RumaResponse(redact_event::v3::Response::new(redaction_id)))
}

// ---------------------------------------------------------------------------
// Event & member lookups
// ---------------------------------------------------------------------------

pub async fn members(
    State((pool, _)): State<MatrixState>,
    auth: MatrixAuth,
    Ruma { body: request }: Ruma<get_member_events::v3::Request>,
) -> Result<RumaResponse<get_member_events::v3::Response>, MatrixError> {
    authz::joined_power_context(&pool.db_pool, &request.room_id, &auth.mxid).await?;
    let state = event::current_state_events(&pool.db_pool, &request.room_id)
        .await
        .map_err(db_error)?;
    let chunk: Vec<_> = state
        .into_iter()
        .filter(|e| e.event_type == "m.room.member")
        .filter_map(|mut e| {
            e.event_json["event_id"] = serde_json::Value::String(e.event_id);
            serde_json::from_value(e.event_json).ok()
        })
        .collect();
    Ok(RumaResponse(get_member_events::v3::Response::new(chunk)))
}

pub async fn get_room_event(
    State((pool, _)): State<MatrixState>,
    auth: MatrixAuth,
    Ruma { body: request }: Ruma<get_room_event::v3::Request>,
) -> Result<RumaResponse<get_room_event::v3::Response>, MatrixError> {
    authz::joined_power_context(&pool.db_pool, &request.room_id, &auth.mxid).await?;
    let row = event::find_room_event(&pool.db_pool, &request.room_id, &request.event_id)
        .await
        .map_err(db_error)?
        .ok_or_else(|| MatrixError::not_found("Event not found"))?;
    let mut json = row.event_json;
    json["event_id"] = serde_json::Value::String(row.event_id);
    let raw = serde_json::from_value(json)
        .map_err(|e| MatrixError::unknown(format!("stored event does not parse: {e}")))?;
    Ok(RumaResponse(get_room_event::v3::Response::new(raw)))
}

// ---------------------------------------------------------------------------
// Alias directory
// ---------------------------------------------------------------------------

pub async fn create_alias(
    State((pool, _)): State<MatrixState>,
    auth: MatrixAuth,
    Ruma { body: request }: Ruma<alias::create_alias::v3::Request>,
) -> Result<RumaResponse<alias::create_alias::v3::Response>, MatrixError> {
    if !matches!(
        event::room_version(&pool.db_pool, &request.room_id).await,
        Ok(Some(_))
    ) {
        return Err(MatrixError::not_found("Unknown room"));
    }
    let existing = MatrixRoomAliases::find_by_id(request.room_alias.to_string())
        .one(&pool.db_pool)
        .await
        .map_err(db_error)?;
    if existing.is_some() {
        return Err(MatrixError::conflict("Alias already exists"));
    }
    matrix_room_aliases::ActiveModel {
        alias: Set(request.room_alias.to_string()),
        room_id: Set(request.room_id.to_string()),
        creator: Set(auth.user_id),
        created_at: Set(chrono::Utc::now().fixed_offset()),
    }
    .insert(&pool.db_pool)
    .await
    .map_err(db_error)?;
    Ok(RumaResponse(alias::create_alias::v3::Response::new()))
}

pub async fn get_alias(
    State((pool, _)): State<MatrixState>,
    _auth: MatrixAuth,
    Ruma { body: request }: Ruma<alias::get_alias::v3::Request>,
) -> Result<RumaResponse<alias::get_alias::v3::Response>, MatrixError> {
    let row = MatrixRoomAliases::find_by_id(request.room_alias.to_string())
        .one(&pool.db_pool)
        .await
        .map_err(db_error)?
        .ok_or_else(|| MatrixError::not_found("Alias not found"))?;
    let room_id = RoomId::parse(row.room_id)
        .map_err(|e| MatrixError::unknown(format!("stored alias target invalid: {e}")))?;
    Ok(RumaResponse(alias::get_alias::v3::Response::new(
        room_id,
        vec![],
    )))
}

pub async fn delete_alias(
    State((pool, _)): State<MatrixState>,
    auth: MatrixAuth,
    Ruma { body: request }: Ruma<alias::delete_alias::v3::Request>,
) -> Result<RumaResponse<alias::delete_alias::v3::Response>, MatrixError> {
    let row = MatrixRoomAliases::find_by_id(request.room_alias.to_string())
        .one(&pool.db_pool)
        .await
        .map_err(db_error)?
        .ok_or_else(|| MatrixError::not_found("Alias not found"))?;
    // Only the creator may delete the alias for now.
    if row.creator != auth.user_id {
        return Err(MatrixError::forbidden(
            "Only the alias creator may delete it",
        ));
    }
    MatrixRoomAliases::delete_by_id(request.room_alias.to_string())
        .exec(&pool.db_pool)
        .await
        .map_err(db_error)?;
    Ok(RumaResponse(alias::delete_alias::v3::Response::new()))
}

pub async fn room_aliases(
    State((pool, _)): State<MatrixState>,
    auth: MatrixAuth,
    Ruma { body: request }: Ruma<aliases::v3::Request>,
) -> Result<RumaResponse<aliases::v3::Response>, MatrixError> {
    authz::joined_power_context(&pool.db_pool, &request.room_id, &auth.mxid).await?;
    let rows = MatrixRoomAliases::find()
        .filter(matrix_room_aliases::Column::RoomId.eq(request.room_id.to_string()))
        .all(&pool.db_pool)
        .await
        .map_err(db_error)?;
    let aliases = rows
        .into_iter()
        .filter_map(|r| RoomAliasId::parse(r.alias).ok())
        .collect::<Vec<OwnedRoomAliasId>>();
    let response = aliases::v3::Response::new(aliases);
    Ok(RumaResponse(response))
}

pub fn configure_route() -> axum::Router<MatrixState> {
    axum::Router::new()
        .route("/rooms/{room_id}/kick", axum::routing::post(kick_user))
        .route("/rooms/{room_id}/ban", axum::routing::post(ban_user))
        .route("/rooms/{room_id}/unban", axum::routing::post(unban_user))
        .route("/rooms/{room_id}/forget", axum::routing::post(forget_room))
        .route(
            "/rooms/{room_id}/state/{event_type}/{state_key}",
            axum::routing::put(send_state_event_for_key),
        )
        .route(
            "/rooms/{room_id}/state/{event_type}",
            axum::routing::put(send_state_event_for_empty_key),
        )
        .route(
            "/rooms/{room_id}/redact/{event_id}/{txn_id}",
            axum::routing::put(redact_event),
        )
        .route("/rooms/{room_id}/members", axum::routing::get(members))
        .route(
            "/rooms/{room_id}/event/{event_id}",
            axum::routing::get(get_room_event),
        )
        .route("/rooms/{room_id}/aliases", axum::routing::get(room_aliases))
        .route(
            "/directory/room/{room_alias}",
            axum::routing::put(create_alias)
                .get(get_alias)
                .delete(delete_alias),
        )
}
