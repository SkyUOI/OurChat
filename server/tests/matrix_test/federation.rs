use serde_json::{Value, json};

use crate::fake_hs::FakeHomeserver;
use crate::helper;

/// Create a room with the given preset and return its id.
async fn create_room(app: &client::TestApp, token: &str, preset: &str) -> String {
    let res = app
        .matrix_api_post(
            "client/v3/createRoom",
            Some(token),
            &json!({ "preset": preset, "name": "Federation Test" }),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), 200, "{res:?}");
    res.json::<Value>().await.unwrap()["room_id"]
        .as_str()
        .unwrap()
        .to_owned()
}

struct Setup {
    app: client::TestApp,
    token: String,
    domain: String,
    remote_user: String,
}

/// (setup, fake remote homeserver, room_id)
async fn setup_with_room(preset: &str) -> (Setup, FakeHomeserver, String) {
    let mut app = helper::new_with_launching_instance().await.unwrap();
    let user = app.new_user().await.unwrap();
    let token = helper::matrix_login(&app, &user).await.unwrap();
    let domain = app.app_config.http_cfg.domain();

    let fake = FakeHomeserver::spawn().await;
    server::matrix::federation::resolve::register_override(
        fake.server_name.to_string(),
        fake.base_url.clone(),
    );
    let remote_user = format!("@remote_user:{}", fake.server_name);
    let room_id = create_room(&app, &token, preset).await;

    (
        Setup {
            app,
            token,
            domain,
            remote_user,
        },
        fake,
        room_id,
    )
}

impl Setup {
    fn base(&self) -> String {
        // The base Uri renders with a trailing slash; the request paths
        // already start with '/', so strip it to avoid a '//' path.
        let mut base = self.app.app_config.http_cfg.base_url().to_string();
        if let Some(host) = self.app.app_config.http_cfg.base_url().host()
            && (host == "0.0.0.0" || host == "127.0.0.1")
        {
            let port = self
                .app
                .app_config
                .http_cfg
                .base_url()
                .port_u16()
                .unwrap_or(80);
            base = format!("http://localhost:{port}");
        }
        base.trim_end_matches('/').to_owned()
    }

    async fn signed_get(&self, fake: &FakeHomeserver, path: &str) -> reqwest::Response {
        let url = format!("{}{}", self.base(), path);
        self.app
            .http_client
            .get(&url)
            .header(
                "Authorization",
                fake.signed_authorization("GET", &url, b"", &self.domain),
            )
            .send()
            .await
            .unwrap()
    }

    async fn signed_put(&self, fake: &FakeHomeserver, path: &str, body: &str) -> reqwest::Response {
        let url = format!("{}{}", self.base(), path);
        self.app
            .http_client
            .put(&url)
            .header("Content-Type", "application/json")
            .header(
                "Authorization",
                fake.signed_authorization("PUT", &url, body.as_bytes(), &self.domain),
            )
            .body(body.to_owned())
            .send()
            .await
            .unwrap()
    }
}

#[tokio::test]
async fn key_publication_is_signed() {
    let (mut setup, _fake, _room) = setup_with_room("public_chat").await;
    let res = setup.app.matrix_api_get("key/v2/server").await.unwrap();
    assert_eq!(res.status(), 200, "{res:?}");
    let body: Value = res.json().await.unwrap();

    assert_eq!(body["server_name"], setup.domain);
    let public_key = body["verify_keys"]["ed25519:0"]["key"].as_str().unwrap();
    assert!(!public_key.is_empty());

    // The document's self-signature must verify with the published key.
    let mut value = body.clone();
    value.as_object_mut().unwrap().remove("unsigned");
    let canonical = ruma::canonical_json::CanonicalJsonValue::try_from(value).unwrap();
    let ruma::canonical_json::CanonicalJsonValue::Object(map) = canonical else {
        panic!("not an object")
    };
    let mut key_set = std::collections::BTreeMap::new();
    key_set.insert(
        "ed25519:0".to_owned(),
        ruma::serde::Base64::parse(public_key).unwrap(),
    );
    let mut key_map = std::collections::BTreeMap::new();
    key_map.insert(setup.domain.clone(), key_set);
    ruma::signatures::verify_json(&key_map, &map).expect("self-signature verifies");

    setup.app.async_drop().await;
}

#[tokio::test]
async fn federation_requests_require_valid_signature() {
    let (mut setup, fake, room_id) = setup_with_room("public_chat").await;
    let make_join_path = format!(
        "/_matrix/federation/v1/make_join/{room_id}/{}?ver=11",
        setup.remote_user
    );

    // unsigned -> 401
    let res = setup
        .app
        .http_client
        .get(format!("{}{}", setup.base(), make_join_path))
        .send()
        .await
        .unwrap();
    let status = res.status();
    let text = res.text().await.unwrap_or_default();
    assert_eq!(status, 401, "unsigned request: {text}");

    // signed with a different key -> 401
    let impostor = FakeHomeserver::spawn().await;
    let impostor_url = format!("{}{}", setup.base(), make_join_path);
    let res = setup
        .app
        .http_client
        .get(&impostor_url)
        .header(
            "Authorization",
            impostor.signed_authorization("GET", &impostor_url, b"", &setup.domain),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 401);
    let body: Value = res.json().await.unwrap();
    assert_eq!(body["errcode"], "M_UNAUTHORIZED");

    // signed for a different destination -> 401
    let res = setup
        .app
        .http_client
        .get(format!("{}{}", setup.base(), make_join_path))
        .header(
            "Authorization",
            fake.signed_authorization(
                "GET",
                &format!("{}{}", setup.base(), make_join_path),
                b"",
                "other.example.org:8448",
            ),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 401);

    setup.app.async_drop().await;
}

#[tokio::test]
async fn remote_user_joins_public_room() {
    let (mut setup, fake, room_id) = setup_with_room("public_chat").await;

    // make_join
    let path = format!(
        "/_matrix/federation/v1/make_join/{room_id}/{}?ver=11",
        setup.remote_user
    );
    let res = setup.signed_get(&fake, &path).await;
    let status = res.status();
    let text = res.text().await.unwrap();
    assert_eq!(status, 200, "make_join failed: {text}");
    let body: Value = serde_json::from_str(&text).unwrap();
    let stub = &body["event"];
    assert_eq!(stub["type"], "m.room.member");
    assert_eq!(stub["sender"], setup.remote_user);
    assert_eq!(stub["state_key"], setup.remote_user);
    assert_eq!(stub["content"]["membership"], "join");
    assert!(
        stub["prev_events"]
            .as_array()
            .is_some_and(|p| !p.is_empty())
    );
    assert!(
        stub["signatures"].is_null(),
        "make_join stub must be unsigned"
    );

    // complete and send the join
    let canonical: ruma::canonical_json::CanonicalJsonObject =
        serde_json::from_value(stub.clone()).unwrap();
    let (event_id, pdu_json) = fake.complete_join_stub(canonical);

    let send_path = format!("/_matrix/federation/v2/send_join/{room_id}/{event_id}");
    let res = setup.signed_put(&fake, &send_path, &pdu_json).await;
    let status = res.status();
    let text = res.text().await.unwrap();
    assert_eq!(status, 200, "send_join failed: {text}");
    let body: Value = serde_json::from_str(&text).unwrap();
    // the state returned to the joining server includes the remote member
    let member = body["state"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["type"] == "m.room.member" && e["state_key"] == setup.remote_user)
        .expect("remote membership in returned state");
    assert_eq!(member["content"]["membership"], "join");
    assert!(body["auth_chain"].as_array().is_some_and(|c| !c.is_empty()));

    // the local member sees the remote join through sync
    let sync: Value = setup
        .app
        .matrix_api_get_with_token("client/v3/sync", &setup.token)
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let timeline = sync["rooms"]["join"][&room_id]["timeline"]["events"]
        .as_array()
        .unwrap();
    assert!(timeline.iter().any(|e| e["type"] == "m.room.member"
        && e["state_key"] == setup.remote_user
        && e["content"]["membership"] == "join"));

    // the joining server can fetch the event and the state ids
    let res = setup
        .signed_get(&fake, &format!("/_matrix/federation/v1/event/{event_id}"))
        .await;
    let status = res.status();
    let text = res.text().await.unwrap();
    assert_eq!(status, 200, "get_event failed: {text}");
    let body: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(body["pdus"][0]["sender"], setup.remote_user);

    let res = setup
        .signed_get(
            &fake,
            &format!("/_matrix/federation/v1/state_ids/{room_id}?event_id={event_id}"),
        )
        .await;
    assert_eq!(res.status(), 200);
    let body: Value = res.json().await.unwrap();
    assert!(
        body["pdu_ids"]
            .as_array()
            .unwrap()
            .iter()
            .any(|id| id.as_str() == Some(event_id.as_str()))
    );

    // replaying the same join event is idempotent-ish (no error)
    let res = setup.signed_put(&fake, &send_path, &pdu_json).await;
    assert_eq!(res.status(), 200, "{res:?}");

    setup.app.async_drop().await;
}

#[tokio::test]
async fn remote_join_rejections() {
    let (mut setup, fake, private_room) = setup_with_room("private_chat").await;

    // invite-only room: no remote joins until federation invites exist
    let path = format!(
        "/_matrix/federation/v1/make_join/{private_room}/{}?ver=11",
        setup.remote_user
    );
    let res = setup.signed_get(&fake, &path).await;
    assert_eq!(res.status(), 403);
    let body: Value = res.json().await.unwrap();
    assert_eq!(body["errcode"], "M_FORBIDDEN");

    // unsupported room version negotiation
    let (mut setup2, fake2, room2) = setup_with_room("public_chat").await;
    let path = format!(
        "/_matrix/federation/v1/make_join/{room2}/{}?ver=9&ver=10",
        setup2.remote_user
    );
    let res = setup2.signed_get(&fake2, &path).await;
    assert_eq!(res.status(), 400);
    let body: Value = res.json().await.unwrap();
    assert_eq!(body["errcode"], "M_INCOMPATIBLE_ROOM_VERSION");

    setup.app.async_drop().await;
    setup2.app.async_drop().await;
}
