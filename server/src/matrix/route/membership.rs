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
    let content = RoomMemberEventContent::new(MembershipState::Invite);
    let event_id = event::create_state_event(
        &pool.db_pool,
        &room,
        &auth.mxid,
        &StateEventType::RoomMember,
        invitee.as_str(),
        to_canonical(&content)?,
        &server_name,
    )
    .await?;

    // Remote invitees: hand the signed invite to their homeserver (v2),
    // which countersigns and delivers it to the invitee.
    if invitee.server_name() != server_name {
        deliver_remote_invite(&pool.db_pool, &server_name, &room, &event_id, invitee).await?;
    }

    event::deliver_to_federation(&pool.db_pool, &server_name, &request.room_id, &event_id).await;
    Ok(RumaResponse(invite_user::v3::Response::new()))
}

/// Send a locally-created invite event to the invitee's homeserver and keep
/// the countersigned copy.
pub async fn deliver_remote_invite(
    db: &sea_orm::DatabaseConnection,
    our_name: &ruma::ServerName,
    room: &RoomContext,
    event_id: &ruma::EventId,
    invitee: &ruma::UserId,
) -> Result<(), MatrixError> {
    let row = event::find_room_event(db, &room.room_id, event_id)
        .await
        .map_err(db_error)?
        .ok_or_else(|| MatrixError::unknown("invite event disappeared"))?;

    let body = serde_json::json!({
        "room_version": room.room_version.as_str(),
        "event": row.event_json,
        "invite_room_state": [],
    });
    let response = crate::matrix::federation::outbound::signed_request(
        our_name,
        invitee.server_name(),
        "PUT",
        &format!(
            "/_matrix/federation/v2/invite/{}/{}",
            room.room_id, event_id
        ),
        Some(&body),
    )
    .await
    .map_err(|e| {
        tracing::warn!("remote invite delivery failed: {e}");
        MatrixError::unknown("Remote homeserver rejected the invite")
    })?;
    if !response.status().is_success() {
        return Err(MatrixError::unknown(
            "Remote homeserver rejected the invite",
        ));
    }
    Ok(())
}

pub async fn join_room(
    State((pool, shared)): State<MatrixState>,
    auth: MatrixAuth,
    Ruma { body: request }: Ruma<join_room_by_id::v3::Request>,
) -> Result<RumaResponse<join_room_by_id::v3::Response>, MatrixError> {
    let server_name = ruma::ServerName::parse(shared.cfg().http_cfg.domain())
        .map_err(|e| MatrixError::unknown(format!("invalid server name: {e}")))?;

    // A room we have no local copy of (never seen, or only a stub created
    // by an inbound invite) is remote: join it over federation.
    let room_known = event::room_version(&pool.db_pool, &request.room_id)
        .await
        .map_err(db_error)?
        .is_some();
    let local_create =
        room_known && event::room_has_local_create(&pool.db_pool, &request.room_id).await;
    if !local_create {
        return join_remote_room(&pool.db_pool, &server_name, &auth.mxid, &request.room_id)
            .await
            .map(|()| RumaResponse(join_room_by_id::v3::Response::new(request.room_id.clone())));
    }

    let room = room_context(&pool.db_pool, &request.room_id).await?;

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
    let event_id = event::create_state_event(
        &pool.db_pool,
        &room,
        &auth.mxid,
        &StateEventType::RoomMember,
        auth.mxid.as_str(),
        to_canonical(&content)?,
        &server_name,
    )
    .await?;
    event::deliver_to_federation(&pool.db_pool, &server_name, &request.room_id, &event_id).await;

    Ok(RumaResponse(join_room_by_id::v3::Response::new(
        request.room_id.clone(),
    )))
}

/// Join a room hosted on a remote server: make_join -> sign -> send_join,
/// then persist the returned state and our join event.
async fn join_remote_room(
    db: &sea_orm::DatabaseConnection,
    our_name: &ruma::ServerName,
    user: &ruma::UserId,
    room_id: &ruma::RoomId,
) -> Result<(), MatrixError> {
    // v11 room ids may omit the server part; joining those requires a via
    // hint from an invite, which we don't store yet.
    let destination = room_id
        .server_name()
        .ok_or_else(|| MatrixError::not_found("Cannot resolve the homeserver of this room id"))?
        .to_owned();

    // Negotiate a room version we support.
    let response = crate::matrix::federation::outbound::signed_request(
        our_name,
        &destination,
        "GET",
        &format!(
            "/_matrix/federation/v1/make_join/{}/{}?ver=11&ver=10",
            room_id, user
        ),
        None,
    )
    .await
    .map_err(|e| MatrixError::unknown(format!("make_join failed: {e}")))?;
    if !response.status().is_success() {
        return Err(MatrixError::forbidden("Remote server refused the join"));
    }
    let body: serde_json::Value = response
        .json()
        .await
        .map_err(|e| MatrixError::unknown(format!("invalid make_join response: {e}")))?;
    let room_version = body["room_version"]
        .as_str()
        .and_then(|v| v.parse::<ruma::RoomVersionId>().ok())
        .ok_or_else(|| MatrixError::unknown("make_join without a supported room version"))?;
    let rules = room_version
        .rules()
        .ok_or_else(|| MatrixError::unknown("unsupported room version"))?;

    let mut pdu: ruma::canonical_json::CanonicalJsonObject =
        serde_json::from_value(body["event"].clone())
            .map_err(|e| MatrixError::not_json(format!("invalid join template: {e}")))?;
    ruma::signatures::hash_and_sign_event(
        our_name.as_str(),
        &*crate::matrix::keys::MATRIX_SIGNING_KEY,
        &mut pdu,
        &rules.redaction,
    )
    .map_err(|e| MatrixError::unknown(format!("failed to sign join event: {e}")))?;
    let event_id = format!(
        "${}",
        ruma::signatures::reference_hash(&pdu, &rules).unwrap_or_default()
    );

    // send_join v2
    let response = crate::matrix::federation::outbound::signed_request(
        our_name,
        &destination,
        "PUT",
        &format!("/_matrix/federation/v2/send_join/{}/{}", room_id, event_id),
        Some(&serde_json::to_value(&pdu).unwrap_or_default()),
    )
    .await
    .map_err(|e| MatrixError::unknown(format!("send_join failed: {e}")))?;
    if !response.status().is_success() {
        return Err(MatrixError::unknown(
            "Remote server rejected the join event",
        ));
    }
    let body: serde_json::Value = response
        .json()
        .await
        .map_err(|e| MatrixError::unknown(format!("invalid send_join response: {e}")))?;

    // Register the room and persist the remote state (trusted from the
    // authenticated response), then our own signed join event. The room row
    // may already exist as a stub from the inbound invite.
    if event::room_version(db, room_id)
        .await
        .map_err(db_error)?
        .is_none()
    {
        event::insert_room(db, room_id, &room_version, 0)
            .await
            .map_err(db_error)?;
    }
    let room = RoomContext {
        room_id: room_id.to_owned(),
        room_version,
    };
    for key in ["state", "auth_chain"] {
        if let Some(events) = body[key].as_array() {
            for event_json in events {
                let Ok(pdu) = ruma::canonical_json::CanonicalJsonValue::try_from(
                    event_json.clone(),
                )
                .map(|v| match v {
                    ruma::canonical_json::CanonicalJsonValue::Object(o) => o,
                    _ => Default::default(),
                }) else {
                    continue;
                };
                let sender_server = pdu
                    .get("sender")
                    .and_then(|v| v.as_str())
                    .and_then(|s| ruma::UserId::parse(s).ok())
                    .map(|u| u.server_name().to_owned())
                    .unwrap_or_else(|| destination.clone());
                event::persist_foreign_event(db, &room, &sender_server, pdu, None).await?;
            }
        }
    }
    event::persist_foreign_event(db, &room, our_name, pdu, None).await?;
    Ok(())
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
