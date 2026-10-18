//! An in-process fake remote homeserver used by the federation tests.
//!
//! Beyond publishing its signing key, it implements enough of the
//! server-server API to interoperate with the OurChat homeserver:
//! send transactions, v2 invites, make_join/send_join and media download.

use std::sync::Arc;

use parking_lot::Mutex;
use ruma::api::federation::authentication::{XMatrix, XMatrixSigningInput};
use ruma::api::federation::discovery::ServerSigningKeys;
use ruma::serde::Base64;
use ruma::signatures::{Ed25519KeyPair, hash_and_sign_event, sign_event, sign_json};
use ruma::{MilliSecondsSinceUnixEpoch, ServerName};

#[derive(Default)]
pub struct Captured {
    pub transactions: Vec<serde_json::Value>,
    pub invites: Vec<serde_json::Value>,
    pub joins: Vec<serde_json::Value>,
}

/// A minimal remote homeserver with its own ed25519 key and a key endpoint.
pub struct FakeHomeserver {
    pub server_name: ruma::OwnedServerName,
    pub base_url: String,
    pub key: Arc<Ed25519KeyPair>,
    pub remote_user: ruma::OwnedUserId,
    pub captured: Arc<Mutex<Captured>>,
}

const V11: ruma::RoomVersionId = ruma::RoomVersionId::V11;

fn v11_rules() -> ruma::room_version_rules::RoomVersionRules {
    V11.rules().unwrap()
}

impl FakeHomeserver {
    /// Spawn the server-server endpoints on a random local port.
    pub async fn spawn() -> Self {
        let key = std::sync::Arc::new(
            Ed25519KeyPair::from_der(&Ed25519KeyPair::generate(), "0".to_owned())
                .expect("generate ed25519 key"),
        );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server_name: ruma::OwnedServerName = format!("localhost:{port}").parse().unwrap();
        let base_url = format!("http://localhost:{port}");
        let remote_user: ruma::OwnedUserId =
            format!("@remote_user:localhost:{port}").parse().unwrap();
        let captured: Arc<Mutex<Captured>> = Default::default();

        let key_for_keys = Arc::clone(&key);
        let server_name_for_keys = server_name.clone();
        let captured_for_txns = Arc::clone(&captured);
        let app = axum::Router::new()
            .route(
                "/_matrix/key/v2/server",
                axum::routing::get(move || {
                    let key = key_for_keys;
                    let server_name = server_name_for_keys;
                    async move {
                        let keys = Self::signing_keys_document(&server_name, &key);
                        axum::Json(serde_json::to_value(&keys).unwrap())
                    }
                }),
            )
            .route(
                "/_matrix/federation/v1/send/{txn_id}",
                axum::routing::put(
                    move |axum::extract::Path(txn_id): axum::extract::Path<String>,
                          body: String| {
                        let captured = captured_for_txns;
                        async move {
                            captured
                                .lock()
                                .transactions
                                .push(serde_json::from_str(&body).unwrap_or_default());
                            let _ = txn_id;
                            axum::response::Response::new(axum::body::Body::from(r#"{"pdus":{}}"#))
                        }
                    },
                ),
            )
            .route(
                "/_matrix/federation/v2/invite/{room_id}/{event_id}",
                axum::routing::put({
                    let key = Arc::clone(&key);
                    let server_name = server_name.clone();
                    let captured = Arc::clone(&captured);
                    move |body: String| async move {
                        let mut value: serde_json::Value =
                            serde_json::from_str(&body).unwrap_or_default();
                        captured.lock().invites.push(value.clone());
                        // countersign the invite event
                        if let Some(event) = value.get_mut("event").and_then(|e| e.as_object_mut())
                            && let Ok(Some(ruma::canonical_json::CanonicalJsonValue::Object(
                                mut map,
                            ))) = serde_json::to_value(event.clone())
                                .map(|v| ruma::canonical_json::CanonicalJsonValue::try_from(v).ok())
                        {
                            let _ = sign_event(
                                server_name.as_str(),
                                key.as_ref(),
                                &mut map,
                                &v11_rules().redaction,
                            );
                            event.insert(
                                "signatures".to_owned(),
                                serde_json::to_value(&map["signatures"]).unwrap_or_default(),
                            );
                        }
                        axum::Json(serde_json::json!({ "event": value["event"] }))
                    }
                }),
            )
            .route(
                "/_matrix/federation/v1/make_join/{room_id}/{user_id}",
                axum::routing::get(
                    move |axum::extract::Path((room_id, user_id)): axum::extract::Path<(
                        String,
                        String,
                    )>| {
                        async move {
                            // Build an unsigned join template for the requesting user.
                            let stub = serde_json::json!({
                                "type": "m.room.member",
                                "room_id": room_id,
                                "sender": user_id,
                                "state_key": user_id,
                                "content": { "membership": "join" },
                                "origin_server_ts": MilliSecondsSinceUnixEpoch::now().get(),
                                "depth": 3,
                                "prev_events": [],
                                "auth_events": [],
                            });
                            axum::Json(serde_json::json!({
                                "room_version": "11",
                                "event": stub,
                            }))
                        }
                    },
                ),
            )
            .route(
                "/_matrix/federation/v2/send_join/{room_id}/{event_id}",
                axum::routing::put({
                    let key = Arc::clone(&key);
                    let server_name = server_name.clone();
                    let captured = Arc::clone(&captured);
                    move |axum::extract::Path((room_id, _event_id)): axum::extract::Path<(
                        String,
                        String,
                    )>,
                          body: axum::body::Bytes| async move {
                        let remote_user = format!("@remote_user:{server_name}");
                        let body = String::from_utf8_lossy(&body).to_string();
                        captured
                            .lock()
                            .joins
                            .push(serde_json::from_str(&body).unwrap_or_default());
                        let state =
                            build_fake_room_state(&room_id, &remote_user, &key, &server_name);
                        axum::Json(serde_json::json!({
                            "state": state,
                            "auth_chain": [],
                        }))
                    }
                }),
            )
            .route(
                "/_matrix/federation/v1/media/download/{server_name}/{media_id}",
                axum::routing::get(move || async move {
                    (
                        [(http::header::CONTENT_TYPE, "text/plain")],
                        "remote media bytes",
                    )
                }),
            );

        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });

        Self {
            server_name,
            base_url,
            key,
            remote_user,
            captured,
        }
    }

    fn signing_keys_document(server_name: &ServerName, key: &Ed25519KeyPair) -> ServerSigningKeys {
        let mut keys = ServerSigningKeys::new(
            server_name.to_owned(),
            MilliSecondsSinceUnixEpoch::now()
                .checked_add(std::time::Duration::from_secs(60 * 60 * 24))
                .unwrap_or_else(MilliSecondsSinceUnixEpoch::now),
        );
        keys.verify_keys.insert(
            "ed25519:0".parse().unwrap(),
            ruma::api::federation::discovery::VerifyKey::new(Base64::new(
                key.public_key().to_vec(),
            )),
        );
        let mut value = serde_json::to_value(&keys).unwrap();
        let obj = value.as_object_mut().unwrap();
        obj.remove("signatures");
        let mut canonical = ruma::canonical_json::CanonicalJsonValue::try_from(value).unwrap();
        if let ruma::canonical_json::CanonicalJsonValue::Object(ref mut map) = canonical {
            sign_json(server_name.as_str(), key, map).unwrap();
        }
        let json = serde_json::to_value(&canonical).unwrap();
        serde_json::from_value(json).unwrap()
    }

    /// Build the Authorization header value for a signed federation request.
    ///
    /// `url` is the full request URL; the signed URI (path + query) is taken
    /// from the url-normalized form, matching what the receiving server
    /// sees after the HTTP client normalizes the request target.
    pub fn signed_authorization(
        &self,
        method: &str,
        url: &str,
        body: &[u8],
        destination: &str,
    ) -> String {
        let parsed = reqwest::Url::parse(url).expect("valid url");
        let uri = match parsed.query() {
            Some(query) => format!("{}?{query}", parsed.path()),
            None => parsed.path().to_owned(),
        };
        let mut request = http::Request::builder()
            .method(method)
            .uri(uri)
            .body(Vec::new())
            .unwrap();
        if !body.is_empty() {
            *request.body_mut() = body.to_vec();
        }
        let input = XMatrixSigningInput::new(
            self.server_name.clone(),
            destination.parse().unwrap(),
            &self.key,
        );
        let xmatrix = XMatrix::sign_http_request(&request, input).expect("sign X-Matrix");
        xmatrix.to_string()
    }

    /// Complete a make_join stub into a fully signed event: content hash,
    /// signature and the derived event id (room v11 format).
    pub fn complete_join_stub(
        &self,
        mut stub: ruma::canonical_json::CanonicalJsonObject,
    ) -> (String, String) {
        let rules = v11_rules();
        hash_and_sign_event(
            self.server_name.as_str(),
            &*self.key,
            &mut stub,
            &rules.redaction,
        )
        .expect("sign join event");
        let event_id = format!(
            "${}",
            ruma::signatures::reference_hash(&stub, &rules).unwrap()
        );
        let json = serde_json::to_string(&stub).unwrap();
        (event_id, json)
    }

    /// Build and sign one standalone event as the remote user.
    pub fn signed_event(
        &self,
        room_id: &str,
        event_type: &str,
        content: serde_json::Value,
    ) -> String {
        let mut pdu: ruma::canonical_json::CanonicalJsonObject =
            serde_json::from_value(serde_json::json!({
                "type": event_type,
                "room_id": room_id,
                "sender": self.remote_user.as_str(),
                "content": content,
                "origin_server_ts": MilliSecondsSinceUnixEpoch::now().get(),
                "depth": 100,
                "prev_events": [],
                "auth_events": [],
            }))
            .unwrap();
        let rules = v11_rules();
        hash_and_sign_event(
            self.server_name.as_str(),
            &*self.key,
            &mut pdu,
            &rules.redaction,
        )
        .expect("sign event");
        serde_json::to_string(&pdu).unwrap()
    }

    /// Build and sign an invite event from the remote user to a local user.
    pub fn signed_invite_event(&self, room_id: &str, target: &str) -> (String, String) {
        let mut pdu: ruma::canonical_json::CanonicalJsonObject =
            serde_json::from_value(serde_json::json!({
                "type": "m.room.member",
                "room_id": room_id,
                "sender": self.remote_user.as_str(),
                "state_key": target,
                "content": { "membership": "invite" },
                "origin_server_ts": MilliSecondsSinceUnixEpoch::now().get(),
                "depth": 1,
                "prev_events": [],
                "auth_events": [],
            }))
            .unwrap();
        let rules = v11_rules();
        hash_and_sign_event(
            self.server_name.as_str(),
            &*self.key,
            &mut pdu,
            &rules.redaction,
        )
        .expect("sign invite");
        let event_id = format!(
            "${}",
            ruma::signatures::reference_hash(&pdu, &rules).unwrap()
        );
        let json = serde_json::to_string(&pdu).unwrap();
        (event_id, json)
    }
}

/// Signed create/member/power-levels events of the fake room.
fn build_fake_room_state(
    room_id: &str,
    remote_user: &str,
    key: &Ed25519KeyPair,
    server_name: &ruma::ServerName,
) -> Vec<serde_json::Value> {
    let mut events = vec![];
    let rules = v11_rules();
    for (event_type, state_key, content) in [
        (
            "m.room.create",
            "",
            serde_json::json!({ "room_version": "11" }),
        ),
        (
            "m.room.member",
            remote_user,
            serde_json::json!({ "membership": "join" }),
        ),
        (
            "m.room.power_levels",
            "",
            serde_json::json!({ "users": { remote_user: 100 } }),
        ),
    ] {
        let mut pdu: ruma::canonical_json::CanonicalJsonObject =
            serde_json::from_value(serde_json::json!({
                "type": event_type,
                "room_id": room_id,
                "sender": remote_user,
                "state_key": state_key,
                "content": content,
                "origin_server_ts": MilliSecondsSinceUnixEpoch::now().get(),
                "depth": 1,
                "prev_events": [],
                "auth_events": [],
            }))
            .unwrap();
        hash_and_sign_event(server_name.as_str(), key, &mut pdu, &rules.redaction)
            .expect("sign state event");
        events.push(serde_json::to_value(&pdu).unwrap());
    }
    events
}
