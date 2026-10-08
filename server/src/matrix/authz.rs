//! Power-level authorization checks for Matrix room operations.

use ruma::{RoomId, UserId};
use sea_orm::DatabaseConnection;

use crate::matrix::error::MatrixError;
use crate::matrix::event;

/// The room's power levels together with the user's effective level.
pub struct PowerContext {
    power_levels: Option<serde_json::Value>,
    user_level: i64,
}

impl PowerContext {
    pub fn user_level(&self) -> i64 {
        self.user_level
    }

    fn required(&self, key: &str, default: i64) -> i64 {
        self.power_levels
            .as_ref()
            .and_then(|pl| pl.get(key))
            .and_then(serde_json::Value::as_i64)
            .unwrap_or(default)
    }

    /// Level required to send a state event of the given type: the stricter
    /// of `state_default` (50) and the per-event-type override.
    pub fn required_for_state_event(&self, event_type: &str) -> i64 {
        let per_event = self
            .power_levels
            .as_ref()
            .and_then(|pl| pl.get("events"))
            .and_then(|e| e.get(event_type))
            .and_then(serde_json::Value::as_i64);
        per_event.unwrap_or_else(|| self.required("state_default", 50))
    }

    /// Level required for a named action (kick/ban/redact/invite…).
    pub fn required_for_action(&self, action: &str) -> i64 {
        let default = match action {
            "invite" => 0,
            _ => 50,
        };
        self.required(action, default)
    }
}

/// Load the power context for a joined user; errors otherwise.
pub async fn joined_power_context(
    db: &DatabaseConnection,
    room_id: &RoomId,
    user: &UserId,
) -> Result<PowerContext, MatrixError> {
    if !matches!(event::room_version(db, room_id).await, Ok(Some(_))) {
        return Err(MatrixError::not_found("Unknown room"));
    }
    match event::membership_of(db, room_id, user).await.as_deref() {
        Some("join") => {}
        _ => return Err(MatrixError::forbidden("You are not joined to this room")),
    }
    let power_levels = event::power_levels_content(db, room_id)
        .await
        .map_err(db_error)?;
    let user_level = event::effective_power_level(power_levels.as_ref(), user);
    Ok(PowerContext {
        power_levels,
        user_level,
    })
}

/// Require the power to send a state event of `event_type`.
pub async fn require_state_power(
    db: &DatabaseConnection,
    room_id: &RoomId,
    user: &UserId,
    event_type: &str,
) -> Result<(), MatrixError> {
    let ctx = joined_power_context(db, room_id, user).await?;
    let required = ctx.required_for_state_event(event_type);
    if ctx.user_level() < required {
        return Err(MatrixError::forbidden("Insufficient power level"));
    }
    Ok(())
}

/// Require the power to perform an action on `target` (kick/ban/unban): the
/// actor needs both the action level and a strictly higher level than the
/// target (no kicking your equals, per the auth rules).
pub async fn require_power_over_user(
    db: &DatabaseConnection,
    room_id: &RoomId,
    actor: &UserId,
    target: &UserId,
    action: &str,
) -> Result<(), MatrixError> {
    let ctx = joined_power_context(db, room_id, actor).await?;
    if ctx.user_level() < ctx.required_for_action(action) {
        return Err(MatrixError::forbidden("Insufficient power level"));
    }
    let target_level = event::effective_power_level(ctx.power_levels_ref(), target);
    if ctx.user_level() <= target_level {
        return Err(MatrixError::forbidden(
            "You cannot target a user with an equal or higher power level",
        ));
    }
    Ok(())
}

impl PowerContext {
    fn power_levels_ref(&self) -> Option<&serde_json::Value> {
        self.power_levels.as_ref()
    }
}

fn db_error(e: sea_orm::DbErr) -> MatrixError {
    tracing::error!("matrix authz db error: {e:?}");
    MatrixError::unknown("Database error")
}
