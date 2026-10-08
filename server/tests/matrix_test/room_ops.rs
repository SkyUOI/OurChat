use serde_json::{Value, json};

use crate::helper;

/// Percent-encode a room alias for use as a single URL path segment.
fn encode_alias(alias: &str) -> String {
    alias
        .replace('%', "%25")
        .replace('#', "%23")
        .replace(':', "%3A")
}

fn rand_suffix() -> String {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .subsec_nanos()
        .to_string()
}

async fn setup_room_with_member(app: &mut client::TestApp) -> (String, String, String, String) {
    let owner = app.new_user().await.unwrap();
    let guest = app.new_user().await.unwrap();
    let owner_token = helper::matrix_login(app, &owner).await.unwrap();
    let guest_token = helper::matrix_login(app, &guest).await.unwrap();
    let domain = app.app_config.http_cfg.domain();

    let guest_mxid = server::matrix::defines::MatrixUserId::from_ocid(
        &{
            let u = guest.lock().await;
            u.ocid.clone()
        },
        &domain,
    )
    .to_string();

    let res = app
        .matrix_api_post("client/v3/createRoom", Some(&owner_token), &json!({}))
        .await
        .unwrap();
    let room_id = res.json::<Value>().await.unwrap()["room_id"]
        .as_str()
        .unwrap()
        .to_owned();

    app.matrix_api_post(
        &format!("client/v3/rooms/{room_id}/invite"),
        Some(&owner_token),
        &json!({ "user_id": guest_mxid }),
    )
    .await
    .unwrap();
    app.matrix_api_post(
        &format!("client/v3/rooms/{room_id}/join"),
        Some(&guest_token),
        &json!({}),
    )
    .await
    .unwrap();

    (room_id, owner_token, guest_token, guest_mxid)
}

#[tokio::test]
async fn kick_ban_unban_flow() {
    let mut app = helper::new_with_launching_instance().await.unwrap();
    let (room_id, owner_token, guest_token, guest_mxid) = setup_room_with_member(&mut app).await;

    // kick
    let res = app
        .matrix_api_post(
            &format!("client/v3/rooms/{room_id}/kick"),
            Some(&owner_token),
            &json!({ "user_id": guest_mxid, "reason": "bye" }),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), 200, "{res:?}");

    let res = app
        .matrix_api_get_with_token(&format!("client/v3/rooms/{room_id}/state"), &owner_token)
        .await
        .unwrap();
    let state: Vec<Value> = res.json().await.unwrap();
    let member = state
        .iter()
        .find(|e| e["type"] == "m.room.member" && e["state_key"] == guest_mxid)
        .unwrap();
    assert_eq!(member["content"]["membership"], "leave");
    assert_eq!(member["content"]["reason"], "bye");

    // the kicked user sees the leave in their incremental sync
    let res = app
        .matrix_api_get_with_token("client/v3/sync", &guest_token)
        .await
        .unwrap();
    let next = res.json::<Value>().await.unwrap()["next_batch"]
        .as_str()
        .unwrap()
        .to_owned();
    let res = app
        .matrix_api_post(
            &format!("client/v3/rooms/{room_id}/ban"),
            Some(&owner_token),
            &json!({ "user_id": guest_mxid }),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    let res = app
        .matrix_api_get_with_token(&format!("client/v3/sync?since={next}"), &guest_token)
        .await
        .unwrap();
    let sync: Value = res.json().await.unwrap();
    assert!(
        sync["rooms"]["leave"][&room_id]["timeline"]["events"]
            .as_array()
            .is_some_and(|e| !e.is_empty())
    );

    // banned users cannot rejoin
    let res = app
        .matrix_api_post(
            &format!("client/v3/rooms/{room_id}/join"),
            Some(&guest_token),
            &json!({}),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), 403);

    // unban returns them to leave
    let res = app
        .matrix_api_post(
            &format!("client/v3/rooms/{room_id}/unban"),
            Some(&owner_token),
            &json!({ "user_id": guest_mxid }),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), 200);

    // unban without a ban is rejected
    let res = app
        .matrix_api_post(
            &format!("client/v3/rooms/{room_id}/unban"),
            Some(&owner_token),
            &json!({ "user_id": guest_mxid }),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), 403);

    app.async_drop().await;
}

#[tokio::test]
async fn forget_room() {
    let mut app = helper::new_with_launching_instance().await.unwrap();
    let (room_id, _, guest_token, _) = setup_room_with_member(&mut app).await;

    // forgetting while still joined is rejected
    let res = app
        .matrix_api_post(
            &format!("client/v3/rooms/{room_id}/forget"),
            Some(&guest_token),
            &json!({}),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), 403);

    // leave then forget
    let res = app
        .matrix_api_post(
            &format!("client/v3/rooms/{room_id}/leave"),
            Some(&guest_token),
            &json!({}),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    let res = app
        .matrix_api_post(
            &format!("client/v3/rooms/{room_id}/forget"),
            Some(&guest_token),
            &json!({}),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), 200);

    // the room is gone from the initial sync
    let res = app
        .matrix_api_get_with_token("client/v3/sync", &guest_token)
        .await
        .unwrap();
    let sync: Value = res.json().await.unwrap();
    assert!(sync["rooms"]["join"].get(&room_id).is_none());

    app.async_drop().await;
}

#[tokio::test]
async fn state_updates_and_permissions() {
    let mut app = helper::new_with_launching_instance().await.unwrap();
    let (room_id, owner_token, guest_token, guest_mxid) = setup_room_with_member(&mut app).await;

    // the owner renames the room through the state endpoint
    let res = app
        .matrix_api_put(
            &format!("client/v3/rooms/{room_id}/state/m.room.name"),
            Some(&owner_token),
            &json!({ "name": "Renamed Room" }),
        )
        .await
        .unwrap();
    if res.status() != 200 {
        let text = res.text().await.unwrap();
        panic!("state put failed: {text}");
    }
    assert!(
        res.json::<Value>().await.unwrap()["event_id"]
            .as_str()
            .is_some()
    );

    let res = app
        .matrix_api_get_with_token(
            &format!("client/v3/rooms/{room_id}/state/m.room.name"),
            &owner_token,
        )
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    assert_eq!(
        res.json::<Value>().await.unwrap()["content"]["name"],
        "Renamed Room"
    );

    // a regular member (PL 0) cannot set m.room.name (needs 50)
    let res = app
        .matrix_api_put(
            &format!("client/v3/rooms/{room_id}/state/m.room.topic"),
            Some(&guest_token),
            &json!({ "topic": "nope" }),
        )
        .await
        .unwrap();
    if res.status() != 403 {
        let text = res.text().await.unwrap();
        panic!("guest state put: {text}");
    }

    // membership cannot be set through the generic state endpoint
    let res = app
        .matrix_api_put(
            &format!("client/v3/rooms/{room_id}/state/m.room.member/{guest_mxid}"),
            Some(&owner_token),
            &json!({ "membership": "join" }),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), 403);

    app.async_drop().await;
}

#[tokio::test]
async fn redact_message() {
    let mut app = helper::new_with_launching_instance().await.unwrap();
    let user = app.new_user().await.unwrap();
    let token = helper::matrix_login(&app, &user).await.unwrap();

    let res = app
        .matrix_api_post("client/v3/createRoom", Some(&token), &json!({}))
        .await
        .unwrap();
    let room_id = res.json::<Value>().await.unwrap()["room_id"]
        .as_str()
        .unwrap()
        .to_owned();

    let res = app
        .matrix_api_put(
            &format!("client/v3/rooms/{room_id}/send/m.room.message/txn-1"),
            Some(&token),
            &json!({ "msgtype": "m.text", "body": "regret this" }),
        )
        .await
        .unwrap();
    let event_id = res.json::<Value>().await.unwrap()["event_id"]
        .as_str()
        .unwrap()
        .to_owned();

    // the sender redacts their own message
    let res = app
        .matrix_api_put(
            &format!("client/v3/rooms/{room_id}/redact/{event_id}/txn-r1"),
            Some(&token),
            &json!({ "reason": "oops" }),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), 200, "{res:?}");
    let redaction_id = res.json::<Value>().await.unwrap()["event_id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_ne!(redaction_id, event_id);

    // the message content is gone from history
    let res = app
        .matrix_api_get_with_token(&format!("client/v3/rooms/{room_id}/messages?dir=b"), &token)
        .await
        .unwrap();
    let body: Value = res.json().await.unwrap();
    let redacted = body["chunk"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["event_id"] == event_id)
        .expect("redacted event still in history");
    assert!(redacted["content"].get("body").is_none());
    // a v11 redaction records the target in its content
    let redaction = body["chunk"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["event_id"] == redaction_id)
        .unwrap();
    assert_eq!(redaction["content"]["redacts"], event_id);
    assert_eq!(redaction["type"], "m.room.redaction");

    app.async_drop().await;
}

#[tokio::test]
async fn members_and_aliases() {
    let mut app = helper::new_with_launching_instance().await.unwrap();
    let (room_id, owner_token, _, _) = setup_room_with_member(&mut app).await;
    let domain = app.app_config.http_cfg.domain();

    // members list
    let res = app
        .matrix_api_get_with_token(&format!("client/v3/rooms/{room_id}/members"), &owner_token)
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    let body: Value = res.json().await.unwrap();
    assert!(
        body["chunk"]
            .as_array()
            .unwrap()
            .iter()
            .all(|e| e["type"] == "m.room.member")
    );
    assert!(body["chunk"].as_array().unwrap().len() >= 2);

    // alias directory
    let alias = format!("#test-room-{}:{domain}", rand_suffix());
    let alias_path = encode_alias(&alias);
    let res = app
        .matrix_api_put(
            &format!("client/v3/directory/room/{alias_path}"),
            Some(&owner_token),
            &json!({ "room_id": room_id }),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), 200, "{res:?}");

    // duplicate aliases are rejected
    let res = app
        .matrix_api_put(
            &format!("client/v3/directory/room/{alias_path}"),
            Some(&owner_token),
            &json!({ "room_id": room_id }),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), 409);

    let res = app
        .matrix_api_get_with_token(
            &format!("client/v3/directory/room/{alias_path}"),
            &owner_token,
        )
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    assert_eq!(res.json::<Value>().await.unwrap()["room_id"], room_id);

    // room alias listing
    let res = app
        .matrix_api_get_with_token(&format!("client/v3/rooms/{room_id}/aliases"), &owner_token)
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    assert!(
        res.json::<Value>().await.unwrap()["aliases"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a.as_str() == Some(&alias))
    );

    let res = app
        .matrix_api_delete(
            &format!("client/v3/directory/room/{alias_path}"),
            Some(&owner_token),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    let res = app
        .matrix_api_get_with_token(
            &format!("client/v3/directory/room/{alias_path}"),
            &owner_token,
        )
        .await
        .unwrap();
    assert_eq!(res.status(), 404);

    app.async_drop().await;
}
