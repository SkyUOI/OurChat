use serde_json::{Value, json};

use crate::helper;

async fn create_room(app: &client::TestApp, token: &str) -> String {
    let res = app
        .matrix_api_post(
            "client/v3/createRoom",
            Some(token),
            &json!({ "name": "Messaging Test" }),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), 200, "{res:?}");
    res.json::<Value>().await.unwrap()["room_id"]
        .as_str()
        .unwrap()
        .to_owned()
}

async fn send_message(
    app: &client::TestApp,
    token: &str,
    room_id: &str,
    txn: &str,
    text: &str,
) -> String {
    let res = app
        .matrix_api_put(
            &format!("client/v3/rooms/{room_id}/send/m.room.message/{txn}"),
            Some(token),
            &json!({ "msgtype": "m.text", "body": text }),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), 200, "{res:?}");
    res.json::<Value>().await.unwrap()["event_id"]
        .as_str()
        .unwrap()
        .to_owned()
}

async fn sync(app: &client::TestApp, token: &str, since: Option<&str>) -> Value {
    let url = match since {
        Some(s) => format!("client/v3/sync?since={s}"),
        None => "client/v3/sync".to_owned(),
    };
    let res = app.matrix_api_get_with_token(&url, token).await.unwrap();
    assert_eq!(res.status(), 200, "{res:?}");
    res.json().await.unwrap()
}

fn timeline_texts(sync: &Value, room_id: &str) -> Vec<String> {
    sync["rooms"]["join"][room_id]["timeline"]["events"]
        .as_array()
        .map(|events| {
            events
                .iter()
                .filter(|e| e["type"] == "m.room.message")
                .filter_map(|e| e["content"]["body"].as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

#[tokio::test]
async fn send_and_sync() {
    let mut app = helper::new_with_launching_instance().await.unwrap();
    let user = app.new_user().await.unwrap();
    let token = helper::matrix_login(&app, &user).await.unwrap();

    let room_id = create_room(&app, &token).await;
    let event_id = send_message(&app, &token, &room_id, "txn1", "hello world").await;
    assert!(event_id.starts_with('$'));

    // initial sync shows the room with the message in the timeline
    let initial = sync(&app, &token, None).await;
    let next_batch = initial["next_batch"].as_str().unwrap().to_owned();
    assert!(next_batch.starts_with('s'), "{next_batch}");
    let texts = timeline_texts(&initial, &room_id);
    assert_eq!(texts, vec!["hello world".to_owned()]);
    // the timeline event carries an event id but no room id (sync format)
    let timeline_event = initial["rooms"]["join"][&room_id]["timeline"]["events"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["type"] == "m.room.message")
        .unwrap()
        .clone();
    assert_eq!(timeline_event["event_id"].as_str().unwrap(), event_id);
    assert!(timeline_event.get("room_id").is_none());

    // incremental sync only returns the new event
    send_message(&app, &token, &room_id, "txn2", "second message").await;
    let incremental = sync(&app, &token, Some(&next_batch)).await;
    let texts = timeline_texts(&incremental, &room_id);
    assert_eq!(texts, vec!["second message".to_owned()]);

    // a sync with no changes omits the rooms object entirely
    let next2 = incremental["next_batch"].as_str().unwrap().to_owned();
    let idle = sync(&app, &token, Some(&next2)).await;
    assert!(idle.get("rooms").is_none());

    app.async_drop().await;
}

#[tokio::test]
async fn invite_join_and_receive() {
    let mut app = helper::new_with_launching_instance().await.unwrap();
    let owner = app.new_user().await.unwrap();
    let guest = app.new_user().await.unwrap();
    let owner_token = helper::matrix_login(&app, &owner).await.unwrap();
    let guest_token = helper::matrix_login(&app, &guest).await.unwrap();
    let domain = app.app_config.http_cfg.domain();

    let guest_mxid = server::matrix::defines::MatrixUserId::from_ocid(
        &{
            let u = guest.lock().await;
            u.ocid.clone()
        },
        &domain,
    )
    .to_string();

    let room_id = create_room(&app, &owner_token).await;

    // invite
    let res = app
        .matrix_api_post(
            &format!("client/v3/rooms/{room_id}/invite"),
            Some(&owner_token),
            &json!({ "user_id": guest_mxid }),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), 200, "{res:?}");

    // the invitee's initial sync shows the invite with stripped state
    let guest_sync = sync(&app, &guest_token, None).await;
    let invite_state = &guest_sync["rooms"]["invite"][&room_id]["invite_state"]["events"];
    let invite_events = invite_state.as_array().unwrap();
    assert!(
        invite_events
            .iter()
            .any(|e| e["type"] == "m.room.create" && e.get("room_id").is_none())
    );
    assert!(
        invite_events
            .iter()
            .any(|e| e["type"] == "m.room.join_rules")
    );
    let member_invite = invite_events
        .iter()
        .find(|e| e["type"] == "m.room.member" && e["state_key"] == guest_mxid)
        .expect("invitee membership in stripped state");
    assert_eq!(member_invite["content"]["membership"], "invite");

    // join
    let res = app
        .matrix_api_post(
            &format!("client/v3/rooms/{room_id}/join"),
            Some(&guest_token),
            &json!({}),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), 200, "{res:?}");

    // the owner sends a message; the guest's incremental sync delivers it
    let guest_next = guest_sync["next_batch"].as_str().unwrap().to_owned();
    send_message(&app, &owner_token, &room_id, "txn-a", "hi guest").await;
    let incremental = sync(&app, &guest_token, Some(&guest_next)).await;
    let texts = timeline_texts(&incremental, &room_id);
    assert_eq!(texts, vec!["hi guest".to_owned()]);

    // the guest is no longer in the invite section after joining
    assert!(
        incremental
            .get("rooms")
            .and_then(|r| r.get("invite"))
            .and_then(Value::as_object)
            .is_none_or(|m| m.is_empty())
    );

    app.async_drop().await;
}

#[tokio::test]
async fn txn_idempotency() {
    let mut app = helper::new_with_launching_instance().await.unwrap();
    let user = app.new_user().await.unwrap();
    let token = helper::matrix_login(&app, &user).await.unwrap();
    let room_id = create_room(&app, &token).await;

    let first = send_message(&app, &token, &room_id, "same-txn", "only once").await;
    // replaying the same txn id must return the original event id
    let second = send_message(&app, &token, &room_id, "same-txn", "only once").await;
    assert_eq!(first, second);

    // and the message appears exactly once in the timeline
    let initial = sync(&app, &token, None).await;
    let texts = timeline_texts(&initial, &room_id);
    assert_eq!(texts, vec!["only once".to_owned()]);

    app.async_drop().await;
}

#[tokio::test]
async fn messages_pagination() {
    let mut app = helper::new_with_launching_instance().await.unwrap();
    let user = app.new_user().await.unwrap();
    let token = helper::matrix_login(&app, &user).await.unwrap();
    let room_id = create_room(&app, &token).await;

    for i in 0..5 {
        send_message(
            &app,
            &token,
            &room_id,
            &format!("txn-{i}"),
            &format!("message {i}"),
        )
        .await;
    }

    // newest-first page of 3
    let res = app
        .matrix_api_get_with_token(
            &format!("client/v3/rooms/{room_id}/messages?dir=b&limit=3"),
            &token,
        )
        .await
        .unwrap();
    assert_eq!(res.status(), 200, "{res:?}");
    let body: Value = res.json().await.unwrap();
    let chunk = body["chunk"].as_array().unwrap();
    let texts: Vec<&str> = chunk
        .iter()
        .filter_map(|e| e["content"]["body"].as_str())
        .collect();
    assert_eq!(texts, vec!["message 4", "message 3", "message 2"]);
    let end = body["end"].as_str().unwrap().to_owned();
    assert!(end.starts_with('t'), "{end}");

    // continue pagination to the remaining events
    let res = app
        .matrix_api_get_with_token(
            &format!("client/v3/rooms/{room_id}/messages?dir=b&limit=3&from={end}"),
            &token,
        )
        .await
        .unwrap();
    let body: Value = res.json().await.unwrap();
    let texts: Vec<&str> = body["chunk"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|e| e["content"]["body"].as_str())
        .collect();
    assert_eq!(texts, vec!["message 1", "message 0"]);

    app.async_drop().await;
}

#[tokio::test]
async fn join_and_send_permissions() {
    let mut app = helper::new_with_launching_instance().await.unwrap();
    let owner = app.new_user().await.unwrap();
    let outsider = app.new_user().await.unwrap();
    let owner_token = helper::matrix_login(&app, &owner).await.unwrap();
    let outsider_token = helper::matrix_login(&app, &outsider).await.unwrap();

    let room_id = create_room(&app, &owner_token).await;

    // joining a private room without an invite is rejected
    let res = app
        .matrix_api_post(
            &format!("client/v3/rooms/{room_id}/join"),
            Some(&outsider_token),
            &json!({}),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), 403);
    assert_eq!(res.json::<Value>().await.unwrap()["errcode"], "M_FORBIDDEN");

    // sending into a room you are not in is rejected
    let res = app
        .matrix_api_put(
            &format!("client/v3/rooms/{room_id}/send/m.room.message/txn-x"),
            Some(&outsider_token),
            &json!({ "msgtype": "m.text", "body": "sneak" }),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), 403);

    // leaving a room you were never in is a no-op (200)
    let res = app
        .matrix_api_post(
            &format!("client/v3/rooms/{room_id}/leave"),
            Some(&outsider_token),
            &json!({}),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), 200);

    app.async_drop().await;
}
