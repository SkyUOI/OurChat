//! OurChat Server

mod ourchat_service;

use crate::db::user::get_account_info_db;
use crate::process::basic::get_preset_user_status::get_preset_user_status;
use crate::process::basic::support::support;
use crate::process::db::get_id;
use crate::process::error_msg::{self, ACCOUNT_DELETED, SERVER_ERROR};
use crate::process::{self, ErrAuth};
use crate::{SERVER_INFO, SharedData};
use anyhow::Context;
use base::constants::{ID, JWT_HEADER, OCID, VERSION_SPLIT};
use base::database::DbPool;
use metrics::gauge;
use migration::predefined::AccountStatus;
use pb::service::auth::authorize::v1::{AuthRequest, AuthResponse};
use pb::service::auth::email_verify::v1::{VerifyRequest, VerifyResponse};
use pb::service::auth::register::v1::{RegisterRequest, RegisterResponse};
use pb::service::auth::v1::auth_service_server::{self, AuthServiceServer};
use pb::service::basic::preset_user_status::v1::{
    GetPresetUserStatusRequest, GetPresetUserStatusResponse,
};
use pb::service::basic::server::v1::RunningStatus;
use pb::service::basic::support::v1::{SupportRequest, SupportResponse};
use pb::service::basic::v1::basic_service_server::{BasicService, BasicServiceServer};
use pb::service::basic::v1::{
    GetIdRequest, GetIdResponse, GetServerInfoRequest, PingRequest, PingResponse, TimestampRequest,
    TimestampResponse,
};
use pb::service::basic::voip::v1::{GetVoipConfigRequest, GetVoipConfigResponse};
use pb::service::ourchat::v1::our_chat_service_server::OurChatServiceServer;
use pb::service::server_manage::config::v1::{
    GetConfigRequest, GetConfigResponse, SetConfigRequest, SetConfigResponse,
};
use pb::service::server_manage::delete_account::v1::{DeleteAccountRequest, DeleteAccountResponse};
use pb::service::server_manage::monitoring::v1::{
    GetHistoricalMetricsRequest, GetHistoricalMetricsResponse, GetMonitoringMetricsRequest,
    GetMonitoringMetricsResponse,
};
use pb::service::server_manage::operations::v1::{
    GetPanelStatusRequest, GetPanelStatusResponse, ListAuditEventsRequest, ListAuditEventsResponse,
};
use pb::service::server_manage::publish_announcement::v1::{
    PublishAnnouncementRequest, PublishAnnouncementResponse,
};
use pb::service::server_manage::session_manage::v1::{ListSessionsRequest, ListSessionsResponse};
use pb::service::server_manage::set_server_status::v1::{
    SetServerStatusRequest, SetServerStatusResponse,
};
use pb::service::server_manage::user_manage::v1::{
    AssignServerRoleRequest, AssignServerRoleResponse, BanUserRequest, BanUserResponse,
    ListServerRolePermissionsRequest, ListServerRolePermissionsResponse, ListServerRolesRequest,
    ListServerRolesResponse, ListUserServerRolesRequest, ListUserServerRolesResponse,
    ListUsersRequest, ListUsersResponse, RemoveServerRoleRequest, RemoveServerRoleResponse,
    UnbanUserRequest, UnbanUserResponse,
};
use pb::service::server_manage::v1::server_manage_service_server::{
    ServerManageService, ServerManageServiceServer,
};
use process::error_msg::not_found;
use std::pin::Pin;
use std::sync::{Arc, LazyLock};
use tonic::service::Routes;
use tonic::{Request, Response, Status};

pub use ourchat_service::*;
use redis::AsyncCommands;

/// RPC Server implementation for OurChat
/// Handles all service requests and manages connections
#[derive(Debug)]
pub struct RpcServer {
    pub db: DbPool,
    pub shared_data: Arc<SharedData>,
    pub rabbitmq: deadpool_lapin::Pool,
}

/// Server management service provider
pub struct ServerManageServiceProvider {
    pub shared_data: Arc<SharedData>,
    pub db: DbPool,
    pub rabbitmq: deadpool_lapin::Pool,
}

/// Wrapper around deadpool_lapin::Object that tracks connection metrics
pub struct TrackedRabbitMqObject {
    pub inner: deadpool_lapin::Object,
}

impl Drop for TrackedRabbitMqObject {
    fn drop(&mut self) {
        gauge!("rabbitmq_connections").decrement(1.0);
    }
}

impl std::ops::Deref for TrackedRabbitMqObject {
    type Target = deadpool_lapin::Object;
    fn deref(&self) -> &Self::Target {
        &self.inner
    }
}

impl std::ops::DerefMut for TrackedRabbitMqObject {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.inner
    }
}

impl ServerManageServiceProvider {
    pub async fn get_rabbitmq_manager(&self) -> anyhow::Result<TrackedRabbitMqObject> {
        let inner = self
            .rabbitmq
            .get()
            .await
            .context("cannot get rabbitmq connection")?;
        gauge!("rabbitmq_connections").increment(1.0);
        Ok(TrackedRabbitMqObject { inner })
    }
}

impl RpcServer {
    /// Create a new RPC server instance
    ///
    /// # Arguments
    /// * `ip` - Server address to bind to
    /// * `db` - Database connection pool
    /// * `shared_data` - Shared server data
    /// * `rabbitmq` - RabbitMQ connection pool
    pub fn new(db: DbPool, shared_data: Arc<SharedData>, rabbitmq: deadpool_lapin::Pool) -> Self {
        Self {
            db,
            shared_data,
            rabbitmq,
        }
    }

    /// Start the RPC server and listen for connections
    ///
    /// # Arguments
    /// * `shutdown_rev` - Shutdown receiver to gracefully stop the server
    ///
    /// # Returns
    /// Result indicating success or failure
    pub async fn construct_grpc(self) -> anyhow::Result<Routes> {
        // Initialize service providers with shared resources
        let basic_service = BasicServiceProvider {
            shared_data: self.shared_data.clone(),
            db: self.db.clone(),
        };
        let auth_service = AuthServiceProvider {
            shared_data: self.shared_data.clone(),
            db: self.db.clone(),
            rabbitmq: self.rabbitmq.clone(),
        };
        let server_manage_service = ServerManageServiceProvider {
            shared_data: self.shared_data.clone(),
            db: self.db.clone(),
            rabbitmq: self.rabbitmq.clone(),
        };

        // Create service instances with interceptors for authentication and maintenance checks
        let main_svc = OurChatServiceServer::with_interceptor(self, move |mut req| {
            Self::check_auth(&mut req)?;
            Ok(req)
        });

        let basic_svc = BasicServiceServer::new(basic_service);

        let auth_svc = AuthServiceServer::new(auth_service);

        let server_manage_svc =
            ServerManageServiceServer::with_interceptor(server_manage_service, move |mut req| {
                Self::check_auth(&mut req)?;
                Ok(req)
            });

        // enable reflection
        let reflection_service = tonic_reflection::server::Builder::configure()
            .register_encoded_file_descriptor_set(pb::FILE_DESCRIPTOR)
            .build_v1()?;
        // Build the gRPC router with all services
        let mut builder = Routes::builder();
        builder
            .add_service(main_svc)
            .add_service(basic_svc)
            .add_service(auth_svc)
            .add_service(server_manage_svc)
            .add_service(reflection_service);
        let routes = builder.routes();
        let svc = routes.prepare();
        Ok(svc)
    }

    /// Verify authentication token from request metadata and extract user ID
    ///
    /// # Arguments
    /// * `req` - The request to check authentication for
    ///
    /// # Returns
    /// * `Ok(ID)` - The authenticated user's ID
    /// * `Err(Status)` - Authentication error status
    #[allow(clippy::result_large_err)]
    fn check_auth(req: &mut Request<()>) -> Result<ID, Status> {
        // Check if token exists in metadata
        match req.metadata().get(JWT_HEADER) {
            Some(token) => {
                match process::check_token(
                    token
                        .to_str()
                        .map_err(|_| Status::invalid_argument(error_msg::token::INVALID))?,
                ) {
                    Ok(jwt) => {
                        let ret = jwt.id;
                        // Store user ID in request metadata for later use
                        req.metadata_mut().insert(
                            "id",
                            jwt.id
                                .to_string()
                                .parse()
                                .map_err(|_| Status::invalid_argument(error_msg::token::INVALID))?,
                        );
                        tracing::info!(user_id = %jwt.id, "JWT Authentication successful");
                        Ok(ret)
                    }
                    Err(e) => {
                        tracing::info!(error = %e, "JWT Authentication failed");
                        match e {
                            ErrAuth::JWT(_) => {
                                Err(Status::unauthenticated(error_msg::token::INVALID))
                            }
                            ErrAuth::Expire => {
                                Err(Status::unauthenticated(error_msg::token::EXPIRED))
                            }
                            ErrAuth::UnsupportedAuthorizationHeader => {
                                Err(Status::unauthenticated(
                                    error_msg::token::UNSUPPORTED_AUTHORIZATION_HEADER,
                                ))
                            }
                            ErrAuth::IncorrectFormat => {
                                Err(Status::unauthenticated(error_msg::token::INCORRECT_FORMAT))
                            }
                        }
                    }
                }
            }
            None => {
                tracing::info!("JWT Authentication failed: missing token");
                Err(Status::unauthenticated(error_msg::token::MISSING))
            }
        }
    }

    /// Check if the user account exists, is not deleted, and is not banned
    /// server-wide.
    ///
    /// # Arguments
    /// * `id` - User ID to check
    ///
    /// # Returns
    /// * `Ok(())` - Account exists and is active
    /// * `Err(Status)` - Account not found, deleted, or server-banned
    async fn check_account_status(&self, id: ID) -> Result<(), Status> {
        let account = match get_account_info_db(id, &self.db.db_pool)
            .await
            .map_err(|e| {
                tracing::error!("Failed to get account info: {:?}", e);
                Status::internal(SERVER_ERROR)
            })? {
            Some(account) => account,
            None => return Err(Status::unauthenticated(not_found::USER)),
        };

        // Return error if the account has been deleted
        if account.account_status == AccountStatus::Deleted as i32 {
            return Err(Status::unauthenticated(ACCOUNT_DELETED));
        }

        // Enforce server-wide bans written by BanUser. The ban key is set with
        // an optional TTL, so an expired ban is treated as "not banned".
        let ban_key = crate::db::redis_mappings::map_server_ban_to_redis(id);
        let mut conn = self.db.redis();
        let banned: bool = match conn.exists::<_, bool>(&ban_key).await {
            Ok(exists) => exists,
            // On a transient Redis error we fail open but log loudly, so the
            // legitimate non-banned majority is not locked out by an infra
            // blip. A banned user cannot exploit this without also taking down
            // Redis.
            Err(e) => {
                tracing::warn!("failed to query server_ban for user {}: {:?}", id, e);
                false
            }
        };
        if banned {
            return Err(Status::permission_denied(error_msg::BAN));
        }

        Ok(())
    }

    pub async fn get_rabbitmq_manager(&self) -> anyhow::Result<TrackedRabbitMqObject> {
        let inner = self
            .rabbitmq
            .get()
            .await
            .context("cannot get rabbitmq connection")?;
        gauge!("rabbitmq_connections").increment(1.0);
        Ok(TrackedRabbitMqObject { inner })
    }
}

/// Authentication service provider
#[derive(Debug)]
pub struct AuthServiceProvider {
    pub shared_data: Arc<SharedData>,
    pub db: DbPool,
    pub rabbitmq: deadpool_lapin::Pool,
}

impl AuthServiceProvider {
    pub async fn get_rabbitmq_manager(&self) -> anyhow::Result<TrackedRabbitMqObject> {
        let inner = self
            .rabbitmq
            .get()
            .await
            .context("cannot get rabbitmq connection")?;
        gauge!("rabbitmq_connections").increment(1.0);
        Ok(TrackedRabbitMqObject { inner })
    }
}

/// Stream type for verification responses
pub type VerifyStream =
    Pin<Box<dyn tokio_stream::Stream<Item = Result<VerifyResponse, Status>> + Send>>;

/// Implementation of Authentication service methods
#[tonic::async_trait]
impl auth_service_server::AuthService for AuthServiceProvider {
    #[tracing::instrument(skip(self))]
    async fn register(
        &self,
        request: Request<RegisterRequest>,
    ) -> Result<Response<RegisterResponse>, Status> {
        process::register::register(self, request).await
    }

    #[tracing::instrument(skip(self))]
    async fn auth(&self, request: Request<AuthRequest>) -> Result<Response<AuthResponse>, Status> {
        process::auth::auth(self, request).await
    }

    type VerifyStream = VerifyStream;

    #[tracing::instrument(skip(self))]
    async fn verify(
        &self,
        request: Request<VerifyRequest>,
    ) -> Result<Response<Self::VerifyStream>, Status> {
        process::verify::email_verify(self, request).await
    }
}

/// Basic service implementation providing server information and utilities
#[derive(Debug)]
pub struct BasicServiceProvider {
    pub shared_data: Arc<SharedData>,
    pub db: DbPool,
}

/// Implementation of Basic service methods
#[tonic::async_trait]
impl BasicService for BasicServiceProvider {
    /// Get current server timestamp in UTC
    #[tracing::instrument(skip(self))]
    async fn timestamp(
        &self,
        _request: Request<TimestampRequest>,
    ) -> Result<Response<TimestampResponse>, Status> {
        // Return current UTC timestamp
        let time = chrono::Utc::now();
        let res = TimestampResponse {
            timestamp: Some(time.into()),
        };
        Ok(Response::new(res))
    }

    /// Get server information including the version, status and configuration
    #[tracing::instrument(skip(self))]
    async fn get_server_info(
        &self,
        _request: Request<GetServerInfoRequest>,
    ) -> Result<Response<pb::service::basic::server::v1::GetServerInfoResponse>, Status> {
        let mut res = SERVER_INFO_RPC.clone();
        res.status = self.shared_data.get_maintaining().into();
        // The minimum client version comes from the runtime configuration, so
        // it cannot be baked into the static SERVER_INFO_RPC
        res.minimum_client_version = Some(
            self.shared_data
                .cfg()
                .main_cfg
                .minimum_client_version
                .into(),
        );
        Ok(Response::new(res))
    }

    /// Convert OCID to internal user ID
    #[tracing::instrument(skip(self))]
    async fn get_id(
        &self,
        request: Request<GetIdRequest>,
    ) -> Result<Response<GetIdResponse>, Status> {
        let req = request.into_inner();
        match get_id(&OCID(req.ocid), &self.db).await {
            Ok(id) => Ok(Response::new(GetIdResponse { id: *id })),
            Err(_) => Err(Status::not_found(not_found::USER)),
        }
    }

    /// Handle support requests
    #[tracing::instrument(skip(self))]
    async fn support(
        &self,
        request: Request<SupportRequest>,
    ) -> Result<Response<SupportResponse>, Status> {
        support(self, request).await
    }

    #[tracing::instrument(skip(self))]
    async fn get_preset_user_status(
        &self,
        request: Request<GetPresetUserStatusRequest>,
    ) -> Result<Response<GetPresetUserStatusResponse>, Status> {
        get_preset_user_status(self, request).await
    }

    #[tracing::instrument(skip(self))]
    async fn ping(&self, _request: Request<PingRequest>) -> Result<Response<PingResponse>, Status> {
        Ok(Response::new(PingResponse {}))
    }

    /// Get VoIP configuration (STUN/TURN servers). Requires authentication so
    /// TURN credentials are not handed out to anonymous clients.
    #[tracing::instrument(skip(self))]
    async fn get_voip_config(
        &self,
        request: Request<GetVoipConfigRequest>,
    ) -> Result<Response<GetVoipConfigResponse>, Status> {
        process::get_voip_config(self, request).await
    }
}

// Static server information initialized at startup
// Contains version, name, and other immutable server properties
// `minimum_client_version` is filled per-request in the RPC handler because it
// comes from the runtime configuration
static SERVER_INFO_RPC: LazyLock<pb::service::basic::server::v1::GetServerInfoResponse> =
    LazyLock::new(|| pb::service::basic::server::v1::GetServerInfoResponse {
        server_version: Some(*VERSION_SPLIT),
        status: RunningStatus::Normal as i32,
        unique_identifier: SERVER_INFO.unique_id.to_string(),
        server_name: SERVER_INFO.server_name.to_string(),
        minimum_client_version: None,
    });

/// Server management service implementation
/// Provides administrative functions like account deletion
#[tonic::async_trait]
impl ServerManageService for ServerManageServiceProvider {
    /// Permanently delete a user account
    #[tracing::instrument(skip(self))]
    async fn delete_account(
        &self,
        request: Request<DeleteAccountRequest>,
    ) -> Result<Response<DeleteAccountResponse>, Status> {
        let actor = process::get_id_from_req(&request);
        let target = Some(request.get_ref().user_id);
        let response = process::delete_account(self, request).await?;
        if let Some(actor) = actor {
            process::record_audit(&self.db, actor, "deleteAccount", target).await;
        }
        Ok(response)
    }

    #[tracing::instrument(skip(self))]
    async fn set_server_status(
        &self,
        request: Request<SetServerStatusRequest>,
    ) -> Result<Response<SetServerStatusResponse>, Status> {
        let actor = process::get_id_from_req(&request);
        let target = None;
        let response = process::set_server_status(self, request).await?;
        if let Some(actor) = actor {
            process::record_audit(&self.db, actor, "setServerStatus", target).await;
        }
        Ok(response)
    }

    #[tracing::instrument(skip(self))]
    async fn publish_announcement(
        &self,
        request: Request<PublishAnnouncementRequest>,
    ) -> Result<Response<PublishAnnouncementResponse>, Status> {
        let actor = process::get_id_from_req(&request);
        let target = None;
        let response = process::publish_announcement(self, request).await?;
        if let Some(actor) = actor {
            process::record_audit(&self.db, actor, "publishAnnouncement", target).await;
        }
        Ok(response)
    }

    #[tracing::instrument(skip(self))]
    async fn get_config(
        &self,
        request: Request<GetConfigRequest>,
    ) -> Result<Response<GetConfigResponse>, Status> {
        process::get_config(self, request).await
    }

    #[tracing::instrument(skip(self))]
    async fn set_config(
        &self,
        request: Request<SetConfigRequest>,
    ) -> Result<Response<SetConfigResponse>, Status> {
        let actor = process::get_id_from_req(&request);
        let target = None;
        let response = process::set_config(self, request).await?;
        if let Some(actor) = actor {
            process::record_audit(&self.db, actor, "setConfig", target).await;
        }
        Ok(response)
    }

    #[tracing::instrument(skip(self))]
    async fn get_monitoring_metrics(
        &self,
        request: Request<GetMonitoringMetricsRequest>,
    ) -> Result<Response<GetMonitoringMetricsResponse>, Status> {
        process::get_monitoring_metrics(self, request).await
    }

    #[tracing::instrument(skip(self))]
    async fn get_historical_metrics(
        &self,
        request: Request<GetHistoricalMetricsRequest>,
    ) -> Result<Response<GetHistoricalMetricsResponse>, Status> {
        process::get_historical_metrics(self, request).await
    }

    async fn get_panel_status(
        &self,
        request: Request<GetPanelStatusRequest>,
    ) -> Result<Response<GetPanelStatusResponse>, Status> {
        process::get_panel_status(self, request).await
    }

    async fn list_audit_events(
        &self,
        request: Request<ListAuditEventsRequest>,
    ) -> Result<Response<ListAuditEventsResponse>, Status> {
        process::list_audit_events(self, request).await
    }

    #[tracing::instrument(skip(self))]
    async fn list_users(
        &self,
        request: Request<ListUsersRequest>,
    ) -> Result<Response<ListUsersResponse>, Status> {
        process::list_users(self, request).await
    }

    #[tracing::instrument(skip(self))]
    async fn ban_user(
        &self,
        request: Request<BanUserRequest>,
    ) -> Result<Response<BanUserResponse>, Status> {
        let actor = process::get_id_from_req(&request);
        let target = Some(request.get_ref().user_id);
        let response = process::server_ban_user(self, request).await?;
        if let Some(actor) = actor {
            process::record_audit(&self.db, actor, "banUser", target).await;
        }
        Ok(response)
    }

    #[tracing::instrument(skip(self))]
    async fn unban_user(
        &self,
        request: Request<UnbanUserRequest>,
    ) -> Result<Response<UnbanUserResponse>, Status> {
        let actor = process::get_id_from_req(&request);
        let target = Some(request.get_ref().user_id);
        let response = process::server_unban_user(self, request).await?;
        if let Some(actor) = actor {
            process::record_audit(&self.db, actor, "unbanUser", target).await;
        }
        Ok(response)
    }

    #[tracing::instrument(skip(self))]
    async fn assign_server_role(
        &self,
        request: Request<AssignServerRoleRequest>,
    ) -> Result<Response<AssignServerRoleResponse>, Status> {
        let actor = process::get_id_from_req(&request);
        let target = Some(request.get_ref().user_id);
        let response = process::assign_server_role(self, request).await?;
        if let Some(actor) = actor {
            process::record_audit(&self.db, actor, "assignRole", target).await;
        }
        Ok(response)
    }

    #[tracing::instrument(skip(self))]
    async fn remove_server_role(
        &self,
        request: Request<RemoveServerRoleRequest>,
    ) -> Result<Response<RemoveServerRoleResponse>, Status> {
        let actor = process::get_id_from_req(&request);
        let target = Some(request.get_ref().user_id);
        let response = process::remove_server_role(self, request).await?;
        if let Some(actor) = actor {
            process::record_audit(&self.db, actor, "removeRole", target).await;
        }
        Ok(response)
    }

    #[tracing::instrument(skip(self))]
    async fn list_user_server_roles(
        &self,
        request: Request<ListUserServerRolesRequest>,
    ) -> Result<Response<ListUserServerRolesResponse>, Status> {
        process::list_user_server_roles(self, request).await
    }

    #[tracing::instrument(skip(self))]
    async fn list_server_roles(
        &self,
        request: Request<ListServerRolesRequest>,
    ) -> Result<Response<ListServerRolesResponse>, Status> {
        process::list_server_roles(self, request).await
    }

    #[tracing::instrument(skip(self))]
    async fn list_server_role_permissions(
        &self,
        request: Request<ListServerRolePermissionsRequest>,
    ) -> Result<Response<ListServerRolePermissionsResponse>, Status> {
        process::list_server_role_permissions(self, request).await
    }

    #[tracing::instrument(skip(self))]
    async fn list_sessions(
        &self,
        request: Request<ListSessionsRequest>,
    ) -> Result<Response<ListSessionsResponse>, Status> {
        process::list_sessions(self, request).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_version_split() {
        let ver_concat = format!(
            "{}.{}.{}",
            VERSION_SPLIT.major, VERSION_SPLIT.minor, VERSION_SPLIT.patch
        );
        assert_eq!(ver_concat, base::build::PKG_VERSION);
    }
}
