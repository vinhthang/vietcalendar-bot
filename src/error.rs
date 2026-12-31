//! The one error type behind every REST status and MCP tool error.

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AppError {
    InvalidRequest(String),
    Unauthorized,
    ChatNotAllowed(i64),
    NotFound(String),
    DeliveryInProgress,
    /// An earlier attempt with this key was never confirmed.
    PriorDeliveryUnknown,
    TelegramRejected {
        description: String,
        retry_after: Option<i64>,
    },
    TelegramUnreachable,
    StorageUnavailable,
    /// This attempt may or may not have been posted.
    DeliveryUnconfirmed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ErrorBody {
    /// Stable machine-readable code.
    pub error: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    /// Seconds to wait before retrying, when Telegram gives one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retry_after: Option<i64>,
}

impl AppError {
    pub fn status(&self) -> u16 {
        match self {
            Self::InvalidRequest(_) => 400,
            Self::Unauthorized => 401,
            Self::ChatNotAllowed(_) => 403,
            Self::NotFound(_) => 404,
            Self::DeliveryInProgress | Self::PriorDeliveryUnknown => 409,
            Self::TelegramRejected { .. } | Self::TelegramUnreachable => 502,
            Self::StorageUnavailable => 503,
            Self::DeliveryUnconfirmed => 504,
        }
    }

    pub fn body(&self) -> ErrorBody {
        let (error, message) = match self {
            Self::InvalidRequest(message) => ("invalid_request", message.clone()),
            Self::Unauthorized => {
                return ErrorBody {
                    error: "unauthorized".into(),
                    message: None,
                    retry_after: None,
                };
            }
            Self::ChatNotAllowed(chat_id) => (
                "chat_not_allowed",
                format!(
                    "chat {chat_id} is not in TELEGRAM_ALLOWED_CHAT_IDS and has not used /register"
                ),
            ),
            Self::NotFound(message) => ("not_found", message.clone()),
            Self::DeliveryInProgress => (
                "delivery_in_progress",
                "a send with this idempotency_key is still in progress".into(),
            ),
            Self::PriorDeliveryUnknown => (
                "delivery_unknown",
                "an earlier send with this idempotency_key was never confirmed; check the chat, \
                 then use force: true to send again"
                    .into(),
            ),
            Self::TelegramRejected { description, .. } => {
                ("telegram_rejected", description.clone())
            }
            Self::TelegramUnreachable => (
                "telegram_unreachable",
                "could not connect to Telegram; nothing was sent".into(),
            ),
            Self::StorageUnavailable => (
                "storage_unavailable",
                "the database is unavailable; nothing was sent".into(),
            ),
            Self::DeliveryUnconfirmed => (
                "delivery_unknown",
                "Telegram did not confirm this message, so it may have been posted; check the \
                 chat before sending again with force: true"
                    .into(),
            ),
        };
        let retry_after = match self {
            Self::TelegramRejected { retry_after, .. } => *retry_after,
            _ => None,
        };
        ErrorBody {
            error: error.into(),
            message: Some(message),
            retry_after,
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn status_and_code_of_every_error() {
        let rejected = AppError::TelegramRejected {
            description: "Too Many Requests".into(),
            retry_after: None,
        };
        let cases = [
            (AppError::InvalidRequest("x".into()), 400, "invalid_request"),
            (AppError::Unauthorized, 401, "unauthorized"),
            (AppError::ChatNotAllowed(7), 403, "chat_not_allowed"),
            (AppError::NotFound("x".into()), 404, "not_found"),
            (AppError::DeliveryInProgress, 409, "delivery_in_progress"),
            (AppError::PriorDeliveryUnknown, 409, "delivery_unknown"),
            (rejected, 502, "telegram_rejected"),
            (AppError::TelegramUnreachable, 502, "telegram_unreachable"),
            (AppError::StorageUnavailable, 503, "storage_unavailable"),
            (AppError::DeliveryUnconfirmed, 504, "delivery_unknown"),
        ];
        for (error, status, code) in cases {
            assert_eq!(error.status(), status, "{error:?}");
            let body = error.body();
            assert_eq!(body.error, code, "{error:?}");
            assert_eq!(body.message.is_some(), status != 401, "{error:?}");
        }
    }

    #[test]
    fn body_shapes() {
        let body = |error: AppError| serde_json::to_value(error.body()).unwrap();
        assert_eq!(
            body(AppError::Unauthorized),
            json!({ "error": "unauthorized" })
        );
        assert_eq!(
            body(AppError::InvalidRequest("text is empty".into())),
            json!({ "error": "invalid_request", "message": "text is empty" })
        );
        let rejected = AppError::TelegramRejected {
            description: "Too Many Requests: retry after 5".into(),
            retry_after: Some(5),
        };
        assert_eq!(
            body(rejected),
            json!({
                "error": "telegram_rejected",
                "message": "Too Many Requests: retry after 5",
                "retry_after": 5
            })
        );
    }

    #[test]
    fn unknown_delivery_messages_tell_the_agent_about_force() {
        for error in [
            AppError::PriorDeliveryUnknown,
            AppError::DeliveryUnconfirmed,
        ] {
            assert!(error.body().message.unwrap().contains("force"));
        }
    }
}
