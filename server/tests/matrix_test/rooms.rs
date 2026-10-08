use serde_json::{Value, json};

use crate::helper;

fn create_room_body(extra: Value) -> Value {
    let mut body = json!({
        "name": "Test Room",
        "topic": "A room created by the integration tests",
        "preset": "private_chat",
    });
    if let (Value::Object(dst), Value::Object(src)) = (&mut body, extra) {
        for (k, v) in src {
            dst.insert(k, v);
        }
    }
    body
}

#[tokio::test]
async fn create_room_and_read_state() {
    let mut app = helper::new_with_launching_instance().await.unwrap();
    let user = app.new_user().await.unwrap();
    let token = helper::matrix_login(&app, &user).await.unwrap();
    let domain = app.app_config.http_cfg.domain();

    let res = app
        .matrix_api_post(
            "client/v3/createRoom",
            Some(&token),
            &create_room_body(json!({})),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), 200, "{res:?}");
    let body: Value = res.json().await.unwrap();
    let room_id = body["room_id"].as_str().unwrap().to_owned();
    assert!(
        room_id.starts_with('!') && room_id.ends_with(&domain),
        "{room_id}"
    );

    // joined_rooms lists it
    let res = app
        .matrix_api_post("client/v3/joined_rooms", Some(&token), &json!({}))
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    let body: Value = res.json().await.unwrap();
    assert!(
        body["joined_rooms"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r.as_str() == Some(&room_id))
    );

    // full state contains the expected events
    let res = app
        .matrix_api_get_with_token(&format!("client/v3/rooms/{room_id}/state"), &token)
        .await
        .unwrap();
    assert_eq!(res.status(), 200, "{res:?}");
    let state: Vec<Value> = res.json().await.unwrap();
    let find = |t: &str, sk: &str| {
        state
            .iter()
            .find(|e| e["type"] == t && e["state_key"] == sk)
            .unwrap_or_else(|| panic!("missing {t} in state"))
            .clone()
    };
    let create = find("m.room.create", "");
    assert_eq!(create["content"]["room_version"], "11");

    let mxid = server::matrix::defines::MatrixUserId::from_ocid(
        &{
            let u = user.lock().await;
            u.ocid.clone()
        },
        &domain,
    )
    .to_string();
    let member = find("m.room.member", &mxid);
    assert_eq!(member["content"]["membership"], "join");
    let power_levels = find("m.room.power_levels", "");
    assert_eq!(power_levels["content"]["users"][&mxid], 100);
    assert_eq!(
        find("m.room.join_rules", "")["content"]["join_rule"],
        "invite"
    );
    assert_eq!(
        find("m.room.history_visibility", "")["content"]["history_visibility"],
        "shared"
    );
    assert_eq!(find("m.room.name", "")["content"]["name"], "Test Room");
    assert_eq!(
        find("m.room.topic", "")["content"]["topic"],
        "A room created by the integration tests"
    );

    // every event carries an event id, hashes and a server signature
    for event in &state {
        assert!(event["event_id"].as_str().unwrap().starts_with('$'));
        assert!(event["hashes"]["sha256"].is_string());
        assert!(event["signatures"][&domain]["ed25519:0"].is_string());
        assert!(event["auth_events"].as_array().is_some());
        assert!(event["prev_events"].as_array().is_some());
    }

    // single state event (empty state key via both route shapes)
    let res = app
        .matrix_api_get_with_token(
            &format!("client/v3/rooms/{room_id}/state/m.room.create"),
            &token,
        )
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    let body: Value = res.json().await.unwrap();
    assert_eq!(body["content"]["room_version"], "11");

    // the fully-qualified variant with an explicit state key
    let res = app
        .matrix_api_get_with_token(
            &format!("client/v3/rooms/{room_id}/state/m.room.member/{mxid}"),
            &token,
        )
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    let body: Value = res.json().await.unwrap();
    assert_eq!(body["content"]["membership"], "join");

    app.async_drop().await;
}

#[tokio::test]
async fn create_room_with_invite() {
    let mut app = helper::new_with_launching_instance().await.unwrap();
    let owner = app.new_user().await.unwrap();
    let invitee = app.new_user().await.unwrap();
    let owner_token = helper::matrix_login(&app, &owner).await.unwrap();
    let invitee_token = helper::matrix_login(&app, &invitee).await.unwrap();
    let domain = app.app_config.http_cfg.domain();

    let invitee_mxid = server::matrix::defines::MatrixUserId::from_ocid(
        &{
            let u = invitee.lock().await;
            u.ocid.clone()
        },
        &domain,
    )
    .to_string();

    let res = app
        .matrix_api_post(
            "client/v3/createRoom",
            Some(&owner_token),
            &create_room_body(json!({ "is_direct": true, "invite": [invitee_mxid] })),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), 200, "{res:?}");
    let room_id = res.json::<Value>().await.unwrap()["room_id"]
        .as_str()
        .unwrap()
        .to_owned();

    // the invite shows up in the room state
    let res = app
        .matrix_api_get_with_token(&format!("client/v3/rooms/{room_id}/state"), &owner_token)
        .await
        .unwrap();
    let state: Vec<Value> = res.json().await.unwrap();
    let invite_event = state
        .iter()
        .find(|e| e["type"] == "m.room.member" && e["state_key"] == invitee_mxid)
        .expect("invite membership missing");
    assert_eq!(invite_event["content"]["membership"], "invite");
    assert_eq!(invite_event["content"]["is_direct"], true);

    // the invitee is not joined, so they cannot read the state
    let res = app
        .matrix_api_get_with_token(&format!("client/v3/rooms/{room_id}/state"), &invitee_token)
        .await
        .unwrap();
    assert_eq!(res.status(), 403);
    let body: Value = res.json().await.unwrap();
    assert_eq!(body["errcode"], "M_FORBIDDEN");

    let res = app
        .matrix_api_post("client/v3/joined_rooms", Some(&invitee_token), &json!({}))
        .await
        .unwrap();
    let body: Value = res.json().await.unwrap();
    assert!(
        !body["joined_rooms"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r.as_str() == Some(&room_id))
    );

    app.async_drop().await;
}

#[tokio::test]
async fn create_room_rejections() {
    let mut app = helper::new_with_launching_instance().await.unwrap();
    let user = app.new_user().await.unwrap();
    let token = helper::matrix_login(&app, &user).await.unwrap();

    // unsupported room version
    let res = app
        .matrix_api_post(
            "client/v3/createRoom",
            Some(&token),
            &create_room_body(json!({ "room_version": "9" })),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), 400);
    let body: Value = res.json().await.unwrap();
    assert_eq!(body["errcode"], "M_UNSUPPORTED_ROOM_VERSION");

    // remote invites need federation (not yet implemented)
    let res = app
        .matrix_api_post(
            "client/v3/createRoom",
            Some(&token),
            &create_room_body(json!({ "invite": ["@someone:remote.example.org"] })),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), 403);
    let body: Value = res.json().await.unwrap();
    assert_eq!(body["errcode"], "M_FORBIDDEN");

    // unknown room
    let res = app
        .matrix_api_get_with_token("client/v3/rooms/!doesnotexist:nowhere/state", &token)
        .await
        .unwrap();
    assert_eq!(res.status(), 404);
    let body: Value = res.json().await.unwrap();
    assert_eq!(body["errcode"], "M_NOT_FOUND");

    app.async_drop().await;
}
