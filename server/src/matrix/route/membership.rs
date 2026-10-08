//! `POST /v3/rooms/{room_id}/invite|join|leave`.

use axum::extract::State;
use ruma::api::client::membership::{invite_user, join_room_by_id, leave_room};
use ruma::events::StateEventType;
use ruma::events::room::member::{MembershipState, RoomMemberEventContent};
use sea_orm::DatabaseConnection;

use crate::matrix::auth::{MatrixAuth, MatrixState};
use crate::matrix::error::MatrixError;
use crate::matrix::event::{self, RoomContext};
use crate::matrix::ruma_wrapper::{Ruma, RumaResponse};

fn db_error(e: sea_orm::DbErr) -> MatrixError {
    tracing::error!("matrix membership db error: {e:?}");
    MatrixError::unknown("Database error")
}

/// Load room context (room must exist), returning version.
async fn room_context(
    db: &DatabaseConnection,
    room_id: &ruma::RoomId,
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

pub async fn invite_user(
    State((pool, shared)): State<MatrixState>,
    auth: MatrixAuth,
    Ruma { body: request }: Ruma<invite_user::v3::Request>,
) -> Result<RumaResponse<invite_user::v3::Response>, MatrixError> {
    let room = room_context(&pool.db_pool, &request.room_id).await?;

    // Inviter must be joined and hold the required power level.
    match event::membership_of(&pool.db_pool, &request.room_id, &auth.mxid)
        .await
        .as_deref()
    {
        Some("join") => {}
        _ => return Err(MatrixError::forbidden("You are not joined to this room")),
    }
    let power_levels = event::power_levels_content(&pool.db_pool, &request.room_id)
        .await
        .map_err(db_error)?;
    let required = event::required_power_level(power_levels.as_ref(), "invite");
    let actual = event::effective_power_level(power_levels.as_ref(), &auth.mxid);
    if actual < required {
        return Err(MatrixError::forbidden("Insufficient power level to invite"));
    }

    // Only local users can be invited until federation exists.
    let server_name = ruma::ServerName::parse(shared.cfg().http_cfg.domain())
        .map_err(|e| MatrixError::unknown(format!("invalid server name: {e}")))?;
    let invitee = match &request.recipient {
        ruma::api::client::membership::invite_user::v3::InvitationRecipient::UserId(id) => {
            &id.user_id
        }
        _ => {
            return Err(MatrixError::forbidden(
                "Third-party invites are not supported",
            ));
        }
    };
    if invitee.server_name() != server_name {
        return Err(MatrixError::forbidden(
            "Inviting users on other homeservers requires federation support",
        ));
    }

    let content = RoomMemberEventContent::new(MembershipState::Invite);
    event::create_state_event(
        &pool.db_pool,
        &room,
        &auth.mxid,
        &StateEventType::RoomMember,
        invitee.as_str(),
        to_canonical(&content)?,
        &server_name,
    )
    .await?;

    Ok(RumaResponse(invite_user::v3::Response::new()))
}

pub async fn join_room(
    State((pool, shared)): State<MatrixState>,
    auth: MatrixAuth,
    Ruma { body: request }: Ruma<join_room_by_id::v3::Request>,
) -> Result<RumaResponse<join_room_by_id::v3::Response>, MatrixError> {
    let room = room_context(&pool.db_pool, &request.room_id).await?;
    let server_name = ruma::ServerName::parse(shared.cfg().http_cfg.domain())
        .map_err(|e| MatrixError::unknown(format!("invalid server name: {e}")))?;

    let membership = event::membership_of(&pool.db_pool, &request.room_id, &auth.mxid).await;
    match membership.as_deref() {
        // Idempotent re-joins.
        Some("join") => {
            return Ok(RumaResponse(join_room_by_id::v3::Response::new(
                request.room_id.clone(),
            )));
        }
        // Either invited, or joining a public room.
        Some("invite") => {}
        _ => {
            let join_rule = current_join_rule(&pool.db_pool, &request.room_id).await;
            if join_rule.as_deref() != Some("public") {
                return Err(MatrixError::forbidden("You are not invited to this room"));
            }
        }
    }

    let content = RoomMemberEventContent::new(MembershipState::Join);
    event::create_state_event(
        &pool.db_pool,
        &room,
        &auth.mxid,
        &StateEventType::RoomMember,
        auth.mxid.as_str(),
        to_canonical(&content)?,
        &server_name,
    )
    .await?;

    Ok(RumaResponse(join_room_by_id::v3::Response::new(
        request.room_id.clone(),
    )))
}

pub async fn leave_room(
    State((pool, shared)): State<MatrixState>,
    auth: MatrixAuth,
    Ruma { body: request }: Ruma<leave_room::v3::Request>,
) -> Result<RumaResponse<leave_room::v3::Response>, MatrixError> {
    let room = room_context(&pool.db_pool, &request.room_id).await?;
    let server_name = ruma::ServerName::parse(shared.cfg().http_cfg.domain())
        .map_err(|e| MatrixError::unknown(format!("invalid server name: {e}")))?;

    match event::membership_of(&pool.db_pool, &request.room_id, &auth.mxid)
        .await
        .as_deref()
    {
        Some("join") | Some("invite") => {}
        // Leaving a room you're not in is a no-op per spec.
        _ => return Ok(RumaResponse(leave_room::v3::Response::new())),
    }

    let content = RoomMemberEventContent::new(MembershipState::Leave);
    event::create_state_event(
        &pool.db_pool,
        &room,
        &auth.mxid,
        &StateEventType::RoomMember,
        auth.mxid.as_str(),
        to_canonical(&content)?,
        &server_name,
    )
    .await?;

    Ok(RumaResponse(leave_room::v3::Response::new()))
}

/// Current m.room.join_rules join_rule value, e.g. "public" / "invite".
async fn current_join_rule(db: &DatabaseConnection, room_id: &ruma::RoomId) -> Option<String> {
    let state = event::current_state_events(db, room_id).await.ok()?;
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

fn to_canonical<T: serde::Serialize>(
    value: &T,
) -> Result<ruma::canonical_json::CanonicalJsonObject, MatrixError> {
    let json = serde_json::to_value(value)
        .map_err(|e| MatrixError::unknown(format!("failed to serialize content: {e}")))?;
    match ruma::canonical_json::CanonicalJsonValue::try_from(json) {
        Ok(ruma::canonical_json::CanonicalJsonValue::Object(o)) => Ok(o),
        _ => Err(MatrixError::unknown(
            "content is not canonical-JSON compatible",
        )),
    }
}

pub fn configure_route() -> axum::Router<MatrixState> {
    axum::Router::new()
        .route("/rooms/{room_id}/invite", axum::routing::post(invite_user))
        .route("/rooms/{room_id}/join", axum::routing::post(join_room))
        .route("/rooms/{room_id}/leave", axum::routing::post(leave_room))
}
