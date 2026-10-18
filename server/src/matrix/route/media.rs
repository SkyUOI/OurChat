//! Media repository: authenticated upload/download/config (MSC3916),
//! mapped onto the OurChat `files` table and `files_storage`.

use axum::body::Bytes;
use axum::extract::State;
use ruma::api::client::{
    authenticated_media::{get_content, get_content_thumbnail, get_media_config},
    media::create_content,
};
use sea_orm::{ActiveModelTrait, ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter};

use entities::files::{Column as FilesColumn, Entity as Files};

use crate::matrix::auth::{MatrixAuth, MatrixState};
use crate::matrix::error::MatrixError;
use crate::matrix::ruma_wrapper::{Ruma, RumaResponse};

/// Hard cap for matrix media uploads, matching the Ruma wrapper's body cap.
const MAX_UPLOAD_BYTES: usize = 4 * 1024 * 1024;

fn db_error(e: sea_orm::DbErr) -> MatrixError {
    tracing::error!("matrix media db error: {e:?}");
    MatrixError::unknown("Database error")
}

/// `POST /_matrix/media/v3/upload` (authenticated per MSC3916): store the
/// body in files_storage and return the mxc URI (media id = file key).
pub async fn create_content(
    State((pool, shared)): State<MatrixState>,
    auth: MatrixAuth,
    request: axum::extract::Request,
) -> Result<RumaResponse<create_content::v3::Response>, MatrixError> {
    let (parts, body) = request.into_parts();
    let bytes = axum::body::to_bytes(body, MAX_UPLOAD_BYTES)
        .await
        .map_err(|_| MatrixError::too_large("Upload too large"))?;
    let content_type = parts
        .headers
        .get(http::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);

    let mxc = store_media(
        &pool.db_pool,
        &shared,
        auth.user_id,
        &bytes,
        content_type.as_deref(),
    )
    .await?;

    Ok(RumaResponse(create_content::v3::Response::new(mxc)))
}

async fn store_media(
    db: &DatabaseConnection,
    shared: &crate::SharedData,
    user_id: i64,
    bytes: &[u8],
    content_type: Option<&str>,
) -> Result<ruma::OwnedMxcUri, MatrixError> {
    use sha3::{Digest, Sha3_256};

    let mut hasher = Sha3_256::new();
    hasher.update(bytes);
    let hash = hex::encode(hasher.finalize());
    let key = crate::process::generate_key_name(&hash);

    let path = crate::db::file_storage::generate_hierarchical_path(
        &shared.cfg().main_cfg.files_storage_path,
        (user_id as u64).into(),
        &key,
    );
    if let Some(parent) = path.parent() {
        tokio::fs::create_dir_all(parent)
            .await
            .map_err(|e| MatrixError::unknown(format!("failed to create media dir: {e}")))?;
    }
    tokio::fs::write(&path, bytes)
        .await
        .map_err(|e| MatrixError::unknown(format!("failed to write media: {e}")))?;

    entities::files::ActiveModel {
        key: sea_orm::Set(key.clone()),
        date: sea_orm::Set(chrono::Utc::now().timestamp()),
        auto_clean: sea_orm::Set(false),
        path: sea_orm::Set(path.to_string_lossy().to_string()),
        user_id: sea_orm::Set(user_id),
        session_id: sea_orm::Set(None),
        content_type: sea_orm::Set(content_type.map(str::to_owned)),
        original_filename: sea_orm::Set(None),
    }
    .insert(db)
    .await
    .map_err(|e| {
        // Don't leave the just-written file behind on failure.
        let _ = std::fs::remove_file(&path);
        db_error(e)
    })?;

    let domain = shared.cfg().http_cfg.domain();
    Ok(ruma::OwnedMxcUri::from(format!("mxc://{domain}/{key}")))
}

async fn load_media(
    db: &DatabaseConnection,
    server_name: &ruma::ServerName,
    media_id: &str,
    domain: &str,
) -> Result<(Bytes, Option<String>), MatrixError> {
    if server_name.as_str() != domain {
        let our_name = ruma::ServerName::parse(domain)
            .map_err(|e| MatrixError::unknown(format!("invalid server name: {e}")))?;
        let response = crate::matrix::federation::outbound::signed_request(
            &our_name,
            server_name,
            "GET",
            &format!(
                "/_matrix/federation/v1/media/download/{}/{}",
                server_name, media_id
            ),
            None,
        )
        .await
        .map_err(|e| {
            tracing::warn!("remote media fetch failed: {e}");
            MatrixError::not_found("Media not found")
        })?;
        if !response.status().is_success() {
            return Err(MatrixError::not_found("Media not found"));
        }
        let content_type = response
            .headers()
            .get(http::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);
        let bytes = response
            .bytes()
            .await
            .map_err(|e| MatrixError::unknown(format!("media read failed: {e}")))?;
        return Ok((bytes, content_type));
    }
    let row = Files::find()
        .filter(FilesColumn::Key.eq(media_id))
        .one(db)
        .await
        .map_err(db_error)?
        .ok_or_else(|| MatrixError::not_found("Media not found"))?;
    let bytes = tokio::fs::read(&row.path)
        .await
        .map_err(|e| MatrixError::unknown(format!("failed to read media: {e}")))?;
    Ok((Bytes::from(bytes), row.content_type))
}

/// `GET /_matrix/client/v1/media/download/{serverName}/{mediaId}`.
pub async fn get_content(
    State((pool, shared)): State<MatrixState>,
    _auth: MatrixAuth,
    Ruma { body: request }: Ruma<get_content::v1::Request>,
) -> Result<RumaResponse<get_content::v1::Response>, MatrixError> {
    let domain = shared.cfg().http_cfg.domain();
    let (file, content_type) = load_media(
        &pool.db_pool,
        &request.server_name,
        &request.media_id,
        &domain,
    )
    .await?;
    let response = get_content::v1::Response::new(
        file.to_vec(),
        content_type.unwrap_or_else(|| "application/octet-stream".to_owned()),
        ruma::http_headers::ContentDisposition::new(
            ruma::http_headers::ContentDispositionType::Inline,
        ),
    );
    Ok(RumaResponse(response))
}

/// `GET /_matrix/client/v1/media/thumbnail/{serverName}/{mediaId}`.
/// No image resizing yet: the original content is served.
pub async fn get_content_thumbnail(
    State((pool, shared)): State<MatrixState>,
    _auth: MatrixAuth,
    Ruma { body: request }: Ruma<get_content_thumbnail::v1::Request>,
) -> Result<RumaResponse<get_content_thumbnail::v1::Response>, MatrixError> {
    let domain = shared.cfg().http_cfg.domain();
    let (file, content_type) = load_media(
        &pool.db_pool,
        &request.server_name,
        &request.media_id,
        &domain,
    )
    .await?;
    let response = get_content_thumbnail::v1::Response::new(
        file.to_vec(),
        content_type.unwrap_or_else(|| "application/octet-stream".to_owned()),
        ruma::http_headers::ContentDisposition::new(
            ruma::http_headers::ContentDispositionType::Inline,
        ),
    );
    Ok(RumaResponse(response))
}

/// `GET /_matrix/client/v1/media/config`.
pub async fn get_media_config(
    State(_): State<MatrixState>,
    _auth: MatrixAuth,
) -> Result<RumaResponse<get_media_config::v1::Response>, MatrixError> {
    let response = get_media_config::v1::Response::new(
        ruma::UInt::new(MAX_UPLOAD_BYTES as u64).unwrap_or_default(),
    );
    Ok(RumaResponse(response))
}

/// Routes mounted at /_matrix/client/v1 (authenticated media, MSC3916).
pub fn configure_client_v1_route() -> axum::Router<MatrixState> {
    axum::Router::new()
        .route(
            "/media/download/{server_name}/{media_id}",
            axum::routing::get(get_content),
        )
        .route(
            "/media/thumbnail/{server_name}/{media_id}",
            axum::routing::get(get_content_thumbnail),
        )
        .route("/media/config", axum::routing::get(get_media_config))
}

/// Routes mounted at /_matrix/media/v3 (upload, authenticated per MSC3916).
pub fn configure_media_route() -> axum::Router<MatrixState> {
    axum::Router::new().route("/upload", axum::routing::post(create_content))
}
