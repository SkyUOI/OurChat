use serde_json::{Value, json};

use crate::helper;

async fn login(app: &mut client::TestApp) -> (String, String) {
    let user = app.new_user().await.unwrap();
    let token = helper::matrix_login(app, &user).await.unwrap();
    let mxid = server::matrix::defines::MatrixUserId::from_ocid(
        &{
            let u = user.lock().await;
            u.ocid.clone()
        },
        &{ app.app_config.http_cfg.domain() },
    )
    .to_string();
    (token, mxid)
}

#[tokio::test]
async fn displayname_round_trip() {
    let mut app = helper::new_with_launching_instance().await.unwrap();
    let (token, mxid) = login(&mut app).await;

    // defaults to the OurChat user name
    let res = app
        .matrix_api_get_with_token(&format!("client/v3/profile/{mxid}/displayname"), &token)
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    assert!(
        res.json::<Value>().await.unwrap()["displayname"]
            .as_str()
            .is_some()
    );

    // set and read back
    let res = app
        .matrix_api_put(
            &format!("client/v3/profile/{mxid}/displayname"),
            Some(&token),
            &json!({ "displayname": "Matrix Display Name" }),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), 200, "{res:?}");
    let res = app
        .matrix_api_get_with_token(&format!("client/v3/profile/{mxid}/displayname"), &token)
        .await
        .unwrap();
    assert_eq!(
        res.json::<Value>().await.unwrap()["displayname"],
        "Matrix Display Name"
    );

    // avatar_url is unset by default
    let res = app
        .matrix_api_get_with_token(&format!("client/v3/profile/{mxid}/avatar_url"), &token)
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    assert!(
        res.json::<Value>()
            .await
            .unwrap()
            .get("avatar_url")
            .is_none()
    );

    app.async_drop().await;
}

#[tokio::test]
async fn account_data_round_trip() {
    let mut app = helper::new_with_launching_instance().await.unwrap();
    let (token, mxid) = login(&mut app).await;

    let res = app
        .matrix_api_put(
            &format!("client/v3/user/{mxid}/account_data/org.example.pref"),
            Some(&token),
            &json!({ "theme": "dark" }),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), 200, "{res:?}");

    let res = app
        .matrix_api_get_with_token(
            &format!("client/v3/user/{mxid}/account_data/org.example.pref"),
            &token,
        )
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    assert_eq!(res.json::<Value>().await.unwrap()["theme"], "dark");

    // unknown account data 404s
    let res = app
        .matrix_api_get_with_token(
            &format!("client/v3/user/{mxid}/account_data/org.example.missing"),
            &token,
        )
        .await
        .unwrap();
    assert_eq!(res.status(), 404);

    // shows up in the initial sync
    let res = app
        .matrix_api_get_with_token("client/v3/sync", &token)
        .await
        .unwrap();
    let sync: Value = res.json().await.unwrap();
    assert!(
        sync["account_data"]["events"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["type"] == "org.example.pref")
    );

    app.async_drop().await;
}

#[tokio::test]
async fn tags_flow() {
    let mut app = helper::new_with_launching_instance().await.unwrap();
    let (token, mxid) = login(&mut app).await;

    let res = app
        .matrix_api_post("client/v3/createRoom", Some(&token), &json!({}))
        .await
        .unwrap();
    let room_id = res.json::<Value>().await.unwrap()["room_id"]
        .as_str()
        .unwrap()
        .to_owned();

    // set a favourite tag
    let res = app
        .matrix_api_put(
            &format!("client/v3/user/{mxid}/rooms/{room_id}/tags/m.favourite"),
            Some(&token),
            &json!({ "order": 0.5 }),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), 200, "{res:?}");

    let res = app
        .matrix_api_get_with_token(
            &format!("client/v3/user/{mxid}/rooms/{room_id}/tags"),
            &token,
        )
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    let body: Value = res.json().await.unwrap();
    assert_eq!(body["tags"]["m.favourite"]["order"], 0.5);

    // tags surface as m.tag room account data in sync
    let res = app
        .matrix_api_get_with_token("client/v3/sync", &token)
        .await
        .unwrap();
    let sync: Value = res.json().await.unwrap();
    let mtag = sync["rooms"]["join"][&room_id]["account_data"]["events"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["type"] == "m.tag")
        .expect("m.tag in room account data");
    assert!(mtag["content"]["tags"]["m.favourite"].is_object());

    // delete removes it
    let res = app
        .matrix_api_delete(
            &format!("client/v3/user/{mxid}/rooms/{room_id}/tags/m.favourite"),
            Some(&token),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    let res = app
        .matrix_api_get_with_token(
            &format!("client/v3/user/{mxid}/rooms/{room_id}/tags"),
            &token,
        )
        .await
        .unwrap();
    assert!(
        res.json::<Value>().await.unwrap()["tags"]
            .as_object()
            .unwrap()
            .is_empty()
    );

    app.async_drop().await;
}

#[tokio::test]
async fn filter_round_trip() {
    let mut app = helper::new_with_launching_instance().await.unwrap();
    let (token, mxid) = login(&mut app).await;

    let filter = json!({ "room": { "timeline": { "limit": 5 } } });
    let res = app
        .matrix_api_post(
            &format!("client/v3/user/{mxid}/filter"),
            Some(&token),
            &filter,
        )
        .await
        .unwrap();
    assert_eq!(res.status(), 200, "{res:?}");
    let filter_id = res.json::<Value>().await.unwrap()["filter_id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(!filter_id.is_empty());

    let res = app
        .matrix_api_get_with_token(&format!("client/v3/user/{mxid}/filter/{filter_id}"), &token)
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    assert_eq!(
        res.json::<Value>().await.unwrap()["room"]["timeline"]["limit"],
        5
    );

    // unknown filter ids 404
    let res = app
        .matrix_api_get_with_token(&format!("client/v3/user/{mxid}/filter/999999"), &token)
        .await
        .unwrap();
    assert_eq!(res.status(), 404);

    app.async_drop().await;
}
