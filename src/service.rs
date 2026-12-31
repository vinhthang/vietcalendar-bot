//! The five operations and the webhook, independent of how they are called.

use std::collections::BTreeSet;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use time::OffsetDateTime;
use tokio::sync::{OnceCell, RwLock};

use crate::config::ServeConfig;
use crate::error::AppError;
use crate::formatter;
use crate::models::{
    AckInboxRequest, AckResponse, BotStatus, DeliveryStatusRequest, DeliveryStatusResponse,
    InboxResponse, ListInboxRequest, Mode, SendMessageRequest, SendMessageResponse, SendStatus,
    ToolCall, check_key,
};
use crate::store::{Claim, ClaimOutcome, DeliveryKey, NewMessage, Store};
use crate::telegram::{OutgoingMessage, SendError, Telegram};
use crate::vietcalendar::{Calendar, Today};

const DEFAULT_INBOX_LIMIT: i64 = 50;
const MAX_INBOX_LIMIT: i64 = 100;
const DRY_RUN_MESSAGE_ID: i64 = -1;

const GREETING: &str = "Xin chào! Gửi /today để xem ngày dương lịch và âm lịch hôm nay. \
                        Các tin nhắn khác được lưu lại cho trợ lý.";
const CALENDAR_UNAVAILABLE: &str = "Không tra được lịch lúc này. Vui lòng thử lại sau.";

#[derive(Clone)]
pub struct Service(Arc<Inner>);

struct Inner {
    /// Absent in `dry_run` mode, so that mode cannot contact Telegram.
    telegram: Option<Telegram>,
    telegram_configured: bool,
    allowed_chat_ids: BTreeSet<i64>,
    default_chat_id: Option<i64>,
    calendar: Calendar,
    vietcalendar_url: String,
    store: Store,
    username: OnceCell<String>,
    /// Every send holds this for reading, so `finish_sends` can wait for all.
    sends: Arc<RwLock<()>>,
}

impl Service {
    pub fn new(config: &ServeConfig, store: Store) -> Result<Self, reqwest::Error> {
        let telegram = match (config.mode, &config.telegram_token) {
            (Mode::Live, Some(token)) => Some(Telegram::new(&config.telegram_api_url, token)?),
            (Mode::DryRun, _) | (Mode::Live, None) => None,
        };
        Ok(Self(Arc::new(Inner {
            telegram,
            telegram_configured: config.telegram_token.is_some(),
            allowed_chat_ids: config.allowed_chat_ids.clone(),
            default_chat_id: config.default_chat_id,
            calendar: Calendar::new(&config.vietcalendar_url)?,
            vietcalendar_url: config.vietcalendar_url.clone(),
            store,
            username: OnceCell::new(),
            sends: Arc::default(),
        })))
    }

    fn mode(&self) -> Mode {
        match self.0.telegram {
            Some(_) => Mode::Live,
            None => Mode::DryRun,
        }
    }

    pub async fn call(&self, call: ToolCall) -> Result<Value, AppError> {
        match call {
            ToolCall::GetBotStatus => Ok(to_value(self.status().await)),
            ToolCall::SendMessage(request) => self.send_message(request).await.map(to_value),
            ToolCall::GetDeliveryStatus(request) => {
                self.delivery_status(request).await.map(to_value)
            }
            ToolCall::ListInbox(request) => self.list_inbox(request).await.map(to_value),
            ToolCall::AckInbox(request) => self.ack_inbox(request).await.map(to_value),
        }
    }

    pub async fn status(&self) -> BotStatus {
        let pending = self
            .0
            .store
            .counts()
            .await
            .ok()
            .map(|counts| counts.pending);
        BotStatus {
            mode: self.mode(),
            telegram_configured: self.0.telegram_configured,
            allowed_chats_count: self.0.allowed_chat_ids.len(),
            storage_ok: pending.is_some(),
            inbox_pending: pending,
            vietcalendar_url: self.0.vietcalendar_url.clone(),
        }
    }

    pub async fn send_message(
        &self,
        request: SendMessageRequest,
    ) -> Result<SendMessageResponse, AppError> {
        // Dropping this future when the caller disconnects must not drop the
        // Telegram request, or its outcome would be lost.
        let service = self.clone();
        let running = self.0.sends.clone().read_owned().await;
        let sending = tokio::spawn(async move {
            let _running = running;
            service.send(request).await
        });
        sending.await.unwrap_or_else(|error| {
            tracing::error!(%error, "send task ended early");
            Err(AppError::DeliveryUnconfirmed)
        })
    }

    /// Waits for sends whose callers have left. Call it once no request can
    /// arrive any more.
    pub async fn finish_sends(&self) {
        drop(self.0.sends.write().await);
    }

    async fn send(&self, request: SendMessageRequest) -> Result<SendMessageResponse, AppError> {
        let chat_id = self.chat_or_default(request.chat_id)?;
        let text = formatter::render(&request)?;
        if !self.0.allowed_chat_ids.contains(&chat_id) {
            return Err(AppError::ChatNotAllowed(chat_id));
        }
        let claim = match &request.idempotency_key {
            None => None,
            Some(key) => {
                check_key(key)?;
                let delivery = self.delivery_key(chat_id, key);
                let force = request.force.unwrap_or(false);
                match self.0.store.claim(delivery, force).await? {
                    ClaimOutcome::Claimed(claim) => Some(claim),
                    ClaimOutcome::InProgress => return Err(AppError::DeliveryInProgress),
                    ClaimOutcome::Unknown => return Err(AppError::PriorDeliveryUnknown),
                    ClaimOutcome::AlreadyDelivered { message_id } => {
                        return Ok(SendMessageResponse {
                            status: SendStatus::AlreadyDelivered,
                            chat_id,
                            message_id,
                            rendered_text: None,
                            idempotency_key: request.idempotency_key,
                        });
                    }
                }
            }
        };

        let message = OutgoingMessage {
            chat_id,
            text,
            reply_to_message_id: request.reply_to_message_id,
            message_thread_id: request.message_thread_id,
        };
        let (status, outcome) = match &self.0.telegram {
            Some(telegram) => (SendStatus::Delivered, telegram.send_message(&message).await),
            None => (SendStatus::DryRunPreview, Ok(DRY_RUN_MESSAGE_ID)),
        };
        if let Some(claim) = &claim {
            self.record(claim, &outcome).await?;
        }
        match outcome {
            Ok(message_id) => Ok(SendMessageResponse {
                status,
                chat_id,
                message_id,
                rendered_text: Some(message.text),
                idempotency_key: request.idempotency_key,
            }),
            Err(error) => {
                tracing::warn!(chat_id, %error, "Telegram did not accept a message");
                Err(match error {
                    SendError::Rejected {
                        description,
                        retry_after,
                    } => AppError::TelegramRejected {
                        description,
                        retry_after,
                    },
                    SendError::Unreachable(_) => AppError::TelegramUnreachable,
                    SendError::Unconfirmed(_) => AppError::DeliveryUnconfirmed,
                })
            }
        }
    }

    /// Writes the outcome to the ledger. If that fails, the claim stays in
    /// place and reads as `unknown` after 60 seconds, so the caller must not
    /// be told anything more certain.
    async fn record(
        &self,
        claim: &Claim,
        outcome: &Result<i64, SendError>,
    ) -> Result<(), AppError> {
        let store = &self.0.store;
        let recorded = match outcome {
            Ok(message_id) => store.confirm(claim, *message_id).await,
            Err(SendError::Rejected { .. } | SendError::Unreachable(_)) => {
                store.release(claim).await
            }
            Err(SendError::Unconfirmed(_)) => store.mark_unknown(claim).await,
        };
        match recorded {
            Ok(true) => Ok(()),
            Ok(false) => {
                tracing::warn!(
                    ?outcome,
                    "a newer send replaced this one before it finished"
                );
                Ok(())
            }
            Err(_) => {
                tracing::error!(?outcome, "could not record the outcome of a send");
                Err(AppError::DeliveryUnconfirmed)
            }
        }
    }

    pub async fn delivery_status(
        &self,
        request: DeliveryStatusRequest,
    ) -> Result<DeliveryStatusResponse, AppError> {
        check_key(&request.idempotency_key)?;
        let chat_id = self.chat_or_default(request.chat_id)?;
        let delivery = self.delivery_key(chat_id, &request.idempotency_key);
        self.0.store.delivery(&delivery).await
    }

    pub async fn list_inbox(&self, request: ListInboxRequest) -> Result<InboxResponse, AppError> {
        let limit = request.limit.unwrap_or(DEFAULT_INBOX_LIMIT);
        if !(1..=MAX_INBOX_LIMIT).contains(&limit) {
            return Err(AppError::InvalidRequest(format!(
                "limit must be between 1 and {MAX_INBOX_LIMIT}"
            )));
        }
        let include_acked = request.include_acked.unwrap_or(false);
        self.0
            .store
            .list_inbox(include_acked, limit, &self.0.allowed_chat_ids)
            .await
    }

    pub async fn ack_inbox(&self, request: AckInboxRequest) -> Result<AckResponse, AppError> {
        let update_id = request.update_id;
        if !self.0.store.ack(update_id).await? {
            return Err(AppError::NotFound(format!(
                "no inbox message has update_id {update_id}"
            )));
        }
        Ok(AckResponse {
            update_id,
            acknowledged: true,
        })
    }

    fn chat_or_default(&self, chat_id: Option<i64>) -> Result<i64, AppError> {
        chat_id.or(self.0.default_chat_id).ok_or_else(|| {
            AppError::InvalidRequest("chat_id is required because no default chat is set".into())
        })
    }

    fn delivery_key(&self, chat_id: i64, key: &str) -> DeliveryKey {
        DeliveryKey {
            mode: self.mode(),
            chat_id,
            key: key.to_owned(),
        }
    }

    /// Whether `/command@name` is meant for this bot. In a group, the bot can
    /// also see commands for others.
    async fn is_own_name(&self, name: &str) -> bool {
        let Some(telegram) = &self.0.telegram else {
            return true;
        };
        match self
            .0
            .username
            .get_or_try_init(|| telegram.username())
            .await
        {
            Ok(own) => own.eq_ignore_ascii_case(name),
            Err(error) => {
                tracing::warn!(error, "cannot learn the bot's name, so answering anyway");
                true
            }
        }
    }

    /// Handles one webhook body. An error means the update was not recorded
    /// and Telegram should deliver it again.
    pub async fn handle_update(&self, body: &[u8]) -> Result<(), AppError> {
        let Ok(Update {
            update_id,
            message:
                Some(Message {
                    message_id,
                    message_thread_id,
                    is_topic_message,
                    date,
                    chat,
                    from,
                    text: Some(text),
                }),
        }) = serde_json::from_slice(body)
        else {
            return Ok(());
        };
        if !self.0.allowed_chat_ids.contains(&chat.id) {
            return Ok(());
        }
        // Telegram also sets a thread ID on replies outside forums, and posting
        // to such a thread fails.
        let message_thread_id = message_thread_id.filter(|_| is_topic_message);

        let command = match Command::parse(&text) {
            Some((command, None)) => Some(command),
            Some((command, Some(name))) if self.is_own_name(name).await => Some(command),
            _ => None,
        };
        if let Some(command) = command {
            if !self.0.store.record_update(update_id).await? {
                return Ok(());
            }
            let request = match command {
                Command::Start => plain(GREETING),
                Command::Today => match self.0.calendar.today().await {
                    Ok(today) => describe(&today),
                    Err(error) => {
                        tracing::warn!(error, "calendar lookup failed");
                        plain(CALENDAR_UNAVAILABLE)
                    }
                },
            };
            let request = SendMessageRequest {
                chat_id: Some(chat.id),
                message_thread_id,
                ..request
            };
            // `send` logs failures, and a retry could not reach this point again.
            let _ = self.send(request).await;
            return Ok(());
        }

        let Ok(sent_at) = OffsetDateTime::from_unix_timestamp(date) else {
            return Ok(());
        };
        let message = NewMessage {
            update_id,
            chat_id: chat.id,
            message_id,
            message_thread_id,
            sender_id: from.as_ref().map(|sender| sender.id),
            sender_name: from.map(|sender| match sender.last_name {
                Some(last_name) => format!("{} {last_name}", sender.first_name),
                None => sender.first_name,
            }),
            text,
            sent_at,
        };
        self.0
            .store
            .store_message(&message, &self.0.allowed_chat_ids)
            .await?;
        Ok(())
    }
}

/// These types contain only strings, numbers, and options, which cannot fail
/// to serialize.
fn to_value(value: impl Serialize) -> Value {
    serde_json::to_value(value).unwrap_or(Value::Null)
}

fn plain(text: &str) -> SendMessageRequest {
    SendMessageRequest {
        text: text.to_owned(),
        ..Default::default()
    }
}

fn describe(today: &Today) -> SendMessageRequest {
    let solar = today.solar_date;
    let holiday = if today.is_holiday { "Có" } else { "Không" };
    SendMessageRequest {
        title: Some("Hôm nay".into()),
        ..plain(&format!(
            "Dương lịch: {:02}/{:02}/{}\nÂm lịch: {}\nNgày lễ: {holiday}",
            solar.day(),
            u8::from(solar.month()),
            solar.year(),
            today.lunar_date,
        ))
    }
}

enum Command {
    Start,
    Today,
}

impl Command {
    /// Accepts `/today`, `/today@name`, and either followed by arguments.
    /// Returns the name as well.
    fn parse(text: &str) -> Option<(Self, Option<&str>)> {
        let word = text.split_whitespace().next()?.strip_prefix('/')?;
        let (command, bot) = match word.split_once('@') {
            Some((command, bot)) => (command, Some(bot)),
            None => (word, None),
        };
        if command.eq_ignore_ascii_case("start") {
            Some((Self::Start, bot))
        } else if command.eq_ignore_ascii_case("today") {
            Some((Self::Today, bot))
        } else {
            None
        }
    }
}

#[derive(Deserialize)]
struct Update {
    update_id: i64,
    message: Option<Message>,
}

#[derive(Deserialize)]
struct Message {
    message_id: i64,
    message_thread_id: Option<i64>,
    #[serde(default)]
    is_topic_message: bool,
    date: i64,
    chat: Chat,
    from: Option<Sender>,
    text: Option<String>,
}

#[derive(Deserialize)]
struct Chat {
    id: i64,
}

#[derive(Deserialize)]
struct Sender {
    id: i64,
    first_name: String,
    last_name: Option<String>,
}
