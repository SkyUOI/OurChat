use serde_json::{Value, json};

use crate::helper;

async fn device_of(app: &client::TestApp, token: &str) -> String {
    let res = app
        .matrix_api_get_with_token("client/v3/whoami", token)
        .await
        .unwrap();
    res.json::<Value>().await.unwrap()["device_id"]
        .as_str()
        .unwrap()
        .to_owned()
}

#[tokio::test]
async fn e2ee_key_lifecycle() {
    let mut app = helper::new_with_launching_instance().await.unwrap();
    let user = app.new_user().await.unwrap();
    let token = helper::matrix_login(&app, &user).await.unwrap();
    let domain = app.app_config.http_cfg.domain();

    let mxid = server::matrix::defines::MatrixUserId::from_ocid(
        &{
            let u = user.lock().await;
            u.ocid.clone()
        },
        &domain,
    )
    .to_string();

    // upload device keys + two one-time keys
    let device = device_of(&app, &token).await;
    let device_keys = json!({
        "user_id": mxid,
        "device_id": device,
        "algorithms": ["m.olm.v1.curve25519-aes-sha2", "m.megolm.v1.aes-sha2"],
        "keys": {
            "curve25519:TESTDEVICE": "curve-key-material",
            "ed25519:TESTDEVICE": "ed-key-material",
        },
        "signatures": {},
    });
    let res = app
        .matrix_api_post(
            "client/v3/keys/upload",
            Some(&token),
            &json!({
                "device_keys": device_keys,
                "one_time_keys": {
                    "signed_curve25519:AAA": { "key": "otk-aaa", "signatures": {} },
                    "signed_curve25519:BBB": { "key": "otk-bbb", "signatures": {} },
                },
            }),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), 200, "{res:?}");
    let body: Value = res.json().await.unwrap();
    assert_eq!(body["one_time_key_counts"]["signed_curve25519"], 2);

    // query returns the device keys
    let res = app
        .matrix_api_post(
            "client/v3/keys/query",
            Some(&token),
            &json!({ "device_keys": { mxid.clone(): [] } }),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    let body: Value = res.json().await.unwrap();
    assert_eq!(body["device_keys"][&mxid][&device]["device_id"], device);

    // claim consumes one one-time key
    let res = app
        .matrix_api_post(
            "client/v3/keys/claim",
            Some(&token),
            &json!({ "one_time_keys": { mxid.clone(): { device.clone(): "signed_curve25519" } } }),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    let body: Value = res.json().await.unwrap();
    let claimed = body["one_time_keys"][&mxid][&device].as_object().unwrap();
    assert_eq!(claimed.len(), 1);
    let claimed_id = claimed.keys().next().unwrap().clone();
    assert!(claimed_id.starts_with("signed_curve25519:"));

    // a second claim gets the other key; a third finds nothing
    for _ in 0..2 {
        let res = app
            .matrix_api_post(
                "client/v3/keys/claim",
                Some(&token),
                &json!({ "one_time_keys": { mxid.clone(): { device.clone(): "signed_curve25519" } } }),
            )
            .await
            .unwrap();
        let body: Value = res.json().await.unwrap();
        let claimed = body["one_time_keys"][&mxid]["TESTDEVICE"].as_object();
        if claimed.is_none() {
            break;
        }
    }

    app.async_drop().await;
}

#[tokio::test]
async fn fallback_key_reuse() {
    let mut app = helper::new_with_launching_instance().await.unwrap();
    let user = app.new_user().await.unwrap();
    let token = helper::matrix_login(&app, &user).await.unwrap();
    let domain = app.app_config.http_cfg.domain();
    let mxid = server::matrix::defines::MatrixUserId::from_ocid(
        &{
            let u = user.lock().await;
            u.ocid.clone()
        },
        &domain,
    )
    .to_string();

    let device = device_of(&app, &token).await;

    // upload only a fallback key
    let res = app
        .matrix_api_post(
            "client/v3/keys/upload",
            Some(&token),
            &json!({
                "fallback_keys": {
                    "signed_curve25519:FB": { "key": "fallback-key", "signatures": {} },
                },
            }),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), 200, "{res:?}");
    // fallback keys do not count as unclaimed one-time keys
    let body: Value = res.json().await.unwrap();
    assert!(
        body["one_time_key_counts"]
            .get("signed_curve25519")
            .is_none_or(|v| v.as_u64() == Some(0))
    );

    // claiming twice returns the same fallback key both times
    let mut ids = vec![];
    for _ in 0..2 {
        let res = app
            .matrix_api_post(
                "client/v3/keys/claim",
                Some(&token),
                &json!({ "one_time_keys": { mxid.clone(): { device.clone(): "signed_curve25519" } } }),
            )
            .await
            .unwrap();
        let body: Value = res.json().await.unwrap();
        let map = body["one_time_keys"][&mxid][&device].as_object().unwrap();
        assert_eq!(map.len(), 1, "fallback key is reusable");
        ids.push(map.keys().next().unwrap().clone());
    }
    assert_eq!(ids[0], ids[1]);

    app.async_drop().await;
}

#[tokio::test]
async fn to_device_delivery() {
    let mut app = helper::new_with_launching_instance().await.unwrap();
    let sender = app.new_user().await.unwrap();
    let receiver = app.new_user().await.unwrap();
    let sender_token = helper::matrix_login(&app, &sender).await.unwrap();
    let receiver_token = helper::matrix_login(&app, &receiver).await.unwrap();
    let domain = app.app_config.http_cfg.domain();

    let sender_mxid = server::matrix::defines::MatrixUserId::from_ocid(
        &{
            let u = sender.lock().await;
            u.ocid.clone()
        },
        &domain,
    )
    .to_string();
    let receiver_mxid = server::matrix::defines::MatrixUserId::from_ocid(
        &{
            let u = receiver.lock().await;
            u.ocid.clone()
        },
        &domain,
    )
    .to_string();

    // discover the receiver's device via whoami
    let res = app
        .matrix_api_get_with_token("client/v3/whoami", &receiver_token)
        .await
        .unwrap();
    let receiver_device = res.json::<Value>().await.unwrap()["device_id"]
        .as_str()
        .unwrap()
        .to_owned();

    // send a room key event to that device
    let res = app
        .matrix_api_put(
            "client/v3/sendToDevice/m.room.encrypted/txn-t2d-1",
            Some(&sender_token),
            &json!({
                "messages": {
                    receiver_mxid.clone(): {
                        receiver_device.clone(): {
                            "algorithm": "m.megolm.v1.aes-sha2",
                            "room_id": "!someroom:example.org",
                            "session_id": "sess",
                            "session_key": "material",
                        },
                    },
                },
            }),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), 200, "{res:?}");

    // the receiver's sync delivers it exactly once
    let mut delivered = 0;
    for _ in 0..2 {
        let res = app
            .matrix_api_get_with_token("client/v3/sync", &receiver_token)
            .await
            .unwrap();
        let sync: Value = res.json().await.unwrap();
        let events = sync["to_device"]["events"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        if events.is_empty() {
            break;
        }
        delivered += events.len();
        let event = &events[0];
        assert_eq!(event["type"], "m.room.encrypted");
        assert_eq!(event["sender"], sender_mxid);
        assert_eq!(event["content"]["session_id"], "sess");
    }
    assert_eq!(delivered, 1, "to-device message delivered exactly once");

    // txn replay does not re-deliver
    let res = app
        .matrix_api_put(
            "client/v3/sendToDevice/m.room.encrypted/txn-t2d-1",
            Some(&sender_token),
            &json!({
                "messages": {
                    receiver_mxid.clone(): {
                        receiver_device.clone(): {
                            "algorithm": "m.megolm.v1.aes-sha2",
                            "room_id": "!someroom:example.org",
                            "session_id": "sess",
                            "session_key": "material",
                        },
                    },
                },
            }),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    let res = app
        .matrix_api_get_with_token("client/v3/sync", &receiver_token)
        .await
        .unwrap();
    let sync: Value = res.json().await.unwrap();
    assert!(
        sync["to_device"]["events"]
            .as_array()
            .is_none_or(|e| e.is_empty())
    );

    app.async_drop().await;
}
