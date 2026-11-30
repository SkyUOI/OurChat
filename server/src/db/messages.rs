use std::time::Duration;

use entities::{message_records, prelude::MessageRecords};
use migration::predefined::PredefinedPermissions;
use pb::time::TimeStamp;
use sea_orm::{
    ActiveModelTrait, ActiveValue, ConnectionTrait, DatabaseBackend, EntityTrait, ModelTrait,
    Paginator, PaginatorTrait, Statement,
};

use super::session::if_permission_exist;
use base::constants::{ID, SessionID};
use pb::service::ourchat::msg_delivery::v1::fetch_msgs_response::RespondEventType;

#[derive(Debug, thiserror::Error)]
pub enum MsgError {
    #[error("database error:{0:?}")]
    DbError(#[from] sea_orm::DbErr),
    #[error("unknown error:{0:?}")]
    UnknownError(#[from] anyhow::Error),
    #[error("Don't have privilege")]
    PermissionDenied,
    #[error("recall time limit exceeded")]
    TimeLimitExceeded,
    #[error("not found")]
    NotFound,
    #[error("serde error:{0:?}")]
    SerdeError(#[from] serde_json::Error),
}

/// Get the messages of the sessions which the user is a member of,
/// where the time of the message is greater than `end_timestamp`.
///
/// The parameter `page_size` is used to limit the number of messages returned in one query,
/// and the messages are returned in descending order of their timestamps.
///
/// If `announcement_only` is true, only announcement messages are returned.
///
/// # Errors
///
/// Returns `MsgError::DbError` if a database error occurs.
pub async fn get_session_msgs<T: ConnectionTrait>(
    user_id: ID,
    end_timestamp: TimeStamp,
    db_conn: &T,
    page_size: u64,
    announcement_only: bool,
) -> Result<Paginator<'_, T, sea_orm::SelectModel<message_records::Model>>, MsgError> {
    let msgs = if announcement_only {
        // Filter for announcements only - check if msg_data contains "announcementResponse"
        message_records::Entity::find()
            .from_raw_sql(Statement::from_sql_and_values(
                DatabaseBackend::Postgres,
                r#"SELECT * FROM message_records
WHERE time > $1 AND
is_all_user = true AND
msg_data ? 'announcementResponse'
ORDER BY time, msg_id"#,
                [end_timestamp.into()],
            ))
            .paginate(db_conn, page_size)
    } else {
        message_records::Entity::find()
            .from_raw_sql(Statement::from_sql_and_values(
                DatabaseBackend::Postgres,
                r#"SELECT * FROM message_records
WHERE time > $1 AND
((sender_id = $2 OR EXISTS (SELECT * FROM session_relation WHERE user_id = $2 AND session_id = message_records.session_id)) OR (is_all_user = true))
ORDER BY time, msg_id"#,
                    [end_timestamp.into(), user_id.into()],
            ))
            .paginate(db_conn, page_size)
    };
    Ok(msgs)
}

/// Get a single message record by its id.
///
/// Returns `MsgError::NotFound` if no record exists with the given id.
pub async fn get_msg_by_id<T: ConnectionTrait>(
    msg_id: u64,
    db_conn: &T,
) -> Result<message_records::Model, MsgError> {
    match MessageRecords::find_by_id(msg_id as i64)
        .one(db_conn)
        .await?
    {
        Some(m) => Ok(m),
        None => Err(MsgError::NotFound),
    }
}

/// Delete a message from the database. The message is specified by `msg_id`.
/// If `deleter_id` is `Some`, the function will check whether the deleter has permission to delete the
/// message, and return `MsgError::WithoutPrivilege` if not. If `deleter_id` is `None`, this check
/// will be skipped.
///
/// A user may only recall their own messages within `recall_time_limit` after they were sent,
/// unless they hold the `RecallMsg` permission, which is not bound by the time limit.
/// A zero `recall_time_limit` disables the time limit.
///
/// Returns `MsgError::NotFound` if the message is not found, or `MsgError::DbError` if a database
/// error occurs.
pub async fn del_msg(
    msg_id: u64,
    session_id: SessionID,
    deleter_id: Option<ID>,
    recall_time_limit: Duration,
    db_conn: &impl ConnectionTrait,
) -> Result<(), MsgError> {
    let msg_id = msg_id as i64;
    let msg = match MessageRecords::find_by_id(msg_id).one(db_conn).await? {
        None => return Err(MsgError::NotFound),
        Some(d) => d,
    };
    if let Some(deleter) = deleter_id {
        let is_sender = msg
            .sender_id
            .is_some_and(|sender| i64::from(deleter) == sender);
        let within_time_limit = is_sender
            && (recall_time_limit.is_zero() || chrono::Utc::now() <= msg.time + recall_time_limit);
        if !within_time_limit {
            // Either the deleter is not the sender, or the sender is out of time:
            // the `RecallMsg` permission is required in both cases.
            if !if_permission_exist(
                deleter,
                session_id,
                PredefinedPermissions::RecallMsg.into(),
                db_conn,
            )
            .await?
            {
                return Err(if is_sender {
                    MsgError::TimeLimitExceeded
                } else {
                    MsgError::PermissionDenied
                });
            }
        }
    }
    msg.delete(db_conn).await?;
    Ok(())
}

/// Insert a new message record into the database.
///
/// The message is specified by `user_id`, `session_id`, `msg`, and `is_encrypted`.
/// The return value is the `MsgID` of the inserted record.
///
/// Returns `MsgError::DbError` if a database error occurs.
pub async fn insert_msg_record(
    sender_id: Option<ID>,
    session_id: Option<SessionID>,
    msg: RespondEventType,
    is_encrypted: bool,
    db_conn: &impl ConnectionTrait,
    is_all_user: bool,
) -> Result<message_records::Model, MsgError> {
    let msg = message_records::ActiveModel {
        msg_data: ActiveValue::Set(serde_json::to_value(msg)?),
        sender_id: ActiveValue::Set(sender_id.map(i64::from)),
        session_id: ActiveValue::Set(session_id.map(i64::from)),
        is_encrypted: ActiveValue::Set(is_encrypted),
        is_all_user: ActiveValue::Set(is_all_user),
        ..Default::default()
    };
    let msg = msg.insert(db_conn).await?;
    Ok(msg)
}

/// Get messages from a specific session that were sent before `before_time`,
/// ordered by time descending (newest first among the older messages).
///
/// The function checks that the user is either the sender of the message,
/// a member of the session, or the message is a broadcast (is_all_user).
///
/// Returns at most `limit` messages. Use `limit + 1` in the caller to determine
/// `has_more` by checking if the result count exceeds the requested limit.
pub async fn get_session_history_msgs<T: ConnectionTrait>(
    user_id: ID,
    session_id: SessionID,
    before_time: TimeStamp,
    limit: u64,
    db_conn: &T,
) -> Result<Vec<message_records::Model>, MsgError> {
    let msgs = message_records::Entity::find()
        .from_raw_sql(Statement::from_sql_and_values(
            DatabaseBackend::Postgres,
            r#"SELECT * FROM message_records
WHERE session_id = $1 AND time < $2 AND
((sender_id = $3 OR EXISTS (SELECT * FROM session_relation WHERE user_id = $3 AND session_id = message_records.session_id)) OR (is_all_user = true))
ORDER BY time DESC
LIMIT $4"#,
            [
                session_id.into(),
                before_time.into(),
                user_id.into(),
                limit.into(),
            ],
        ))
        .all(db_conn)
        .await?;
    Ok(msgs)
}
