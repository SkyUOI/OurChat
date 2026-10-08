use sea_orm_migration::{prelude::*, schema::*};

use crate::enums::MatrixRemoteServerKeys;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        // Cache of other homeservers' published signing keys, used to
        // verify inbound federation requests and events.
        manager
            .create_table(
                Table::create()
                    .table(MatrixRemoteServerKeys::Table)
                    .if_not_exists()
                    .col(string(MatrixRemoteServerKeys::ServerName))
                    .col(string_len(MatrixRemoteServerKeys::KeyId, 64))
                    .col(string(MatrixRemoteServerKeys::PublicKey))
                    .col(big_integer(MatrixRemoteServerKeys::ValidUntilTs))
                    .col(
                        timestamp_with_time_zone(MatrixRemoteServerKeys::FetchedAt)
                            .default(Expr::current_timestamp()),
                    )
                    .primary_key(
                        Index::create()
                            .col(MatrixRemoteServerKeys::ServerName)
                            .col(MatrixRemoteServerKeys::KeyId),
                    )
                    .to_owned(),
            )
            .await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .drop_table(
                Table::drop()
                    .table(MatrixRemoteServerKeys::Table)
                    .to_owned(),
            )
            .await
    }
}
