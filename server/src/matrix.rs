pub mod auth;
pub mod authz;
pub mod defines;
pub mod error;
pub mod event;
pub mod federation;
pub mod keys;
pub mod route;
pub mod ruma_wrapper;

pub use auth::MatrixState;

pub fn configure_matrix(state: MatrixState) -> axum::Router {
    axum::Router::new()
        .nest("/client", route::client::configure_versions_route())
        .nest("/client/v3", route::client::configure_route())
        .nest("/client/v1", route::media::configure_client_v1_route())
        .nest("/media/v3", route::media::configure_media_route())
        .nest("/key", route::federation::configure_key_route())
        .nest("/federation", route::federation::configure_route())
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            federation::middleware,
        ))
        .with_state(state)
}
