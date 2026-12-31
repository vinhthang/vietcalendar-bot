//! REST client behind `vietcalendar-bot mcp`.
//!
//! The database is only reachable inside the cluster, so the stdio process
//! forwards every operation to the running service.

use std::time::Duration;

use reqwest::{Method, Url};
use serde_json::Value;

use crate::config::{RemoteConfig, Secret};
use crate::error::ErrorBody;
use crate::models::ToolCall;

const CONNECT_LIMIT: Duration = Duration::from_secs(5);
/// Longer than the service can take to send and record a message.
const TOTAL_LIMIT: Duration = Duration::from_secs(30);

#[derive(Clone)]
pub struct Remote {
    http: reqwest::Client,
    bot_url: String,
    auth_token: Secret,
}

impl Remote {
    pub fn new(config: &RemoteConfig) -> Result<Self, reqwest::Error> {
        Ok(Self {
            http: reqwest::Client::builder()
                .connect_timeout(CONNECT_LIMIT)
                .timeout(TOTAL_LIMIT)
                .build()?,
            bot_url: config.bot_url.clone(),
            auth_token: config.auth_token.clone(),
        })
    }

    pub async fn call(&self, call: &ToolCall) -> Result<Value, ErrorBody> {
        let request = match call {
            ToolCall::GetBotStatus => self.request(Method::GET, &["status"])?,
            ToolCall::SendMessage(message) => {
                self.request(Method::POST, &["messages"])?.json(message)
            }
            ToolCall::GetDeliveryStatus(delivery) => {
                let request =
                    self.request(Method::GET, &["deliveries", &delivery.idempotency_key])?;
                match delivery.chat_id {
                    Some(chat_id) => request.query(&[("chat_id", chat_id)]),
                    None => request,
                }
            }
            ToolCall::ListInbox(filter) => self.request(Method::GET, &["inbox"])?.query(filter),
            ToolCall::AckInbox(ack) => {
                let update_id = ack.update_id.to_string();
                self.request(Method::POST, &["inbox", &update_id, "ack"])?
            }
        };
        let response = request.send().await.map_err(|error| {
            if error.is_connect() {
                self.unavailable("cannot connect")
            } else {
                self.unavailable("no answer; a message may have been posted")
            }
        })?;
        let status = response.status();
        let body = response.bytes().await.unwrap_or_default();
        if status.is_success() {
            serde_json::from_slice(&body).map_err(|_| self.unavailable("unexpected answer"))
        } else {
            // A proxy in between answers with its own page instead.
            Err(serde_json::from_slice(&body)
                .unwrap_or_else(|_| self.unavailable(&format!("it answered {status}"))))
        }
    }

    /// `segments` are percent-encoded, so a key may contain any character.
    fn request(
        &self,
        method: Method,
        segments: &[&str],
    ) -> Result<reqwest::RequestBuilder, ErrorBody> {
        let mut url =
            Url::parse(&self.bot_url).map_err(|_| self.unavailable("BOT_URL is not a URL"))?;
        url.path_segments_mut()
            .map_err(|()| self.unavailable("BOT_URL cannot have a path"))?
            .pop_if_empty()
            .extend(["api", "v1"])
            .extend(segments);
        Ok(self
            .http
            .request(method, url)
            .bearer_auth(self.auth_token.expose()))
    }

    fn unavailable(&self, reason: &str) -> ErrorBody {
        ErrorBody {
            error: "service_unavailable".into(),
            message: Some(format!("vietcalendar-bot at {}: {reason}", self.bot_url)),
            retry_after: None,
        }
    }
}
