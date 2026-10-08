use serde_json::{Value, json};

use crate::helper;

fn login_body(user_field: &str, password: &str) -> Value {
    json!({
        "type": "m.login.password",
        "identifier": {"type": "m.id.user", "user": user_field},
        "password": password,
        "initial_device_display_name": "matrix test",
    })
}

#[tokio::test]
async fn login_flow() {
    let mut app = helper::new_with_launching_instance().await.unwrap();
    let user = app.new_user().await.unwrap();
    let u = user.lock().await;
    let domain = app.app_config.http_cfg.domain();

    // GET /login advertises the password flow
    let res = app.matrix_api_get("client/v3/login").await.unwrap();
    assert_eq!(res.status(), 200);
    let body: Value = res.json().await.unwrap();
    assert_eq!(body["flows"][0]["type"], "m.login.password");

    // POST /login with the bare OCID
    let res = app
        .matrix_api_post("client/v3/login", None, &login_body(&u.ocid, &u.password))
        .await
        .unwrap();
    assert_eq!(res.status(), 200, "{res:?}");
    let body: Value = res.json().await.unwrap();
    let token = body["access_token"].as_str().unwrap().to_owned();
    let device_id = body["device_id"].as_str().unwrap().to_owned();
    let expected_mxid =
        server::matrix::defines::MatrixUserId::from_ocid(&u.ocid, &domain).to_string();
    assert_eq!(body["user_id"].as_str().unwrap(), expected_mxid);
    assert!(!token.is_empty());
    assert!(!device_id.is_empty());

    // whoami resolves the token
    let res = app
        .matrix_api_get_with_token("client/v3/whoami", &token)
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    let body: Value = res.json().await.unwrap();
    assert_eq!(body["user_id"].as_str().unwrap(), expected_mxid);
    assert_eq!(body["device_id"].as_str().unwrap(), device_id);
    assert_eq!(body["is_guest"], false);

    // logout invalidates the token and the device
    let res = app
        .matrix_api_post("client/v3/logout", Some(&token), &json!({}))
        .await
        .unwrap();
    assert_eq!(res.status(), 200);

    let res = app
        .matrix_api_get_with_token("client/v3/whoami", &token)
        .await
        .unwrap();
    assert_eq!(res.status(), 401);
    let body: Value = res.json().await.unwrap();
    assert_eq!(body["errcode"], "M_UNKNOWN_TOKEN");
    assert_eq!(body["soft_logout"], false);

    drop(u);
    app.async_drop().await;
}

#[tokio::test]
async fn login_accepts_mxid_and_case_folded_localpart() {
    let mut app = helper::new_with_launching_instance().await.unwrap();
    let user = app.new_user().await.unwrap();
    let u = user.lock().await;
    let domain = app.app_config.http_cfg.domain();
    let expected_mxid =
        server::matrix::defines::MatrixUserId::from_ocid(&u.ocid, &domain).to_string();

    // fully-qualified MXID with the escaped localpart
    let res = app
        .matrix_api_post(
            "client/v3/login",
            None,
            &login_body(&expected_mxid, &u.password),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), 200, "{res:?}");
    let body: Value = res.json().await.unwrap();
    assert_eq!(body["user_id"].as_str().unwrap(), expected_mxid);
    assert!(!body["access_token"].as_str().unwrap().is_empty());

    // downcased localpart (what Element sends after lowercasing the input)
    let res = app
        .matrix_api_post(
            "client/v3/login",
            None,
            &login_body(&expected_mxid.to_lowercase(), &u.password),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), 200, "{res:?}");

    drop(u);
    app.async_drop().await;
}

#[tokio::test]
async fn login_rejects_bad_credentials() {
    let mut app = helper::new_with_launching_instance().await.unwrap();
    let user = app.new_user().await.unwrap();
    let u = user.lock().await;

    // wrong password
    let res = app
        .matrix_api_post(
            "client/v3/login",
            None,
            &login_body(&u.ocid, "definitely-wrong-password"),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), 403);
    let body: Value = res.json().await.unwrap();
    assert_eq!(body["errcode"], "M_FORBIDDEN");

    // unknown user
    let res = app
        .matrix_api_post(
            "client/v3/login",
            None,
            &login_body("nosuchocid", "irrelevant"),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), 403);
    let body: Value = res.json().await.unwrap();
    assert_eq!(body["errcode"], "M_FORBIDDEN");

    // unsupported login type
    let res = app
        .matrix_api_post(
            "client/v3/login",
            None,
            &json!({"type": "m.login.token", "token": "x"}),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), 403);
    let body: Value = res.json().await.unwrap();
    assert_eq!(body["errcode"], "M_FORBIDDEN");

    drop(u);
    app.async_drop().await;
}

#[tokio::test]
async fn whoami_requires_token() {
    let mut app = helper::new_with_launching_instance().await.unwrap();

    let res = app.matrix_api_get("client/v3/whoami").await.unwrap();
    assert_eq!(res.status(), 401);
    let body: Value = res.json().await.unwrap();
    assert_eq!(body["errcode"], "M_MISSING_TOKEN");

    let res = app
        .matrix_api_get_with_token("client/v3/whoami", "ocg_bogus_token")
        .await
        .unwrap();
    assert_eq!(res.status(), 401);
    let body: Value = res.json().await.unwrap();
    assert_eq!(body["errcode"], "M_UNKNOWN_TOKEN");

    app.async_drop().await;
}
