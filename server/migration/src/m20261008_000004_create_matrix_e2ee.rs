use sea_orm_migration::{prelude::*, schema::*};

use crate::enums::{MatrixDeviceKeys, MatrixOneTimeKeys, MatrixToDeviceMessages};

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        // E2EE device identity keys (the server only stores and relays).
        manager
            .create_table(
                Table::create()
                    .table(MatrixDeviceKeys::Table)
                    .if_not_exists()
                    .col(string(MatrixDeviceKeys::UserMxid))
                    .col(string_len(MatrixDeviceKeys::DeviceId, 255))
                    .col(json_binary(MatrixDeviceKeys::KeysJson))
                    .col(big_integer(MatrixDeviceKeys::UploadedTs))
                    .primary_key(
                        Index::create()
                            .col(MatrixDeviceKeys::UserMxid)
                            .col(MatrixDeviceKeys::DeviceId),
                    )
                    .to_owned(),
            )
            .await?;

        // One-time keys; `key_id` is the full "algorithm:key_id" string.
        // Fallback keys are reused until replaced.
        manager
            .create_table(
                Table::create()
                    .table(MatrixOneTimeKeys::Table)
                    .if_not_exists()
                    .col(string(MatrixOneTimeKeys::UserMxid))
                    .col(string_len(MatrixOneTimeKeys::DeviceId, 255))
                    .col(string_len(MatrixOneTimeKeys::KeyId, 255))
                    .col(text(MatrixOneTimeKeys::KeyJson))
                    .col(boolean(MatrixOneTimeKeys::IsFallback).default(Expr::value(false)))
                    .col(
                        timestamp_with_time_zone(MatrixOneTimeKeys::CreatedAt)
                            .default(Expr::current_timestamp()),
                    )
                    .primary_key(
                        Index::create()
                            .col(MatrixOneTimeKeys::UserMxid)
                            .col(MatrixOneTimeKeys::DeviceId)
                            .col(MatrixOneTimeKeys::KeyId),
                    )
                    .to_owned(),
            )
            .await?;

        // Queued to-device messages, delivered and dropped on sync.
        manager
            .create_table(
                Table::create()
                    .table(MatrixToDeviceMessages::Table)
                    .if_not_exists()
                    .col(big_integer(MatrixToDeviceMessages::Id).auto_increment())
                    .col(string(MatrixToDeviceMessages::UserMxid))
                    .col(string_len(MatrixToDeviceMessages::DeviceId, 255))
                    .col(string_len(MatrixToDeviceMessages::EventType, 255))
                    .col(string(MatrixToDeviceMessages::Sender))
                    .col(json_binary(MatrixToDeviceMessages::ContentJson))
                    .col(
                        timestamp_with_time_zone(MatrixToDeviceMessages::CreatedAt)
                            .default(Expr::current_timestamp()),
                    )
                    .primary_key(Index::create().col(MatrixToDeviceMessages::Id))
                    .to_owned(),
            )
            .await?;
        manager
            .create_index(
                Index::create()
                    .name("idx-matrix_to_device-recipient")
                    .table(MatrixToDeviceMessages::Table)
                    .col(MatrixToDeviceMessages::UserMxid)
                    .col(MatrixToDeviceMessages::DeviceId)
                    .col(MatrixToDeviceMessages::Id)
                    .to_owned(),
            )
            .await?;
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .drop_table(
                Table::drop()
                    .table(MatrixToDeviceMessages::Table)
                    .to_owned(),
            )
            .await?;
        manager
            .drop_table(Table::drop().table(MatrixOneTimeKeys::Table).to_owned())
            .await?;
        manager
            .drop_table(Table::drop().table(MatrixDeviceKeys::Table).to_owned())
            .await
    }
}
