//! `GET/PUT /v3/profile/{user_id}/displayname|avatar_url` and `GET /profile/{user_id}`.

use axum::extract::State;
use ruma::api::client::profile::{
    get_avatar_url, get_display_name, set_avatar_url, set_display_name,
};
use sea_orm::{ActiveModelTrait, DatabaseConnection, EntityTrait, Set};

use entities::matrix_profiles::{ActiveModel, Entity as MatrixProfiles};

use crate::db::matrix as matrix_db;
use crate::matrix::auth::{MatrixAuth, MatrixState};
use crate::matrix::error::MatrixError;
use crate::matrix::ruma_wrapper::{Ruma, RumaResponse};

fn db_error(e: sea_orm::DbErr) -> MatrixError {
    tracing::error!("matrix profile db error: {e:?}");
    MatrixError::unknown("Database error")
}

/// Resolve a local MXID to the OurChat user id.
async fn local_user_id(
    db: &DatabaseConnection,
    mxid: &ruma::UserId,
    domain: &str,
) -> Result<i64, MatrixError> {
    let localpart = mxid.localpart().to_owned();
    let Some(ocid) =
        crate::matrix::defines::unescape_localpart(&localpart).or_else(|| Some(localpart.clone()))
    else {
        return Err(MatrixError::not_found("User not found"));
    };
    let user = matrix_db::get_user_by_ocid(db, &ocid)
        .await
        .map_err(db_error)?
        .or(
            match matrix_db::get_user_by_ocid_ignoring_case(db, &ocid).await {
                Ok(u) => u,
                Err(e) => return Err(db_error(e)),
            },
        );
    let user = user.ok_or_else(|| MatrixError::not_found("User not found"));
    if mxid.server_name().as_str() != domain {
        return Err(MatrixError::not_found("User not found"));
    }
    user.map(|u| u.id)
}

struct Profile {
    displayname: Option<String>,
    avatar_url: Option<String>,
}

async fn load_profile(db: &DatabaseConnection, user_id: i64) -> Result<Profile, MatrixError> {
    let row = MatrixProfiles::find_by_id(user_id)
        .one(db)
        .await
        .map_err(db_error)?;
    let account = crate::db::user::get_account_info_db((user_id as u64).into(), db)
        .await
        .map_err(db_error)?
        .ok_or_else(|| MatrixError::not_found("User not found"))?;
    Ok(Profile {
        // The OurChat user name is the displayname fallback.
        displayname: row
            .as_ref()
            .and_then(|r| r.displayname.clone())
            .or(Some(account.name)),
        avatar_url: row.and_then(|r| r.avatar_url),
    })
}

pub async fn get_display_name(
    State((pool, shared)): State<MatrixState>,
    _auth: MatrixAuth,
    Ruma { body: request }: Ruma<get_display_name::v3::Request>,
) -> Result<RumaResponse<get_display_name::v3::Response>, MatrixError> {
    let domain = shared.cfg().http_cfg.domain();
    let user_id = local_user_id(&pool.db_pool, &request.user_id, &domain).await?;
    let profile = load_profile(&pool.db_pool, user_id).await?;
    let mut response = get_display_name::v3::Response::default();
    response.displayname = profile.displayname;
    Ok(RumaResponse(response))
}

pub async fn set_display_name(
    State((pool, shared)): State<MatrixState>,
    auth: MatrixAuth,
    Ruma { body: request }: Ruma<set_display_name::v3::Request>,
) -> Result<RumaResponse<set_display_name::v3::Response>, MatrixError> {
    if request.user_id != auth.mxid {
        return Err(MatrixError::forbidden("You can only edit your own profile"));
    }
    let domain = shared.cfg().http_cfg.domain();
    let user_id = local_user_id(&pool.db_pool, &request.user_id, &domain).await?;
    upsert_profile_field(&pool.db_pool, user_id, |am| {
        am.displayname = Set(request.displayname.clone());
    })
    .await?;
    Ok(RumaResponse(set_display_name::v3::Response::new()))
}

pub async fn get_avatar_url(
    State((pool, shared)): State<MatrixState>,
    _auth: MatrixAuth,
    Ruma { body: request }: Ruma<get_avatar_url::v3::Request>,
) -> Result<RumaResponse<get_avatar_url::v3::Response>, MatrixError> {
    let domain = shared.cfg().http_cfg.domain();
    let user_id = local_user_id(&pool.db_pool, &request.user_id, &domain).await?;
    let profile = load_profile(&pool.db_pool, user_id).await?;
    let mut response = get_avatar_url::v3::Response::default();
    response.avatar_url = profile.avatar_url.map(ruma::OwnedMxcUri::from);
    Ok(RumaResponse(response))
}

pub async fn set_avatar_url(
    State((pool, shared)): State<MatrixState>,
    auth: MatrixAuth,
    Ruma { body: request }: Ruma<set_avatar_url::v3::Request>,
) -> Result<RumaResponse<set_avatar_url::v3::Response>, MatrixError> {
    if request.user_id != auth.mxid {
        return Err(MatrixError::forbidden("You can only edit your own profile"));
    }
    let domain = shared.cfg().http_cfg.domain();
    let user_id = local_user_id(&pool.db_pool, &request.user_id, &domain).await?;
    upsert_profile_field(&pool.db_pool, user_id, |am| {
        am.avatar_url = Set(request.avatar_url.as_ref().map(|u| u.to_string()));
    })
    .await?;
    Ok(RumaResponse(set_avatar_url::v3::Response::new()))
}

async fn upsert_profile_field(
    db: &DatabaseConnection,
    user_id: i64,
    apply: impl FnOnce(&mut ActiveModel),
) -> Result<(), MatrixError> {
    let existing = MatrixProfiles::find_by_id(user_id)
        .one(db)
        .await
        .map_err(db_error)?;
    match existing {
        Some(model) => {
            let mut am: ActiveModel = model.into();
            apply(&mut am);
            am.update(db).await.map_err(db_error)?;
        }
        None => {
            let mut am = ActiveModel {
                user_id: Set(user_id),
                ..Default::default()
            };
            apply(&mut am);
            am.insert(db).await.map_err(db_error)?;
        }
    }
    Ok(())
}

pub fn configure_route() -> axum::Router<MatrixState> {
    axum::Router::new()
        .route(
            "/profile/{user_id}/displayname",
            axum::routing::get(get_display_name).put(set_display_name),
        )
        .route(
            "/profile/{user_id}/avatar_url",
            axum::routing::get(get_avatar_url).put(set_avatar_url),
        )
}
