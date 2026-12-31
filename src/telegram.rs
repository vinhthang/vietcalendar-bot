//! Telegram Bot API client.
//!
//! The API URL contains the bot token, so every error drops its URL.

use std::fmt;
use std::time::Duration;

use serde::Deserialize;
use serde_json::{Value, json};

use crate::config::Secret;

const CONNECT_LIMIT: Duration = Duration::from_secs(5);
const TOTAL_LIMIT: Duration = Duration::from_secs(10);

/// The command menu, also listed by `/start` and `/help`.
pub const BOT_COMMANDS: [(&str, &str); 5] = [
    ("start", "Menu lệnh và trạng thái đăng ký"),
    ("help", "Danh sách lệnh hỗ trợ"),
    ("today", "Lịch âm hôm nay"),
    ("register", "Đăng ký nhận tin và gửi tin cho trợ lý AI"),
    ("unregister", "Hủy đăng ký và xóa tin nhắn chờ"),
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutgoingMessage {
    pub chat_id: i64,
    /// Telegram HTML.
    pub text: String,
    pub reply_to_message_id: Option<i64>,
    pub message_thread_id: Option<i64>,
}

/// Why a send failed, sorted by whether the message may have been posted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SendError {
    /// Telegram answered `4xx`: certainly not posted.
    Rejected {
        description: String,
        retry_after: Option<i64>,
    },
    /// No connection was established: certainly not posted.
    Unreachable(String),
    /// Anything else: may have been posted.
    Unconfirmed(String),
}

impl fmt::Display for SendError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (Self::Rejected { description, .. }
        | Self::Unreachable(description)
        | Self::Unconfirmed(description)) = self;
        f.write_str(description)
    }
}

#[derive(Clone)]
pub struct Telegram {
    http: reqwest::Client,
    base: Secret,
}

#[derive(Deserialize)]
struct Reply {
    result: Option<Value>,
    description: Option<String>,
    parameters: Option<ReplyParameters>,
}

#[derive(Deserialize)]
struct ReplyParameters {
    retry_after: Option<i64>,
}

impl Telegram {
    pub fn new(api_url: &str, token: &Secret) -> Result<Self, reqwest::Error> {
        Self::with_limits(api_url, token, CONNECT_LIMIT, TOTAL_LIMIT)
    }

    fn with_limits(
        api_url: &str,
        token: &Secret,
        connect: Duration,
        total: Duration,
    ) -> Result<Self, reqwest::Error> {
        Ok(Self {
            http: reqwest::Client::builder()
                .connect_timeout(connect)
                .timeout(total)
                .redirect(reqwest::redirect::Policy::none())
                .build()?,
            base: Secret::new(format!("{api_url}/bot{}", token.expose())),
        })
    }

    /// Returns the ID of the posted message.
    pub async fn send_message(&self, message: &OutgoingMessage) -> Result<i64, SendError> {
        let mut body = json!({
            "chat_id": message.chat_id,
            "text": message.text,
            "parse_mode": "HTML"
        });
        if let Some(message_id) = message.reply_to_message_id {
            body["reply_parameters"] = json!({ "message_id": message_id });
        }
        if let Some(thread_id) = message.message_thread_id {
            body["message_thread_id"] = json!(thread_id);
        }
        let result = self.call("sendMessage", body).await?;
        result["message_id"].as_i64().ok_or_else(|| {
            SendError::Unconfirmed("Telegram accepted the request without a message ID".into())
        })
    }

    pub async fn get_me(&self) -> Result<Value, String> {
        self.administer("getMe", json!({})).await
    }

    /// The bot's own name, without the `@`.
    pub async fn username(&self) -> Result<String, String> {
        let me = self.get_me().await?;
        let name = me["username"].as_str();
        name.map(str::to_owned)
            .ok_or_else(|| "Telegram did not name the bot".into())
    }

    pub async fn set_webhook(&self, url: &str, secret: &Secret) -> Result<Value, String> {
        let body = json!({
            "url": url,
            "secret_token": secret.expose(),
            "allowed_updates": ["message"]
        });
        self.administer("setWebhook", body).await
    }

    pub async fn get_webhook_info(&self) -> Result<Value, String> {
        self.administer("getWebhookInfo", json!({})).await
    }

    pub async fn delete_webhook(&self) -> Result<Value, String> {
        self.administer("deleteWebhook", json!({})).await
    }

    /// Replaces Telegram's command menu for every chat.
    pub async fn set_my_commands(&self) -> Result<Value, String> {
        let commands = BOT_COMMANDS.map(
            |(command, description)| json!({ "command": command, "description": description }),
        );
        let body = json!({ "commands": commands });
        self.administer("setMyCommands", body).await
    }

    /// Like `set_my_commands`, but a failure is only logged.
    pub async fn update_menu(&self) {
        if let Err(error) = self.set_my_commands().await {
            tracing::warn!(error, "could not update the command menu in Telegram");
        }
    }

    async fn administer(&self, method: &str, body: Value) -> Result<Value, String> {
        self.call(method, body)
            .await
            .map_err(|error| error.to_string())
    }

    async fn call(&self, method: &str, body: Value) -> Result<Value, SendError> {
        let request = self
            .http
            .post(format!("{}/{method}", self.base.expose()))
            .json(&body);
        let response = request.send().await.map_err(|error| {
            let description = describe(error.without_url());
            // The connect limit is shorter than the total limit, so a slow
            // connection also ends up here rather than as a plain timeout.
            if description.connecting {
                SendError::Unreachable(description.text)
            } else {
                SendError::Unconfirmed(description.text)
            }
        })?;

        let status = response.status();
        let reply = response.json::<Reply>().await;
        if status.is_client_error() {
            let reply = reply.ok();
            return Err(SendError::Rejected {
                retry_after: reply
                    .as_ref()
                    .and_then(|reply| reply.parameters.as_ref())
                    .and_then(|parameters| parameters.retry_after),
                description: reply
                    .and_then(|reply| reply.description)
                    .unwrap_or_else(|| format!("Telegram answered {status}")),
            });
        }
        if !status.is_success() {
            return Err(SendError::Unconfirmed(format!(
                "Telegram answered {status}"
            )));
        }
        match reply {
            Ok(Reply {
                result: Some(result),
                ..
            }) => Ok(result),
            Ok(_) => Err(SendError::Unconfirmed(
                "Telegram's answer has no result".into(),
            )),
            Err(error) => Err(SendError::Unconfirmed(describe(error.without_url()).text)),
        }
    }
}

struct Failure {
    connecting: bool,
    text: String,
}

/// `reqwest` hides the useful part of an error in its sources.
fn describe(error: reqwest::Error) -> Failure {
    let mut text = error.to_string();
    let mut source = std::error::Error::source(&error);
    while let Some(cause) = source {
        text = format!("{text}: {cause}");
        source = cause.source();
    }
    Failure {
        connecting: error.is_connect(),
        text,
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};
    use std::time::Instant;

    use axum::Router;
    use axum::http::{StatusCode, Uri};
    use axum::response::IntoResponse;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    use super::*;

    const TOKEN: &str = "123:very-secret";

    type Requests = Arc<Mutex<Vec<(String, Value)>>>;

    fn client(api_url: &str) -> Telegram {
        Telegram::with_limits(
            api_url,
            &Secret::new(TOKEN),
            Duration::from_millis(300),
            Duration::from_millis(600),
        )
        .unwrap()
    }

    /// A server that records requests and always gives the same answer.
    async fn mock(answer: impl IntoResponse + Clone + Send + Sync + 'static) -> (String, Requests) {
        let requests = Requests::default();
        let seen = requests.clone();
        let app = Router::new().fallback(move |uri: Uri, body: String| {
            let body = serde_json::from_str(&body).unwrap_or(Value::Null);
            seen.lock().unwrap().push((uri.path().to_owned(), body));
            let answer = answer.clone();
            async move { answer }
        });
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await });
        (url, requests)
    }

    /// A server that reads the whole request and then runs `after` on the socket.
    async fn raw_server(reply: Option<&'static str>, hold: Duration) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                let mut buffer = [0; 4096];
                let _ = socket.read(&mut buffer).await;
                if let Some(reply) = reply {
                    let _ = socket.write_all(reply.as_bytes()).await;
                }
                tokio::time::sleep(hold).await;
            }
        });
        address.to_string()
    }

    fn hello() -> OutgoingMessage {
        OutgoingMessage {
            chat_id: 42,
            text: "<b>hi</b>".into(),
            reply_to_message_id: None,
            message_thread_id: None,
        }
    }

    fn accepted() -> axum::Json<Value> {
        axum::Json(json!({ "ok": true, "result": { "message_id": 77 } }))
    }

    async fn send_error(api_url: &str) -> SendError {
        let error = client(api_url).send_message(&hello()).await.unwrap_err();
        assert!(!format!("{error:?}").contains("secret"), "{error:?}");
        error
    }

    #[tokio::test]
    async fn sends_html_and_returns_the_message_id() {
        let (url, requests) = mock(accepted()).await;
        let telegram = client(&url);
        assert_eq!(telegram.send_message(&hello()).await, Ok(77));
        let reply = OutgoingMessage {
            reply_to_message_id: Some(5),
            message_thread_id: Some(6),
            ..hello()
        };
        assert_eq!(telegram.send_message(&reply).await, Ok(77));

        let path = format!("/bot{TOKEN}/sendMessage");
        assert_eq!(
            *requests.lock().unwrap(),
            [
                (
                    path.clone(),
                    json!({ "chat_id": 42, "text": "<b>hi</b>", "parse_mode": "HTML" })
                ),
                (
                    path,
                    json!({
                        "chat_id": 42,
                        "text": "<b>hi</b>",
                        "parse_mode": "HTML",
                        "reply_parameters": { "message_id": 5 },
                        "message_thread_id": 6
                    })
                ),
            ]
        );
    }

    #[tokio::test]
    async fn client_errors_are_certain_rejections() {
        let body =
            json!({ "ok": false, "error_code": 400, "description": "Bad Request: chat not found" });
        let (url, _) = mock((StatusCode::BAD_REQUEST, axum::Json(body))).await;
        assert_eq!(
            send_error(&url).await,
            SendError::Rejected {
                description: "Bad Request: chat not found".into(),
                retry_after: None
            }
        );

        let body = json!({
            "ok": false,
            "description": "Too Many Requests: retry after 5",
            "parameters": { "retry_after": 5 }
        });
        let (url, _) = mock((StatusCode::TOO_MANY_REQUESTS, axum::Json(body))).await;
        assert_eq!(
            send_error(&url).await,
            SendError::Rejected {
                description: "Too Many Requests: retry after 5".into(),
                retry_after: Some(5)
            }
        );

        let (url, _) = mock((StatusCode::FORBIDDEN, "<html>")).await;
        assert_eq!(
            send_error(&url).await,
            SendError::Rejected {
                description: "Telegram answered 403 Forbidden".into(),
                retry_after: None
            }
        );
    }

    #[tokio::test]
    async fn no_connection_is_certainly_not_sent() {
        let closed = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", closed.local_addr().unwrap());
        drop(closed);
        let error = send_error(&url).await;
        assert!(matches!(error, SendError::Unreachable(_)), "{error:?}");

        // The TLS handshake fails, so the request is never written.
        let address = raw_server(Some("not tls"), Duration::ZERO).await;
        let error = send_error(&format!("https://{address}")).await;
        assert!(matches!(error, SendError::Unreachable(_)), "{error:?}");
    }

    #[tokio::test]
    async fn anything_after_the_request_started_is_unconfirmed() {
        let (server_error, _) = mock((StatusCode::INTERNAL_SERVER_ERROR, "oops")).await;
        let (redirect, redirected) =
            mock((StatusCode::FOUND, [("location", "/elsewhere")], "")).await;
        let (garbage, _) = mock("not json").await;
        let (no_id, _) = mock(axum::Json(json!({ "ok": true, "result": true }))).await;
        let dropped = raw_server(None, Duration::ZERO).await;
        let truncated = raw_server(
            Some("HTTP/1.1 200 OK\r\ncontent-length: 100\r\n\r\n{\"ok\":true"),
            Duration::ZERO,
        )
        .await;
        for url in [
            server_error,
            redirect,
            garbage,
            no_id,
            format!("http://{dropped}"),
            format!("http://{truncated}"),
        ] {
            let error = send_error(&url).await;
            assert!(matches!(error, SendError::Unconfirmed(_)), "{error:?}");
        }
        assert_eq!(redirected.lock().unwrap().len(), 1, "redirect not followed");
    }

    #[tokio::test]
    async fn a_silent_server_times_out_as_unconfirmed() {
        let address = raw_server(None, Duration::from_secs(5)).await;
        let started = Instant::now();
        let error = send_error(&format!("http://{address}")).await;
        assert!(matches!(error, SendError::Unconfirmed(_)), "{error:?}");
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    #[tokio::test]
    async fn administration_calls_use_the_documented_methods() {
        let (url, requests) = mock(axum::Json(json!({ "ok": true, "result": { "id": 1 } }))).await;
        let telegram = client(&url);
        let secret = Secret::new("hook-secret");
        let hook = "https://bot.example.com/telegram/webhook";
        for result in [
            telegram.get_me().await,
            telegram.set_webhook(hook, &secret).await,
            telegram.get_webhook_info().await,
            telegram.delete_webhook().await,
        ] {
            assert_eq!(result, Ok(json!({ "id": 1 })));
        }
        let path = |method: &str| format!("/bot{TOKEN}/{method}");
        assert_eq!(
            *requests.lock().unwrap(),
            [
                (path("getMe"), json!({})),
                (
                    path("setWebhook"),
                    json!({
                        "url": hook,
                        "secret_token": "hook-secret",
                        "allowed_updates": ["message"]
                    })
                ),
                (path("getWebhookInfo"), json!({})),
                (path("deleteWebhook"), json!({})),
            ]
        );
    }

    /// AC-008-3
    #[tokio::test]
    async fn the_menu_has_exactly_the_five_commands() {
        let (url, requests) = mock(axum::Json(json!({ "ok": true, "result": true }))).await;
        assert_eq!(client(&url).set_my_commands().await, Ok(json!(true)));
        let command =
            |name: &str, description: &str| json!({ "command": name, "description": description });
        let body = json!({
            "commands": [
                command("start", "Menu lệnh và trạng thái đăng ký"),
                command("help", "Danh sách lệnh hỗ trợ"),
                command("today", "Lịch âm hôm nay"),
                command("register", "Đăng ký nhận tin và gửi tin cho trợ lý AI"),
                command("unregister", "Hủy đăng ký và xóa tin nhắn chờ"),
            ]
        });
        assert_eq!(
            *requests.lock().unwrap(),
            [(format!("/bot{TOKEN}/setMyCommands"), body)]
        );
    }

    /// AC-008-4
    #[tokio::test]
    async fn a_failed_menu_update_explains_without_the_token() {
        let (url, _) = mock((StatusCode::INTERNAL_SERVER_ERROR, "oops")).await;
        let silent = raw_server(None, Duration::from_secs(5)).await;
        for url in [url, format!("http://{silent}"), "http://127.0.0.1:1".into()] {
            let error = client(&url).set_my_commands().await.unwrap_err();
            assert!(!error.is_empty() && !error.contains("secret"), "{error}");
        }
    }

    #[tokio::test]
    async fn administration_errors_explain_without_the_token() {
        let body = json!({ "ok": false, "description": "Unauthorized" });
        let (url, _) = mock((StatusCode::UNAUTHORIZED, axum::Json(body))).await;
        assert_eq!(client(&url).get_me().await, Err("Unauthorized".into()));

        let error = client("http://127.0.0.1:1").get_me().await.unwrap_err();
        assert!(!error.contains("secret"), "{error}");
    }
}
