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
    axum::Router::new().nest("/client", route::client::configure_route())
}
