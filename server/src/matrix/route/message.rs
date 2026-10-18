//! `PUT /v3/rooms/{room_id}/send/{event_type}/{txn_id}` and
//! `GET /v3/rooms/{room_id}/messages`.

use axum::extract::State;
use ruma::api::client::message::{get_message_events, send_message_event};
use ruma::events::TimelineEventType;
use sea_orm::DatabaseConnection;

use crate::matrix::auth::{MatrixAuth, MatrixState};
use crate::matrix::error::MatrixError;
use crate::matrix::event::{self, RoomContext};
use crate::matrix::ruma_wrapper::{Ruma, RumaResponse};

const MAX_MESSAGES_LIMIT: u64 = 100;

/// Stream token helpers: `t{stream_ordering}`.
fn parse_token(token: &str) -> Option<i64> {
    token.strip_prefix('t')?.parse().ok()
}

pub async fn send_message_event(
    State((pool, shared)): State<MatrixState>,
    auth: MatrixAuth,
    Ruma { body: request }: Ruma<send_message_event::v3::Request>,
) -> Result<RumaResponse<send_message_event::v3::Response>, MatrixError> {
    require_joined(&pool.db_pool, &request.room_id, &auth.mxid).await?;

    // Replay protection: the same txn from the same device returns the
    // originally created event.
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
        let event_id = ruma::EventId::parse(event_id)
            .map_err(|e| MatrixError::unknown(format!("stored txn event id invalid: {e}")))?;
        return Ok(RumaResponse(send_message_event::v3::Response::new(
            event_id,
        )));
    }

    let room_version = event::room_version(&pool.db_pool, &request.room_id)
        .await
        .map_err(db_error)?
        .ok_or_else(|| MatrixError::not_found("Unknown room"))?;
    let server_name = ruma::ServerName::parse(shared.cfg().http_cfg.domain())
        .map_err(|e| MatrixError::unknown(format!("invalid server name: {e}")))?;

    let content = raw_content_to_canonical(&request.body)?;

    let event_id = event::create_message_event(
        &pool.db_pool,
        &RoomContext {
            room_id: request.room_id.clone(),
            room_version,
        },
        &auth.mxid,
        &TimelineEventType::from(request.event_type.clone()),
        content,
        None,
        &server_name,
    )
    .await?;

    event::save_txn(
        &pool.db_pool,
        auth.user_id,
        auth.device_id.as_str(),
        &request.room_id,
        request.txn_id.as_str(),
        &event_id,
    )
    .await
    .map_err(db_error)?;

    // Push the event to remote homeservers with members in this room.
    event::deliver_to_federation(&pool.db_pool, &server_name, &request.room_id, &event_id).await;

    Ok(RumaResponse(send_message_event::v3::Response::new(
        event_id,
    )))
}

pub async fn get_message_events(
    State((pool, _)): State<MatrixState>,
    auth: MatrixAuth,
    Ruma { body: request }: Ruma<get_message_events::v3::Request>,
) -> Result<RumaResponse<get_message_events::v3::Response>, MatrixError> {
    require_joined(&pool.db_pool, &request.room_id, &auth.mxid).await?;

    let limit = u64::from(request.limit).min(MAX_MESSAGES_LIMIT);

    let (rows, start_token) = match request.dir {
        ruma::api::Direction::Backward => {
            let end = request
                .from
                .as_deref()
                .and_then(parse_token)
                .unwrap_or(i64::MAX);
            let rows = event::room_events_before(&pool.db_pool, &request.room_id, end, limit)
                .await
                .map_err(db_error)?;
            (rows, format!("t{end}"))
        }
        ruma::api::Direction::Forward => {
            let start = request.from.as_deref().and_then(parse_token).unwrap_or(0);
            let rows = event::room_events_after(&pool.db_pool, &request.room_id, start, limit)
                .await
                .map_err(db_error)?;
            (rows, format!("t{start}"))
        }
    };

    // Room-version-11 PDUs don't embed the event id; client-facing events do.
    let chunk = rows
        .iter()
        .map(|r| {
            let mut json = r.event_json.clone();
            json["event_id"] = serde_json::Value::String(r.event_id.clone());
            serde_json::from_value(json)
        })
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| MatrixError::unknown(format!("stored event does not parse: {e}")))?;

    // The end token points at the oldest/newest returned event so the next
    // page starts exactly after/before the returned window.
    let end_token = rows
        .last()
        .map(|r| format!("t{}", r.stream_ordering))
        .filter(|_| !rows.is_empty());

    let mut response = get_message_events::v3::Response::new();
    response.start = start_token;
    response.end = end_token;
    response.chunk = chunk;
    Ok(RumaResponse(response))
}

/// Convert a raw event content payload to canonical JSON.
fn raw_content_to_canonical(
    raw: &ruma::serde::Raw<ruma::events::AnyMessageLikeEventContent>,
) -> Result<ruma::canonical_json::CanonicalJsonObject, MatrixError> {
    let value = serde_json::to_value(raw)
        .map_err(|e| MatrixError::not_json(format!("event content does not serialize: {e}")))?;
    ruma::canonical_json::CanonicalJsonValue::try_from(value)
        .ok()
        .and_then(|v| match v {
            ruma::canonical_json::CanonicalJsonValue::Object(o) => Some(o),
            _ => None,
        })
        .ok_or_else(|| MatrixError::not_json("event content must be a JSON object"))
}

async fn require_joined(
    db: &DatabaseConnection,
    room_id: &ruma::RoomId,
    user: &ruma::UserId,
) -> Result<(), MatrixError> {
    if !matches!(event::room_version(db, room_id).await, Ok(Some(_))) {
        return Err(MatrixError::not_found("Unknown room"));
    }
    match event::membership_of(db, room_id, user).await.as_deref() {
        Some("join") => Ok(()),
        _ => Err(MatrixError::forbidden("You are not joined to this room")),
    }
}

fn db_error(e: sea_orm::DbErr) -> MatrixError {
    tracing::error!("matrix message db error: {e:?}");
    MatrixError::unknown("Database error")
}

pub fn configure_route() -> axum::Router<MatrixState> {
    axum::Router::new()
        .route(
            "/rooms/{room_id}/send/{event_type}/{txn_id}",
            axum::routing::put(send_message_event),
        )
        .route(
            "/rooms/{room_id}/messages",
            axum::routing::get(get_message_events),
        )
}
