//! Runs the real router against mock upstreams and a disposable PostgreSQL.

mod common;

use std::sync::Arc;
use std::time::{Duration, Instant};

use common::{
    App, BOT_NAME, HOOK_SECRET, LEGACY, MODERN, Proxy, Reply, calendar_result, eventually,
    text_update,
};
use reqwest::Method;
use serde_json::{Value, json};
use sqlx::PgPool;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use tokio::sync::Semaphore;
use vietcalendar_bot::store::Store;

const KEY: &str = "daily-poem:2026-12-31";

const DRY_RUN: (&str, &str) = ("DRY_RUN", "true");

async fn age_claims(pool: &PgPool) {
    sqlx::query("UPDATE deliveries SET claimed_at = claimed_at - interval '61 seconds'")
        .execute(pool)
        .await
        .unwrap();
}

// ---- REQ-001: MCP and REST ----

/// AC-001-1
#[sqlx::test]
async fn mcp_and_rest_return_the_same_bodies(pool: PgPool) {
    let app = App::start(pool, &[DRY_RUN]).await;
    assert_eq!(app.webhook(&text_update(1, 42, "hello")).await, 200);
    app.send(json!({ "text": "x", "idempotency_key": KEY }))
        .await;

    let get = |path: &str| (Method::GET, path.to_owned(), None);
    let post = |path: &str, body: &Value| (Method::POST, path.to_owned(), Some(body.clone()));
    let message = json!({ "text": "a < b", "title": "T", "message_thread_id": 3 });
    let empty = json!({ "text": "" });
    let foreign = json!({ "text": "x", "chat_id": 999 });
    let misspelled = json!({ "text": "x", "idempotencyKey": "k" });
    let repeated = json!({ "text": "x", "idempotency_key": KEY });
    let cases = [
        ("get_bot_status", json!({}), get("/status"), 200),
        (
            "send_message",
            message.clone(),
            post("/messages", &message),
            200,
        ),
        (
            "send_message",
            repeated.clone(),
            post("/messages", &repeated),
            200,
        ),
        (
            "send_message",
            empty.clone(),
            post("/messages", &empty),
            400,
        ),
        (
            "send_message",
            misspelled.clone(),
            post("/messages", &misspelled),
            400,
        ),
        (
            "send_message",
            foreign.clone(),
            post("/messages", &foreign),
            403,
        ),
        (
            "get_delivery_status",
            json!({ "idempotency_key": KEY }),
            get(&format!("/deliveries/{KEY}")),
            200,
        ),
        (
            "get_delivery_status",
            json!({ "idempotency_key": "a/b c", "chat_id": -100 }),
            get("/deliveries/a%2Fb%20c?chat_id=-100"),
            200,
        ),
        (
            "list_inbox",
            json!({ "include_acked": true, "limit": 10 }),
            get("/inbox?include_acked=true&limit=10"),
            200,
        ),
        (
            "list_inbox",
            json!({ "limit": 0 }),
            get("/inbox?limit=0"),
            400,
        ),
        (
            "ack_inbox",
            json!({ "update_id": 1 }),
            post("/inbox/1/ack", &Value::Null),
            200,
        ),
        (
            "ack_inbox",
            json!({ "update_id": 5 }),
            post("/inbox/5/ack", &Value::Null),
            404,
        ),
    ];
    for version in LEGACY.into_iter().chain([MODERN]) {
        for (tool, arguments, (method, path, body), status) in cases.clone() {
            let rest = app.rest(method, &path, body).await;
            assert_eq!(rest.0, status, "{tool} {arguments}: {}", rest.1);
            let params = json!({ "name": tool, "arguments": arguments });
            let reply = app.mcp(version, "tools/call", params).await;
            let result = &reply["result"];
            assert_eq!(result["isError"], json!(status >= 400), "{version} {reply}");
            assert_eq!(result["structuredContent"], rest.1, "{version} {tool}");
            let text = result["content"][0]["text"].as_str().unwrap();
            assert_eq!(serde_json::from_str::<Value>(text).unwrap(), rest.1);
        }
    }
}

/// AC-001-1
#[sqlx::test]
async fn both_protocol_eras_list_exactly_five_tools(pool: PgPool) {
    let app = App::start(pool, &[]).await;
    for version in LEGACY {
        let params = json!({
            "protocolVersion": version,
            "capabilities": {},
            "clientInfo": { "name": "test", "version": "1" }
        });
        let reply = app.mcp(version, "initialize", params).await;
        assert_eq!(reply["result"]["protocolVersion"], version, "{reply}");
        assert_eq!(reply["result"]["serverInfo"]["name"], "vietcalendar-bot");
        assert!(reply["result"]["capabilities"]["tools"].is_object());
    }
    let discovered = app.mcp(MODERN, "server/discover", json!({})).await;
    let supported = discovered["result"]["supportedVersions"]
        .as_array()
        .unwrap();
    for version in LEGACY.into_iter().chain([MODERN]) {
        assert!(supported.contains(&json!(version)), "{discovered}");

        let reply = app.mcp(version, "tools/list", json!({})).await;
        let tools = reply["result"]["tools"].as_array().unwrap();
        let mut names: Vec<_> = tools
            .iter()
            .map(|tool| tool["name"].as_str().unwrap())
            .collect();
        names.sort_unstable();
        assert_eq!(
            names,
            [
                "ack_inbox",
                "get_bot_status",
                "get_delivery_status",
                "list_inbox",
                "send_message"
            ]
        );
        for tool in tools {
            assert_eq!(tool["inputSchema"]["type"], "object", "{tool}");
            assert!(tool["description"].as_str().unwrap().len() > 20, "{tool}");
        }
    }
    let send = &app.mcp(MODERN, "tools/list", json!({})).await["result"]["tools"][1];
    assert_eq!(send["name"], "send_message");
    assert_eq!(send["inputSchema"]["required"], json!(["text"]));
}

#[sqlx::test]
async fn an_unknown_tool_is_a_protocol_error(pool: PgPool) {
    let app = App::start(pool, &[]).await;
    let params = json!({ "name": "post_poem", "arguments": {} });
    let reply = app.mcp(MODERN, "tools/call", params).await;
    assert_eq!(reply["error"]["code"], -32602, "{reply}");
    assert!(reply.get("result").is_none());
}

/// AC-001-1
#[sqlx::test]
async fn openapi_describes_every_route(pool: PgPool) {
    let app = App::start(pool, &[]).await;
    let url = format!("{}/api-docs/openapi.json", app.url);
    let document: Value = app
        .http
        .get(url)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(document["openapi"], "3.1.0");
    // Without the declared scheme, Swagger UI cannot send the token.
    let scheme = &document["components"]["securitySchemes"]["bearer"];
    assert_eq!(scheme, &json!({ "type": "http", "scheme": "bearer" }));

    let mut documented = Vec::new();
    for (path, operations) in document["paths"].as_object().unwrap() {
        for (method, operation) in operations.as_object().unwrap() {
            documented.push(format!("{method} {path}"));
            assert!(operation["security"].is_array(), "{method} {path}");
            // An unregistered route would answer 404 or 405.
            let path = path.replace("{key}", "k").replace("{update_id}", "1");
            let method = Method::from_bytes(method.to_uppercase().as_bytes()).unwrap();
            let request = app.http.request(method, format!("{}{path}", app.url));
            assert_eq!(request.send().await.unwrap().status(), 401, "{path}");
        }
    }
    documented.sort_unstable();
    assert_eq!(
        documented,
        [
            "get /api/v1/deliveries/{key}",
            "get /api/v1/inbox",
            "get /api/v1/status",
            "post /api/v1/inbox/{update_id}/ack",
            "post /api/v1/messages",
        ]
    );
    let swagger = app
        .http
        .get(format!("{}/swagger-ui/", app.url))
        .send()
        .await;
    assert_eq!(swagger.unwrap().status(), 200);
}

/// AC-001-2
#[sqlx::test]
async fn requests_without_the_exact_token_change_nothing(pool: PgPool) {
    let app = App::start(pool, &[]).await;
    let send = json!({ "text": "x", "idempotency_key": KEY });
    let routes = [
        (Method::GET, "/api/v1/status", None),
        (Method::POST, "/api/v1/messages", Some(send.clone())),
        (Method::GET, "/api/v1/deliveries/k", None),
        (Method::GET, "/api/v1/inbox", None),
        (Method::POST, "/api/v1/inbox/1/ack", None),
        (
            Method::POST,
            "/mcp",
            Some(common::mcp_body(
                MODERN,
                "tools/call",
                json!({ "name": "send_message", "arguments": send }),
            )),
        ),
        (Method::GET, "/mcp", None),
    ];
    let headers = [
        None,
        Some("Bearer "),
        Some("Bearer test-toke"),
        Some("Bearer test-tokem"),
        Some("Bearer test-token2"),
        Some("Basic test-token"),
        Some("test-token"),
    ];
    for (method, path, body) in routes {
        for header in headers {
            let mut request = app
                .http
                .request(method.clone(), format!("{}{path}", app.url));
            if let Some(header) = header {
                request = request.header("Authorization", header);
            }
            if let Some(body) = &body {
                request = request.json(body);
            }
            let response = request.send().await.unwrap();
            assert_eq!(response.status(), 401, "{method} {path} {header:?}");
            assert_eq!(response.headers()["www-authenticate"], "Bearer");
            let body: Value = response.json().await.unwrap();
            assert_eq!(body, json!({ "error": "unauthorized" }));
        }
    }
    assert_eq!(app.count_rows().await, 0);
    assert_eq!(app.telegram.count(), 0);
}

/// AC-001-3
#[sqlx::test]
async fn mcp_checks_host_origin_and_version(pool: PgPool) {
    let app = App::start(pool, &[]).await;
    let list = || app.mcp_request(MODERN, "tools/list", json!({}));
    let status = async |request: reqwest::RequestBuilder| request.send().await.unwrap().status();

    assert_eq!(status(list()).await, 200);
    for host in ["localhost", "bot.example.com", "bot.example.com:443"] {
        assert_eq!(status(list().header("Host", host)).await, 200, "{host}");
    }
    assert_eq!(status(list().header("Host", "evil.example")).await, 403);
    for origin in ["http://localhost", "https://bot.example.com", "null"] {
        assert_eq!(
            status(list().header("Origin", origin)).await,
            403,
            "{origin}"
        );
    }

    // Both ways to name a version: per-request metadata, and only the header.
    let unsupported = "1900-01-01";
    let mut with_meta = common::mcp_body(MODERN, "tools/list", json!({}));
    with_meta["params"]["_meta"]["io.modelcontextprotocol/protocolVersion"] = json!(unsupported);
    let header_only = common::mcp_body(LEGACY[0], "tools/list", json!({}));
    for body in [with_meta, header_only] {
        let response = app
            .http
            .post(format!("{}/mcp", app.url))
            .bearer_auth(common::AUTH)
            .header("Accept", "application/json, text/event-stream")
            .header("MCP-Protocol-Version", unsupported)
            .header("Mcp-Method", "tools/list")
            .json(&body)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 400, "{body}");
        let reply: Value = response.json().await.unwrap();
        assert_eq!(reply["jsonrpc"], "2.0", "{reply}");
        assert_eq!(reply["error"]["code"], -32022, "{reply}");
        let supported = reply["error"]["data"]["supported"].as_array().unwrap();
        assert!(supported.contains(&json!(MODERN)), "{reply}");
    }
}

// ---- REQ-002: dry run ----

/// AC-002-1, INV-4
#[sqlx::test]
async fn dry_run_previews_without_contacting_telegram(pool: PgPool) {
    for (overrides, configured) in [
        (&[("TELEGRAM_BOT_TOKEN", "")][..], false),
        (&[DRY_RUN][..], true),
    ] {
        let app = App::start(pool.clone(), overrides).await;
        let (_, status) = app.get("/status").await;
        assert_eq!(
            status,
            json!({
                "mode": "dry_run",
                "telegram_configured": configured,
                "allowed_chats_count": 2,
                "storage_ok": true,
                "inbox_pending": 0,
                "vietcalendar_url": app.calendar.url
            })
        );
        let preview = app.send(json!({ "text": "a < b", "title": "T" })).await;
        assert_eq!(
            preview,
            (
                200,
                json!({
                    "status": "dry_run_preview",
                    "chat_id": 42,
                    "message_id": -1,
                    "rendered_text": "<b>T</b>\n\na &lt; b"
                })
            )
        );
        assert_eq!(app.send(json!({ "text": "" })).await.0, 400);
        assert_eq!(app.send(json!({ "text": "x", "chat_id": 9 })).await.0, 403);
        assert_eq!(app.webhook(&text_update(1, 42, "/start")).await, 200);
        assert_eq!(app.telegram.count(), 0);
        sqlx::query("TRUNCATE processed_updates")
            .execute(&pool)
            .await
            .unwrap();
    }
}

// ---- REQ-003: sending ----

/// AC-003-1, INV-1
#[sqlx::test]
async fn a_key_posts_once_until_forced(pool: PgPool) {
    let app = App::start(pool, &[]).await;
    let request =
        |text: &str, force: bool| json!({ "text": text, "idempotency_key": KEY, "force": force });

    let first = app.send(request("one", false)).await;
    let expected = json!({
        "status": "delivered",
        "chat_id": 42,
        "message_id": 100,
        "rendered_text": "one",
        "idempotency_key": KEY
    });
    assert_eq!(first, (200, expected));

    let repeated = app.send(request("two", false)).await;
    let expected = json!({
        "status": "already_delivered",
        "chat_id": 42,
        "message_id": 100,
        "idempotency_key": KEY
    });
    assert_eq!(repeated, (200, expected));
    assert_eq!(app.telegram.count(), 1);

    let forced = app.send(request("three", true)).await;
    assert_eq!(forced.1["status"], "delivered");
    assert_eq!(forced.1["message_id"], 101);
    assert_eq!(app.telegram.last_text(), "three");

    let status = app.delivery(KEY).await;
    assert_eq!(status["status"], "delivered");
    assert_eq!(status["message_id"], 101);
    assert!(status["delivered_at"].as_str().unwrap().ends_with('Z'));
}

/// AC-003-1
#[sqlx::test]
async fn formats_and_optional_fields_reach_telegram(pool: PgPool) {
    let app = App::start(pool, &[]).await;
    let parts = |format: &str| {
        json!({
            "text": "<i>x</i>", "title": "<t>", "header": "<h>", "footer": "<f>",
            "format": format, "chat_id": -100,
            "reply_to_message_id": 5, "message_thread_id": 6
        })
    };
    for (format, text) in [("plain", "&lt;i&gt;x&lt;/i&gt;"), ("html", "<i>x</i>")] {
        assert_eq!(app.send(parts(format)).await.0, 200);
        let (method, body) = app.telegram.requests().pop().unwrap();
        assert_eq!(method, "sendMessage");
        assert_eq!(
            body,
            json!({
                "chat_id": -100,
                "text": format!("<b>&lt;t&gt;</b>\n\n&lt;h&gt;\n\n{text}\n\n&lt;f&gt;"),
                "parse_mode": "HTML",
                "reply_parameters": { "message_id": 5 },
                "message_thread_id": 6
            })
        );
    }
}

/// AC-003-2, INV-4
#[sqlx::test]
async fn invalid_sends_reach_neither_telegram_nor_the_ledger(pool: PgPool) {
    let app = App::start(pool.clone(), &[]).await;
    let keyed = |extra: Value| {
        let mut body = json!({ "text": "x", "idempotency_key": KEY });
        body.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        body
    };
    let cases = [
        (keyed(json!({ "text": "" })), 400, "invalid_request"),
        (
            keyed(json!({ "text": "x".repeat(4097) })),
            400,
            "invalid_request",
        ),
        (keyed(json!({ "chat_id": 999 })), 403, "chat_not_allowed"),
        (
            keyed(json!({ "idempotency_key": "" })),
            400,
            "invalid_request",
        ),
        (
            keyed(json!({ "idempotency_key": "k".repeat(201) })),
            400,
            "invalid_request",
        ),
        (
            keyed(json!({ "idempotency_key": "a\u{0}b" })),
            400,
            "invalid_request",
        ),
        (
            keyed(json!({ "idempotency_key": ".." })),
            400,
            "invalid_request",
        ),
        (
            keyed(json!({ "format": "markdown" })),
            400,
            "invalid_request",
        ),
    ];
    for (body, status, code) in cases {
        let (actual, error) = app.send(body.clone()).await;
        assert_eq!((actual, &error["error"]), (status, &json!(code)), "{body}");
    }
    let malformed = app
        .http
        .post(format!("{}/api/v1/messages", app.url))
        .bearer_auth(common::AUTH)
        .header("Content-Type", "application/json")
        .body("{not json")
        .send()
        .await
        .unwrap();
    assert_eq!(malformed.status(), 400);
    assert!(!malformed.headers().contains_key("www-authenticate"));
    let error: Value = malformed.json().await.unwrap();
    assert_eq!(error["error"], "invalid_request");
    assert_eq!(app.count_rows().await, 0);
    assert_eq!(app.telegram.count(), 0);

    let longest = keyed(json!({ "text": "x".repeat(4096), "idempotency_key": "ệ".repeat(200) }));
    assert_eq!(app.send(longest).await.0, 200);
    assert_eq!(app.telegram.count(), 1);

    let no_default = App::start(pool, &[("TELEGRAM_CHAT_ID", "")]).await;
    let (status, error) = no_default.send(json!({ "text": "x" })).await;
    assert_eq!((status, &error["error"]), (400, &json!("invalid_request")));
    assert_eq!(no_default.get("/deliveries/k").await.0, 400);
}

/// AC-003-2, INV-1
#[sqlx::test]
async fn a_send_in_progress_blocks_the_same_key(pool: PgPool) {
    let app = App::start(pool, &[]).await;
    let gate = Arc::new(Semaphore::new(0));
    app.telegram.reply_with(Reply::AcceptAfter(gate.clone()));
    let request = json!({ "text": "x", "idempotency_key": KEY });

    let first = app.send(request.clone());
    let others = async {
        eventually("Telegram has the request", async || {
            app.telegram.count() == 1
        })
        .await;
        assert_eq!(app.delivery(KEY).await, json!({ "status": "sending" }));
        for force in [false, true] {
            let mut again = request.clone();
            again["force"] = json!(force);
            let (status, error) = app.send(again).await;
            assert_eq!(
                (status, &error["error"]),
                (409, &json!("delivery_in_progress"))
            );
        }
        gate.add_permits(1);
    };
    let ((status, body), ()) = tokio::join!(first, others);
    assert_eq!((status, &body["status"]), (200, &json!("delivered")));
    assert_eq!(app.telegram.count(), 1);
}

/// AC-003-3, INV-2
#[sqlx::test]
async fn a_certain_failure_restores_the_key(pool: PgPool) {
    let telegram = common::MockTelegram::start().await;
    let proxy = Proxy::start(telegram.url.trim_start_matches("http://").to_owned()).await;
    let through_proxy = format!("http://127.0.0.1:{}", proxy.port);
    let app = App::start(pool, &[("TELEGRAM_API_URL", &through_proxy)]).await;

    let old = json!({ "text": "old", "idempotency_key": "old" });
    assert_eq!(app.send(old).await.0, 200);
    let before = app.delivery("old").await;
    let new = json!({ "text": "new", "idempotency_key": "new" });
    let forced = json!({ "text": "again", "idempotency_key": "old", "force": true });

    let bad_request = json!({ "ok": false, "description": "Bad Request: can't parse entities" });
    let limited = json!({
        "ok": false,
        "description": "Too Many Requests: retry after 9",
        "parameters": { "retry_after": 9 }
    });
    for (answer, expected) in [
        (
            Some((400, bad_request)),
            json!({ "error": "telegram_rejected", "message": "Bad Request: can't parse entities" }),
        ),
        (
            Some((429, limited)),
            json!({
                "error": "telegram_rejected",
                "message": "Too Many Requests: retry after 9",
                "retry_after": 9
            }),
        ),
        (None, json!({ "error": "telegram_unreachable" })),
    ] {
        match answer {
            Some((status, body)) => telegram.reply_with(Reply::Answer(status, body)),
            None => proxy.cut().await,
        }
        for request in [&new, &forced] {
            let (status, mut error) = app.send(request.clone()).await;
            assert_eq!(status, 502, "{error}");
            if expected.get("message").is_none() {
                error.as_object_mut().unwrap().remove("message");
            }
            assert_eq!(error, expected);
        }
        assert_eq!(app.delivery("new").await, json!({ "status": "not_found" }));
        assert_eq!(app.delivery("old").await, before);
    }

    proxy.restore().await;
    telegram.reply_with(Reply::Accept);
    for request in [new, forced] {
        assert_eq!(app.send(request).await.1["status"], "delivered");
    }
}

async fn assert_unknown_until_forced(app: &App, telegram: &common::MockTelegram) {
    telegram.reply_with(Reply::Accept);
    assert_eq!(app.delivery(KEY).await, json!({ "status": "unknown" }));
    let before = telegram.count();
    let (status, error) = app
        .send(json!({ "text": "x", "idempotency_key": KEY }))
        .await;
    assert_eq!((status, &error["error"]), (409, &json!("delivery_unknown")));
    assert_eq!(telegram.count(), before);

    let forced = json!({ "text": "x", "idempotency_key": KEY, "force": true });
    assert_eq!(app.send(forced).await.1["status"], "delivered");
    assert_eq!(telegram.count(), before + 1);
    assert_eq!(app.delivery(KEY).await["status"], "delivered");
}

/// AC-003-4, INV-1, INV-2
#[sqlx::test]
async fn a_server_error_is_unknown(pool: PgPool) {
    let app = App::start(pool, &[]).await;
    app.telegram
        .reply_with(Reply::Answer(500, json!({ "ok": false })));
    let (status, error) = app
        .send(json!({ "text": "x", "idempotency_key": KEY }))
        .await;
    assert_eq!((status, &error["error"]), (504, &json!("delivery_unknown")));
    assert_unknown_until_forced(&app, &app.telegram).await;

    // Without a key there is no ledger, but the caller is still told.
    app.telegram
        .reply_with(Reply::Answer(500, json!({ "ok": false })));
    assert_eq!(app.send(json!({ "text": "x" })).await.0, 504);
}

/// AC-003-4, INV-2
#[sqlx::test]
async fn a_connection_lost_after_the_request_is_unknown(pool: PgPool) {
    let telegram = common::MockTelegram::start().await;
    let proxy = Proxy::start(telegram.url.trim_start_matches("http://").to_owned()).await;
    let through_proxy = format!("http://127.0.0.1:{}", proxy.port);
    let app = App::start(pool, &[("TELEGRAM_API_URL", &through_proxy)]).await;
    telegram.reply_with(Reply::AcceptAfter(Arc::new(Semaphore::new(0))));

    let cut = async {
        eventually("Telegram has the request", async || telegram.count() == 1).await;
        proxy.cut().await;
    };
    let ((status, error), ()) = tokio::join!(
        app.send(json!({ "text": "x", "idempotency_key": KEY })),
        cut
    );
    assert_eq!((status, &error["error"]), (504, &json!("delivery_unknown")));
    proxy.restore().await;
    assert_unknown_until_forced(&app, &telegram).await;
}

/// AC-003-4: uses the real 10-second limit.
#[sqlx::test]
async fn a_timeout_is_unknown(pool: PgPool) {
    let app = App::start(pool, &[]).await;
    app.telegram
        .reply_with(Reply::AcceptAfter(Arc::new(Semaphore::new(0))));
    let started = Instant::now();
    let (status, error) = app
        .send(json!({ "text": "x", "idempotency_key": KEY }))
        .await;
    assert_eq!((status, &error["error"]), (504, &json!("delivery_unknown")));
    let elapsed = started.elapsed();
    assert!(
        elapsed >= Duration::from_secs(9) && elapsed < Duration::from_secs(12),
        "{elapsed:?}"
    );
    assert_unknown_until_forced(&app, &app.telegram).await;
}

/// The caller can go away without hiding what happened to the message.
#[sqlx::test]
async fn a_disconnected_caller_does_not_lose_the_result(pool: PgPool) {
    let app = App::start(pool, &[]).await;
    let gate = Arc::new(Semaphore::new(0));
    app.telegram.reply_with(Reply::AcceptAfter(gate.clone()));
    let request = app
        .http
        .post(format!("{}/api/v1/messages", app.url))
        .bearer_auth(common::AUTH)
        .timeout(Duration::from_millis(500))
        .json(&json!({ "text": "x", "idempotency_key": KEY }));
    assert!(request.send().await.unwrap_err().is_timeout());
    assert_eq!(app.telegram.count(), 1);
    // Give the server time to notice the closed connection.
    tokio::time::sleep(Duration::from_millis(200)).await;
    gate.add_permits(1);
    eventually("the result is recorded", async || {
        app.delivery(KEY).await["status"] == "delivered"
    })
    .await;
}

/// AC-003-5
#[sqlx::test]
async fn a_dry_run_key_still_posts_when_live(pool: PgPool) {
    let request = json!({ "text": "x", "idempotency_key": KEY });
    let dry = App::start(pool.clone(), &[DRY_RUN]).await;
    assert_eq!(
        dry.send(request.clone()).await.1["status"],
        "dry_run_preview"
    );
    let repeated = dry.send(request.clone()).await.1;
    assert_eq!(repeated["status"], "already_delivered");
    assert_eq!(repeated["message_id"], -1);

    let live = App::start(pool, &[]).await;
    assert_eq!(live.delivery(KEY).await, json!({ "status": "not_found" }));
    assert_eq!(live.send(request).await.1["status"], "delivered");
    assert_eq!(live.telegram.count(), 1);
}

// ---- REQ-004: webhook and inbox ----

/// AC-004-1
#[sqlx::test]
async fn today_and_start_are_answered(pool: PgPool) {
    let app = App::start(pool, &[]).await;
    let cases = [
        (
            "/today",
            calendar_result("2026-12-31", (23, 11, 2026, false), false),
            "<b>Hôm nay</b>\n\nDương lịch: 31/12/2026\nÂm lịch: 23/11/2026\nNgày lễ: Không",
        ),
        (
            "/today@vietcalendar_bot",
            calendar_result("2025-07-25", (1, 6, 2025, true), false),
            "<b>Hôm nay</b>\n\nDương lịch: 25/07/2025\nÂm lịch: 01/06/2025 (tháng nhuận)\nNgày lễ: Không",
        ),
        (
            "/today now",
            calendar_result("2023-03-21", (30, 2, 2023, false), true),
            "<b>Hôm nay</b>\n\nDương lịch: 21/03/2023\nÂm lịch: 30/02/2023\nNgày lễ: Có",
        ),
    ];
    for (id, (command, calendar, expected)) in (1..).zip(cases) {
        app.calendar.answer_with(200, calendar, Duration::ZERO);
        assert_eq!(app.webhook(&text_update(id, -100, command)).await, 200);
        let (_, body) = app.telegram.requests().pop().unwrap();
        assert_eq!(body["chat_id"], -100);
        assert_eq!(body["text"], expected, "{command}");
    }
    assert_eq!(app.webhook(&text_update(9, 42, "/start")).await, 200);
    assert!(app.telegram.last_text().contains("/today"));
    // Four replies, and one `getMe` to learn the bot's own name.
    assert_eq!(app.telegram.count(), 5);
    assert_eq!(app.get("/inbox").await.1["total_buffered"], 0);
}

/// AC-004-1, AC-004-3
#[sqlx::test]
async fn a_command_for_another_bot_is_ordinary_text(pool: PgPool) {
    let app = App::start(pool.clone(), &[]).await;
    for (id, command) in [(1, "/today@other_bot"), (2, "/start@other_bot now")] {
        assert_eq!(app.webhook(&text_update(id, -100, command)).await, 200);
    }
    let sends = || {
        let requests = app.telegram.requests();
        let sends = requests
            .iter()
            .filter(|(method, _)| method == "sendMessage");
        sends.count()
    };
    assert_eq!(sends(), 0);
    let inbox = app.get("/inbox").await.1;
    assert_eq!(inbox["items"][0]["text"], "/today@other_bot");
    assert_eq!(inbox["total_buffered"], 2);

    // Usernames ignore case, and the name is asked for only once.
    let own = format!("/start@{}", BOT_NAME.to_uppercase());
    assert_eq!(app.webhook(&text_update(3, -100, &own)).await, 200);
    assert_eq!((sends(), app.telegram.count()), (1, 2));

    // Without an answer to `getMe`, the bot still answers.
    let app = App::start(pool, &[]).await;
    app.telegram.reply_with(Reply::Answer(500, json!({})));
    assert_eq!(app.webhook(&text_update(4, -100, &own)).await, 200);
    let methods: Vec<_> = app.telegram.requests().into_iter().map(|r| r.0).collect();
    assert_eq!(methods, ["getMe", "sendMessage"]);
}

#[sqlx::test]
async fn replies_stay_in_the_forum_topic(pool: PgPool) {
    let app = App::start(pool, &[]).await;
    let mut in_topic = text_update(1, -100, "/today");
    in_topic["message"]["message_thread_id"] = json!(6);
    in_topic["message"]["is_topic_message"] = json!(true);
    app.webhook(&in_topic).await;
    assert_eq!(app.telegram.requests()[0].1["message_thread_id"], 6);

    // Outside a forum, Telegram sets a thread ID that cannot be posted to.
    let mut in_reply_thread = text_update(2, -100, "/today");
    in_reply_thread["message"]["message_thread_id"] = json!(7);
    app.webhook(&in_reply_thread).await;
    assert!(
        app.telegram.requests()[1]
            .1
            .get("message_thread_id")
            .is_none()
    );
}

/// AC-004-2
#[sqlx::test]
async fn the_webhook_needs_its_secret(pool: PgPool) {
    let update = text_update(1, 42, "/start");
    for (configured, sent) in [
        (HOOK_SECRET, None),
        (HOOK_SECRET, Some("")),
        (HOOK_SECRET, Some("hook-secres")),
        ("", None),
        ("", Some("")),
        ("", Some(HOOK_SECRET)),
    ] {
        let app = App::start(pool.clone(), &[("TELEGRAM_WEBHOOK_SECRET", configured)]).await;
        let mut request = app
            .http
            .post(format!("{}/telegram/webhook", app.url))
            .json(&update);
        if let Some(sent) = sent {
            request = request.header("X-Telegram-Bot-Api-Secret-Token", sent);
        }
        let response = request.send().await.unwrap();
        assert_eq!(response.status(), 401, "{configured:?} {sent:?}");
        assert_eq!(app.telegram.count(), 0);
        assert_eq!(app.count_rows().await, 0);
    }
}

/// AC-004-2, INV-3, INV-4
#[sqlx::test]
async fn ignored_updates_leave_no_trace(pool: PgPool) {
    let app = App::start(pool, &[]).await;
    let mut photo = text_update(2, 42, "");
    photo["message"].as_object_mut().unwrap().remove("text");
    photo["message"]["photo"] = json!([{ "file_id": "f" }]);
    let mut edited = text_update(3, 42, "hi");
    let message = edited.as_object_mut().unwrap().remove("message").unwrap();
    edited["edited_message"] = message;
    for ignored in [
        text_update(1, 999, "/start"),
        text_update(1, 999, "hello"),
        photo,
        edited,
        json!({ "hello": "world" }),
        json!([]),
    ] {
        assert_eq!(app.webhook(&ignored).await, 200, "{ignored}");
    }
    let not_json = app
        .http
        .post(format!("{}/telegram/webhook", app.url))
        .header("X-Telegram-Bot-Api-Secret-Token", HOOK_SECRET)
        .body("not json")
        .send()
        .await
        .unwrap();
    assert_eq!(not_json.status(), 200);
    assert_eq!(app.count_rows().await, 0);
    assert_eq!(app.telegram.count(), 0);
}

/// AC-004-2, INV-3
#[sqlx::test]
async fn a_repeated_update_has_one_effect(pool: PgPool) {
    let app = App::start(pool, &[]).await;
    let (command, message) = (text_update(1, 42, "/start"), text_update(2, 42, "hello"));
    let deliveries =
        (0..8).map(|index| app.webhook(if index % 2 == 0 { &command } else { &message }));
    for status in futures_join(deliveries).await {
        assert_eq!(status, 200);
    }
    assert_eq!(app.webhook(&command).await, 200);
    assert_eq!(app.telegram.count(), 1);
    assert_eq!(app.get("/inbox").await.1["total_buffered"], 1);
}

/// Polls the given futures concurrently without another dependency.
async fn futures_join<T>(futures: impl Iterator<Item = impl Future<Output = T>>) -> Vec<T> {
    let mut pending: Vec<_> = futures.map(|future| (Box::pin(future), None)).collect();
    std::future::poll_fn(|context| {
        let mut done = true;
        for (future, output) in &mut pending {
            if output.is_none() {
                match future.as_mut().poll(context) {
                    std::task::Poll::Ready(value) => *output = Some(value),
                    std::task::Poll::Pending => done = false,
                }
            }
        }
        if done {
            std::task::Poll::Ready(())
        } else {
            std::task::Poll::Pending
        }
    })
    .await;
    pending
        .into_iter()
        .filter_map(|(_, output)| output)
        .collect()
}

/// AC-004-3
#[sqlx::test]
async fn messages_are_listed_and_acknowledged(pool: PgPool) {
    let app = App::start(pool, &[]).await;
    let mut topic = text_update(2, -100, "second");
    topic["message"]["message_thread_id"] = json!(6);
    topic["message"]["is_topic_message"] = json!(true);
    topic["message"].as_object_mut().unwrap().remove("from");
    for update in [text_update(1, 42, "/unknown first"), topic] {
        assert_eq!(app.webhook(&update).await, 200);
    }
    let (_, inbox) = app.get("/inbox").await;
    assert_eq!(
        inbox,
        json!({
            "items": [
                {
                    "update_id": 1, "chat_id": 42, "message_id": 1001, "sender_id": 7,
                    "sender_name": "Lan Anh", "text": "/unknown first",
                    "sent_at": "2026-12-31T06:53:21Z", "acked": false, "allowlisted": true
                },
                {
                    "update_id": 2, "chat_id": -100, "message_id": 1002, "message_thread_id": 6,
                    "text": "second", "sent_at": "2026-12-31T06:53:22Z", "acked": false,
                    "allowlisted": true
                }
            ],
            "total_buffered": 2
        })
    );
    for _ in 0..2 {
        let ack = app.rest(Method::POST, "/inbox/1/ack", None).await;
        assert_eq!(ack, (200, json!({ "update_id": 1, "acknowledged": true })));
    }
    let (status, error) = app.rest(Method::POST, "/inbox/77/ack", None).await;
    assert_eq!((status, &error["error"]), (404, &json!("not_found")));
    assert_eq!(app.get("/status").await.1["inbox_pending"], 1);

    let (_, pending) = app.get("/inbox").await;
    assert_eq!(pending["items"].as_array().unwrap().len(), 1);
    assert_eq!(pending["total_buffered"], 2);
    let (_, all) = app.get("/inbox?include_acked=true&limit=1").await;
    assert_eq!(all["items"][0]["acked"], true);
    assert_eq!(all["items"].as_array().unwrap().len(), 1);

    for (path, expected) in [
        ("/inbox?limit=0", 400),
        ("/inbox?limit=1", 200),
        ("/inbox?limit=100", 200),
        ("/inbox?limit=101", 400),
        ("/inbox?limit=many", 400),
        ("/inbox?limits=5", 400),
        ("/inbox?include_acked=maybe", 400),
        ("/deliveries/k?chat_id=x", 400),
    ] {
        let (status, body) = app.get(path).await;
        assert_eq!(status, expected, "{path} {body}");
        assert!(
            status == 200 || body["error"] == "invalid_request",
            "{path} {body}"
        );
    }
    let (status, body) = app.rest(Method::POST, "/inbox/x/ack", None).await;
    assert_eq!((status, &body["error"]), (400, &json!("invalid_request")));
}

/// AC-004-4
#[sqlx::test]
async fn calendar_failures_are_reported_to_the_user(pool: PgPool) {
    let app = App::start(pool.clone(), &[]).await;
    let rpc_error = json!({ "jsonrpc": "2.0", "id": 1, "error": { "code": -1, "message": "x" } });
    let valid = calendar_result("2026-12-31", (23, 11, 2026, false), false);
    let cases = [
        (503, valid.clone(), Duration::ZERO),
        (200, rpc_error, Duration::ZERO),
        (200, json!({ "result": "?" }), Duration::ZERO),
        (200, valid, Duration::from_secs(8)),
    ];
    for (id, (status, body, delay)) in (1..).zip(cases) {
        app.calendar.answer_with(status, body, delay);
        let started = Instant::now();
        assert_eq!(app.webhook(&text_update(id, 42, "/today")).await, 200);
        assert!(started.elapsed() < Duration::from_secs(5));
        assert_eq!(app.telegram.count() as i64, id);
        let text = app.telegram.last_text();
        assert!(text.contains("Không tra được lịch"), "{text}");
    }

    let refused = App::start(pool, &[("VIETCALENDAR_URL", "http://127.0.0.1:1")]).await;
    assert_eq!(refused.webhook(&text_update(10, 42, "/today")).await, 200);
    assert!(refused.telegram.last_text().contains("Không tra được lịch"));

    // A reply that cannot be sent must not make Telegram retry the update.
    refused
        .telegram
        .reply_with(Reply::Answer(500, json!({ "ok": false })));
    assert_eq!(refused.webhook(&text_update(11, 42, "/start")).await, 200);
}

// ---- REQ-006: losing the database ----

/// A server whose database connections go through a proxy.
async fn app_with_fragile_database(
    options: PgConnectOptions,
    overrides: &[(&str, &str)],
) -> (App, Proxy) {
    let target = format!("{}:{}", options.get_host(), options.get_port());
    let proxy = Proxy::start(target).await;
    let through_proxy = options.host("127.0.0.1").port(proxy.port);
    let pool = Store::pool_options().connect_lazy_with(through_proxy);
    Store::new(pool.clone()).migrate().await.unwrap();
    (App::start(pool, overrides).await, proxy)
}

/// AC-006-3
#[sqlx::test]
async fn losing_the_database_is_reported_and_recovers(
    _pool: PgPoolOptions,
    options: PgConnectOptions,
) {
    let (app, proxy) = app_with_fragile_database(options, &[]).await;
    let request = json!({ "text": "x", "idempotency_key": KEY });
    let message = text_update(1, 42, "hello");
    proxy.cut().await;

    let unavailable = async |method: Method, path: &str, body: Option<Value>| {
        let started = Instant::now();
        let (status, error) = app.rest(method, path, body).await;
        assert_eq!(
            (status, &error["error"]),
            (503, &json!("storage_unavailable")),
            "{path}"
        );
        assert!(started.elapsed() < Duration::from_secs(6), "{path}");
    };
    let health = async || {
        let response = app
            .http
            .get(format!("{}/health", app.url))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 200);
        let body: Value = response.json().await.unwrap();
        assert_eq!(body, json!({ "status": "ok" }));
    };
    let hook = async || assert_eq!(app.webhook(&message).await, 503);
    let command = async || assert_eq!(app.webhook(&text_update(2, 42, "/start")).await, 503);
    let ignored = async || assert_eq!(app.webhook(&text_update(3, 999, "x")).await, 200);
    let status = async || {
        let (code, status) = app.get("/status").await;
        assert_eq!((code, &status["storage_ok"]), (200, &json!(false)));
        assert!(status.get("inbox_pending").is_none());
    };
    tokio::join!(
        unavailable(Method::POST, "/messages", Some(request.clone())),
        unavailable(Method::GET, "/deliveries/k", None),
        unavailable(Method::GET, "/inbox", None),
        unavailable(Method::POST, "/inbox/1/ack", None),
        health(),
        hook(),
        command(),
        ignored(),
        status(),
    );
    assert_eq!(app.telegram.count(), 0);

    // A send without a key does not need the ledger.
    assert_eq!(app.send(json!({ "text": "x" })).await.0, 200);

    proxy.restore().await;
    let (status, body) = app.send(request).await;
    assert_eq!(
        (status, &body["status"]),
        (200, &json!("delivered")),
        "{body}"
    );
    assert_eq!(app.webhook(&message).await, 200);
    assert_eq!(app.get("/inbox").await.1["total_buffered"], 1);
}

/// AC-006-3, INV-2
#[sqlx::test]
async fn a_claim_whose_commit_answer_was_lost_does_not_block_the_key(
    _pool: PgPoolOptions,
    options: PgConnectOptions,
) {
    let (app, proxy) = app_with_fragile_database(options, &[]).await;
    let mut request = json!({ "text": "x", "idempotency_key": KEY });
    let mut before = json!({ "status": "not_found" });
    for sends in [0, 1] {
        proxy.lose_next_commit();
        let (status, error) = app.send(request.clone()).await;
        assert_eq!(
            (status, &error["error"]),
            (503, &json!("storage_unavailable"))
        );
        assert_eq!(app.telegram.count(), sends);
        assert_eq!(app.delivery(KEY).await, before);

        assert_eq!(app.send(request.clone()).await.1["status"], "delivered");
        before = app.delivery(KEY).await;
        request["force"] = json!(true);
    }
}

/// AC-003-4, INV-2
#[sqlx::test]
async fn a_result_that_cannot_be_recorded_is_unknown(
    _pool: PgPoolOptions,
    options: PgConnectOptions,
) {
    let (app, proxy) = app_with_fragile_database(options, &[]).await;
    let request = json!({ "text": "x", "idempotency_key": KEY, "force": true });
    // Even a certain rejection leaves the key in doubt if it cannot be freed.
    for rejected in [false, true] {
        let gate = Arc::new(Semaphore::new(0));
        let rejection = json!({ "ok": false, "description": "Bad Request" });
        app.telegram.reply_with(match rejected {
            false => Reply::AcceptAfter(gate.clone()),
            true => Reply::AnswerAfter(gate.clone(), 400, rejection),
        });
        let before = app.telegram.count();
        let lose_database = async {
            eventually("Telegram has the request", async || {
                app.telegram.count() > before
            })
            .await;
            proxy.cut().await;
            gate.add_permits(1);
        };
        let ((status, error), ()) = tokio::join!(app.send(request.clone()), lose_database);
        proxy.restore().await;
        assert_eq!(
            (status, &error["error"]),
            (504, &json!("delivery_unknown")),
            "{rejected}"
        );
        assert_eq!(app.delivery(KEY).await, json!({ "status": "sending" }));
        age_claims(&app.pool).await;
        assert_unknown_until_forced(&app, &app.telegram).await;
    }
}
