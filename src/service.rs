//! The six operations and the webhook, independent of how they are called.

use std::collections::BTreeSet;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use time::OffsetDateTime;
use tokio::sync::{OnceCell, RwLock};

use crate::cache::{Change, Registrations};
use crate::config::ServeConfig;
use crate::error::AppError;
use crate::formatter;
use crate::models::{
    AckInboxRequest, AckResponse, BotStatus, DeliveryStatusRequest, DeliveryStatusResponse,
    InboxResponse, ListInboxRequest, ListUsersRequest, ListUsersResponse, Mode, SendMessageRequest,
    SendMessageResponse, SendStatus, ToolCall, check_key,
};
use crate::store::{
    Claim, ClaimOutcome, DeliveryKey, NewMessage, NewUser, Registration, Removal, Store,
    StoreOutcome,
};
use crate::telegram::{BOT_COMMANDS, OutgoingMessage, SendError, Telegram};
use crate::vietcalendar::{Calendar, Today};

const DEFAULT_PAGE: i64 = 50;
const MAX_PAGE: i64 = 100;
const DRY_RUN_MESSAGE_ID: i64 = -1;

const STATE_ALLOWLISTED: &str = "Trạng thái: luôn được bật theo cấu hình.";
const STATE_REGISTERED: &str = "Trạng thái: đã đăng ký. Trợ lý AI đọc được tin nhắn của bạn và \
                                có thể nhắn cho bạn.";
const STATE_NOT_REGISTERED: &str = "Trạng thái: chưa đăng ký, nên tin nhắn của bạn không được \
                                    lưu. Gửi /register để đăng ký.";
const REGISTERED: &str = "Đã đăng ký. Từ giờ trợ lý AI đọc được tin nhắn bạn gửi ở đây và có thể \
                          nhắn cho bạn. Gửi /unregister để dừng.";
const REGISTERED_BEFORE: &str = "Bạn đã đăng ký từ trước.";
const REMOVED: &str = "Đã hủy đăng ký và xóa các tin nhắn đang chờ.";
const REMOVED_ALLOWLISTED: &str = "Đã hủy đăng ký. Cuộc trò chuyện này vẫn được bật theo cấu \
                                   hình, nên tin nhắn vẫn được lưu.";
const NOT_REGISTERED: &str = "Bạn chưa đăng ký.";
const PRIVATE_ONLY: &str = "Lệnh này chỉ dùng được khi nhắn riêng với bot.";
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
    registrations: Registrations,
    username: OnceCell<String>,
    /// Detached work holds this for reading, so `finish_work` can wait for all.
    working: Arc<RwLock<()>>,
}

impl Service {
    /// Must be called inside a runtime.
    pub fn new(config: &ServeConfig, store: Store) -> Result<Self, Box<dyn std::error::Error>> {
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
            registrations: Registrations::new(config.redis_url.as_ref())?,
            username: OnceCell::new(),
            working: Arc::default(),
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
            ToolCall::ListUsers(request) => self.list_users(request).await.map(to_value),
            ToolCall::AckInbox(request) => self.ack_inbox(request).await.map(to_value),
        }
    }

    pub async fn status(&self) -> BotStatus {
        let counts = self.0.store.counts().await.ok();
        BotStatus {
            mode: self.mode(),
            telegram_configured: self.0.telegram_configured,
            allowed_chats_count: self.0.allowed_chat_ids.len(),
            storage_ok: counts.is_some(),
            inbox_pending: counts.map(|counts| counts.pending),
            registered_users_count: counts.map(|counts| counts.registered),
            vietcalendar_url: self.0.vietcalendar_url.clone(),
        }
    }

    pub async fn send_message(
        &self,
        request: SendMessageRequest,
    ) -> Result<SendMessageResponse, AppError> {
        let service = self.clone();
        self.detached(async move { service.send(request).await })
            .await
            .unwrap_or(Err(AppError::DeliveryUnconfirmed))
    }

    /// Runs `work` to its end even if the caller disconnects. Otherwise the
    /// outcome of a request to Telegram or of a commit could be lost. Returns
    /// `None` if `work` panicked.
    async fn detached<T: Send + 'static>(
        &self,
        work: impl Future<Output = T> + Send + 'static,
    ) -> Option<T> {
        let working = self.0.working.clone().read_owned().await;
        let running = tokio::spawn(async move {
            let _working = working;
            work.await
        });
        let finished = running.await;
        finished
            .inspect_err(|error| tracing::error!(%error, "a task ended early"))
            .ok()
    }

    /// Waits for work whose callers have left. Call it once no request can
    /// arrive any more.
    pub async fn finish_work(&self) {
        drop(self.0.working.write().await);
    }

    /// Shows the bot's commands in Telegram. Does nothing in `dry_run` mode.
    pub async fn update_menu(&self) {
        if let Some(telegram) = &self.0.telegram {
            telegram.update_menu().await;
        }
    }

    fn is_allowlisted(&self, chat_id: i64) -> bool {
        self.0.allowed_chat_ids.contains(&chat_id)
    }

    async fn is_registered(&self, chat_id: i64) -> Result<bool, AppError> {
        let read = self.0.store.is_registered(chat_id);
        self.0.registrations.lookup(chat_id, read).await
    }

    async fn send(&self, request: SendMessageRequest) -> Result<SendMessageResponse, AppError> {
        let chat_id = self.chat_or_default(request.chat_id)?;
        let text = formatter::render(&request)?;
        if !self.is_allowlisted(chat_id) && !self.is_registered(chat_id).await? {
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
        let limit = page_size(request.limit)?;
        let include_acked = request.include_acked.unwrap_or(false);
        self.0
            .store
            .list_inbox(include_acked, limit, &self.0.allowed_chat_ids)
            .await
    }

    pub async fn list_users(
        &self,
        request: ListUsersRequest,
    ) -> Result<ListUsersResponse, AppError> {
        let limit = page_size(request.limit)?;
        self.0.store.list_users(request.after_chat_id, limit).await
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
        let private = chat.kind.as_deref() == Some("private");
        let allowlisted = self.is_allowlisted(chat.id);
        // Before anything else, so that strangers' groups cause no work.
        if !private && !allowlisted {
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
            let service = self.clone();
            let origin = Origin {
                update_id,
                chat_id: chat.id,
                private,
                message_thread_id,
                sender: from,
            };
            return self
                .detached(async move { service.answer(command, origin).await })
                .await
                .unwrap_or(Err(AppError::StorageUnavailable));
        }

        if !allowlisted && !self.is_registered(chat.id).await? {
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
            sender_name: from.as_ref().map(Sender::full_name),
            text,
            sent_at,
        };
        let stored = self
            .0
            .store
            .store_message(&message, &self.0.allowed_chat_ids)
            .await?;
        if stored == StoreOutcome::NotRegistered {
            self.correct_registration(chat.id).await;
        }
        Ok(())
    }

    /// Replaces a remembered answer that PostgreSQL contradicted. Reads again,
    /// because the chat may have registered in the meantime.
    async fn correct_registration(&self, chat_id: i64) {
        let read = self.0.store.is_registered(chat_id);
        let effect = |registered: &bool| match registered {
            true => Change::Registered,
            false => Change::NotRegistered,
        };
        // `store` logs failures, and the message itself needs no retry.
        let _ = self.0.registrations.change(chat_id, read, effect).await;
    }

    /// Carries out one command and replies to it. An error means that Telegram
    /// should deliver the update again.
    async fn answer(&self, command: Command, origin: Origin) -> Result<(), AppError> {
        let Origin {
            update_id, chat_id, ..
        } = origin;
        let store = &self.0.store;
        let reply = match command {
            Command::Start | Command::Help => {
                // Read before recording: after a failure in between, the
                // redelivered update would count as answered.
                let state = if self.is_allowlisted(chat_id) {
                    STATE_ALLOWLISTED
                } else if self.is_registered(chat_id).await? {
                    STATE_REGISTERED
                } else {
                    STATE_NOT_REGISTERED
                };
                if !store.record_update(update_id).await? {
                    return Ok(());
                }
                plain(&directory(state))
            }
            Command::Today => {
                if !store.record_update(update_id).await? {
                    return Ok(());
                }
                match self.0.calendar.today().await {
                    Ok(today) => describe(&today),
                    Err(error) => {
                        tracing::warn!(error, "calendar lookup failed");
                        plain(CALENDAR_UNAVAILABLE)
                    }
                }
            }
            Command::Register | Command::Unregister if !origin.private => {
                if !store.record_update(update_id).await? {
                    return Ok(());
                }
                plain(PRIVATE_ONLY)
            }
            Command::Register => match self.register(&origin).await? {
                Registration::New => plain(REGISTERED),
                Registration::Updated => plain(REGISTERED_BEFORE),
                Registration::Duplicate => return Ok(()),
            },
            Command::Unregister => match self.unregister(&origin).await? {
                Removal::Removed if self.is_allowlisted(chat_id) => plain(REMOVED_ALLOWLISTED),
                Removal::Removed => plain(REMOVED),
                Removal::NotRegistered => plain(NOT_REGISTERED),
                Removal::Duplicate => return Ok(()),
            },
        };
        self.reply(&origin, &reply).await;
        Ok(())
    }

    async fn register(&self, origin: &Origin) -> Result<Registration, AppError> {
        let user = NewUser {
            chat_id: origin.chat_id,
            username: origin.sender.as_ref().and_then(|s| s.username.clone()),
            display_name: origin.sender.as_ref().map(Sender::full_name),
        };
        let work = self.0.store.register_user(origin.update_id, &user);
        let effect = |outcome: &Registration| match outcome {
            Registration::New | Registration::Updated => Change::Registered,
            Registration::Duplicate => Change::Nothing,
        };
        self.0
            .registrations
            .change(origin.chat_id, work, effect)
            .await
    }

    async fn unregister(&self, origin: &Origin) -> Result<Removal, AppError> {
        let chat_id = origin.chat_id;
        let keep_inbox = self.is_allowlisted(chat_id);
        let store = &self.0.store;
        let work = store.unregister_user(origin.update_id, chat_id, keep_inbox);
        let effect = |outcome: &Removal| match outcome {
            Removal::Removed => Change::Removed,
            Removal::NotRegistered => Change::NotRegistered,
            Removal::Duplicate => Change::Nothing,
        };
        self.0.registrations.change(chat_id, work, effect).await
    }

    /// Answers the chat that sent a command, registered or not. A failure is
    /// only logged, since a redelivered update could not reach this point.
    async fn reply(&self, origin: &Origin, reply: &SendMessageRequest) {
        let Some(telegram) = &self.0.telegram else {
            return;
        };
        let chat_id = origin.chat_id;
        let text = match formatter::render(reply) {
            Ok(text) => text,
            Err(error) => {
                tracing::error!(chat_id, ?error, "cannot render a reply");
                return;
            }
        };
        let message = OutgoingMessage {
            chat_id,
            text,
            reply_to_message_id: None,
            message_thread_id: origin.message_thread_id,
        };
        if let Err(error) = telegram.send_message(&message).await {
            tracing::warn!(chat_id, %error, "Telegram did not accept a reply");
        }
    }
}

fn page_size(limit: Option<i64>) -> Result<i64, AppError> {
    let limit = limit.unwrap_or(DEFAULT_PAGE);
    if (1..=MAX_PAGE).contains(&limit) {
        Ok(limit)
    } else {
        Err(AppError::InvalidRequest(format!(
            "limit must be between 1 and {MAX_PAGE}"
        )))
    }
}

fn directory(state: &str) -> String {
    let commands = BOT_COMMANDS.map(|(command, description)| format!("/{command} - {description}"));
    format!(
        "Xin chào! Bot có các lệnh sau:\n{}\n\n{state}",
        commands.join("\n")
    )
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

/// Where a command came from.
struct Origin {
    update_id: i64,
    chat_id: i64,
    private: bool,
    message_thread_id: Option<i64>,
    sender: Option<Sender>,
}

#[derive(Clone, Copy)]
enum Command {
    Start,
    Help,
    Today,
    Register,
    Unregister,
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
        let command = match command.to_ascii_lowercase().as_str() {
            "start" => Self::Start,
            "help" => Self::Help,
            "today" => Self::Today,
            "register" => Self::Register,
            "unregister" | "remove" => Self::Unregister,
            _ => return None,
        };
        Some((command, bot))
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
    #[serde(rename = "type")]
    kind: Option<String>,
}

#[derive(Deserialize)]
struct Sender {
    id: i64,
    first_name: String,
    last_name: Option<String>,
    username: Option<String>,
}

impl Sender {
    fn full_name(&self) -> String {
        match &self.last_name {
            Some(last_name) => format!("{} {last_name}", self.first_name),
            None => self.first_name.clone(),
        }
    }
}
