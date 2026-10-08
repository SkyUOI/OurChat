pub mod auth;
pub mod authz;
pub mod defines;
pub mod error;
pub mod event;
pub mod keys;
pub mod route;
pub mod ruma_wrapper;

pub use auth::MatrixState;

pub fn configure_matrix() -> axum::Router<MatrixState> {
    axum::Router::new()
        .nest("/client", route::client::configure_versions_route())
        .nest("/client/v3", route::client::configure_route())
        .nest("/client/v1", route::media::configure_client_v1_route())
        .nest("/media/v3", route::media::configure_media_route())
}
