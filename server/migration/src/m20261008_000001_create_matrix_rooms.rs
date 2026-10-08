use sea_orm_migration::{prelude::*, schema::*};

use crate::enums::{MatrixEvents, MatrixRoomMembers, MatrixRoomState, MatrixRooms, User};

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .create_table(
                Table::create()
                    .table(MatrixRooms::Table)
                    .if_not_exists()
                    .col(string(MatrixRooms::RoomId))
                    .col(string_len(MatrixRooms::RoomVersion, 8))
                    .col(big_unsigned(MatrixRooms::Creator))
                    .col(
                        timestamp_with_time_zone(MatrixRooms::CreatedAt)
                            .default(Expr::current_timestamp()),
                    )
                    .foreign_key(
                        ForeignKey::create()
                            .from(MatrixRooms::Table, MatrixRooms::Creator)
                            .to(User::Table, User::Id)
                            .on_update(ForeignKeyAction::Cascade)
                            .on_delete(ForeignKeyAction::Cascade),
                    )
                    .primary_key(Index::create().col(MatrixRooms::RoomId))
                    .to_owned(),
            )
            .await?;

        // Append-only PDU storage. `event_json` holds the full canonical
        // event; the other columns are extracted for indexing and queries.
        // `stream_ordering` is a global monotone sequence used as the sync
        // token (Synapse-style stream IDs).
        manager
            .create_table(
                Table::create()
                    .table(MatrixEvents::Table)
                    .if_not_exists()
                    .col(big_integer(MatrixEvents::StreamOrdering).auto_increment())
                    .col(string(MatrixEvents::EventId))
                    .col(string(MatrixEvents::RoomId))
                    .col(string(MatrixEvents::Sender))
                    .col(string(MatrixEvents::EventType))
                    .col(string_len_null(MatrixEvents::StateKey, 255))
                    .col(json_binary(MatrixEvents::Content))
                    .col(json_binary(MatrixEvents::EventJson))
                    .col(big_unsigned(MatrixEvents::OriginServerTs))
                    .col(big_unsigned(MatrixEvents::Depth))
                    .col(json_binary(MatrixEvents::PrevEvents))
                    .col(json_binary(MatrixEvents::AuthEvents))
                    .col(string_len_null(MatrixEvents::Redacts, 255))
                    .col(boolean(MatrixEvents::SoftFailed).default(Expr::value(false)))
                    .col(boolean(MatrixEvents::Rejected).default(Expr::value(false)))
                    .foreign_key(
                        ForeignKey::create()
                            .from(MatrixEvents::Table, MatrixEvents::RoomId)
                            .to(MatrixRooms::Table, MatrixRooms::RoomId)
                            .on_update(ForeignKeyAction::Cascade)
                            .on_delete(ForeignKeyAction::Cascade),
                    )
                    .primary_key(Index::create().col(MatrixEvents::StreamOrdering))
                    .to_owned(),
            )
            .await?;
        manager
            .create_index(
                Index::create()
                    .unique()
                    .name("idx-matrix_events-event-id")
                    .table(MatrixEvents::Table)
                    .col(MatrixEvents::EventId)
                    .to_owned(),
            )
            .await?;
        manager
            .create_index(
                Index::create()
                    .name("idx-matrix_events-room-stream")
                    .table(MatrixEvents::Table)
                    .col(MatrixEvents::RoomId)
                    .col(MatrixEvents::StreamOrdering)
                    .to_owned(),
            )
            .await?;

        // Current state cache: (room, type, state_key) -> event
        manager
            .create_table(
                Table::create()
                    .table(MatrixRoomState::Table)
                    .if_not_exists()
                    .col(string(MatrixRoomState::RoomId))
                    .col(string(MatrixRoomState::EventType))
                    .col(string_len(MatrixRoomState::StateKey, 255))
                    .col(string(MatrixRoomState::EventId))
                    .foreign_key(
                        ForeignKey::create()
                            .from(MatrixRoomState::Table, MatrixRoomState::RoomId)
                            .to(MatrixRooms::Table, MatrixRooms::RoomId)
                            .on_update(ForeignKeyAction::Cascade)
                            .on_delete(ForeignKeyAction::Cascade),
                    )
                    .foreign_key(
                        ForeignKey::create()
                            .from(MatrixRoomState::Table, MatrixRoomState::EventId)
                            .to(MatrixEvents::Table, MatrixEvents::EventId)
                            .on_update(ForeignKeyAction::Cascade)
                            .on_delete(ForeignKeyAction::Cascade),
                    )
                    .primary_key(
                        Index::create()
                            .col(MatrixRoomState::RoomId)
                            .col(MatrixRoomState::EventType)
                            .col(MatrixRoomState::StateKey),
                    )
                    .to_owned(),
            )
            .await?;

        // Denormalized membership for cheap joined/invited queries.
        manager
            .create_table(
                Table::create()
                    .table(MatrixRoomMembers::Table)
                    .if_not_exists()
                    .col(string(MatrixRoomMembers::RoomId))
                    .col(string(MatrixRoomMembers::UserId))
                    .col(string_len(MatrixRoomMembers::Membership, 16))
                    .col(string(MatrixRoomMembers::EventId))
                    .col(
                        timestamp_with_time_zone(MatrixRoomMembers::UpdatedAt)
                            .default(Expr::current_timestamp()),
                    )
                    .foreign_key(
                        ForeignKey::create()
                            .from(MatrixRoomMembers::Table, MatrixRoomMembers::RoomId)
                            .to(MatrixRooms::Table, MatrixRooms::RoomId)
                            .on_update(ForeignKeyAction::Cascade)
                            .on_delete(ForeignKeyAction::Cascade),
                    )
                    .foreign_key(
                        ForeignKey::create()
                            .from(MatrixRoomMembers::Table, MatrixRoomMembers::EventId)
                            .to(MatrixEvents::Table, MatrixEvents::EventId)
                            .on_update(ForeignKeyAction::Cascade)
                            .on_delete(ForeignKeyAction::Cascade),
                    )
                    .primary_key(
                        Index::create()
                            .col(MatrixRoomMembers::RoomId)
                            .col(MatrixRoomMembers::UserId),
                    )
                    .to_owned(),
            )
            .await?;
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .drop_table(Table::drop().table(MatrixRoomMembers::Table).to_owned())
            .await?;
        manager
            .drop_table(Table::drop().table(MatrixRoomState::Table).to_owned())
            .await?;
        manager
            .drop_table(Table::drop().table(MatrixEvents::Table).to_owned())
            .await?;
        manager
            .drop_table(Table::drop().table(MatrixRooms::Table).to_owned())
            .await
    }
}
