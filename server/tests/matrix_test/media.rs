use serde_json::{Value, json};

use crate::helper;

#[tokio::test]
async fn media_upload_and_download() {
    let mut app = helper::new_with_launching_instance().await.unwrap();
    let user = app.new_user().await.unwrap();
    let token = helper::matrix_login(&app, &user).await.unwrap();
    let domain = app.app_config.http_cfg.domain();

    // upload requires an access token (authenticated media)
    let res = app
        .matrix_api_request(
            reqwest::Method::POST,
            "media/v3/upload",
            None,
            None,
            Some(("test image bytes for ourchat matrix media", "text/plain")),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), 401);

    let res = app
        .matrix_api_request(
            reqwest::Method::POST,
            "media/v3/upload",
            Some(&token),
            None,
            Some(("test image bytes for ourchat matrix media", "text/plain")),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), 200, "{res:?}");
    let body: Value = res.json().await.unwrap();
    let mxc = body["content_uri"].as_str().unwrap().to_owned();
    assert!(mxc.starts_with("mxc://"), "{mxc}");
    let media_id = mxc
        .trim_start_matches(&format!("mxc://{domain}/"))
        .to_owned();
    assert!(!media_id.is_empty());

    // config advertises the upload cap
    let res = app
        .matrix_api_get_with_token("client/v1/media/config", &token)
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    let body: Value = res.json().await.unwrap();
    assert!(body["m.upload.size"].as_u64().is_some());

    // authenticated download returns the bytes
    let res = app
        .matrix_api_request(
            reqwest::Method::GET,
            &format!("client/v1/media/download/{domain}/{media_id}"),
            Some(&token),
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(res.status(), 200, "{res:?}");
    assert_eq!(res.headers()["content-type"], "text/plain");
    let bytes = res.bytes().await.unwrap();
    assert_eq!(bytes.as_ref(), b"test image bytes for ourchat matrix media");

    // download without a token is rejected
    let res = app
        .matrix_api_request(
            reqwest::Method::GET,
            &format!("client/v1/media/download/{domain}/{media_id}"),
            None,
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(res.status(), 401);

    // thumbnail endpoint serves the original content for now
    let res = app
        .matrix_api_request(
            reqwest::Method::GET,
            &format!(
                "client/v1/media/thumbnail/{domain}/{media_id}?width=32&height=32&method=scale"
            ),
            Some(&token),
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(res.status(), 200);

    // unknown media 404s
    let res = app
        .matrix_api_request(
            reqwest::Method::GET,
            &format!("client/v1/media/download/{domain}/nonexistent"),
            Some(&token),
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(res.status(), 404);

    // remote media needs federation
    let res = app
        .matrix_api_request(
            reqwest::Method::GET,
            "client/v1/media/download/remote.example.org/whatever",
            Some(&token),
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(res.status(), 404);

    app.async_drop().await;
}

#[tokio::test]
async fn media_in_messages() {
    let mut app = helper::new_with_launching_instance().await.unwrap();
    let user = app.new_user().await.unwrap();
    let token = helper::matrix_login(&app, &user).await.unwrap();

    let res = app
        .matrix_api_request(
            reqwest::Method::POST,
            "media/v3/upload",
            Some(&token),
            None,
            Some(("an avatar", "image/png")),
        )
        .await
        .unwrap();
    let mxc = res.json::<Value>().await.unwrap()["content_uri"]
        .as_str()
        .unwrap()
        .to_owned();

    // the mxc can be used as an avatar URL
    let res = app
        .matrix_api_get_with_token("client/v3/whoami", &token)
        .await
        .unwrap();
    let mxid = res.json::<Value>().await.unwrap()["user_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let res = app
        .matrix_api_put(
            &format!("client/v3/profile/{mxid}/avatar_url"),
            Some(&token),
            &json!({ "avatar_url": mxc }),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), 200, "{res:?}");
    let res = app
        .matrix_api_get_with_token(&format!("client/v3/profile/{mxid}/avatar_url"), &token)
        .await
        .unwrap();
    assert_eq!(res.json::<Value>().await.unwrap()["avatar_url"], mxc);

    app.async_drop().await;
}
