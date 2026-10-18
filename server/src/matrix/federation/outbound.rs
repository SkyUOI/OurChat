//! Outbound federation: signed requests to remote homeservers.

use ruma::api::federation::authentication::{XMatrix, XMatrixSigningInput};
use ruma::{MilliSecondsSinceUnixEpoch, OwnedServerName, ServerName};
use sea_orm::{ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter};

use entities::matrix_room_members::{Column as MemberColumn, Entity as MatrixRoomMembers};

use crate::matrix::federation::resolve::federation_base_url;
use crate::matrix::keys::MATRIX_SIGNING_KEY;

/// Send a signed federation request to `destination`.
///
/// `path_and_query` is the full request target (starting with `/`).
pub async fn signed_request(
    our_name: &ServerName,
    destination: &ServerName,
    method: &str,
    path_and_query: &str,
    body: Option<&serde_json::Value>,
) -> Result<reqwest::Response, String> {
    let base = federation_base_url(destination).await;
    let url = format!("{base}{path_and_query}");

    // The signature covers the normalized request target, mirroring what the
    // remote server will see on the wire.
    let parsed = reqwest::Url::parse(&url).map_err(|e| format!("invalid url: {e}"))?;
    let signed_uri = match parsed.query() {
        Some(query) => format!("{}?{query}", parsed.path()),
        None => parsed.path().to_owned(),
    };
    let body_bytes = body
        .map(|b| serde_json::to_vec(b).unwrap_or_default())
        .unwrap_or_default();

    let http_request = http::Request::builder()
        .method(method)
        .uri(&signed_uri)
        .body(body_bytes.clone())
        .map_err(|e| format!("request build failed: {e}"))?;
    let input = XMatrixSigningInput::new(
        our_name.to_owned(),
        destination.to_owned(),
        &MATRIX_SIGNING_KEY,
    );
    let xmatrix = XMatrix::sign_http_request(&http_request, input)
        .map_err(|e| format!("signing failed: {e:?}"))?;

    let mut request = reqwest::Client::new()
        .request(
            reqwest::Method::from_bytes(method.as_bytes())
                .map_err(|e| format!("bad method: {e}"))?,
            &url,
        )
        .timeout(std::time::Duration::from_secs(15))
        .header("Authorization", xmatrix.to_string());
    if let Some(body) = body {
        request = request.json(body);
    }
    request
        .send()
        .await
        .map_err(|e| format!("request failed: {e}"))
}

/// Push events to one remote server over `/federation/v1/send/{txnId}`.
pub async fn send_transaction(
    our_name: &ServerName,
    destination: &ServerName,
    pdus: Vec<serde_json::Value>,
) -> Result<(), String> {
    let txn_id = crate::helper::generate_random_string(24).to_uppercase();
    let body = serde_json::json!({
        "origin": our_name.as_str(),
        "origin_server_ts": MilliSecondsSinceUnixEpoch::now().get(),
        "pdus": pdus,
    });
    let response = signed_request(
        our_name,
        destination,
        "PUT",
        &format!("/_matrix/federation/v1/send/{txn_id}"),
        Some(&body),
    )
    .await?;
    if !response.status().is_success() {
        return Err(format!(
            "remote rejected transaction: {}",
            response.status()
        ));
    }
    Ok(())
}

/// Deliver a locally-created event to every remote server with a joined
/// member in the room. Failures are logged only; a persistent retry queue
/// is future work.
pub async fn deliver_event_to_remotes(
    db: &DatabaseConnection,
    our_name: &ServerName,
    room_id: &ruma::RoomId,
    event_json: &serde_json::Value,
) {
    let members = match MatrixRoomMembers::find()
        .filter(MemberColumn::RoomId.eq(room_id.to_string()))
        .filter(MemberColumn::Membership.eq("join"))
        .all(db)
        .await
    {
        Ok(members) => members,
        Err(e) => {
            tracing::warn!("failed to list room members for federation delivery: {e:?}");
            return;
        }
    };
    let mut remotes: Vec<OwnedServerName> = vec![];
    for member in members {
        let Ok(user) = ruma::UserId::parse(member.user_id.as_str()) else {
            continue;
        };
        let server = user.server_name();
        if server != our_name && !remotes.iter().any(|s| s == server) {
            remotes.push(server.to_owned());
        }
    }
    for destination in remotes {
        if let Err(e) = send_transaction(our_name, &destination, vec![event_json.clone()]).await {
            tracing::warn!("federation delivery to {destination} failed (no retry yet): {e}");
        }
    }
}
