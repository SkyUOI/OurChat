use client::{TestApp, oc_helper::client::ConfigWithArgs, oc_helper::user::TestUserShared};
use serde_json::{Value, json};

pub fn get_test_config() -> anyhow::Result<ConfigWithArgs> {
    let mut ret = TestApp::get_test_config()?;
    ret.0.http_cfg.enable_matrix = true;
    Ok(ret)
}

pub async fn new_with_launching_instance() -> anyhow::Result<TestApp> {
    TestApp::new_with_launching_instance_custom_cfg(get_test_config()?, |_| {}).await
}

/// Log a registered OurChat test user in through the Matrix API, returning
/// the access token.
pub async fn matrix_login(app: &TestApp, user: &TestUserShared) -> anyhow::Result<String> {
    let u = user.lock().await;
    let res = app
        .matrix_api_post(
            "client/v3/login",
            None,
            &json!({
                "type": "m.login.password",
                "identifier": {"type": "m.id.user", "user": u.ocid.to_string()},
                "password": u.password.clone(),
            }),
        )
        .await?;
    assert_eq!(res.status(), 200, "{res:?}");
    let body: Value = res.json().await?;
    Ok(body["access_token"]
        .as_str()
        .expect("access token")
        .to_owned())
}
