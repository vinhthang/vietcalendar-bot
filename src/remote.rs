//! REST client behind `vietcalendar-bot mcp`.
//!
//! The database is only reachable inside the cluster, so the stdio process
//! forwards every operation to the running service. A proxy usually sits between
//! the two, so an answer can be lost after the service has posted a message.

use std::time::Duration;

use reqwest::{Method, Url};
use serde_json::Value;

use crate::config::{RemoteConfig, Secret};
use crate::error::ErrorBody;
use crate::models::{ToolCall, check_key};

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
                // A URL path cannot carry every invalid key to the service.
                check_key(&delivery.idempotency_key).map_err(|error| error.body())?;
                let request =
                    self.request(Method::GET, &["deliveries", &delivery.idempotency_key])?;
                match delivery.chat_id {
                    Some(chat_id) => request.query(&[("chat_id", chat_id)]),
                    None => request,
                }
            }
            ToolCall::ListInbox(filter) => self.request(Method::GET, &["inbox"])?.query(filter),
            ToolCall::ListUsers(page) => self.request(Method::GET, &["users"])?.query(page),
            ToolCall::AckInbox(ack) => {
                let update_id = ack.update_id.to_string();
                self.request(Method::POST, &["inbox", &update_id, "ack"])?
            }
        };
        let response = request.send().await.map_err(|error| {
            if error.is_connect() {
                self.unavailable("cannot connect")
            } else {
                self.lost_answer(call, "no answer")
            }
        })?;
        let status = response.status();
        // An incomplete body is handled below, like any other unreadable one.
        let body = response.bytes().await.unwrap_or_else(|error| {
            tracing::warn!(%status, error = %error.without_url(), "the answer was cut off");
            Default::default()
        });
        if status.is_success() {
            return serde_json::from_slice(&body)
                .map_err(|_| self.lost_answer(call, "unexpected answer"));
        }
        Err(serde_json::from_slice(&body).unwrap_or_else(|_| {
            // Not from the service: a proxy answered with its own page. With a
            // `4xx` it refused the request, otherwise it may have passed it on.
            let reason = format!("it answered {status}");
            if status.is_client_error() {
                self.unavailable(&reason)
            } else {
                self.lost_answer(call, &reason)
            }
        }))
    }

    /// The service may have handled the request, which matters only for a send.
    fn lost_answer(&self, call: &ToolCall, reason: &str) -> ErrorBody {
        if !matches!(call, ToolCall::SendMessage(_)) {
            return self.unavailable(reason);
        }
        ErrorBody {
            error: "delivery_unknown".into(),
            message: Some(format!(
                "vietcalendar-bot at {}: {reason}, so the message may have been posted. \
                 Repeating the call with the same idempotency_key and without force cannot post \
                 it twice; without a key, check the chat first",
                self.bot_url
            )),
            retry_after: None,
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

#[cfg(test)]
mod tests {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    use super::*;
    use crate::models::SendMessageRequest;

    /// Reads one request, writes `answer` as is, and closes the connection.
    async fn call(answer: &'static str, call: ToolCall) -> ErrorBody {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let bot_url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut request = [0; 4096];
            assert!(stream.read(&mut request).await.unwrap() > 0);
            stream.write_all(answer.as_bytes()).await.unwrap();
        });
        let config = RemoteConfig {
            auth_token: Secret::new("t"),
            bot_url,
        };
        let remote = Remote::new(&config).unwrap();
        remote.call(&call).await.unwrap_err()
    }

    fn send() -> ToolCall {
        ToolCall::SendMessage(SendMessageRequest {
            text: "x".into(),
            ..Default::default()
        })
    }

    /// AC-003-4
    #[tokio::test]
    async fn a_send_whose_answer_was_lost_is_unknown() {
        for answer in [
            "",
            "HTTP/1.1 502 Bad Gateway\r\ncontent-length: 6\r\n\r\n<html>",
            "HTTP/1.1 504 Gateway Timeout\r\ncontent-length: 0\r\n\r\n",
            "HTTP/1.1 200 OK\r\ncontent-length: 500\r\n\r\n{\"status\":",
            "HTTP/1.1 200 OK\r\ncontent-length: 6\r\n\r\n<html>",
        ] {
            let error = call(answer, send()).await;
            assert_eq!(error.error, "delivery_unknown", "{answer}");
            let message = error.message.unwrap();
            assert!(message.contains("may have been posted"), "{message}");

            // Nothing else can be posted, so nothing else is in doubt.
            let error = call(answer, ToolCall::GetBotStatus).await;
            assert_eq!(error.error, "service_unavailable", "{answer}");
        }
    }

    /// AC-001-4
    #[tokio::test]
    async fn a_send_that_never_reached_the_service_is_not_in_doubt() {
        for answer in [
            "HTTP/1.1 403 Forbidden\r\ncontent-length: 6\r\n\r\n<html>",
            "HTTP/1.1 404 Not Found\r\ncontent-length: 500\r\n\r\n<html>",
        ] {
            let error = call(answer, send()).await;
            assert_eq!(error.error, "service_unavailable", "{answer}");
        }
    }

    #[tokio::test]
    async fn an_error_from_the_service_is_passed_on() {
        let answer = "HTTP/1.1 502 Bad Gateway\r\ncontent-length: 46\r\n\r\n\
                      {\"error\":\"telegram_rejected\",\"retry_after\":30}";
        let error = call(answer, send()).await;
        assert_eq!(
            (error.error.as_str(), error.retry_after),
            ("telegram_rejected", Some(30))
        );
    }
}
