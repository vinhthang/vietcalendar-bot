//! Runs the built binary as its users do.

mod common;

use std::process::{Output, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use common::{AUTH, LEGACY, MODERN, MockTelegram, Reply, eventually, mcp_body, text_update};
use serde_json::{Value, json};
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use sqlx::{ConnectOptions, PgPool};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::Semaphore;

const KEY: &str = "daily-poem:2026-12-31";

/// The binary with only the given environment. Empty values are passed as is.
fn bot(arguments: &[&str], environment: &[(&str, &str)]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_vietcalendar-bot"));
    command
        .args(arguments)
        .env_clear()
        .envs(environment.iter().copied())
        .stdin(Stdio::null())
        .kill_on_drop(true);
    command
}

async fn run(arguments: &[&str], environment: &[(&str, &str)]) -> Output {
    let output = bot(arguments, environment).output();
    tokio::time::timeout(Duration::from_secs(15), output)
        .await
        .expect("the command finishes within 15 seconds")
        .unwrap()
}

/// Asserts a clean failure and returns what it printed.
async fn failure(arguments: &[&str], environment: &[(&str, &str)]) -> String {
    let output = run(arguments, environment).await;
    let printed = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(output.status.code(), Some(1), "{arguments:?} {printed}");
    assert!(!printed.contains("panicked"), "{printed}");
    printed
}

fn free_port() -> u16 {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.local_addr().unwrap().port()
}

struct Server {
    url: String,
    child: Child,
    http: reqwest::Client,
}

impl Server {
    async fn start(port: u16, database: &str, telegram: &str) -> Self {
        let child = bot(
            &[],
            &[
                ("DATABASE_URL", database),
                ("MCP_AUTH_TOKEN", AUTH),
                ("PORT", &port.to_string()),
                ("TELEGRAM_API_URL", telegram),
                ("TELEGRAM_BOT_TOKEN", "1:test"),
                ("TELEGRAM_ALLOWED_CHAT_IDS", "42"),
                ("TELEGRAM_CHAT_ID", "42"),
                ("TELEGRAM_WEBHOOK_SECRET", common::HOOK_SECRET),
            ],
        )
        .spawn()
        .unwrap();
        let server = Self {
            url: format!("http://127.0.0.1:{port}"),
            child,
            http: reqwest::Client::new(),
        };
        eventually("the server is healthy", async || {
            let health = server.http.get(format!("{}/health", server.url)).send();
            health.await.is_ok_and(|response| response.status() == 200)
        })
        .await;
        server
    }

    async fn get(&self, path: &str) -> Value {
        let request = self.http.get(format!("{}/api/v1{path}", self.url));
        let response = request.bearer_auth(AUTH).send().await.unwrap();
        response.json().await.unwrap()
    }

    fn send(
        &self,
        body: Value,
    ) -> impl Future<Output = reqwest::Result<reqwest::Response>> + 'static {
        self.http
            .post(format!("{}/api/v1/messages", self.url))
            .bearer_auth(AUTH)
            .json(&body)
            .send()
    }

    async fn signal(&self, signal: &str) {
        let pid = self.child.id().expect("the server is running");
        let status = Command::new("sh")
            .args(["-c", &format!("kill -{signal} {pid}")])
            .status()
            .await;
        assert!(status.unwrap().success());
    }
}

/// An MCP client on the standard streams of `vietcalendar-bot mcp`.
struct StdioClient {
    child: Child,
    stdin: ChildStdin,
    stdout: Lines<BufReader<ChildStdout>>,
    version: &'static str,
}

impl StdioClient {
    async fn start(version: &'static str, url: &str, token: &str) -> Self {
        // DATABASE_URL is absent: this process must never need it (INV-5).
        let mut child = bot(&["mcp"], &[("BOT_URL", url), ("MCP_AUTH_TOKEN", token)])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut client = Self {
            stdin: child.stdin.take().unwrap(),
            stdout: BufReader::new(child.stdout.take().unwrap()).lines(),
            child,
            version,
        };
        if version != MODERN {
            let params = json!({
                "protocolVersion": version,
                "capabilities": {},
                "clientInfo": { "name": "test", "version": "1" }
            });
            let reply = client.request("initialize", params).await;
            assert_eq!(reply["result"]["protocolVersion"], version, "{reply}");
            let ready = json!({ "jsonrpc": "2.0", "method": "notifications/initialized" });
            client.write(&ready).await;
        }
        client
    }

    async fn write(&mut self, message: &Value) {
        let line = format!("{message}\n");
        self.stdin.write_all(line.as_bytes()).await.unwrap();
        self.stdin.flush().await.unwrap();
    }

    async fn request(&mut self, method: &str, params: Value) -> Value {
        let body = mcp_body(self.version, method, params);
        self.write(&body).await;
        let line = tokio::time::timeout(Duration::from_secs(10), self.stdout.next_line())
            .await
            .expect("an answer arrives within 10 seconds")
            .unwrap()
            .expect("the process is still running");
        serde_json::from_str(&line).expect("standard output carries only JSON-RPC")
    }

    async fn call(&mut self, tool: &str, arguments: Value) -> (bool, Value) {
        let params = json!({ "name": tool, "arguments": arguments });
        let reply = self.request("tools/call", params).await;
        let result = &reply["result"];
        let failed = result["isError"]
            .as_bool()
            .unwrap_or_else(|| panic!("{reply}"));
        (failed, result["structuredContent"].clone())
    }
}

/// AC-001-2, AC-002-2, AC-006-2
#[tokio::test]
async fn serve_names_the_missing_setting() {
    let auth = ("MCP_AUTH_TOKEN", AUTH);
    let database = (
        "DATABASE_URL",
        "postgres://u:hidden-password@127.0.0.1:1/bot",
    );
    for (environment, expected) in [
        (vec![database], "MCP_AUTH_TOKEN"),
        (vec![database, ("MCP_AUTH_TOKEN", "")], "MCP_AUTH_TOKEN"),
        (vec![auth], "DATABASE_URL"),
        (vec![auth, ("DATABASE_URL", "")], "DATABASE_URL"),
        (
            vec![auth, ("DATABASE_URL", "hidden-password")],
            "DATABASE_URL",
        ),
        (
            vec![auth, database, ("DRY_RUN", "false")],
            "docs/botfather_setup.md",
        ),
        (
            vec![
                auth,
                database,
                ("DRY_RUN", "false"),
                ("TELEGRAM_BOT_TOKEN", ""),
            ],
            "TELEGRAM_BOT_TOKEN",
        ),
        (
            vec![auth, database, ("REDIS_URL", "http://hidden-password")],
            "REDIS_URL",
        ),
    ] {
        for arguments in [&[][..], &["serve"][..]] {
            let printed = failure(arguments, &environment).await;
            assert!(printed.contains(expected), "{expected}: {printed}");
            assert!(!printed.contains("hidden-password"), "{printed}");
        }
    }
}

/// AC-006-2: waits the full 10 seconds, since the database may be starting.
#[tokio::test]
async fn serve_gives_up_on_an_unreachable_database() {
    let environment = [
        ("MCP_AUTH_TOKEN", AUTH),
        (
            "DATABASE_URL",
            "postgres://u:hidden-password@127.0.0.1:1/bot",
        ),
    ];
    let started = Instant::now();
    let printed = failure(&["serve"], &environment).await;
    assert!(started.elapsed() >= Duration::from_secs(9));
    assert!(printed.contains("DATABASE_URL"), "{printed}");
    assert!(printed.contains("refused"), "the cause is shown: {printed}");
    assert!(!printed.contains("hidden-password"), "{printed}");
}

/// AC-002-2
#[tokio::test]
async fn telegram_commands_need_a_token() {
    let hook = "https://bot.example.com/telegram/webhook";
    for arguments in [
        &["check"][..],
        &["webhook", "set", hook][..],
        &["webhook", "info"][..],
        &["webhook", "delete"][..],
    ] {
        for environment in [&[][..], &[("TELEGRAM_BOT_TOKEN", "")][..]] {
            let printed = failure(arguments, environment).await;
            assert!(printed.contains("TELEGRAM_BOT_TOKEN"), "{printed}");
            assert!(printed.contains("docs/botfather_setup.md"), "{printed}");
        }
    }
}

/// AC-002-3
#[tokio::test]
async fn telegram_commands_ignore_dry_run() {
    let telegram = MockTelegram::start().await;
    let environment = [
        ("DRY_RUN", "true"),
        ("TELEGRAM_API_URL", telegram.url.as_str()),
        ("TELEGRAM_BOT_TOKEN", "1:hidden-token"),
        ("TELEGRAM_WEBHOOK_SECRET", "hidden_secret-1"),
    ];
    let hook = "https://bot.example.com/telegram/webhook";
    let set_body = json!({
        "url": hook,
        "secret_token": "hidden_secret-1",
        "allowed_updates": ["message"]
    });
    for (arguments, method, body) in [
        (&["check"][..], "getMe", json!({})),
        (&["webhook", "info"][..], "getWebhookInfo", json!({})),
        (&["webhook", "delete"][..], "deleteWebhook", json!({})),
    ] {
        let before = telegram.count();
        let output = run(arguments, &environment).await;
        let printed = String::from_utf8(output.stdout).unwrap();
        assert!(output.status.success(), "{arguments:?} {:?}", output.stderr);
        assert!(
            printed.contains("message_id"),
            "prints the result: {printed}"
        );
        assert!(!printed.contains("hidden"), "{printed}");
        assert_eq!(telegram.count(), before + 1);
        assert_eq!(
            telegram.requests().pop().unwrap(),
            (method.to_owned(), body)
        );
    }

    // AC-008-3: `webhook set` also updates the menu.
    let before = telegram.count();
    let output = run(&["webhook", "set", hook], &environment).await;
    let printed = String::from_utf8(output.stdout).unwrap();
    assert!(output.status.success(), "{:?}", output.stderr);
    assert!(printed.contains("message_id") && !printed.contains("hidden"));
    let requests = telegram.requests().split_off(before);
    assert_eq!(requests.len(), 2, "{requests:?}");
    assert_eq!(requests[0], ("setWebhook".to_owned(), set_body));
    assert_menu(&requests[1]);

    let unauthorized = json!({ "ok": false, "description": "Unauthorized" });
    telegram.reply_with(Reply::Answer(401, unauthorized));
    let printed = failure(&["check"], &environment).await;
    assert!(printed.contains("Unauthorized"), "{printed}");
    assert!(!printed.contains("hidden"), "{printed}");
}

/// The complete request, as the menu must look in Telegram.
fn assert_menu((method, body): &(String, Value)) {
    assert_eq!(method, "setMyCommands");
    let commands = body["commands"].as_array().unwrap();
    let names: Vec<_> = commands.iter().map(|command| &command["command"]).collect();
    assert_eq!(names, ["start", "help", "today", "register", "unregister"]);
    for command in commands {
        assert!(!command["description"].as_str().unwrap().is_empty());
    }
}

/// AC-008-4
#[tokio::test]
async fn webhook_set_survives_a_failed_menu_update() {
    let telegram = MockTelegram::start().await;
    let environment = [
        ("TELEGRAM_API_URL", telegram.url.as_str()),
        ("TELEGRAM_BOT_TOKEN", "1:hidden-token"),
        ("TELEGRAM_WEBHOOK_SECRET", "ok"),
    ];
    let arguments = ["webhook", "set", "https://bot.example.com/telegram/webhook"];
    // The second waits the full 10 seconds.
    for reply in [
        Reply::Answer(500, json!({ "ok": false })),
        Reply::AcceptAfter(Arc::new(Semaphore::new(0))),
    ] {
        telegram.reply_to_menu_with(reply);
        let output = run(&arguments, &environment).await;
        assert!(output.status.success());
        assert!(String::from_utf8_lossy(&output.stdout).contains("message_id"));
        let warnings = String::from_utf8_lossy(&output.stderr);
        assert_eq!(warnings.matches("WARN").count(), 1, "{warnings}");
        assert!(warnings.contains("menu"), "{warnings}");
        assert!(!warnings.contains("hidden"), "{warnings}");
    }

    let before = telegram.count_of("setMyCommands");
    telegram.reply_with(Reply::Answer(500, json!({ "ok": false })));
    failure(&arguments, &environment).await;
    assert_eq!(telegram.count_of("setMyCommands"), before);
}

/// AC-008-3, AC-008-4, INV-4
#[sqlx::test]
async fn serve_updates_the_menu_without_waiting_for_it(
    _: PgPoolOptions,
    options: PgConnectOptions,
) {
    let database = options.to_url_lossy().to_string();
    let accept = Reply::Accept;
    let fail = Reply::Answer(500, json!({ "ok": false }));
    let silent = Reply::AcceptAfter(Arc::new(Semaphore::new(0)));
    for (reply, dry_run, requests, warnings) in [
        (accept.clone(), "false", 1, 0),
        (fail, "false", 1, 1),
        (silent, "false", 1, 0),
        (accept, "true", 0, 0),
    ] {
        let telegram = MockTelegram::start().await;
        telegram.reply_to_menu_with(reply);
        let port = free_port().to_string();
        let mut child = bot(
            &["serve"],
            &[
                ("DATABASE_URL", &database),
                ("MCP_AUTH_TOKEN", AUTH),
                ("PORT", &port),
                ("DRY_RUN", dry_run),
                ("TELEGRAM_API_URL", &telegram.url),
                ("TELEGRAM_BOT_TOKEN", "1:hidden-token"),
            ],
        )
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
        let mut log = child.stderr.take().unwrap();
        eventually("the server is healthy", async || {
            let health = reqwest::get(format!("http://127.0.0.1:{port}/health")).await;
            health.is_ok_and(|response| response.status() == 200)
        })
        .await;
        eventually("the menu is updated", async || telegram.count() == requests).await;
        // Time for a second request, or for the warning.
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(telegram.count(), requests);
        telegram.requests().iter().for_each(assert_menu);

        let pid = child.id().unwrap().to_string();
        let kill = Command::new("sh")
            .args(["-c", &format!("kill {pid}")])
            .status();
        assert!(kill.await.unwrap().success());
        let ended = tokio::time::timeout(Duration::from_secs(3), child.wait()).await;
        assert!(ended.expect("exits without waiting").unwrap().success());
        let mut printed = String::new();
        log.read_to_string(&mut printed).await.unwrap();
        assert_eq!(printed.matches("WARN").count(), warnings, "{printed}");
        assert_eq!(printed.contains("menu"), warnings == 1, "{printed}");
        assert!(!printed.contains("hidden"), "{printed}");
    }
}

/// AC-002-4
#[tokio::test]
async fn webhook_set_checks_its_input_first() {
    let telegram = MockTelegram::start().await;
    let https = "https://bot.example.com/telegram/webhook";
    let long = "a".repeat(257);
    for (url, secret, expected) in [
        (
            "http://bot.example.com/telegram/webhook",
            Some("ok"),
            "webhook URL",
        ),
        (https, None, "TELEGRAM_WEBHOOK_SECRET"),
        (https, Some(""), "TELEGRAM_WEBHOOK_SECRET"),
        (https, Some(long.as_str()), "TELEGRAM_WEBHOOK_SECRET"),
        (https, Some("two words"), "TELEGRAM_WEBHOOK_SECRET"),
    ] {
        let mut environment = vec![
            ("TELEGRAM_API_URL", telegram.url.as_str()),
            ("TELEGRAM_BOT_TOKEN", "1:test"),
        ];
        environment.extend(secret.map(|secret| ("TELEGRAM_WEBHOOK_SECRET", secret)));
        let printed = failure(&["webhook", "set", url], &environment).await;
        assert!(printed.contains(expected), "{printed}");
    }
    assert_eq!(telegram.count(), 0);
}

/// AC-001-1, AC-006-1
#[sqlx::test(migrations = false)]
async fn stdio_returns_the_same_bodies_as_rest(_: PgPoolOptions, options: PgConnectOptions) {
    let telegram = MockTelegram::start().await;
    let database = options.to_url_lossy().to_string();
    let server = Server::start(free_port(), &database, &telegram.url).await;
    let updates = [
        (1, 42, "hello"),
        (2, 42, "again"),
        (3, 5, "/register"),
        (4, 6, "/register"),
    ];
    for (update_id, chat_id, text) in updates {
        let hook = server
            .http
            .post(format!("{}/telegram/webhook", server.url))
            .header("X-Telegram-Bot-Api-Secret-Token", common::HOOK_SECRET)
            .json(&text_update(update_id, chat_id, text));
        assert_eq!(hook.send().await.unwrap().status(), 200);
    }
    let odd_key = "a/b c?d=%2F#ệ";
    let sent = server.send(json!({ "text": "x", "idempotency_key": odd_key }));
    assert_eq!(sent.await.unwrap().status(), 200);

    for version in LEGACY.into_iter().chain([MODERN]) {
        let mut client = StdioClient::start(version, &server.url, AUTH).await;
        let reply = client.request("tools/list", json!({})).await;
        assert_eq!(
            reply["result"]["tools"].as_array().unwrap().len(),
            6,
            "{reply}"
        );

        let status = client.call("get_bot_status", json!({})).await;
        assert_eq!(status, (false, server.get("/status").await));
        let inbox = client
            .call("list_inbox", json!({ "include_acked": true, "limit": 1 }))
            .await;
        assert_eq!(
            inbox,
            (false, server.get("/inbox?include_acked=true&limit=1").await)
        );
        assert_eq!(inbox.1["items"].as_array().unwrap().len(), 1);
        let ack = client.call("ack_inbox", json!({ "update_id": 1 })).await;
        assert_eq!(
            ack,
            (false, json!({ "update_id": 1, "acknowledged": true }))
        );

        let filter = json!({ "limit": 1, "after_chat_id": 5 });
        let users = client.call("list_users", filter).await;
        assert_eq!(
            users,
            (false, server.get("/users?limit=1&after_chat_id=5").await)
        );
        assert_eq!(users.1["users"][0]["chat_id"], 6);

        let (failed, delivery) = client
            .call(
                "get_delivery_status",
                json!({ "idempotency_key": odd_key, "chat_id": 42 }),
            )
            .await;
        assert_eq!((failed, &delivery["status"]), (false, &json!("delivered")));
        let repeated = json!({ "text": "y", "idempotency_key": odd_key });
        let rest: Value = server
            .send(repeated.clone())
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(client.call("send_message", repeated).await, (false, rest));

        for (arguments, code) in [
            (json!({ "text": "x", "chat_id": 999 }), "chat_not_allowed"),
            (json!({ "text": "x", "typo": 1 }), "invalid_request"),
        ] {
            let rest: Value = server
                .send(arguments.clone())
                .await
                .unwrap()
                .json()
                .await
                .unwrap();
            assert_eq!(rest["error"], code);
            assert_eq!(client.call("send_message", arguments).await, (true, rest));
        }
    }
    // Two answers to `/register`, and one message.
    assert_eq!(telegram.count_of("sendMessage"), 3);
}

/// AC-001-1
#[sqlx::test(migrations = false)]
async fn stdio_rejects_a_key_like_rest(_: PgPoolOptions, options: PgConnectOptions) {
    let database = options.to_url_lossy().to_string();
    let server = Server::start(free_port(), &database, "http://127.0.0.1:1").await;
    let mut client = StdioClient::start(MODERN, &server.url, AUTH).await;
    let too_long = "k".repeat(201);
    let rest = server.get(&format!("/deliveries/{too_long}")).await;
    assert_eq!(rest["error"], "invalid_request");
    // A URL path cannot carry the first three.
    for key in ["", ".", "..", &too_long] {
        let arguments = json!({ "idempotency_key": key });
        let answer = client.call("get_delivery_status", arguments).await;
        assert_eq!(answer, (true, rest.clone()), "{key}");
    }
}

/// AC-001-4, INV-5
#[sqlx::test(migrations = false)]
async fn stdio_survives_a_missing_service_and_a_wrong_token(
    _: PgPoolOptions,
    options: PgConnectOptions,
) {
    let port = free_port();
    let url = format!("http://127.0.0.1:{port}");
    let mut client = StdioClient::start(MODERN, &url, AUTH).await;
    for tool in ["get_bot_status", "list_users"] {
        let (failed, error) = client.call(tool, json!({})).await;
        assert_eq!(
            (failed, &error["error"]),
            (true, &json!("service_unavailable"))
        );
    }

    let database = options.to_url_lossy().to_string();
    let server = Server::start(port, &database, "http://127.0.0.1:1").await;
    let (failed, status) = client.call("get_bot_status", json!({})).await;
    assert_eq!((failed, &status["mode"]), (false, &json!("live")));

    let mut stranger = StdioClient::start(MODERN, &server.url, "wrong").await;
    for _ in 0..2 {
        let answer = stranger.call("get_bot_status", json!({})).await;
        assert_eq!(answer, (true, json!({ "error": "unauthorized" })));
    }
    assert!(stranger.child.try_wait().unwrap().is_none());

    // The process ends with its client.
    drop(client.stdin);
    let ended = tokio::time::timeout(Duration::from_secs(5), client.child.wait()).await;
    assert!(
        ended
            .expect("ends when standard input closes")
            .unwrap()
            .success()
    );
}

/// AC-003-4, AC-006-1, INV-2, INV-5
#[sqlx::test(migrations = false)]
async fn a_killed_server_leaves_an_unknown_send(_: PgPoolOptions, options: PgConnectOptions) {
    let telegram = MockTelegram::start().await;
    let database = options.to_url_lossy().to_string();
    let mut server = Server::start(free_port(), &database, &telegram.url).await;
    let earlier = json!({ "text": "x", "idempotency_key": "earlier" });
    assert_eq!(server.send(earlier).await.unwrap().status(), 200);

    telegram.reply_with(Reply::AcceptAfter(Arc::new(Semaphore::new(0))));
    let request = json!({ "text": "x", "idempotency_key": KEY });
    let sending = tokio::spawn(server.send(request.clone()));
    eventually("Telegram has the request", async || {
        telegram.count_of("sendMessage") == 2
    })
    .await;
    server.signal("KILL").await;
    server.child.wait().await.unwrap();
    assert!(sending.await.unwrap().is_err());

    telegram.reply_with(Reply::Accept);
    let server = Server::start(free_port(), &database, &telegram.url).await;
    assert_eq!(
        server.get("/deliveries/earlier").await["status"],
        "delivered"
    );
    let path = format!("/deliveries/{KEY}");
    assert_eq!(server.get(&path).await, json!({ "status": "sending" }));

    let pool = PgPool::connect_with(options).await.unwrap();
    sqlx::query("UPDATE deliveries SET claimed_at = claimed_at - interval '61 seconds'")
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(server.get(&path).await, json!({ "status": "unknown" }));
    assert_eq!(server.send(request.clone()).await.unwrap().status(), 409);
    assert_eq!(telegram.count_of("sendMessage"), 2);
    let mut forced = request;
    forced["force"] = json!(true);
    assert_eq!(server.send(forced).await.unwrap().status(), 200);
    assert_eq!(telegram.count_of("sendMessage"), 3);
}

#[sqlx::test(migrations = false)]
async fn sigterm_finishes_the_send_in_progress(_: PgPoolOptions, options: PgConnectOptions) {
    let telegram = MockTelegram::start().await;
    let database = options.to_url_lossy().to_string();
    let mut server = Server::start(free_port(), &database, &telegram.url).await;
    let gate = Arc::new(Semaphore::new(0));
    telegram.reply_with(Reply::AcceptAfter(gate.clone()));
    let sending = tokio::spawn(server.send(json!({ "text": "x", "idempotency_key": KEY })));
    eventually("Telegram has the request", async || {
        telegram.count_of("sendMessage") == 1
    })
    .await;

    server.signal("TERM").await;
    eventually("new connections are refused", async || {
        let health = reqwest::get(format!("{}/health", server.url)).await;
        health.is_err_and(|error| error.is_connect())
    })
    .await;
    assert!(server.child.try_wait().unwrap().is_none());
    gate.add_permits(1);
    assert_eq!(sending.await.unwrap().unwrap().status(), 200);
    let ended = tokio::time::timeout(Duration::from_secs(5), server.child.wait()).await;
    assert!(
        ended
            .expect("exits after the last request")
            .unwrap()
            .success()
    );
}

/// AC-003-4: the send outlives its caller, also during shutdown.
#[sqlx::test(migrations = false)]
async fn sigterm_waits_for_a_send_whose_caller_left(_: PgPoolOptions, options: PgConnectOptions) {
    let telegram = MockTelegram::start().await;
    let database = options.to_url_lossy().to_string();
    let mut server = Server::start(free_port(), &database, &telegram.url).await;
    let gate = Arc::new(Semaphore::new(0));
    telegram.reply_with(Reply::AcceptAfter(gate.clone()));
    let sending = tokio::spawn(server.send(json!({ "text": "x", "idempotency_key": KEY })));
    eventually("Telegram has the request", async || {
        telegram.count_of("sendMessage") == 1
    })
    .await;
    sending.abort();
    // Long enough for the server to notice, or the open connection keeps it running.
    tokio::time::sleep(Duration::from_millis(300)).await;

    server.signal("TERM").await;
    let early = tokio::time::timeout(Duration::from_millis(500), server.child.wait()).await;
    assert!(early.is_err(), "exited before the send finished: {early:?}");
    gate.add_permits(1);
    let ended = tokio::time::timeout(Duration::from_secs(5), server.child.wait()).await;
    assert!(ended.expect("exits after the send").unwrap().success());

    let server = Server::start(free_port(), &database, &telegram.url).await;
    let delivery = server.get(&format!("/deliveries/{KEY}")).await;
    assert_eq!(delivery["status"], "delivered");
}

/// AC-012-2: `serve` starts with a Redis that is down, and with one that never
/// answers, and says so without the password.
#[sqlx::test]
async fn serve_runs_and_warns_without_redis(_: PgPoolOptions, options: PgConnectOptions) {
    let database = options.to_url_lossy().to_string();
    let silent = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let silent_port = silent.local_addr().unwrap().port();
    for (update_id, redis_port) in [(1, 1), (2, silent_port)] {
        let port = free_port().to_string();
        let redis = format!("redis://:hidden-password@127.0.0.1:{redis_port}");
        let environment = [
            ("DATABASE_URL", database.as_str()),
            ("MCP_AUTH_TOKEN", AUTH),
            ("PORT", &port),
            ("REDIS_URL", &redis),
            ("TELEGRAM_WEBHOOK_SECRET", common::HOOK_SECRET),
        ];
        let mut child = bot(&["serve"], &environment)
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut log = child.stderr.take().unwrap();
        let url = format!("http://127.0.0.1:{port}");
        eventually("the server is healthy", async || {
            let health = reqwest::get(format!("{url}/health")).await;
            health.is_ok_and(|response| response.status() == 200)
        })
        .await;
        let hook = reqwest::Client::new()
            .post(format!("{url}/telegram/webhook"))
            .header("X-Telegram-Bot-Api-Secret-Token", common::HOOK_SECRET)
            .json(&text_update(update_id, 5, "/register"));
        assert_eq!(hook.send().await.unwrap().status(), 200);
        child.kill().await.unwrap();
        let mut printed = String::new();
        log.read_to_string(&mut printed).await.unwrap();
        let warned = |line: &str| line.contains("WARN") && line.contains("Redis");
        assert!(printed.lines().any(warned), "{printed}");
        assert!(!printed.contains("hidden"), "{printed}");
    }
}

// ---- REQ-011: migrations ----

async fn printed(arguments: &[&str], database: &str) -> Value {
    let output = run(arguments, &[("DATABASE_URL", database)]).await;
    let errors = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{arguments:?} {errors}");
    serde_json::from_slice(&output.stdout).expect("standard output carries only the result")
}

/// The version, whether it is applied, and whether the program knows it.
async fn migration_status(database: &str) -> Vec<(i64, bool, bool)> {
    let status = printed(&["migrate", "status"], database).await;
    let entries = status.as_array().unwrap();
    for entry in entries {
        assert!(!entry["description"].as_str().unwrap().is_empty());
        let applied = entry["applied"].as_bool().unwrap();
        assert_eq!(entry["installed_on"].is_string(), applied, "{entry}");
    }
    entries
        .iter()
        .map(|entry| {
            (
                entry["version"].as_i64().unwrap(),
                entry["applied"].as_bool().unwrap(),
                entry.get("known").is_none(),
            )
        })
        .collect()
}

/// AC-011-1
#[sqlx::test(migrations = false)]
async fn migrations_are_listed_applied_once_and_undone(
    _: PgPoolOptions,
    options: PgConnectOptions,
) {
    let database = options.to_url_lossy().to_string();
    let pool = PgPool::connect_with(options).await.unwrap();
    let pending = vec![(1, false, true), (2, false, true)];
    let applied = vec![(1, true, true), (2, true, true)];
    let tables = async || -> i64 {
        sqlx::query_scalar("SELECT count(*) FROM pg_tables WHERE schemaname = 'public'")
            .fetch_one(&pool)
            .await
            .unwrap()
    };
    assert_eq!(migration_status(&database).await, pending);
    assert_eq!(tables().await, 0, "the status changes nothing");

    // Two processes that start together do not get in each other's way.
    let telegram = MockTelegram::start().await;
    let (first, second) = tokio::join!(
        Server::start(free_port(), &database, &telegram.url),
        Server::start(free_port(), &database, &telegram.url),
    );
    assert_eq!(migration_status(&database).await, applied);
    let sent = first.send(json!({ "text": "x", "idempotency_key": KEY }));
    assert_eq!(sent.await.unwrap().status(), 200);
    let hook = second
        .http
        .post(format!("{}/telegram/webhook", second.url))
        .header("X-Telegram-Bot-Api-Secret-Token", common::HOOK_SECRET)
        .json(&text_update(1, 42, "hello"));
    assert_eq!(hook.send().await.unwrap().status(), 200);
    drop((first, second));

    let undone = printed(&["migrate", "undo", "1"], &database).await;
    assert_eq!(undone, json!({ "undone": [2] }));
    let undone = printed(&["migrate", "undo", "1"], &database).await;
    assert_eq!(undone, json!({ "undone": [] }));
    let now = migration_status(&database).await;
    assert_eq!(now, [(1, true, true), (2, false, true)]);

    let server = Server::start(free_port(), &database, &telegram.url).await;
    assert_eq!(migration_status(&database).await, applied);
    let delivery = server.get(&format!("/deliveries/{KEY}")).await;
    assert_eq!(delivery["status"], "delivered");
    assert_eq!(server.get("/inbox").await["total_buffered"], 1);
    let updates: i64 = sqlx::query_scalar("SELECT count(*) FROM processed_updates")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(updates, 1);
}

/// AC-011-2
#[sqlx::test]
async fn a_database_that_does_not_fit_is_left_alone(_: PgPoolOptions, options: PgConnectOptions) {
    let database = options.to_url_lossy().to_string();
    let pool = PgPool::connect_with(options).await.unwrap();
    let serve = [
        ("DATABASE_URL", database.as_str()),
        ("MCP_AUTH_TOKEN", AUTH),
        ("PORT", "0"),
    ];
    let records = async || -> Vec<(i64, Vec<u8>)> {
        sqlx::query_as("SELECT version, checksum FROM _sqlx_migrations ORDER BY version")
            .fetch_all(&pool)
            .await
            .unwrap()
    };
    let refused = async |arguments: &[&str], mentions: &str| {
        let before = records().await;
        let printed = failure(arguments, &serve).await;
        assert!(printed.contains(mentions), "{mentions}: {printed}");
        assert_eq!(records().await, before, "{arguments:?}");
        let users: bool = sqlx::query_scalar("SELECT to_regclass('bot_users') IS NOT NULL")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert!(users, "{arguments:?}");
    };
    for version in ["0", "7"] {
        let expected = format!("migration {version} does not exist");
        refused(&["migrate", "undo", version], &expected).await;
    }

    sqlx::query(
        "INSERT INTO _sqlx_migrations VALUES (9, 'from a newer version', now(), true, '\\x00', 1)",
    )
    .execute(&pool)
    .await
    .unwrap();
    refused(&["serve"], "migration 9").await;
    refused(&["migrate", "undo", "1"], "migration 9").await;
    let status = migration_status(&database).await;
    assert_eq!(status, [(1, true, true), (2, true, true), (9, true, false)]);

    for edited in [2, 1] {
        sqlx::query("DELETE FROM _sqlx_migrations WHERE version = 9")
            .execute(&pool)
            .await
            .unwrap();
        let original: Vec<u8> =
            sqlx::query_scalar("SELECT checksum FROM _sqlx_migrations WHERE version = $1")
                .bind(edited)
                .fetch_one(&pool)
                .await
                .unwrap();
        let record = "UPDATE _sqlx_migrations SET checksum = $1 WHERE version = $2";
        for (checksum, broken) in [(vec![0], true), (original, false)] {
            sqlx::query(record)
                .bind(checksum)
                .bind(edited)
                .execute(&pool)
                .await
                .unwrap();
            if broken {
                let expected = format!("migration {edited}");
                refused(&["serve"], &expected).await;
                refused(&["migrate", "undo", "1"], &expected).await;
            }
        }
    }
}

/// AC-011-2: waits the full 10 seconds, as `serve` does.
#[tokio::test]
async fn migration_commands_name_the_missing_database() {
    let unreachable = "postgres://u:hidden-password@127.0.0.1:1/bot";
    let cases = [
        vec![],
        vec![("DATABASE_URL", "")],
        vec![("DATABASE_URL", "hidden-password")],
        vec![("DATABASE_URL", unreachable)],
    ];
    let mut commands = tokio::task::JoinSet::new();
    for environment in cases {
        for arguments in [&["migrate", "status"][..], &["migrate", "undo", "1"][..]] {
            let environment = environment.clone();
            commands.spawn(async move { failure(arguments, &environment).await });
        }
    }
    let printed = commands.join_all().await;
    assert_eq!(printed.len(), 8);
    for printed in printed {
        assert!(printed.contains("DATABASE_URL"), "{printed}");
        assert!(!printed.contains("hidden-password"), "{printed}");
    }
}
