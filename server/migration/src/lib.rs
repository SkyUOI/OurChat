pub use sea_orm_migration::prelude::*;

// Constants used by other parts of the codebase
pub mod constants;

// Common enum definitions
pub mod enums;

// Predefined roles and permissions
pub mod predefined;

pub mod m20251205_000001_core_tables;
pub mod m20251205_000002_files;
pub mod m20251205_000003_role_permission_system;
pub mod m20251205_000004_server_management;
pub mod m20251205_000005_user_status;
pub mod m20251205_000006_usercontact;
pub mod m20251205_000007_announcements;
pub mod m20251205_000008_webrtc;
pub mod m20251205_000009_oauthverification;
pub mod m20251205_000010_sessioninvitations;
pub mod m20251205_000011_server_management_permissions_extended;
mod m20251230_090033_add_session_in_file_load;
mod m20251231_120000_add_assign_role_permission;
pub mod m20260220_120000_create_metrics_history_table;
pub mod m20260612_000000_add_email_visible;
pub mod m20260612_add_file_metadata;
mod m20261006_000000_remove_member_recall_permission;
mod m20261006_000001_add_session_invitation_policy;
mod m20261006_000002_create_recall_votes;
mod m20261006_000003_create_stickers;
mod m20261008_000000_create_matrix_auth;
mod m20261008_000001_create_matrix_rooms;
mod m20261008_000002_create_matrix_event_txns;
mod m20261008_000003_create_matrix_phase4;
mod m20261008_000004_create_matrix_e2ee;
mod m20261008_000005_create_matrix_federation;

pub struct Migrator;

#[async_trait::async_trait]
impl MigratorTrait for Migrator {
    fn migrations() -> Vec<Box<dyn MigrationTrait>> {
        vec![
            Box::new(m20251205_000001_core_tables::Migration),
            Box::new(m20251205_000002_files::Migration),
            Box::new(m20251205_000003_role_permission_system::Migration),
            Box::new(m20251205_000004_server_management::Migration),
            Box::new(m20251205_000005_user_status::Migration),
            Box::new(m20251205_000006_usercontact::Migration),
            Box::new(m20251205_000007_announcements::Migration),
            Box::new(m20251205_000008_webrtc::Migration),
            Box::new(m20251205_000009_oauthverification::Migration),
            Box::new(m20251205_000010_sessioninvitations::Migration),
            Box::new(m20251205_000011_server_management_permissions_extended::Migration),
            Box::new(m20251230_090033_add_session_in_file_load::Migration),
            Box::new(m20251231_120000_add_assign_role_permission::Migration),
            Box::new(m20260220_120000_create_metrics_history_table::Migration),
            Box::new(m20260612_000000_add_email_visible::Migration),
            Box::new(m20260612_add_file_metadata::Migration),
            Box::new(m20261006_000000_remove_member_recall_permission::Migration),
            Box::new(m20261006_000001_add_session_invitation_policy::Migration),
            Box::new(m20261006_000002_create_recall_votes::Migration),
            Box::new(m20261006_000003_create_stickers::Migration),
            Box::new(m20261008_000000_create_matrix_auth::Migration),
            Box::new(m20261008_000001_create_matrix_rooms::Migration),
            Box::new(m20261008_000002_create_matrix_event_txns::Migration),
            Box::new(m20261008_000003_create_matrix_phase4::Migration),
            Box::new(m20261008_000004_create_matrix_e2ee::Migration),
            Box::new(m20261008_000005_create_matrix_federation::Migration),
        ]
    }
}
