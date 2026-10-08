//! An in-process fake remote homeserver used by the federation tests.

use std::sync::Arc;

use ruma::api::federation::authentication::{XMatrix, XMatrixSigningInput};
use ruma::api::federation::discovery::ServerSigningKeys;
use ruma::serde::Base64;
use ruma::signatures::{Ed25519KeyPair, sign_json};
use ruma::{MilliSecondsSinceUnixEpoch, ServerName};

/// A minimal remote homeserver with its own ed25519 key and a key endpoint.
pub struct FakeHomeserver {
    pub server_name: ruma::OwnedServerName,
    pub base_url: String,
    pub key: Arc<Ed25519KeyPair>,
}

impl FakeHomeserver {
    /// Spawn the key endpoint on a random local port.
    pub async fn spawn() -> Self {
        let key = std::sync::Arc::new(
            Ed25519KeyPair::from_der(&Ed25519KeyPair::generate(), "0".to_owned())
                .expect("generate ed25519 key"),
        );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server_name: ruma::OwnedServerName = format!("localhost:{port}").parse().unwrap();
        let base_url = format!("http://localhost:{port}");

        let key_for_handler = Arc::clone(&key);
        let server_name_for_handler = server_name.clone();
        let app = axum::Router::new().route(
            "/_matrix/key/v2/server",
            axum::routing::get(move || {
                let key = key_for_handler;
                let server_name = server_name_for_handler.clone();
                async move {
                    let keys = Self::signing_keys_document(&server_name, &key);
                    axum::Json(serde_json::to_value(&keys).unwrap())
                }
            }),
        );
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });

        Self {
            server_name,
            base_url,
            key,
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
        use ruma::signatures::{hash_and_sign_event, reference_hash};
        let rules = ruma::RoomVersionId::V11.rules().unwrap();
        hash_and_sign_event(
            self.server_name.as_str(),
            &*self.key,
            &mut stub,
            &rules.redaction,
        )
        .expect("sign join event");
        let event_id = format!("${}", reference_hash(&stub, &rules).unwrap());
        let json = serde_json::to_string(&stub).unwrap();
        (event_id, json)
    }
}
