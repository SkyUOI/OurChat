//! Inbound federation endpoints under `/_matrix/key` and `/_matrix/federation`.

use axum::extract::State;
use ruma::api::federation::{
    discovery::get_remote_server_keys,
    discovery::get_server_keys,
    event::{get_event, get_room_state_ids},
    membership::{create_join_event, prepare_join_event},
};
use ruma::canonical_json::{CanonicalJsonObject, CanonicalJsonValue};
use ruma::events::TimelineEventType;
use ruma::serde::Raw;
use ruma::{EventId, MilliSecondsSinceUnixEpoch, RoomVersionId, UserId};

use crate::matrix::auth::MatrixState;
use crate::matrix::error::MatrixError;
use crate::matrix::event::{self, RoomContext};
use crate::matrix::federation::{FederationOrigin, keys};
use crate::matrix::ruma_wrapper::{Ruma, RumaResponse};

fn db_error(e: sea_orm::DbErr) -> MatrixError {
    tracing::error!("matrix federation db error: {e:?}");
    MatrixError::unknown("Database error")
}

fn our_server_name(shared: &crate::SharedData) -> Result<ruma::OwnedServerName, MatrixError> {
    ruma::ServerName::parse(shared.cfg().http_cfg.domain())
        .map_err(|e| MatrixError::unknown(format!("invalid server name: {e}")))
}

fn to_raw_value(
    value: &serde_json::Value,
) -> Result<Box<serde_json::value::RawValue>, MatrixError> {
    serde_json::value::to_raw_value(value)
        .map_err(|e| MatrixError::unknown(format!("serialization failed: {e}")))
}

fn canonical_int(v: i64) -> CanonicalJsonValue {
    CanonicalJsonValue::Integer(v.try_into().unwrap_or_else(|_| 0i32.into()))
}

// ---------------------------------------------------------------------------
// Key discovery (unauthenticated)
// ---------------------------------------------------------------------------

/// `GET /_matrix/key/v2/server` — publish our signing keys.
pub async fn get_server_keys(
    State((_, shared)): State<MatrixState>,
) -> Result<RumaResponse<get_server_keys::v2::Response>, MatrixError> {
    let name = our_server_name(&shared)?;
    let keys = keys::server_signing_keys(&name)?;
    let raw = Raw::from_json(to_raw_value(
        &serde_json::to_value(&keys)
            .map_err(|e| MatrixError::unknown(format!("serialization failed: {e}")))?,
    )?);
    Ok(RumaResponse(get_server_keys::v2::Response::new(raw)))
}

/// `GET /_matrix/key/v2/query/{serverName}` — minimal notary: serves our own
/// keys when asked about this server, otherwise whatever is cached.
pub async fn get_remote_server_keys(
    State((pool, shared)): State<MatrixState>,
    Ruma { body: request }: Ruma<get_remote_server_keys::v2::Request>,
) -> Result<RumaResponse<get_remote_server_keys::v2::Response>, MatrixError> {
    let our_name = our_server_name(&shared)?;
    let found = if request.server_name == our_name {
        keys::server_signing_keys(&our_name)?
    } else {
        // Notary requests must not trigger fetches of arbitrary servers in
        // this minimal implementation; serve the cache if present.
        match keys::cached_keys_only(&pool.db_pool, &request.server_name).await {
            Ok(Some(cached)) => cached,
            _ => {
                return Ok(RumaResponse(get_remote_server_keys::v2::Response::new(
                    vec![],
                )));
            }
        }
    };
    let raw = Raw::from_json(to_raw_value(
        &serde_json::to_value(&found)
            .map_err(|e| MatrixError::unknown(format!("serialization failed: {e}")))?,
    )?);
    Ok(RumaResponse(get_remote_server_keys::v2::Response::new(
        vec![raw],
    )))
}

// ---------------------------------------------------------------------------
// make_join
// ---------------------------------------------------------------------------

/// `GET /_matrix/federation/v1/make_join/{roomId}/{userId}` — build an
/// unsigned join-event template for a remote user.
pub async fn prepare_join_event(
    State((pool, _)): State<MatrixState>,
    origin: FederationOrigin,
    Ruma { body: request }: Ruma<prepare_join_event::v1::Request>,
) -> Result<RumaResponse<prepare_join_event::v1::Response>, MatrixError> {
    if request.user_id.server_name() != origin.0 {
        return Err(MatrixError::forbidden(
            "User does not belong to the requesting server",
        ));
    }
    let room_version = event::room_version(&pool.db_pool, &request.room_id)
        .await
        .map_err(db_error)?
        .ok_or_else(|| MatrixError::not_found("Unknown room"))?;

    if request.ver.is_empty() || !request.ver.contains(&room_version) {
        return Err(MatrixError::new_bad_request(
            "M_INCOMPATIBLE_ROOM_VERSION",
            "None of the requested room versions are supported by this room",
        ));
    }

    // Until federation invites exist (phase 9), only public rooms can be
    // joined by remote users.
    let join_rule = event::current_join_rule(&pool.db_pool, &request.room_id).await;
    if join_rule.as_deref() != Some("public") {
        return Err(MatrixError::forbidden(
            "This room does not accept remote joins (invite-only until federation invites exist)",
        ));
    }

    let extremities = event::forward_extremities(&pool.db_pool, &request.room_id)
        .await
        .map_err(db_error)?;
    let depth = extremities
        .iter()
        .map(|(_, d)| *d)
        .max()
        .map_or(0, |d| d + 1);
    let auth_ids = event::auth_event_ids_for(
        &pool.db_pool,
        &request.room_id,
        &TimelineEventType::RoomMember,
        Some(request.user_id.as_str()),
        &request.user_id,
    )
    .await
    .map_err(db_error)?;

    let mut stub: CanonicalJsonObject = Default::default();
    stub.insert(
        "auth_events".into(),
        CanonicalJsonValue::Array(
            auth_ids
                .iter()
                .map(|id| CanonicalJsonValue::String(id.clone()))
                .collect(),
        ),
    );
    stub.insert(
        "content".into(),
        CanonicalJsonValue::Object(
            [(
                "membership".to_owned(),
                CanonicalJsonValue::String("join".into()),
            )]
            .into_iter()
            .collect(),
        ),
    );
    stub.insert("depth".into(), canonical_int(depth));
    stub.insert(
        "origin_server_ts".into(),
        canonical_int(i64::from(MilliSecondsSinceUnixEpoch::now().get())),
    );
    stub.insert(
        "prev_events".into(),
        CanonicalJsonValue::Array(
            extremities
                .iter()
                .map(|(id, _)| CanonicalJsonValue::String(id.to_string()))
                .collect(),
        ),
    );
    stub.insert(
        "room_id".into(),
        CanonicalJsonValue::String(request.room_id.to_string()),
    );
    stub.insert(
        "sender".into(),
        CanonicalJsonValue::String(request.user_id.to_string()),
    );
    stub.insert(
        "state_key".into(),
        CanonicalJsonValue::String(request.user_id.to_string()),
    );
    stub.insert(
        "type".into(),
        CanonicalJsonValue::String("m.room.member".into()),
    );

    let mut response = prepare_join_event::v1::Response::new(to_raw_value(
        &serde_json::to_value(&stub)
            .map_err(|e| MatrixError::unknown(format!("serialization failed: {e}")))?,
    )?);
    response.room_version = Some(room_version);
    Ok(RumaResponse(response))
}

// ---------------------------------------------------------------------------
// send_join
// ---------------------------------------------------------------------------

/// `PUT /_matrix/federation/v2/send_join/{roomId}/{eventId}` — accept a
/// fully-signed join event from a remote server.
pub async fn create_join_event(
    State((pool, _)): State<MatrixState>,
    origin: FederationOrigin,
    Ruma { body: request }: Ruma<create_join_event::v2::Request>,
) -> Result<RumaResponse<create_join_event::v2::Response>, MatrixError> {
    let room_version = event::room_version(&pool.db_pool, &request.room_id)
        .await
        .map_err(db_error)?
        .ok_or_else(|| MatrixError::not_found("Unknown room"))?;
    let room = RoomContext {
        room_id: request.room_id.clone(),
        room_version,
    };

    let pdu: CanonicalJsonObject = serde_json::from_str(request.pdu.get())
        .map_err(|e| MatrixError::not_json(format!("invalid join event: {e}")))?;

    // Authorization: m.room.member join, sender == state_key, invited or a
    // public room (remote invites arrive in phase 9).
    let sender = pdu
        .get("sender")
        .and_then(|v| v.as_str())
        .and_then(|s| UserId::parse(s).ok())
        .ok_or_else(|| MatrixError::not_json("join event is missing sender"))?;
    let state_key = pdu
        .get("state_key")
        .and_then(|v| v.as_str())
        .unwrap_or_default();
    if sender.as_str() != state_key {
        return Err(MatrixError::forbidden("join sender must match state_key"));
    }
    if pdu.get("type").and_then(|v| v.as_str()) != Some("m.room.member") {
        return Err(MatrixError::forbidden("event is not a membership event"));
    }
    if pdu
        .get("content")
        .and_then(|c| match c {
            CanonicalJsonValue::Object(o) => Some(o),
            _ => None,
        })
        .and_then(|c| c.get("membership"))
        .and_then(|m| m.as_str())
        != Some("join")
    {
        return Err(MatrixError::forbidden(
            "event is not a join membership event",
        ));
    }
    let invited = matches!(
        event::membership_of(&pool.db_pool, &request.room_id, &sender)
            .await
            .as_deref(),
        Some("invite")
    );
    let public = matches!(event::current_join_rule(&pool.db_pool, &request.room_id).await, Some(rule) if rule == "public");
    if !invited && !public {
        return Err(MatrixError::forbidden("You are not invited to this room"));
    }

    let origin_keys = keys::remote_public_key_map(&pool.db_pool, &origin.0).await?;
    event::persist_foreign_event(&pool.db_pool, &room, &origin.0, pdu, &origin_keys).await?;

    // Respond with the room's current state and its auth chain.
    let state = event::current_state_events(&pool.db_pool, &request.room_id)
        .await
        .map_err(db_error)?
        .into_iter()
        .map(|e| to_raw_value(&e.event_json))
        .collect::<Result<Vec<_>, _>>()?;
    let auth_chain = event::auth_chain_events(&pool.db_pool, &request.room_id)
        .await
        .map_err(db_error)?
        .iter()
        .map(to_raw_value)
        .collect::<Result<Vec<_>, _>>()?;

    let mut room_state = create_join_event::v2::RoomState::new();
    room_state.auth_chain = auth_chain;
    room_state.state = state;
    Ok(RumaResponse(create_join_event::v2::Response::new(
        room_state,
    )))
}

// ---------------------------------------------------------------------------
// Event / state reads for other servers
// ---------------------------------------------------------------------------

pub async fn get_event(
    State((pool, shared)): State<MatrixState>,
    _origin: FederationOrigin,
    Ruma { body: request }: Ruma<get_event::v1::Request>,
) -> Result<RumaResponse<get_event::v1::Response>, MatrixError> {
    let row = event::find_room_event_any(&pool.db_pool, &request.event_id)
        .await
        .map_err(db_error)?
        .ok_or_else(|| MatrixError::not_found("Event not found"))?;
    let raw = to_raw_value(&row.event_json)?;
    Ok(RumaResponse(get_event::v1::Response::new(
        our_server_name(&shared)?,
        MilliSecondsSinceUnixEpoch::now(),
        raw,
    )))
}

pub async fn get_room_state_ids(
    State((pool, _)): State<MatrixState>,
    _origin: FederationOrigin,
    Ruma { body: request }: Ruma<get_room_state_ids::v1::Request>,
) -> Result<RumaResponse<get_room_state_ids::v1::Response>, MatrixError> {
    if event::room_version(&pool.db_pool, &request.room_id)
        .await
        .map_err(db_error)?
        .is_none()
    {
        return Err(MatrixError::not_found("Unknown room"));
    }
    let pdu_ids = event::current_state_events(&pool.db_pool, &request.room_id)
        .await
        .map_err(db_error)?
        .iter()
        .filter_map(|e| EventId::parse(e.event_id.as_str()).ok())
        .collect();
    let auth_chain_ids = event::auth_chain_ids(&pool.db_pool, &request.room_id)
        .await
        .map_err(db_error)?
        .into_iter()
        .filter_map(|id| EventId::parse(id).ok())
        .collect();
    let mut response = get_room_state_ids::v1::Response::new(vec![], vec![]);
    response.auth_chain_ids = auth_chain_ids;
    response.pdu_ids = pdu_ids;
    Ok(RumaResponse(response))
}

/// Key discovery routes (unauthenticated), mounted at /_matrix/key.
pub fn configure_key_route() -> axum::Router<MatrixState> {
    axum::Router::new()
        .route("/v2/server", axum::routing::get(get_server_keys))
        .route(
            "/v2/query/{server_name}",
            axum::routing::get(get_remote_server_keys),
        )
}

/// Federation routes, mounted at /_matrix/federation. The X-Matrix
/// middleware is applied at the top level (see `configure_matrix`) so that
/// signatures cover the full request path; axum `nest` strips the prefix
/// from the URI before inner layers run.
pub fn configure_route() -> axum::Router<MatrixState> {
    use axum::routing::get;
    axum::Router::new()
        .route("/v1/make_join/{room_id}/{user_id}", get(prepare_join_event))
        .route("/v1/event/{event_id}", get(get_event))
        .route("/v1/state_ids/{room_id}", get(get_room_state_ids))
        .route(
            "/v2/send_join/{room_id}/{event_id}",
            axum::routing::put(create_join_event),
        )
}

/// Suppress an unused-import warning for the room-version type used only in
/// doc position.
#[allow(unused)]
fn _unused(v: Option<RoomVersionId>) {}
