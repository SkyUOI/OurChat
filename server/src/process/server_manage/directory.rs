use base::constants::ID;
use entities::{friend, session, session_relation, user, user_role_relation};
use migration::predefined::{AccountStatus, PredefinedRoles, PredefinedServerManagementPermission};
use pb::service::{
    ourchat::session::get_session_info::v1::QueryValues,
    server_manage::{
        session_manage::v1::{ListSessionsRequest, ListSessionsResponse, SessionType},
        user_manage::v1::{ListUsersRequest, ListUsersResponse, UserInfo},
    },
};
use redis::AsyncCommands;
use sea_orm::{
    ColumnTrait, EntityTrait, PaginatorTrait, QueryFilter, QueryOrder, QuerySelect, QueryTrait,
    sea_query::{Expr, Func},
};
use tonic::{Request, Response, Status};

use crate::{
    db::redis_mappings::map_server_ban_to_redis,
    process::{
        check_server_manage_permission, error_msg::SERVER_ERROR,
        session::get_session_info::project_session,
    },
    server::ServerManageServiceProvider,
};

const BANNED: i32 = 2;

fn pagination(page: u32, size: u32) -> (u32, u32) {
    (page.max(1), if size == 0 { 20 } else { size.min(100) })
}

fn internal(error: impl std::fmt::Debug) -> Status {
    tracing::error!(?error, "management directory query failed");
    Status::internal(SERVER_ERROR)
}

fn time_range(
    after: Option<pb::google::protobuf::Timestamp>,
    before: Option<pb::google::protobuf::Timestamp>,
) -> Result<
    (
        Option<pb::time::TimeStampUtc>,
        Option<pb::time::TimeStampUtc>,
    ),
    Status,
> {
    let after = after
        .map(TryInto::try_into)
        .transpose()
        .map_err(|_| Status::invalid_argument("Invalid start time"))?;
    let before = before
        .map(TryInto::try_into)
        .transpose()
        .map_err(|_| Status::invalid_argument("Invalid end time"))?;
    if matches!((after, before), (Some(a), Some(b)) if a > b) {
        return Err(Status::invalid_argument("Start time is after end time"));
    }
    Ok((after, before))
}

fn literal_pattern(value: &str) -> String {
    format!(
        "%{}%",
        value
            .replace('\\', "\\\\")
            .replace('%', "\\%")
            .replace('_', "\\_")
    )
}

pub async fn list_users(
    server: &ServerManageServiceProvider,
    request: Request<ListUsersRequest>,
) -> Result<Response<ListUsersResponse>, Status> {
    use PredefinedServerManagementPermission::ViewUsers;
    check_server_manage_permission(&request, ViewUsers, &server.db).await?;
    let request = request.into_inner();
    let (page, page_size) = request
        .pagination
        .map_or_else(|| pagination(0, 0), |p| pagination(p.page, p.page_size));
    let filter = request.filter.unwrap_or_default();
    let (after, before) = time_range(filter.registered_after, filter.registered_before)?;
    let mut query = user::Entity::find();
    if let Some(email) = filter.email.filter(|s| !s.is_empty()) {
        query = query.filter(Expr::cust_with_exprs(
            "LOWER($1) LIKE LOWER($2)",
            [
                Expr::col(user::Column::Email),
                Expr::val(literal_pattern(&email)),
            ],
        ));
    }
    if let Some(name) = filter.user_name.filter(|s| !s.is_empty()) {
        query = query.filter(Expr::cust_with_exprs(
            "LOWER($1) LIKE LOWER($2)",
            [
                Expr::col(user::Column::Name),
                Expr::val(literal_pattern(&name)),
            ],
        ));
    }
    if let Some(after) = after {
        query = query.filter(user::Column::Time.gte(after));
    }
    if let Some(before) = before {
        query = query.filter(user::Column::Time.lte(before));
    }

    let mut redis = server.db.redis();
    match filter.account_status {
        Some(status @ (0 | BANNED)) => {
            let example = map_server_ban_to_redis(ID(0));
            let prefix = example.strip_suffix('0').unwrap_or(&example);
            let mut pattern = prefix.replace('\\', "\\\\");
            for wildcard in ['*', '?', '[', ']'] {
                pattern = pattern.replace(wildcard, &format!("\\{wildcard}"));
            }
            pattern.push('*');
            let mut keys = redis
                .scan_match::<_, String>(pattern)
                .await
                .map_err(internal)?;
            let mut banned = Vec::new();
            while let Some(key) = keys.next_item().await {
                let key = key.map_err(internal)?;
                if let Some(id) = key
                    .strip_prefix(prefix)
                    .and_then(|key| key.parse::<i64>().ok())
                {
                    banned.push(id);
                }
            }
            query = query.filter(user::Column::AccountStatus.eq(i32::from(AccountStatus::Active)));
            query = if status == BANNED {
                query.filter(user::Column::Id.is_in(banned))
            } else {
                query.filter(user::Column::Id.is_not_in(banned))
            };
        }
        Some(1) => {
            query = query.filter(user::Column::AccountStatus.eq(i32::from(AccountStatus::Deleted)))
        }
        Some(_) => return Err(Status::invalid_argument("Unknown account status")),
        None => {}
    }

    let db = &server.db.db_pool;
    let pag = query
        .order_by_desc(user::Column::Time)
        .order_by_desc(user::Column::Id)
        .paginate(db, u64::from(page_size));
    let total_count = pag.num_items().await.map_err(internal)?;
    let users = pag
        .fetch_page(u64::from(page - 1))
        .await
        .map_err(internal)?;
    let ids: Vec<_> = users.iter().map(|u| u.id).collect();
    let mut counts = std::collections::HashMap::new();
    let mut bans = Vec::new();
    if !ids.is_empty() {
        counts = session_relation::Entity::find()
            .select_only()
            .column(session_relation::Column::UserId)
            .column_as(
                Expr::from(Func::count(Expr::col(session_relation::Column::SessionId))),
                "sessions",
            )
            .filter(session_relation::Column::UserId.is_in(ids))
            .group_by(session_relation::Column::UserId)
            .into_tuple::<(i64, i64)>()
            .all(db)
            .await
            .map_err(internal)?
            .into_iter()
            .collect();
        let keys: Vec<_> = users
            .iter()
            .map(|u| map_server_ban_to_redis(ID(u.id as u64)))
            .collect();
        bans = redis
            .mget::<_, Vec<Option<String>>>(keys)
            .await
            .map_err(internal)?;
    }
    let users = users
        .into_iter()
        .zip(bans)
        .map(|(u, ban)| UserInfo {
            id: u.id as u64,
            ocid: u.ocid,
            email: u.email,
            user_name: u.name,
            account_status: if u.account_status == i32::from(AccountStatus::Active) && ban.is_some()
            {
                BANNED
            } else {
                u.account_status
            },
            register_time: Some(u.time.into()),
            last_seen: None,
            sessions_count: counts.get(&u.id).copied().unwrap_or_default() as u32,
        })
        .collect();
    Ok(Response::new(ListUsersResponse {
        users,
        total_count: total_count.try_into().unwrap_or(u32::MAX),
        page,
        page_size,
    }))
}

pub async fn list_sessions(
    server: &ServerManageServiceProvider,
    request: Request<ListSessionsRequest>,
) -> Result<Response<ListSessionsResponse>, Status> {
    use PredefinedServerManagementPermission::ManageSessions;
    check_server_manage_permission(&request, ManageSessions, &server.db).await?;
    let request = request.into_inner();
    let (page, page_size) = request
        .pagination
        .map_or_else(|| pagination(0, 0), |p| pagination(p.page, p.page_size));
    let filter = request.filter.unwrap_or_default();
    let (after, before) = time_range(filter.created_after, filter.created_before)?;
    let mut query = session::Entity::find();
    if let Some(name) = filter.session_name.filter(|s| !s.is_empty()) {
        query = query.filter(Expr::cust_with_exprs(
            "LOWER($1) LIKE LOWER($2)",
            [
                Expr::col(session::Column::Name),
                Expr::val(literal_pattern(&name)),
            ],
        ));
    }
    if let Some(after) = after {
        query = query.filter(session::Column::CreatedTime.gte(after));
    }
    if let Some(before) = before {
        query = query.filter(session::Column::CreatedTime.lte(before));
    }
    if matches!((filter.min_members, filter.max_members), (Some(min), Some(max)) if min > max) {
        return Err(Status::invalid_argument(
            "Minimum members exceeds maximum members",
        ));
    }
    if let Some(min) = filter.min_members {
        query = query.filter(session::Column::Size.gte(i64::from(min)));
    }
    if let Some(max) = filter.max_members {
        query = query.filter(session::Column::Size.lte(i64::from(max)));
    }
    if let Some(owner) = filter.owner_id {
        let owner =
            i64::try_from(owner).map_err(|_| Status::invalid_argument("Invalid owner ID"))?;
        let owned = user_role_relation::Entity::find()
            .select_only()
            .column(user_role_relation::Column::SessionId)
            .filter(user_role_relation::Column::UserId.eq(owner))
            .filter(user_role_relation::Column::RoleId.eq(PredefinedRoles::Owner as i64));
        query = query.filter(session::Column::SessionId.in_subquery(owned.into_query()));
    }
    let private = || {
        friend::Entity::find()
            .select_only()
            .column(friend::Column::SessionId)
            .into_query()
    };
    match SessionType::try_from(filter.session_type.unwrap_or_default()) {
        Ok(SessionType::Unspecified) => {}
        Ok(SessionType::Private) => {
            query = query.filter(session::Column::SessionId.in_subquery(private()))
        }
        Ok(SessionType::Group) => {
            query = query.filter(session::Column::SessionId.not_in_subquery(private()))
        }
        Ok(SessionType::Channel) => {
            return Err(Status::invalid_argument(
                "Channel sessions are not supported",
            ));
        }
        Err(_) => return Err(Status::invalid_argument("Unknown session type")),
    }

    let query_values = if request.query_values.is_empty() {
        [
            QueryValues::SessionId,
            QueryValues::Name,
            QueryValues::Size,
            QueryValues::CreatedTime,
            QueryValues::UpdatedTime,
        ]
        .map(|value| value as i32)
        .to_vec()
    } else {
        if request
            .query_values
            .iter()
            .any(|value| QueryValues::try_from(*value).is_err())
        {
            return Err(Status::invalid_argument("Unknown session field"));
        }
        request.query_values
    };
    let db = &server.db.db_pool;
    let pag = query
        .order_by_desc(session::Column::CreatedTime)
        .order_by_desc(session::Column::SessionId)
        .paginate(db, u64::from(page_size));
    let total_count = pag.num_items().await.map_err(internal)?;
    let models = pag
        .fetch_page(u64::from(page - 1))
        .await
        .map_err(internal)?;
    let mut sessions = Vec::with_capacity(models.len());
    for model in models {
        sessions.push(
            project_session(db, model, query_values.clone(), true)
                .await
                .map_err(internal)?,
        );
    }
    Ok(Response::new(ListSessionsResponse {
        sessions,
        total_count: total_count.try_into().unwrap_or(u32::MAX),
    }))
}
