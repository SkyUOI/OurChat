use std::time::Duration;

use base::{constants::ID, database::DbPool};
use migration::predefined::PredefinedServerManagementPermission::ViewMonitoring;
use pb::service::server_manage::operations::v1::{
    AuditEvent, GetPanelStatusRequest, GetPanelStatusResponse, ListAuditEventsRequest,
    ListAuditEventsResponse,
};
use redis::AsyncCommands;
use tonic::{Request, Response, Status};

use crate::{
    db::redis_mappings::redis_key,
    process::{check_server_manage_permission, error_msg::SERVER_ERROR},
    server::ServerManageServiceProvider,
};

const AUDIT_ENTRIES: isize = 500;
const PROBE_TIMEOUT: Duration = Duration::from_secs(2);

#[derive(serde::Serialize, serde::Deserialize)]
struct StoredEvent {
    timestamp: i64,
    actor: u64,
    action: String,
    target: Option<u64>,
}

pub async fn get_panel_status(
    server: &ServerManageServiceProvider,
    request: Request<GetPanelStatusRequest>,
) -> Result<Response<GetPanelStatusResponse>, Status> {
    check_server_manage_permission(&request, ViewMonitoring, &server.db).await?;
    let mut redis = server.db.redis();
    let ping = redis::cmd("PING");
    let (postgres, redis, rabbitmq) = tokio::join!(
        tokio::time::timeout(PROBE_TIMEOUT, server.db.db_pool.ping()),
        tokio::time::timeout(PROBE_TIMEOUT, ping.query_async::<String>(&mut redis)),
        tokio::time::timeout(PROBE_TIMEOUT, server.rabbitmq.get()),
    );
    Ok(Response::new(GetPanelStatusResponse {
        maintaining: server.shared_data.get_maintaining(),
        postgresql_healthy: matches!(postgres, Ok(Ok(()))),
        redis_healthy: matches!(redis, Ok(Ok(pong)) if pong == "PONG"),
        rabbitmq_healthy: matches!(rabbitmq, Ok(Ok(connection)) if connection.status().connected()),
    }))
}

pub async fn record_audit(db: &DbPool, actor: ID, action: &str, target: Option<u64>) {
    let event = StoredEvent {
        timestamp: chrono::Utc::now().timestamp(),
        actor: actor.into(),
        action: action.to_owned(),
        target,
    };
    let key = redis_key!("panel_audit");
    let result = async {
        let json = serde_json::to_string(&event)?;
        redis::pipe()
            .atomic()
            .lpush(&key, json)
            .ignore()
            .ltrim(&key, 0, AUDIT_ENTRIES - 1)
            .ignore()
            .query_async::<()>(&mut db.redis())
            .await?;
        anyhow::Ok(())
    };
    if !matches!(
        tokio::time::timeout(PROBE_TIMEOUT, result).await,
        Ok(Ok(()))
    ) {
        tracing::warn!(action, "Could not record management audit event");
    }
}

pub async fn list_audit_events(
    server: &ServerManageServiceProvider,
    request: Request<ListAuditEventsRequest>,
) -> Result<Response<ListAuditEventsResponse>, Status> {
    check_server_manage_permission(&request, ViewMonitoring, &server.db).await?;
    let request = request.into_inner();
    let size = if request.page_size == 0 {
        20
    } else {
        request.page_size.min(100)
    };
    let skip = request.page.saturating_sub(1).saturating_mul(size) as usize;
    let stored: Vec<String> = server
        .db
        .redis()
        .lrange(redis_key!("panel_audit"), 0, AUDIT_ENTRIES - 1)
        .await
        .map_err(|error| {
            tracing::error!(?error, "Could not read management audit events");
            Status::internal(SERVER_ERROR)
        })?;
    let matching: Vec<_> = stored
        .iter()
        .filter_map(|json| serde_json::from_str::<StoredEvent>(json).ok())
        .filter(|event| {
            request
                .action
                .as_ref()
                .is_none_or(|action| action == &event.action)
        })
        .collect();
    let total_count = matching.len() as u32;
    let events = matching
        .into_iter()
        .skip(skip)
        .take(size as usize)
        .map(|event| AuditEvent {
            occurred_at: Some(pb::google::protobuf::Timestamp {
                seconds: event.timestamp,
                nanos: 0,
            }),
            actor_id: event.actor,
            action: event.action,
            target_id: event.target,
        })
        .collect();
    Ok(Response::new(ListAuditEventsResponse {
        events,
        total_count,
    }))
}
