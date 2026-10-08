use sea_orm_migration::{prelude::*, schema::*};

use crate::enums::{
    MatrixAccountData, MatrixFilters, MatrixProfiles, MatrixRoomAliases, MatrixRoomTags,
    MatrixRooms, User,
};

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        // Matrix-side profile overrides; displayname falls back to the
        // OurChat user name, avatar_url has no native equivalent yet.
        manager
            .create_table(
                Table::create()
                    .table(MatrixProfiles::Table)
                    .if_not_exists()
                    .col(big_unsigned(MatrixProfiles::UserId))
                    .col(string_len_null(MatrixProfiles::Displayname, 200))
                    .col(text_null(MatrixProfiles::AvatarUrl))
                    .foreign_key(
                        ForeignKey::create()
                            .from(MatrixProfiles::Table, MatrixProfiles::UserId)
                            .to(User::Table, User::Id)
                            .on_update(ForeignKeyAction::Cascade)
                            .on_delete(ForeignKeyAction::Cascade),
                    )
                    .primary_key(Index::create().col(MatrixProfiles::UserId))
                    .to_owned(),
            )
            .await?;

        // Per-user account data; room_id '' means global. No FK on room_id
        // for that reason.
        manager
            .create_table(
                Table::create()
                    .table(MatrixAccountData::Table)
                    .if_not_exists()
                    .col(big_unsigned(MatrixAccountData::UserId))
                    .col(string_len(MatrixAccountData::RoomId, 255).default(""))
                    .col(string_len(MatrixAccountData::DataType, 255))
                    .col(json_binary(MatrixAccountData::Content))
                    .primary_key(
                        Index::create()
                            .col(MatrixAccountData::UserId)
                            .col(MatrixAccountData::RoomId)
                            .col(MatrixAccountData::DataType),
                    )
                    .to_owned(),
            )
            .await?;

        manager
            .create_table(
                Table::create()
                    .table(MatrixFilters::Table)
                    .if_not_exists()
                    .col(big_integer(MatrixFilters::Id).auto_increment())
                    .col(big_unsigned(MatrixFilters::UserId))
                    .col(json_binary(MatrixFilters::Filter))
                    .primary_key(Index::create().col(MatrixFilters::Id))
                    .to_owned(),
            )
            .await?;

        manager
            .create_table(
                Table::create()
                    .table(MatrixRoomTags::Table)
                    .if_not_exists()
                    .col(big_unsigned(MatrixRoomTags::UserId))
                    .col(string(MatrixRoomTags::RoomId))
                    .col(string_len(MatrixRoomTags::Tag, 255))
                    .col(json_binary(MatrixRoomTags::Content))
                    .primary_key(
                        Index::create()
                            .col(MatrixRoomTags::UserId)
                            .col(MatrixRoomTags::RoomId)
                            .col(MatrixRoomTags::Tag),
                    )
                    .to_owned(),
            )
            .await?;

        manager
            .create_table(
                Table::create()
                    .table(MatrixRoomAliases::Table)
                    .if_not_exists()
                    .col(string(MatrixRoomAliases::Alias))
                    .col(string(MatrixRoomAliases::RoomId))
                    .col(big_unsigned(MatrixRoomAliases::Creator))
                    .col(
                        timestamp_with_time_zone(MatrixRoomAliases::CreatedAt)
                            .default(Expr::current_timestamp()),
                    )
                    .foreign_key(
                        ForeignKey::create()
                            .from(MatrixRoomAliases::Table, MatrixRoomAliases::RoomId)
                            .to(MatrixRooms::Table, MatrixRooms::RoomId)
                            .on_update(ForeignKeyAction::Cascade)
                            .on_delete(ForeignKeyAction::Cascade),
                    )
                    .primary_key(Index::create().col(MatrixRoomAliases::Alias))
                    .to_owned(),
            )
            .await?;
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .drop_table(Table::drop().table(MatrixRoomAliases::Table).to_owned())
            .await?;
        manager
            .drop_table(Table::drop().table(MatrixRoomTags::Table).to_owned())
            .await?;
        manager
            .drop_table(Table::drop().table(MatrixFilters::Table).to_owned())
            .await?;
        manager
            .drop_table(Table::drop().table(MatrixAccountData::Table).to_owned())
            .await?;
        manager
            .drop_table(Table::drop().table(MatrixProfiles::Table).to_owned())
            .await
    }
}
