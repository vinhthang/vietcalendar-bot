//! Mock upstreams and an in-process server for the integration tests.

// Each test binary uses a different part of this module.
#![allow(dead_code)]

use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::time::Duration;

use axum::Router;
use axum::http::{StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use reqwest::Method;
use serde_json::{Value, json};
use sqlx::PgPool;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Semaphore;
use tokio::task::JoinSet;
use vietcalendar_bot::config::{Env, ServeConfig};
use vietcalendar_bot::handlers;
use vietcalendar_bot::service::Service;
use vietcalendar_bot::store::Store;

pub const AUTH: &str = "test-token";
pub const HOOK_SECRET: &str = "hook-secret";
/// The name the mock gives for `getMe`.
pub const BOT_NAME: &str = "vietcalendar_bot";
pub const MODERN: &str = "2026-07-28";
pub const LEGACY: [&str; 3] = ["2025-03-26", "2025-06-18", "2025-11-25"];

async fn serve(app: Router) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await });
    url
}

/// Waits until `check` passes, so tests do not depend on fixed sleeps.
pub async fn eventually(what: &str, mut check: impl AsyncFnMut() -> bool) {
    for _ in 0..200 {
        if check().await {
            return;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("timed out waiting until {what}");
}

#[derive(Clone)]
pub enum Reply {
    Accept,
    Answer(u16, Value),
    /// Accept, but only once the test adds a permit.
    AcceptAfter(Arc<Semaphore>),
    AnswerAfter(Arc<Semaphore>, u16, Value),
}

pub struct MockTelegram {
    pub url: String,
    requests: Mutex<Vec<(String, Value)>>,
    reply: Mutex<Reply>,
    /// `serve` updates the menu on its own schedule, so it has its own answer.
    menu_reply: Mutex<Reply>,
    next_message_id: AtomicI64,
}

impl MockTelegram {
    pub async fn start() -> Arc<Self> {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mock = Arc::new(Self {
            url: format!("http://{}", listener.local_addr().unwrap()),
            requests: Mutex::default(),
            reply: Mutex::new(Reply::Accept),
            menu_reply: Mutex::new(Reply::Accept),
            next_message_id: AtomicI64::new(100),
        });
        let state = mock.clone();
        let app = Router::new().fallback(move |uri: Uri, body: String| {
            let state = state.clone();
            async move { state.answer(uri.path(), &body).await }
        });
        tokio::spawn(async move { axum::serve(listener, app).await });
        mock
    }

    async fn answer(&self, path: &str, body: &str) -> Response {
        let method = path.rsplit('/').next().unwrap().to_owned();
        let body = serde_json::from_str(body).unwrap_or(Value::Null);
        let reply = match method.as_str() {
            "setMyCommands" => self.menu_reply.lock().unwrap().clone(),
            _ => self.reply.lock().unwrap().clone(),
        };
        self.requests.lock().unwrap().push((method, body));
        let answer = match reply {
            Reply::Accept => None,
            Reply::Answer(status, body) => Some((status, body)),
            Reply::AcceptAfter(gate) => {
                gate.acquire().await.unwrap().forget();
                None
            }
            Reply::AnswerAfter(gate, status, body) => {
                gate.acquire().await.unwrap().forget();
                Some((status, body))
            }
        };
        if let Some((status, body)) = answer {
            return (StatusCode::from_u16(status).unwrap(), axum::Json(body)).into_response();
        }
        let message_id = self.next_message_id.fetch_add(1, Ordering::SeqCst);
        let result = json!({ "message_id": message_id, "username": BOT_NAME });
        axum::Json(json!({ "ok": true, "result": result })).into_response()
    }

    pub fn reply_with(&self, reply: Reply) {
        *self.reply.lock().unwrap() = reply;
    }

    pub fn reply_to_menu_with(&self, reply: Reply) {
        *self.menu_reply.lock().unwrap() = reply;
    }

    pub fn count(&self) -> usize {
        self.requests.lock().unwrap().len()
    }

    pub fn count_of(&self, method: &str) -> usize {
        let requests = self.requests.lock().unwrap();
        requests.iter().filter(|(name, _)| name == method).count()
    }

    pub fn requests(&self) -> Vec<(String, Value)> {
        self.requests.lock().unwrap().clone()
    }

    pub fn last_text(&self) -> String {
        let requests = self.requests.lock().unwrap();
        let (_, body) = requests.last().expect("a request was made");
        body["text"].as_str().unwrap().to_owned()
    }
}

pub struct MockCalendar {
    pub url: String,
    answer: Arc<Mutex<(StatusCode, Value, Duration)>>,
}

impl MockCalendar {
    pub async fn start() -> Self {
        let today = calendar_result("2026-12-31", (23, 11, 2026, false), false);
        let answer = Arc::new(Mutex::new((StatusCode::OK, today, Duration::ZERO)));
        let state = answer.clone();
        let handler = move || {
            let (status, body, delay) = state.lock().unwrap().clone();
            async move {
                tokio::time::sleep(delay).await;
                (status, axum::Json(body))
            }
        };
        let url = serve(Router::new().route("/mcp", post(handler))).await;
        Self { url, answer }
    }

    pub fn answer_with(&self, status: u16, body: Value, delay: Duration) {
        *self.answer.lock().unwrap() = (StatusCode::from_u16(status).unwrap(), body, delay);
    }
}

pub fn calendar_result(solar: &str, lunar: (i32, i32, i32, bool), holiday: bool) -> Value {
    let (day, month, year, is_leap) = lunar;
    let payload = json!({
        "solar_date": solar,
        "lunar_date": { "day": day, "month": month, "year": year, "is_leap": is_leap },
        "is_vietnam_holiday": holiday,
        "timezone": "UTC+7 (Indochina Time)"
    });
    json!({
        "jsonrpc": "2.0",
        "id": 1,
        "result": { "content": [{ "type": "text", "text": payload.to_string() }] }
    })
}

/// A TCP proxy that can drop every connection and refuse new ones.
pub struct Proxy {
    pub port: u16,
    target: String,
    lose_commit: Arc<AtomicBool>,
    connections: Mutex<Option<JoinSet<()>>>,
}

impl Proxy {
    pub async fn start(target: String) -> Self {
        let proxy = Self {
            port: 0,
            target,
            lose_commit: Arc::default(),
            connections: Mutex::new(None),
        };
        let port = proxy.listen(0).await;
        Self { port, ..proxy }
    }

    async fn listen(&self, port: u16) -> u16 {
        let listener = TcpListener::bind(("127.0.0.1", port)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let target = self.target.clone();
        let lose_commit = self.lose_commit.clone();
        let mut tasks = JoinSet::new();
        // Aborting this task drops the listener and, with it, every connection.
        tasks.spawn(async move {
            let mut connections = JoinSet::new();
            while let Ok((mut client, _)) = listener.accept().await {
                let target = target.clone();
                let lose_commit = lose_commit.clone();
                connections.spawn(async move {
                    if let Ok(mut server) = TcpStream::connect(target).await {
                        relay(&mut client, &mut server, &lose_commit).await;
                    }
                });
            }
        });
        *self.connections.lock().unwrap() = Some(tasks);
        port
    }

    pub async fn cut(&self) {
        let tasks = self.connections.lock().unwrap().take();
        if let Some(mut tasks) = tasks {
            tasks.shutdown().await;
        }
    }

    pub async fn restore(&self) {
        self.listen(self.port).await;
    }

    /// Lets the next `COMMIT` take effect, then drops that connection instead
    /// of passing on the answer.
    pub fn lose_next_commit(&self) {
        self.lose_commit.store(true, Ordering::SeqCst);
    }
}

/// Copies both ways until either side closes.
async fn relay(client: &mut TcpStream, server: &mut TcpStream, lose_commit: &AtomicBool) {
    let (mut sent, mut answered) = (vec![0; 16 * 1024], vec![0; 16 * 1024]);
    let mut losing = false;
    loop {
        tokio::select! {
            read = client.read(&mut sent) => {
                let Ok(length @ 1..) = read else { return };
                let is_commit = sent[..length].windows(6).any(|part| part == b"COMMIT");
                losing = is_commit && lose_commit.swap(false, Ordering::SeqCst);
                if server.write_all(&sent[..length]).await.is_err() {
                    return;
                }
            }
            read = server.read(&mut answered) => {
                let Ok(length @ 1..) = read else { return };
                if losing || client.write_all(&answered[..length]).await.is_err() {
                    return;
                }
            }
        }
    }
}

pub struct App {
    pub url: String,
    pub pool: PgPool,
    pub telegram: Arc<MockTelegram>,
    pub calendar: MockCalendar,
    pub http: reqwest::Client,
}

impl App {
    /// Starts a live-mode server. `overrides` replace the default environment,
    /// and an empty value unsets one.
    pub async fn start(pool: PgPool, overrides: &[(&str, &str)]) -> Self {
        let telegram = MockTelegram::start().await;
        let calendar = MockCalendar::start().await;
        let defaults = [
            ("DATABASE_URL", "postgres://unused"),
            ("MCP_AUTH_TOKEN", AUTH),
            ("TELEGRAM_BOT_TOKEN", "1:test"),
            ("TELEGRAM_API_URL", telegram.url.as_str()),
            ("TELEGRAM_ALLOWED_CHAT_IDS", "42,-100"),
            ("TELEGRAM_CHAT_ID", "42"),
            ("TELEGRAM_WEBHOOK_SECRET", HOOK_SECRET),
            ("VIETCALENDAR_URL", calendar.url.as_str()),
            ("PUBLIC_HOSTS", "bot.example.com"),
        ];
        let env = Env::from_pairs(defaults.iter().chain(overrides).copied());
        let config = ServeConfig::from_env(&env).unwrap();
        let service = Service::new(&config, Store::new(pool.clone())).unwrap();
        let url = serve(handlers::router(&config, service)).await;
        Self {
            url,
            pool,
            telegram,
            calendar,
            http: reqwest::Client::new(),
        }
    }

    pub async fn rest(&self, method: Method, path: &str, body: Option<Value>) -> (u16, Value) {
        let mut request = self
            .http
            .request(method, format!("{}/api/v1{path}", self.url))
            .bearer_auth(AUTH);
        if let Some(body) = body {
            request = request.json(&body);
        }
        let response = request.send().await.unwrap();
        let status = response.status().as_u16();
        (status, response.json().await.unwrap())
    }

    pub async fn get(&self, path: &str) -> (u16, Value) {
        self.rest(Method::GET, path, None).await
    }

    pub async fn send(&self, body: Value) -> (u16, Value) {
        self.rest(Method::POST, "/messages", Some(body)).await
    }

    pub async fn delivery(&self, key: &str) -> Value {
        let (status, body) = self.get(&format!("/deliveries/{key}")).await;
        assert_eq!(status, 200, "{body}");
        body
    }

    /// Posts a JSON-RPC request the way a client on `version` does.
    pub fn mcp_request(
        &self,
        version: &str,
        method: &str,
        params: Value,
    ) -> reqwest::RequestBuilder {
        mcp_request(
            &self.http,
            &format!("{}/mcp", self.url),
            version,
            method,
            params,
        )
        .bearer_auth(AUTH)
    }

    pub async fn mcp(&self, version: &str, method: &str, params: Value) -> Value {
        let response = self
            .mcp_request(version, method, params)
            .send()
            .await
            .unwrap();
        response.json().await.unwrap()
    }

    pub async fn webhook(&self, update: &Value) -> u16 {
        let response = self
            .http
            .post(format!("{}/telegram/webhook", self.url))
            .header("X-Telegram-Bot-Api-Secret-Token", HOOK_SECRET)
            .json(update)
            .send()
            .await
            .unwrap();
        response.status().as_u16()
    }

    pub async fn count_rows(&self) -> i64 {
        sqlx::query_scalar(
            "SELECT (SELECT count(*) FROM deliveries) + (SELECT count(*) FROM inbox) \
               + (SELECT count(*) FROM processed_updates)",
        )
        .fetch_one(&self.pool)
        .await
        .unwrap()
    }
}

pub fn mcp_body(version: &str, method: &str, mut params: Value) -> Value {
    if version == MODERN {
        params["_meta"] = json!({
            "io.modelcontextprotocol/protocolVersion": version,
            "io.modelcontextprotocol/clientInfo": { "name": "test", "version": "1" },
            "io.modelcontextprotocol/clientCapabilities": {}
        });
    }
    json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params })
}

fn mcp_request(
    http: &reqwest::Client,
    url: &str,
    version: &str,
    method: &str,
    params: Value,
) -> reqwest::RequestBuilder {
    let mut request = http
        .post(url)
        .header("Accept", "application/json, text/event-stream")
        .header("MCP-Protocol-Version", version);
    if version == MODERN {
        request = request.header("Mcp-Method", method);
        if let Some(name) = params["name"].as_str() {
            request = request.header("Mcp-Name", name);
        }
    }
    request.json(&mcp_body(version, method, params))
}

pub fn text_update(update_id: i64, chat_id: i64, text: &str) -> Value {
    json!({
        "update_id": update_id,
        "message": {
            "message_id": update_id + 1000,
            "date": 1_798_700_000 + update_id,
            "chat": { "id": chat_id, "type": "private" },
            "from": {
                "id": 7, "is_bot": false, "first_name": "Lan", "last_name": "Anh",
                "username": "lan_anh"
            },
            "text": text
        }
    })
}

pub fn group_update(update_id: i64, chat_id: i64, text: &str) -> Value {
    let mut update = text_update(update_id, chat_id, text);
    update["message"]["chat"]["type"] = json!("supergroup");
    update
}

/// Test runs share one Redis, so chats that end up there must differ.
pub fn some_chat() -> i64 {
    i64::from(uuid::Uuid::new_v4().as_fields().0) + 1000
}

/// A disposable server.
pub fn redis_url() -> String {
    std::env::var("REDIS_URL").expect("REDIS_URL names a disposable Redis")
}

pub async fn redis() -> redis::aio::MultiplexedConnection {
    let client = redis::Client::open(redis_url()).unwrap();
    client.get_multiplexed_async_connection().await.unwrap()
}
