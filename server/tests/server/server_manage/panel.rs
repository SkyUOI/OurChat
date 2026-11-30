use client::TestApp;
use pb::service::{
    ourchat::session::{get_session_info::v1::QueryValues, new_session::v1::NewSessionRequest},
    server_manage::{
        operations::v1::{GetPanelStatusRequest, ListAuditEventsRequest},
        session_manage::v1::{ListSessionsRequest, Pagination, SessionFilter, SessionType},
        set_server_status::v1::{ServerStatus, SetServerStatusRequest},
        user_manage::v1::{BanUserRequest, ListUsersRequest, UnbanUserRequest, UserFilter},
    },
};
use tonic::Code;

#[tokio::test]
async fn panel_directories_enforce_permissions_and_filter_results() {
    let mut app = TestApp::new_with_launching_instance().await.unwrap();
    let admin = app.new_user().await.unwrap();
    let member = app.new_user().await.unwrap();
    assert_eq!(
        member
            .lock()
            .await
            .server_manage()
            .list_users(ListUsersRequest::default())
            .await
            .unwrap_err()
            .code(),
        Code::PermissionDenied,
    );
    assert_eq!(
        member
            .lock()
            .await
            .server_manage()
            .list_sessions(ListSessionsRequest::default())
            .await
            .unwrap_err()
            .code(),
        Code::PermissionDenied,
    );

    let mut admin = admin.lock().await;
    admin
        .promote_to_admin(app.get_db_connection())
        .await
        .unwrap();
    let admin_id = *admin.id;
    let member_id = *member.lock().await.id;
    let first = admin
        .oc()
        .new_session(NewSessionRequest {
            name: Some("Panel 100%".into()),
            ..Default::default()
        })
        .await
        .unwrap()
        .into_inner()
        .session_id;
    admin
        .oc()
        .new_session(NewSessionRequest {
            name: Some("Panel 100X".into()),
            ..Default::default()
        })
        .await
        .unwrap();
    let results = admin
        .server_manage()
        .list_sessions(ListSessionsRequest {
            filter: Some(SessionFilter {
                session_name: Some("PANEL 100".into()),
                session_type: Some(SessionType::Group as i32),
                owner_id: Some(admin_id),
                ..Default::default()
            }),
            pagination: Some(Pagination {
                page: 2,
                page_size: 1,
            }),
            query_values: vec![QueryValues::SessionId as i32, QueryValues::Members as i32],
        })
        .await
        .unwrap()
        .into_inner();
    assert_eq!(results.total_count, 2);
    assert_eq!(results.sessions.len(), 1);
    assert_eq!(results.sessions[0].session_id, Some(first));
    assert_eq!(results.sessions[0].members, vec![*admin.id]);

    let results = admin
        .server_manage()
        .list_sessions(ListSessionsRequest {
            filter: Some(SessionFilter {
                session_name: Some("100%".into()),
                ..Default::default()
            }),
            ..Default::default()
        })
        .await
        .unwrap()
        .into_inner();
    assert_eq!(results.total_count, 1);

    admin
        .server_manage()
        .ban_user(BanUserRequest {
            user_id: member_id,
            ..Default::default()
        })
        .await
        .unwrap();
    let users = admin
        .server_manage()
        .list_users(ListUsersRequest {
            filter: Some(UserFilter {
                account_status: Some(2),
                ..Default::default()
            }),
            ..Default::default()
        })
        .await
        .unwrap()
        .into_inner();
    assert_eq!(users.total_count, 1);
    assert_eq!(users.users[0].id, member_id);
    assert_eq!(users.users[0].account_status, 2);
    let users = admin
        .server_manage()
        .list_users(ListUsersRequest::default())
        .await
        .unwrap()
        .into_inner();
    assert_eq!(users.total_count, 2);
    assert_eq!(
        users
            .users
            .iter()
            .find(|user| user.id == *admin.id)
            .unwrap()
            .sessions_count,
        2
    );
    admin
        .server_manage()
        .unban_user(UnbanUserRequest { user_id: member_id })
        .await
        .unwrap();
    drop(admin);
    app.async_drop().await;
}

#[tokio::test]
async fn panel_health_and_audit_remain_available_in_maintenance() {
    let mut app = TestApp::new_with_launching_instance().await.unwrap();
    let admin = app.new_user().await.unwrap();
    let mut admin = admin.lock().await;
    assert_eq!(
        admin
            .server_manage()
            .get_panel_status(GetPanelStatusRequest {})
            .await
            .unwrap_err()
            .code(),
        Code::PermissionDenied
    );
    assert_eq!(
        admin
            .server_manage()
            .list_audit_events(ListAuditEventsRequest::default())
            .await
            .unwrap_err()
            .code(),
        Code::PermissionDenied
    );
    admin
        .promote_to_admin(app.get_db_connection())
        .await
        .unwrap();

    admin
        .server_manage()
        .set_server_status(SetServerStatusRequest {
            server_status: ServerStatus::Maintaining as i32,
            reason: String::new(),
        })
        .await
        .unwrap();
    let health = admin
        .server_manage()
        .get_panel_status(GetPanelStatusRequest {})
        .await
        .unwrap()
        .into_inner();
    assert!(
        health.maintaining
            && health.postgresql_healthy
            && health.redis_healthy
            && health.rabbitmq_healthy
    );
    let audit = admin
        .server_manage()
        .list_audit_events(ListAuditEventsRequest {
            action: Some("setServerStatus".into()),
            page: 1,
            page_size: 100,
        })
        .await
        .unwrap()
        .into_inner();
    assert!(
        audit
            .events
            .iter()
            .any(|event| event.actor_id == *admin.id && event.occurred_at.is_some())
    );
    admin
        .server_manage()
        .set_server_status(SetServerStatusRequest {
            server_status: ServerStatus::Normal as i32,
            reason: String::new(),
        })
        .await
        .unwrap();
    drop(admin);
    app.async_drop().await;
}

#[tokio::test]
async fn panel_deep_links_serve_the_application_without_masking_missing_assets() {
    let assets = tempfile::tempdir().unwrap();
    std::fs::write(
        assets.path().join("index.html"),
        "<html>OurChat management</html>",
    )
    .unwrap();
    let (mut config, args) = TestApp::get_test_config().unwrap();
    config.http_cfg.web_panel.enable = true;
    config.http_cfg.web_panel.dist_path = assets.path().into();
    let mut app = TestApp::new_with_launching_instance_custom_cfg((config, args), |_| {})
        .await
        .unwrap();

    for page in ["panel/sessions", "panel/services"] {
        let response = app.http_get(page).await.unwrap();
        assert_eq!(response.status(), http::StatusCode::OK);
        assert!(
            response
                .text()
                .await
                .unwrap()
                .contains("OurChat management")
        );
    }
    let asset = app.http_get("panel/assets/missing.js").await.unwrap();
    assert_eq!(asset.status(), http::StatusCode::NOT_FOUND);

    app.async_drop().await;
}
