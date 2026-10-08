use sea_orm_migration::{prelude::*, schema::*};

use crate::enums::MatrixEventTxns;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        // Client transaction id dedup for PUT /rooms/{id}/send/{type}/{txnId}:
        // replaying a txn returns the originally-created event.
        manager
            .create_table(
                Table::create()
                    .table(MatrixEventTxns::Table)
                    .if_not_exists()
                    .col(big_unsigned(MatrixEventTxns::UserId))
                    .col(string_len(MatrixEventTxns::DeviceId, 255))
                    .col(string(MatrixEventTxns::RoomId))
                    .col(string_len(MatrixEventTxns::TxnId, 255))
                    .col(string(MatrixEventTxns::EventId))
                    .col(
                        timestamp_with_time_zone(MatrixEventTxns::CreatedAt)
                            .default(Expr::current_timestamp()),
                    )
                    .primary_key(
                        Index::create()
                            .col(MatrixEventTxns::UserId)
                            .col(MatrixEventTxns::DeviceId)
                            .col(MatrixEventTxns::RoomId)
                            .col(MatrixEventTxns::TxnId),
                    )
                    .to_owned(),
            )
            .await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .drop_table(Table::drop().table(MatrixEventTxns::Table).to_owned())
            .await
    }
}
