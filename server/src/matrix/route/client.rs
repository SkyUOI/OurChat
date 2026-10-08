use axum::{Json, routing};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

use crate::matrix::auth::MatrixState;

#[derive(Debug, Serialize, Deserialize)]
pub struct VersionResponse {
    pub unstable_features: HashMap<String, bool>,
    pub versions: Vec<String>,
}

pub async fn versions() -> Json<VersionResponse> {
    let response = VersionResponse {
        unstable_features: collection_literals::collection! {},
        versions: vec!["v1.13".to_owned()],
    };
    Json(response)
}

/// Routes mounted at /_matrix/client/versions.
pub fn configure_versions_route() -> axum::Router<MatrixState> {
    axum::Router::new().route("/versions", routing::get(versions))
}

/// Routes mounted at /_matrix/client/v3.
pub fn configure_route() -> axum::Router<MatrixState> {
    super::login::configure_route()
        .merge(super::session::configure_route())
        .merge(super::rooms::configure_route())
        .merge(super::membership::configure_route())
        .merge(super::message::configure_route())
        .merge(super::room_ops::configure_route())
        .merge(super::profile::configure_route())
        .merge(super::config_data::configure_route())
        .merge(super::e2ee::configure_route())
        .merge(super::sync::configure_route())
}
