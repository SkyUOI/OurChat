use sea_orm_migration::{prelude::*, schema::*};

use crate::enums::{MatrixAccessTokens, MatrixDevices, User};

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        // Devices a user has logged in with through the Matrix client-server API.
        manager
            .create_table(
                Table::create()
                    .table(MatrixDevices::Table)
                    .if_not_exists()
                    .col(big_unsigned(MatrixDevices::UserId))
                    .col(string_len(MatrixDevices::DeviceId, 255))
                    .col(string_len_null(MatrixDevices::DisplayName, 255))
                    .col(
                        timestamp_with_time_zone(MatrixDevices::CreatedAt)
                            .default(Expr::current_timestamp()),
                    )
                    .col(timestamp_with_time_zone_null(MatrixDevices::LastSeenTs))
                    .col(string_len_null(MatrixDevices::LastSeenIp, 255))
                    .foreign_key(
                        ForeignKey::create()
                            .from(MatrixDevices::Table, MatrixDevices::UserId)
                            .to(User::Table, User::Id)
                            .on_update(ForeignKeyAction::Cascade)
                            .on_delete(ForeignKeyAction::Cascade),
                    )
                    .primary_key(
                        Index::create()
                            .col(MatrixDevices::UserId)
                            .col(MatrixDevices::DeviceId),
                    )
                    .to_owned(),
            )
            .await?;

        // Opaque Matrix access tokens. Only the SHA-3-256 hash of the token is
        // stored; the raw token is returned to the client once at login.
        manager
            .create_table(
                Table::create()
                    .table(MatrixAccessTokens::Table)
                    .if_not_exists()
                    .col(string_len(MatrixAccessTokens::TokenHash, 64))
                    .col(big_unsigned(MatrixAccessTokens::UserId))
                    .col(string_len(MatrixAccessTokens::DeviceId, 255))
                    .col(
                        timestamp_with_time_zone(MatrixAccessTokens::CreatedAt)
                            .default(Expr::current_timestamp()),
                    )
                    .col(timestamp_with_time_zone_null(MatrixAccessTokens::ExpiresAt))
                    .col(boolean(MatrixAccessTokens::Valid).default(Expr::value(true)))
                    .foreign_key(
                        ForeignKey::create()
                            .from(MatrixAccessTokens::Table, MatrixAccessTokens::UserId)
                            .to(User::Table, User::Id)
                            .on_update(ForeignKeyAction::Cascade)
                            .on_delete(ForeignKeyAction::Cascade),
                    )
                    .primary_key(Index::create().col(MatrixAccessTokens::TokenHash))
                    .to_owned(),
            )
            .await?;
        manager
            .create_index(
                Index::create()
                    .name("idx-matrix_access_tokens-user-device")
                    .table(MatrixAccessTokens::Table)
                    .col(MatrixAccessTokens::UserId)
                    .col(MatrixAccessTokens::DeviceId)
                    .to_owned(),
            )
            .await?;
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .drop_table(Table::drop().table(MatrixAccessTokens::Table).to_owned())
            .await?;
        manager
            .drop_table(Table::drop().table(MatrixDevices::Table).to_owned())
            .await
    }
}
