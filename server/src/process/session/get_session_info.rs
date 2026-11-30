use super::query_session;
use crate::db::manager::manage_permission_existed;
use crate::db::session::in_session;
use crate::process::error_msg::{self, REQUEST_INVALID_VALUE, SERVER_ERROR, not_found};
use crate::{db, server::RpcServer};
use base::constants::ID;
use migration::predefined::PredefinedServerManagementPermission;
use pb::service::ourchat::session::get_session_info::v1::RoleInfo;
use pb::service::ourchat::session::get_session_info::v1::{
    GetSessionInfoRequest, GetSessionInfoResponse, QueryValues,
};
use tonic::{Request, Response, Status};

pub async fn get_session_info(
    server: &RpcServer,
    id: ID,
    request: Request<GetSessionInfoRequest>,
) -> Result<Response<GetSessionInfoResponse>, Status> {
    match get_session_info_impl(server, id, request).await {
        Ok(d) => Ok(Response::new(d)),
        Err(e) => {
            let status = match e {
                GetSessionErr::Db(_) | GetSessionErr::Internal(_) => {
                    tracing::error!("{}", e);
                    Status::internal(SERVER_ERROR)
                }
                GetSessionErr::Status(s) => s,
            };
            Err(status)
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum GetSessionErr {
    #[error("database error:{0:?}")]
    Db(#[from] sea_orm::DbErr),
    #[error("status error:{0:?}")]
    Status(#[from] Status),
    #[error("internal error:{0:?}")]
    Internal(#[from] anyhow::Error),
}

async fn get_session_info_impl(
    server: &RpcServer,
    id: ID,
    request: Request<GetSessionInfoRequest>,
) -> Result<GetSessionInfoResponse, GetSessionErr> {
    let req_inner = request.into_inner();
    let session_id = req_inner.session_id.into();
    let session_data = match query_session(session_id, &server.db.db_pool).await? {
        Some(d) => d,
        None => {
            return Err(GetSessionErr::Status(Status::not_found(not_found::SESSION)));
        }
    };
    let in_session = in_session(id, session_id, &server.db.db_pool).await?;

    // Check if user has ManageSessions server management permission
    // Admins with this permission can view any session's members and roles
    let has_admin_permission = manage_permission_existed(
        id,
        PredefinedServerManagementPermission::ManageSessions as i64,
        &server.db.db_pool,
    )
    .await?;

    project_session(
        &server.db.db_pool,
        session_data,
        req_inner.query_values,
        in_session || has_admin_permission,
    )
    .await
}

pub(crate) async fn project_session(
    db_pool: &impl sea_orm::ConnectionTrait,
    session_data: entities::session::Model,
    query_values: Vec<i32>,
    can_view_members: bool,
) -> Result<GetSessionInfoResponse, GetSessionErr> {
    let mut res = GetSessionInfoResponse::default();
    let session_id = session_data.session_id.into();
    for i in query_values {
        let i = match QueryValues::try_from(i) {
            Ok(i) => i,
            Err(_) => {
                return Err(GetSessionErr::Status(Status::invalid_argument(
                    REQUEST_INVALID_VALUE,
                )));
            }
        };
        match i {
            QueryValues::Unspecified => {}
            QueryValues::SessionId => {
                res.session_id = Some(session_data.session_id as u64);
            }
            QueryValues::Name => {
                res.name = Some(session_data.name.clone());
            }
            QueryValues::AvatarKey => {
                res.avatar_key = Some(session_data.avatar_key.clone().unwrap_or_default());
            }
            QueryValues::CreatedTime => {
                res.created_time = Some(session_data.created_time.into());
            }
            QueryValues::UpdatedTime => {
                res.updated_time = Some(session_data.updated_time.into());
            }
            QueryValues::Members => {
                // Only allow if user is in session OR has admin permission
                if !can_view_members {
                    Err(Status::permission_denied(error_msg::PERMISSION_DENIED))?
                }
                res.members = db::session::get_members(session_id, db_pool)
                    .await?
                    .into_iter()
                    .map(|i| i.user_id as u64)
                    .collect();
            }
            QueryValues::Roles => {
                // Only allow if user is in session OR has admin permission
                if !can_view_members {
                    Err(Status::permission_denied(error_msg::PERMISSION_DENIED))?
                }
                let all_users = db::session::get_all_roles_of_session(session_id, db_pool).await?;
                res.roles = all_users
                    .into_iter()
                    .map(|i| RoleInfo {
                        user_id: i.user_id as u64,
                        role: i.role_id,
                    })
                    .collect();
            }
            QueryValues::Size => {
                res.size = Some(session_data.size as u64);
            }
            QueryValues::Description => {
                res.description = session_data.description.clone();
            }
        }
    }
    Ok(res)
}
