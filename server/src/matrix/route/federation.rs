//! Inbound federation endpoints under `/_matrix/key` and `/_matrix/federation`.

use axum::extract::State;
use ruma::api::federation::{
    discovery::get_remote_server_keys,
    discovery::get_server_keys,
    event::{get_event, get_room_state_ids},
    membership::{create_invite, create_join_event, prepare_join_event},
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
    event::persist_foreign_event(&pool.db_pool, &room, &origin.0, pdu, Some(&origin_keys)).await?;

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

// ---------------------------------------------------------------------------
// Inbound transactions
// ---------------------------------------------------------------------------

/// `PUT /_matrix/federation/v1/send/{txnId}` — receive a batch of PDUs and
/// EDUs from a remote server. PDUs for locally-known rooms are verified and
/// persisted; EDUs are accepted and ignored for now.
pub async fn send_transaction(
    State((pool, _)): State<MatrixState>,
    origin: FederationOrigin,
    axum::extract::Path(transaction_id): axum::extract::Path<String>,
    axum::Json(body): axum::Json<serde_json::Value>,
) -> Result<axum::response::Response, MatrixError> {
    // Transaction dedup across retries, keyed by (origin, txn id) through
    // the generic txn table (user 0 = federation origin transactions).
    let seen = event::find_txn_event_by_key(
        &pool.db_pool,
        0,
        origin.0.as_str(),
        "!fed-send",
        &transaction_id,
    )
    .await
    .map_err(db_error)?;
    if seen.is_some() {
        return Ok(axum::response::Response::new(axum::body::Body::from(
            r#"{"pdus":{}}"#,
        )));
    }
    event::save_txn_by_key(
        &pool.db_pool,
        0,
        origin.0.as_str(),
        "!fed-send",
        &transaction_id,
        None,
    )
    .await
    .map_err(db_error)?;

    let pdus = body
        .get("pdus")
        .and_then(|p| p.as_array())
        .cloned()
        .unwrap_or_default();
    let mut results = serde_json::Map::new();
    for pdu_value in pdus {
        let Ok(pdu) = ruma::canonical_json::CanonicalJsonValue::try_from(pdu_value.clone()).map(
            |v| match v {
                ruma::canonical_json::CanonicalJsonValue::Object(o) => o,
                _ => Default::default(),
            },
        ) else {
            continue;
        };
        let event_id = match handle_inbound_pdu(&pool.db_pool, &origin.0, pdu).await {
            Ok(id) => id,
            Err(e) => {
                // Soft-fail: report the error against the event's own id if
                // it carries a hash-derived one, else skip.
                tracing::warn!("inbound PDU rejected");
                let _ = &e;
                continue;
            }
        };
        results.insert(event_id, serde_json::json!({}));
    }

    let response = serde_json::json!({ "pdus": results });
    Ok(axum::response::Response::new(axum::body::Body::from(
        serde_json::to_vec(&response).unwrap_or_default(),
    )))
}

async fn handle_inbound_pdu(
    db: &sea_orm::DatabaseConnection,
    origin: &ruma::ServerName,
    pdu: ruma::canonical_json::CanonicalJsonObject,
) -> Result<String, MatrixError> {
    let room_id_str = pdu
        .get("room_id")
        .and_then(|v| v.as_str())
        .ok_or_else(|| MatrixError::new_bad_request("M_BAD_JSON", "pdu missing room_id"))?;
    let room_id = ruma::RoomId::parse(room_id_str)
        .map_err(|e| MatrixError::new_bad_request("M_BAD_JSON", &format!("bad room_id: {e}")))?;
    let Some(room_version) = event::room_version(db, &room_id).await.map_err(db_error)? else {
        // Unknown room: nothing to do.
        return Err(MatrixError::not_found("Unknown room"));
    };
    let room = RoomContext {
        room_id: room_id.clone(),
        room_version,
    };
    let key_map = keys::remote_public_key_map(db, origin).await?;
    let event_id = event::persist_foreign_event(db, &room, origin, pdu, Some(&key_map)).await?;
    Ok(event_id.to_string())
}

// ---------------------------------------------------------------------------
// Inbound invites (v2)
// ---------------------------------------------------------------------------

/// `PUT /_matrix/federation/v2/invite/{roomId}/{eventId}` — receive an
/// invite for one of our users, countersign it and queue it for their sync.
pub async fn create_invite(
    State((pool, shared)): State<MatrixState>,
    origin: FederationOrigin,
    Ruma { body: request }: Ruma<create_invite::v2::Request>,
) -> Result<RumaResponse<create_invite::v2::Response>, MatrixError> {
    let rules = request.room_version.rules().ok_or_else(|| {
        MatrixError::new_bad_request("M_INCOMPATIBLE_ROOM_VERSION", "unsupported room version")
    })?;

    let mut pdu: ruma::canonical_json::CanonicalJsonObject =
        serde_json::from_str(request.event.get())
            .map_err(|e| MatrixError::not_json(format!("invalid invite event: {e}")))?;

    // The invite must come from the inviting user's server.
    let sender = pdu
        .get("sender")
        .and_then(|v| v.as_str())
        .and_then(|s| ruma::UserId::parse(s).ok())
        .ok_or_else(|| MatrixError::not_json("invite event is missing sender"))?;
    if sender.server_name() != origin.0 {
        return Err(MatrixError::forbidden(
            "invite sender does not match the request origin",
        ));
    }
    let state_key = pdu
        .get("state_key")
        .and_then(|v| v.as_str())
        .and_then(|s| ruma::UserId::parse(s).ok())
        .ok_or_else(|| MatrixError::not_json("invite event has no target"))?;
    if state_key.server_name() != our_server_name(&shared)? {
        return Err(MatrixError::forbidden("invite target is not a local user"));
    }
    let is_invite = pdu
        .get("content")
        .and_then(|c| match c {
            ruma::canonical_json::CanonicalJsonValue::Object(o) => Some(o),
            _ => None,
        })
        .and_then(|c| c.get("membership"))
        .and_then(|m| m.as_str())
        == Some("invite");
    if !is_invite {
        return Err(MatrixError::forbidden("event is not an invite"));
    }

    // Verify the inviting server's signature before countersigning.
    let origin_keys = keys::remote_public_key_map(&pool.db_pool, &origin.0).await?;
    ruma::signatures::verify_event(&origin_keys, &pdu, &rules).map_err(|e| {
        tracing::warn!("inbound invite verification failed: {e:?}");
        MatrixError::forbidden("invite failed signature verification")
    })?;

    // Countersign with our key.
    ruma::signatures::sign_event(
        our_server_name(&shared)?.as_str(),
        &*crate::matrix::keys::MATRIX_SIGNING_KEY,
        &mut pdu,
        &rules.redaction,
    )
    .map_err(|e| MatrixError::unknown(format!("failed to countersign invite: {e}")))?;

    // Create a stub room record if this server has never seen the room.
    if event::room_version(&pool.db_pool, &request.room_id)
        .await
        .map_err(db_error)?
        .is_none()
    {
        // Resolve a local creator if possible; 0 otherwise (stub room).
        let creator = event::local_user_id_of(&pool.db_pool, &state_key)
            .await
            .unwrap_or_default();
        event::insert_room(
            &pool.db_pool,
            &request.room_id,
            &request.room_version,
            creator,
        )
        .await
        .map_err(db_error)?;
    }
    let room = RoomContext {
        room_id: request.room_id.clone(),
        room_version: request.room_version.clone(),
    };

    // Persist the countersigned invite. It is an outlier in a room we have
    // no state for, so signature verification is skipped on the persisted
    // copy (already done above) and the membership cache is what sync reads.
    let event_id = event::persist_foreign_event(
        &pool.db_pool,
        &room,
        &origin.0,
        pdu.clone(),
        std::option::Option::None,
    )
    .await?;

    // The invite itself serves as the (only) stripped state for the invitee.
    event::upsert_room_state(
        &pool.db_pool,
        &request.room_id,
        "m.room.member",
        state_key.as_str(),
        &event_id,
    )
    .await
    .map_err(db_error)?;

    let raw = serde_json::value::to_raw_value(&serde_json::to_value(&pdu).unwrap_or_default())
        .map_err(|e| MatrixError::unknown(format!("serialization failed: {e}")))?;
    Ok(RumaResponse(create_invite::v2::Response::new(raw)))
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
        .route(
            "/v1/send/{transaction_id}",
            axum::routing::put(send_transaction),
        )
        .route(
            "/v2/invite/{room_id}/{event_id}",
            axum::routing::put(create_invite),
        )
}

/// Suppress an unused-import warning for the room-version type used only in
/// doc position.
#[allow(unused)]
fn _unused(v: Option<RoomVersionId>) {}
