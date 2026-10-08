//! `GET /v3/sync` — initial and incremental sync with long-polling.
//!
//! Sync tokens are `s{stream_ordering}` pointing at the global event stream
//! (Synapse-style stream positions). Long polling waits for the global
//! stream to advance, then rebuilds the response.

use std::time::Duration;

use axum::extract::State;

use ruma::api::client::sync::sync_events;
use ruma::events::AnyStrippedStateEvent;
use ruma::{OwnedRoomId, RoomId};
use sea_orm::DatabaseConnection;

use crate::matrix::auth::{MatrixAuth, MatrixState};
use crate::matrix::error::MatrixError;
use crate::matrix::event::{self, TimelineEventRow};
use crate::matrix::ruma_wrapper::{Ruma, RumaResponse};

/// How many timeline events a room section returns per sync.
const TIMELINE_LIMIT: u64 = 20;
const POLL_INTERVAL: Duration = Duration::from_millis(200);

pub async fn sync_events(
    State((pool, _)): State<MatrixState>,
    auth: MatrixAuth,
    Ruma { body: request }: Ruma<sync_events::v3::Request>,
) -> Result<RumaResponse<sync_events::v3::Response>, MatrixError> {
    let since = request.since.as_deref().and_then(parse_sync_token);

    // Long-poll until the global stream advances past `since`.
    if let (Some(since), Some(timeout)) = (since, request.timeout) {
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            let max = event::max_stream_ordering(&pool.db_pool)
                .await
                .map_err(db_error)?;
            if max > since || tokio::time::Instant::now() >= deadline {
                break;
            }
            tokio::time::sleep(POLL_INTERVAL).await;
        }
    }

    let next_batch_pos = event::max_stream_ordering(&pool.db_pool)
        .await
        .map_err(db_error)?;
    let mut response = sync_events::v3::Response::new(format!("s{next_batch_pos}"));

    // Joined rooms.
    let joined = event::joined_room_ids(&pool.db_pool, &auth.mxid)
        .await
        .map_err(db_error)?;
    for room_id in joined {
        let Some(room_id) = parse_room_id(&room_id) else {
            continue;
        };
        let Some(joined_room) = joined_room_section(&pool.db_pool, &room_id, since)
            .await
            .map_err(db_error)?
        else {
            continue;
        };
        response.rooms.join.insert(room_id, joined_room);
    }

    // Invited rooms (stripped state only).
    let invited = event::invited_room_ids(&pool.db_pool, &auth.mxid, since)
        .await
        .map_err(db_error)?;
    for room_id in invited {
        let Some(room_id) = parse_room_id(&room_id) else {
            continue;
        };
        let stripped = stripped_state(&pool.db_pool, &room_id)
            .await
            .map_err(db_error)?;
        let mut invited_room = sync_events::v3::InvitedRoom::new();
        invited_room.invite_state.events = stripped;
        response.rooms.invite.insert(room_id, invited_room);
    }

    // Left/banned rooms (incremental only): show the leave in the timeline
    // once, so clients can drop the room.
    if let Some(since) = since {
        let left = event::left_room_ids(&pool.db_pool, &auth.mxid, since)
            .await
            .map_err(db_error)?;
        for room_id in left {
            let Some(room_id) = parse_room_id(&room_id) else {
                continue;
            };
            let rows = event::room_events_after(&pool.db_pool, &room_id, since, TIMELINE_LIMIT)
                .await
                .map_err(db_error)?;
            if rows.is_empty() {
                continue;
            }
            let mut left_room = sync_events::v3::LeftRoom::new();
            left_room.timeline.events = rows
                .iter()
                .map(sync_event)
                .collect::<Result<Vec<_>, _>>()
                .unwrap_or_default();
            response.rooms.leave.insert(room_id, left_room);
        }
    }

    // To-device messages: delivered once, then dropped.
    let to_device =
        super::e2ee::drain_to_device_messages(&pool.db_pool, &auth.mxid, auth.device_id.as_str())
            .await
            .map_err(db_error)?;
    for json in to_device {
        if let Ok(raw) =
            serde_json::from_value::<ruma::serde::Raw<ruma::events::AnyToDeviceEvent>>(json)
        {
            response.to_device.events.push(raw);
        }
    }
    // One-time key counts so clients keep their OTK pool topped up.
    let counts =
        super::e2ee::one_time_key_counts(&pool.db_pool, &auth.mxid, auth.device_id.as_str())
            .await
            .map_err(db_error)?;
    response.device_one_time_keys_count = counts;

    // Global and per-room account data (including m.tag).
    let account_data = super::config_data::account_data_events(&pool.db_pool, auth.user_id)
        .await
        .map_err(db_error)?;
    for (room_id, data_type, content) in account_data {
        let raw = match serde_json::from_value::<
            ruma::serde::Raw<ruma::events::AnyGlobalAccountDataEvent>,
        >(serde_json::json!({ "type": data_type, "content": content }))
        {
            Ok(raw) => raw,
            Err(_) => continue,
        };
        if room_id.is_empty() {
            response.account_data.events.push(raw);
        } else if let Some(joined_room) = ruma::RoomId::parse(room_id)
            .ok()
            .and_then(|id| response.rooms.join.get_mut(&id))
        {
            let raw = serde_json::from_value::<
                ruma::serde::Raw<ruma::events::AnyRoomAccountDataEvent>,
            >(serde_json::json!({ "type": data_type, "content": content }))
            .ok();
            if let Some(raw) = raw {
                joined_room.account_data.events.push(raw);
            }
        }
    }
    // Room tags surface as the m.tag room account data event.
    let joined_ids = response
        .rooms
        .join
        .keys()
        .map(|r| r.to_string())
        .collect::<Vec<_>>();
    for room_id in joined_ids {
        let tags = super::config_data::room_tags(&pool.db_pool, auth.user_id, &room_id)
            .await
            .map_err(db_error)?;
        if tags.is_empty() {
            continue;
        }
        let tag_map = serde_json::Map::from_iter(tags);
        if let Ok(raw) =
            serde_json::from_value::<ruma::serde::Raw<ruma::events::AnyRoomAccountDataEvent>>(
                serde_json::json!({ "type": "m.tag", "content": { "tags": tag_map } }),
            )
            && let Some(room) = RoomId::parse(&room_id)
                .ok()
                .and_then(|id| response.rooms.join.get_mut(&id))
        {
            room.account_data.events.push(raw);
        }
    }

    Ok(RumaResponse(response))
}

/// Build the join section for one room; `None` when there is nothing new.
async fn joined_room_section(
    db: &DatabaseConnection,
    room_id: &RoomId,
    since: Option<i64>,
) -> Result<Option<sync_events::v3::JoinedRoom>, sea_orm::DbErr> {
    let timeline_rows = match since {
        None => {
            // Initial sync: the most recent events, oldest first.
            let mut rows = event::room_events_before(db, room_id, i64::MAX, TIMELINE_LIMIT).await?;
            rows.reverse();
            rows
        }
        Some(since) => event::room_events_after(db, room_id, since, TIMELINE_LIMIT).await?,
    };
    // On an incremental sync with no new events the room is simply absent.
    if since.is_some() && timeline_rows.is_empty() {
        return Ok(None);
    }

    let mut room = sync_events::v3::JoinedRoom::new();

    // State before the timeline start (initial sync only; for incremental
    // syncs state changes are part of the timeline itself).
    if since.is_none() {
        let timeline_start = timeline_rows
            .first()
            .map(|r| r.stream_ordering)
            .unwrap_or(i64::MAX);
        let mut state_events = sync_events::v3::StateEvents::new();
        let state_rows = event::current_state_events(db, room_id).await?;
        for row in state_rows {
            let stream = event::event_stream_ordering(db, room_id, &row.event_id).await?;
            if stream >= timeline_start {
                continue;
            }
            let mut json = row.event_json;
            json["event_id"] = serde_json::Value::String(row.event_id.clone());
            if let Ok(raw) =
                serde_json::from_value::<ruma::serde::Raw<ruma::events::AnySyncStateEvent>>(json)
            {
                state_events.events.push(raw);
            }
        }
        room.state = sync_events::v3::State::Before(state_events);
        room.timeline.limited = true;
    }

    room.timeline.prev_batch = timeline_rows
        .first()
        .map(|r| format!("t{}", r.stream_ordering));
    room.timeline.events = timeline_rows
        .iter()
        .map(sync_event)
        .collect::<Result<Vec<_>, _>>()
        .unwrap_or_default();

    Ok(Some(room))
}

/// Convert a stored PDU to a sync timeline event: add the event id, drop the
/// room id (sync events are scoped by their room section).
fn sync_event(
    row: &TimelineEventRow,
) -> Result<ruma::serde::Raw<ruma::events::AnySyncTimelineEvent>, serde_json::Error> {
    let mut json = row.event_json.clone();
    json["event_id"] = serde_json::Value::String(row.event_id.clone());
    if let Some(obj) = json.as_object_mut() {
        obj.remove("room_id");
    }
    serde_json::from_value(json)
}

/// The state events an invitee may see: create, join rules, name, avatar,
/// canonical alias, encryption, and the member events of the parties.
async fn stripped_state(
    db: &DatabaseConnection,
    room_id: &RoomId,
) -> Result<Vec<ruma::serde::Raw<AnyStrippedStateEvent>>, sea_orm::DbErr> {
    const STRIPPED_TYPES: [&str; 6] = [
        "m.room.create",
        "m.room.join_rules",
        "m.room.name",
        "m.room.avatar",
        "m.room.canonical_alias",
        "m.room.encryption",
    ];
    let state = event::current_state_events(db, room_id).await?;
    let mut events = vec![];
    for row in state {
        let is_member = row.event_type == "m.room.member";
        if !is_member && !STRIPPED_TYPES.contains(&row.event_type.as_str()) {
            continue;
        }
        let mut json: serde_json::Value = serde_json::Value::Object(
            [
                (
                    "type".to_owned(),
                    serde_json::Value::String(row.event_type.clone()),
                ),
                (
                    "state_key".to_owned(),
                    serde_json::Value::String(row.state_key.clone().unwrap_or_default()),
                ),
                ("content".to_owned(), strip_content(&row.event_json)),
            ]
            .into_iter()
            .collect(),
        );
        if let Some(sender) = row.event_json.get("sender") {
            json["sender"] = sender.clone();
        }
        if let Ok(raw) = serde_json::from_value::<ruma::serde::Raw<AnyStrippedStateEvent>>(json) {
            events.push(raw);
        }
    }
    Ok(events)
}

fn strip_content(event_json: &serde_json::Value) -> serde_json::Value {
    event_json
        .get("content")
        .cloned()
        .unwrap_or(serde_json::Value::Object(Default::default()))
}

fn parse_sync_token(token: &str) -> Option<i64> {
    token.strip_prefix('s')?.parse().ok()
}

fn parse_room_id(room_id: &str) -> Option<OwnedRoomId> {
    RoomId::parse(room_id).ok()
}

fn db_error(e: sea_orm::DbErr) -> MatrixError {
    tracing::error!("matrix sync db error: {e:?}");
    MatrixError::unknown("Database error")
}

pub fn configure_route() -> axum::Router<MatrixState> {
    axum::Router::new().route("/sync", axum::routing::get(sync_events))
}
