//! Account data, room tags and filter storage:
//! `/user/{user_id}/account_data`, `/user/{user_id}/rooms/{room_id}/…`,
//! `/user/{user_id}/filter[/{filter_id}]`.

use axum::extract::State;
use ruma::api::client::{
    config::{
        get_global_account_data, get_room_account_data, set_global_account_data,
        set_room_account_data,
    },
    filter::{create_filter, get_filter},
    tag::{create_tag, delete_tag, get_tags},
};
use sea_orm::{ActiveModelTrait, ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter, Set};

use entities::matrix_account_data::Entity as MatrixAccountData;
use entities::matrix_filters::Entity as MatrixFilters;
use entities::matrix_room_tags::Entity as MatrixRoomTags;
use entities::{matrix_account_data, matrix_filters, matrix_room_tags};

use crate::matrix::auth::{MatrixAuth, MatrixState};
use crate::matrix::error::MatrixError;
use crate::matrix::ruma_wrapper::{Ruma, RumaResponse};

fn db_error(e: sea_orm::DbErr) -> MatrixError {
    tracing::error!("matrix config data db error: {e:?}");
    MatrixError::unknown("Database error")
}

/// Account data events of a user: `(room_id, type, content)`; room_id is ""
/// for global data. Used by the sync response assembly.
pub async fn account_data_events(
    db: &DatabaseConnection,
    user_id: i64,
) -> Result<Vec<(String, String, serde_json::Value)>, sea_orm::DbErr> {
    let rows = MatrixAccountData::find()
        .filter(matrix_account_data::Column::UserId.eq(user_id))
        .all(db)
        .await?;
    Ok(rows
        .into_iter()
        .map(|r| (r.room_id, r.data_type, r.content))
        .collect())
}

pub async fn room_tags(
    db: &DatabaseConnection,
    user_id: i64,
    room_id: &str,
) -> Result<Vec<(String, serde_json::Value)>, sea_orm::DbErr> {
    let rows = MatrixRoomTags::find()
        .filter(matrix_room_tags::Column::UserId.eq(user_id))
        .filter(matrix_room_tags::Column::RoomId.eq(room_id))
        .all(db)
        .await?;
    Ok(rows.into_iter().map(|r| (r.tag, r.content)).collect())
}

async fn require_self(auth: &MatrixAuth, user_id: &ruma::UserId) -> Result<(), MatrixError> {
    if auth.mxid != *user_id {
        return Err(MatrixError::forbidden("You can only access your own data"));
    }
    Ok(())
}

fn raw_to_value<T>(raw: &ruma::serde::Raw<T>) -> serde_json::Value {
    serde_json::to_value(raw).unwrap_or(serde_json::Value::Null)
}

async fn upsert_account_data(
    db: &DatabaseConnection,
    user_id: i64,
    room_id: &str,
    data_type: &str,
    content: serde_json::Value,
) -> Result<(), MatrixError> {
    let existing = MatrixAccountData::find()
        .filter(matrix_account_data::Column::UserId.eq(user_id))
        .filter(matrix_account_data::Column::RoomId.eq(room_id))
        .filter(matrix_account_data::Column::DataType.eq(data_type))
        .one(db)
        .await
        .map_err(db_error)?;
    match existing {
        Some(model) => {
            let mut am: matrix_account_data::ActiveModel = model.into();
            am.content = Set(content);
            am.update(db).await.map_err(db_error)?;
        }
        None => {
            matrix_account_data::ActiveModel {
                user_id: Set(user_id),
                room_id: Set(room_id.to_owned()),
                data_type: Set(data_type.to_owned()),
                content: Set(content),
            }
            .insert(db)
            .await
            .map_err(db_error)?;
        }
    }
    Ok(())
}

async fn get_account_data(
    db: &DatabaseConnection,
    user_id: i64,
    room_id: &str,
    data_type: &str,
) -> Result<serde_json::Value, MatrixError> {
    let row = MatrixAccountData::find()
        .filter(matrix_account_data::Column::UserId.eq(user_id))
        .filter(matrix_account_data::Column::RoomId.eq(room_id))
        .filter(matrix_account_data::Column::DataType.eq(data_type))
        .one(db)
        .await
        .map_err(db_error)?
        .ok_or_else(|| MatrixError::not_found("Data not found"))?;
    Ok(row.content)
}

pub async fn set_global_account_data(
    State((pool, _)): State<MatrixState>,
    auth: MatrixAuth,
    Ruma { body: request }: Ruma<set_global_account_data::v3::Request>,
) -> Result<RumaResponse<set_global_account_data::v3::Response>, MatrixError> {
    require_self(&auth, &request.user_id).await?;
    upsert_account_data(
        &pool.db_pool,
        auth.user_id,
        "",
        request.event_type.to_string().as_str(),
        raw_to_value(&request.data),
    )
    .await?;
    Ok(RumaResponse(set_global_account_data::v3::Response::new()))
}

pub async fn get_global_account_data(
    State((pool, _)): State<MatrixState>,
    auth: MatrixAuth,
    Ruma { body: request }: Ruma<get_global_account_data::v3::Request>,
) -> Result<RumaResponse<get_global_account_data::v3::Response>, MatrixError> {
    require_self(&auth, &request.user_id).await?;
    let content = get_account_data(
        &pool.db_pool,
        auth.user_id,
        "",
        request.event_type.to_string().as_str(),
    )
    .await?;
    let raw = serde_json::from_value(content)
        .map_err(|e| MatrixError::unknown(format!("stored account data invalid: {e}")))?;
    Ok(RumaResponse(get_global_account_data::v3::Response::new(
        raw,
    )))
}

pub async fn set_room_account_data(
    State((pool, _)): State<MatrixState>,
    auth: MatrixAuth,
    Ruma { body: request }: Ruma<set_room_account_data::v3::Request>,
) -> Result<RumaResponse<set_room_account_data::v3::Response>, MatrixError> {
    require_self(&auth, &request.user_id).await?;
    upsert_account_data(
        &pool.db_pool,
        auth.user_id,
        request.room_id.as_ref(),
        request.event_type.to_string().as_str(),
        raw_to_value(&request.data),
    )
    .await?;
    Ok(RumaResponse(set_room_account_data::v3::Response::new()))
}

pub async fn get_room_account_data(
    State((pool, _)): State<MatrixState>,
    auth: MatrixAuth,
    Ruma { body: request }: Ruma<get_room_account_data::v3::Request>,
) -> Result<RumaResponse<get_room_account_data::v3::Response>, MatrixError> {
    require_self(&auth, &request.user_id).await?;
    let content = get_account_data(
        &pool.db_pool,
        auth.user_id,
        request.room_id.as_ref(),
        request.event_type.to_string().as_str(),
    )
    .await?;
    let raw = serde_json::from_value(content)
        .map_err(|e| MatrixError::unknown(format!("stored account data invalid: {e}")))?;
    Ok(RumaResponse(get_room_account_data::v3::Response::new(raw)))
}

// ---------------------------------------------------------------------------
// Tags
// ---------------------------------------------------------------------------

pub async fn create_tag(
    State((pool, _)): State<MatrixState>,
    auth: MatrixAuth,
    Ruma { body: request }: Ruma<create_tag::v3::Request>,
) -> Result<RumaResponse<create_tag::v3::Response>, MatrixError> {
    require_self(&auth, &request.user_id).await?;
    let existing = MatrixRoomTags::find()
        .filter(matrix_room_tags::Column::UserId.eq(auth.user_id))
        .filter(matrix_room_tags::Column::RoomId.eq(request.room_id.to_string()))
        .filter(matrix_room_tags::Column::Tag.eq(request.tag.to_string()))
        .one(&pool.db_pool)
        .await
        .map_err(db_error)?;
    match existing {
        Some(model) => {
            let mut am: matrix_room_tags::ActiveModel = model.into();
            am.content =
                Set(serde_json::to_value(&request.tag_info).unwrap_or(serde_json::Value::Null));
            am.update(&pool.db_pool).await.map_err(db_error)?;
        }
        None => {
            matrix_room_tags::ActiveModel {
                user_id: Set(auth.user_id),
                room_id: Set(request.room_id.to_string()),
                tag: Set(request.tag.to_string()),
                content: Set(
                    serde_json::to_value(&request.tag_info).unwrap_or(serde_json::Value::Null)
                ),
            }
            .insert(&pool.db_pool)
            .await
            .map_err(db_error)?;
        }
    }
    Ok(RumaResponse(create_tag::v3::Response::new()))
}

pub async fn delete_tag(
    State((pool, _)): State<MatrixState>,
    auth: MatrixAuth,
    Ruma { body: request }: Ruma<delete_tag::v3::Request>,
) -> Result<RumaResponse<delete_tag::v3::Response>, MatrixError> {
    require_self(&auth, &request.user_id).await?;
    MatrixRoomTags::delete_many()
        .filter(matrix_room_tags::Column::UserId.eq(auth.user_id))
        .filter(matrix_room_tags::Column::RoomId.eq(request.room_id.to_string()))
        .filter(matrix_room_tags::Column::Tag.eq(request.tag.to_string()))
        .exec(&pool.db_pool)
        .await
        .map_err(db_error)?;
    Ok(RumaResponse(delete_tag::v3::Response::new()))
}

pub async fn get_tags(
    State((pool, _)): State<MatrixState>,
    auth: MatrixAuth,
    Ruma { body: request }: Ruma<get_tags::v3::Request>,
) -> Result<RumaResponse<get_tags::v3::Response>, MatrixError> {
    require_self(&auth, &request.user_id).await?;
    let stored = room_tags(&pool.db_pool, auth.user_id, request.room_id.as_ref())
        .await
        .map_err(db_error)?;
    let mut tags = ruma::events::tag::Tags::new();
    for (tag, content) in stored {
        let name = ruma::events::tag::TagName::from(tag);
        if let Ok(info) = serde_json::from_value::<ruma::events::tag::TagInfo>(content) {
            tags.insert(name, info);
        }
    }
    Ok(RumaResponse(get_tags::v3::Response::new(tags)))
}

// ---------------------------------------------------------------------------
// Filters
// ---------------------------------------------------------------------------

pub async fn create_filter(
    State((pool, _)): State<MatrixState>,
    auth: MatrixAuth,
    Ruma { body: request }: Ruma<create_filter::v3::Request>,
) -> Result<RumaResponse<create_filter::v3::Response>, MatrixError> {
    require_self(&auth, &request.user_id).await?;
    let row = matrix_filters::ActiveModel {
        id: sea_orm::ActiveValue::NotSet,
        user_id: Set(auth.user_id),
        filter: Set(serde_json::to_value(&request.filter).unwrap_or(serde_json::Value::Null)),
    }
    .insert(&pool.db_pool)
    .await
    .map_err(db_error)?;
    Ok(RumaResponse(create_filter::v3::Response::new(
        row.id.to_string(),
    )))
}

pub async fn get_filter(
    State((pool, _)): State<MatrixState>,
    auth: MatrixAuth,
    Ruma { body: request }: Ruma<get_filter::v3::Request>,
) -> Result<RumaResponse<get_filter::v3::Response>, MatrixError> {
    require_self(&auth, &request.user_id).await?;
    let Ok(filter_id) = request.filter_id.parse::<i64>() else {
        return Err(MatrixError::not_found("Filter not found"));
    };
    let row = MatrixFilters::find_by_id(filter_id)
        .one(&pool.db_pool)
        .await
        .map_err(db_error)?
        .filter(|r| r.user_id == auth.user_id)
        .ok_or_else(|| MatrixError::not_found("Filter not found"))?;
    let raw = serde_json::from_value(row.filter)
        .map_err(|e| MatrixError::unknown(format!("stored filter invalid: {e}")))?;
    Ok(RumaResponse(get_filter::v3::Response::new(raw)))
}

pub fn configure_route() -> axum::Router<MatrixState> {
    axum::Router::new()
        .route(
            "/user/{user_id}/account_data/{event_type}",
            axum::routing::put(set_global_account_data).get(get_global_account_data),
        )
        .route(
            "/user/{user_id}/rooms/{room_id}/account_data/{event_type}",
            axum::routing::put(set_room_account_data).get(get_room_account_data),
        )
        .route(
            "/user/{user_id}/rooms/{room_id}/tags",
            axum::routing::get(get_tags),
        )
        .route(
            "/user/{user_id}/rooms/{room_id}/tags/{tag}",
            axum::routing::put(create_tag).delete(delete_tag),
        )
        .route("/user/{user_id}/filter", axum::routing::post(create_filter))
        .route(
            "/user/{user_id}/filter/{filter_id}",
            axum::routing::get(get_filter),
        )
}
