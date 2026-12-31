//! Types shared by REST, MCP, storage, and the clients.

use std::fmt;

use rmcp::schemars::JsonSchema;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use time::OffsetDateTime;
use utoipa::{IntoParams, ToSchema};

use crate::error::AppError;

const MAX_KEY_CHARS: usize = 200;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    DryRun,
    Live,
}

impl Mode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::DryRun => "dry_run",
            Self::Live => "live",
        }
    }
}

/// A Vietnamese lunar date. It is not a Gregorian date: February can have 30 days.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct LunarDate {
    pub day: i32,
    pub month: i32,
    pub year: i32,
    pub is_leap: bool,
}

impl fmt::Display for LunarDate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:02}/{:02}/{}", self.day, self.month, self.year)?;
        if self.is_leap {
            f.write_str(" (tháng nhuận)")?;
        }
        Ok(())
    }
}

#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
#[schemars(crate = "rmcp::schemars")]
pub enum MessageFormat {
    /// All text is escaped, so it appears exactly as written.
    #[default]
    Plain,
    /// `text` is Telegram HTML. The other parts are still escaped.
    Html,
}

// Unknown fields are rejected so that a misspelled `idempotency_key` fails
// instead of silently sending without duplicate protection.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize, ToSchema, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(crate = "rmcp::schemars")]
pub struct SendMessageRequest {
    /// Message body.
    pub text: String,
    /// Target chat. Defaults to the configured chat; it must be allowlisted or registered.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chat_id: Option<i64>,
    /// How `text` is interpreted. Defaults to `plain`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub format: Option<MessageFormat>,
    /// Shown in bold above the text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Shown between the title and the text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub header: Option<String>,
    /// Shown below the text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub footer: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_to_message_id: Option<i64>,
    /// Forum topic to post in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message_thread_id: Option<i64>,
    /// Identifies one post per chat, for example `daily-poem:2026-12-31`.
    /// Repeating it does not post again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idempotency_key: Option<String>,
    /// Send even if this key was already delivered or its outcome is unknown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub force: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(crate = "rmcp::schemars")]
pub struct DeliveryStatusRequest {
    pub idempotency_key: String,
    /// Defaults to the configured chat.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chat_id: Option<i64>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize, JsonSchema, IntoParams)]
#[serde(deny_unknown_fields)]
#[schemars(crate = "rmcp::schemars")]
#[into_params(parameter_in = Query)]
pub struct ListInboxRequest {
    /// Also return acknowledged messages. Defaults to `false`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub include_acked: Option<bool>,
    /// Number of messages to return, 1 to 100. Defaults to 50.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<i64>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize, JsonSchema, IntoParams)]
#[serde(deny_unknown_fields)]
#[schemars(crate = "rmcp::schemars")]
#[into_params(parameter_in = Query)]
pub struct ListUsersRequest {
    /// Number of users to return, 1 to 100. Defaults to 50.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<i64>,
    /// For the next page, the last `chat_id` of the previous one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after_chat_id: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(crate = "rmcp::schemars")]
pub struct AckInboxRequest {
    /// `update_id` of an inbox item.
    pub update_id: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(crate = "rmcp::schemars")]
pub struct NoArguments {}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct BotStatus {
    pub mode: Mode,
    pub telegram_configured: bool,
    pub allowed_chats_count: usize,
    pub storage_ok: bool,
    /// Unacknowledged inbox messages. Absent while storage is unavailable.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub inbox_pending: Option<i64>,
    /// Chats that used `/register`. Absent while storage is unavailable.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub registered_users_count: Option<i64>,
    pub vietcalendar_url: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SendStatus {
    Delivered,
    DryRunPreview,
    AlreadyDelivered,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct SendMessageResponse {
    pub status: SendStatus,
    pub chat_id: i64,
    /// Telegram's message ID, or -1 in `dry_run` mode.
    pub message_id: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rendered_text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub idempotency_key: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryState {
    Delivered,
    Sending,
    Unknown,
    NotFound,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct DeliveryStatusResponse {
    pub status: DeliveryState,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message_id: Option<i64>,
    #[serde(
        skip_serializing_if = "Option::is_none",
        serialize_with = "time::serde::rfc3339::option::serialize"
    )]
    pub delivered_at: Option<OffsetDateTime>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema, sqlx::FromRow)]
pub struct InboxItem {
    pub update_id: i64,
    pub chat_id: i64,
    pub message_id: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message_thread_id: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sender_id: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sender_name: Option<String>,
    pub text: String,
    #[serde(serialize_with = "time::serde::rfc3339::serialize")]
    pub sent_at: OffsetDateTime,
    pub acked: bool,
    /// `true` if the owner's configuration lists this chat. Otherwise the text comes from a member
    /// of the public who registered.
    pub allowlisted: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct InboxResponse {
    /// Oldest first.
    pub items: Vec<InboxItem>,
    /// Every message held, acknowledged or not.
    pub total_buffered: i64,
}

/// A private chat that used `/register`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema, sqlx::FromRow)]
pub struct RegisteredUser {
    pub chat_id: i64,
    /// Without the `@`. Users choose it and `display_name` themselves.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    #[serde(serialize_with = "time::serde::rfc3339::serialize")]
    pub registered_at: OffsetDateTime,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct ListUsersResponse {
    /// Ordered by `chat_id`. Fewer than `limit` means that this is the last page.
    pub users: Vec<RegisteredUser>,
    /// Every registered user, on this page or not.
    pub total_registered: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct AckResponse {
    pub update_id: i64,
    pub acknowledged: bool,
}

pub fn check_key(key: &str) -> Result<(), AppError> {
    let length = key.chars().count();
    let addressable = !matches!(key, "." | "..") && !key.chars().any(char::is_control);
    if (1..=MAX_KEY_CHARS).contains(&length) && addressable {
        return Ok(());
    }
    Err(AppError::InvalidRequest(format!(
        "idempotency_key must have 1 to {MAX_KEY_CHARS} characters, without control characters, \
         and must not be . or .."
    )))
}

/// One of the six operations with its decoded arguments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToolCall {
    GetBotStatus,
    SendMessage(SendMessageRequest),
    GetDeliveryStatus(DeliveryStatusRequest),
    ListInbox(ListInboxRequest),
    ListUsers(ListUsersRequest),
    AckInbox(AckInboxRequest),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToolCallError {
    UnknownTool,
    InvalidArguments(AppError),
}

impl ToolCall {
    pub fn parse(name: &str, arguments: Value) -> Result<Self, ToolCallError> {
        match name {
            "get_bot_status" => decode(arguments).map(|NoArguments {}| Self::GetBotStatus),
            "send_message" => decode(arguments).map(Self::SendMessage),
            "get_delivery_status" => decode(arguments).map(Self::GetDeliveryStatus),
            "list_inbox" => decode(arguments).map(Self::ListInbox),
            "list_users" => decode(arguments).map(Self::ListUsers),
            "ack_inbox" => decode(arguments).map(Self::AckInbox),
            _ => return Err(ToolCallError::UnknownTool),
        }
        .map_err(ToolCallError::InvalidArguments)
    }
}

/// Decodes request arguments the same way for REST bodies and MCP tools.
pub fn decode<T: DeserializeOwned>(value: Value) -> Result<T, AppError> {
    serde_json::from_value(value).map_err(|error| AppError::InvalidRequest(error.to_string()))
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use time::macros::datetime;

    use super::*;

    #[test]
    fn lunar_february_can_have_thirty_days() {
        let date: LunarDate = serde_json::from_value(
            json!({ "day": 30, "month": 2, "year": 2023, "is_leap": false }),
        )
        .unwrap();
        assert_eq!(date.to_string(), "30/02/2023");
    }

    #[test]
    fn leap_months_are_marked() {
        let date = LunarDate {
            day: 1,
            month: 6,
            year: 2025,
            is_leap: true,
        };
        assert_eq!(date.to_string(), "01/06/2025 (tháng nhuận)");
    }

    #[test]
    fn parses_each_operation() {
        assert_eq!(
            ToolCall::parse("get_bot_status", json!({})),
            Ok(ToolCall::GetBotStatus)
        );
        assert_eq!(
            ToolCall::parse(
                "send_message",
                json!({ "text": "hi", "format": "html", "chat_id": null, "force": true })
            ),
            Ok(ToolCall::SendMessage(SendMessageRequest {
                text: "hi".into(),
                format: Some(MessageFormat::Html),
                force: Some(true),
                ..Default::default()
            }))
        );
        assert_eq!(
            ToolCall::parse("get_delivery_status", json!({ "idempotency_key": "k" })),
            Ok(ToolCall::GetDeliveryStatus(DeliveryStatusRequest {
                idempotency_key: "k".into(),
                chat_id: None
            }))
        );
        assert_eq!(
            ToolCall::parse("list_inbox", json!({ "limit": 5 })),
            Ok(ToolCall::ListInbox(ListInboxRequest {
                include_acked: None,
                limit: Some(5)
            }))
        );
        assert_eq!(
            ToolCall::parse("list_users", json!({ "after_chat_id": 7 })),
            Ok(ToolCall::ListUsers(ListUsersRequest {
                limit: None,
                after_chat_id: Some(7)
            }))
        );
        assert_eq!(
            ToolCall::parse("ack_inbox", json!({ "update_id": 9 })),
            Ok(ToolCall::AckInbox(AckInboxRequest { update_id: 9 }))
        );
    }

    #[test]
    fn rejects_unknown_tools_and_undecodable_arguments() {
        assert_eq!(
            ToolCall::parse("post_poem", json!({})),
            Err(ToolCallError::UnknownTool)
        );
        for (name, arguments, mentions) in [
            ("send_message", json!({}), "text"),
            ("send_message", json!({ "text": 5 }), "string"),
            (
                "send_message",
                json!({ "text": "x", "idempotencyKey": "k" }),
                "idempotencyKey",
            ),
            ("ack_inbox", json!({ "update_id": "9" }), "9"),
            ("get_bot_status", json!({ "verbose": true }), "verbose"),
        ] {
            match ToolCall::parse(name, arguments.clone()) {
                Err(ToolCallError::InvalidArguments(AppError::InvalidRequest(message))) => {
                    assert!(message.contains(mentions), "{message}");
                }
                other => panic!("{name} {arguments}: {other:?}"),
            }
        }
    }

    #[test]
    fn responses_use_rfc3339_and_omit_absent_fields() {
        let delivered = DeliveryStatusResponse {
            status: DeliveryState::Delivered,
            message_id: Some(7),
            delivered_at: Some(datetime!(2026-12-31 01:02:03 UTC)),
        };
        assert_eq!(
            serde_json::to_value(delivered).unwrap(),
            json!({
                "status": "delivered",
                "message_id": 7,
                "delivered_at": "2026-12-31T01:02:03Z"
            })
        );
        let absent = DeliveryStatusResponse {
            status: DeliveryState::NotFound,
            message_id: None,
            delivered_at: None,
        };
        assert_eq!(
            serde_json::to_value(absent).unwrap(),
            json!({ "status": "not_found" })
        );
    }
}
