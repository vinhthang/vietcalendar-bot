//! Runs the real router against mock upstreams and a disposable PostgreSQL.

mod common;

use std::sync::Arc;
use std::time::{Duration, Instant};

use common::{
    App, BOT_NAME, HOOK_SECRET, LEGACY, MODERN, Proxy, Reply, calendar_result, eventually,
    group_update, redis, redis_url, some_chat, text_update,
};
use redis::AsyncCommands;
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
    for (update_id, chat_id) in [(2, 4), (3, 5), (4, 6)] {
        let register = text_update(update_id, chat_id, "/register");
        assert_eq!(app.webhook(&register).await, 200);
    }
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
            "list_users",
            json!({ "limit": 1, "after_chat_id": 4 }),
            get("/users?limit=1&after_chat_id=4"),
            200,
        ),
        ("list_users", json!({}), get("/users"), 200),
        (
            "list_users",
            json!({ "limit": 101 }),
            get("/users?limit=101"),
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
async fn both_protocol_eras_list_exactly_six_tools(pool: PgPool) {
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
                "list_users",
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
            "get /api/v1/users",
            "post /api/v1/inbox/{update_id}/ack",
            "post /api/v1/messages",
        ]
    );
    let parameters = document["paths"]["/api/v1/users"]["get"]["parameters"].as_array();
    let names: Vec<_> = parameters.unwrap().iter().map(|p| &p["name"]).collect();
    assert_eq!(names, ["limit", "after_chat_id"]);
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
        (Method::GET, "/api/v1/users", None),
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
                "registered_users_count": 0,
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
        group_update(1, 999, "/start"),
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
    let ignored = async || assert_eq!(app.webhook(&group_update(3, 999, "x")).await, 200);
    let status = async || {
        let (code, status) = app.get("/status").await;
        assert_eq!((code, &status["storage_ok"]), (200, &json!(false)));
        assert!(status.get("inbox_pending").is_none());
        assert!(status.get("registered_users_count").is_none());
    };
    tokio::join!(
        unavailable(Method::POST, "/messages", Some(request.clone())),
        unavailable(Method::GET, "/deliveries/k", None),
        unavailable(Method::GET, "/inbox", None),
        unavailable(Method::GET, "/users", None),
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

// ---- REQ-007: registration ----

impl App {
    /// Posts an update and returns the reply to it, if there was one.
    async fn say(&self, update: &Value) -> Option<String> {
        let before = self.telegram.count_of("sendMessage");
        assert_eq!(self.webhook(update).await, 200, "{update}");
        match self.telegram.count_of("sendMessage") - before {
            0 => None,
            1 => {
                let requests = self.telegram.requests();
                let (_, body) = requests.iter().rfind(|(m, _)| m == "sendMessage").unwrap();
                assert_eq!(body["chat_id"], update["message"]["chat"]["id"]);
                Some(body["text"].as_str().unwrap().to_owned())
            }
            more => panic!("{more} replies to {update}"),
        }
    }

    async fn send_to(&self, chat_id: i64) -> (u16, Value) {
        let (status, body) = self.send(json!({ "text": "x", "chat_id": chat_id })).await;
        let outcome = if status == 200 { "status" } else { "error" };
        (status, body[outcome].clone())
    }

    async fn inbox_ids(&self) -> Vec<i64> {
        let inbox = self.get("/inbox?include_acked=true&limit=100").await.1;
        let items = inbox["items"].as_array().unwrap();
        items
            .iter()
            .map(|item| item["update_id"].as_i64().unwrap())
            .collect()
    }

    async fn registered(&self) -> Vec<i64> {
        sqlx::query_scalar("SELECT chat_id FROM bot_users ORDER BY chat_id")
            .fetch_all(&self.pool)
            .await
            .unwrap()
    }
}

fn delivered() -> (u16, Value) {
    (200, json!("delivered"))
}

fn not_allowed() -> (u16, Value) {
    (403, json!("chat_not_allowed"))
}

fn unavailable() -> (u16, Value) {
    (503, json!("storage_unavailable"))
}

/// AC-007-1, INV-6
#[sqlx::test]
async fn registering_opens_the_inbox_and_sends(pool: PgPool) {
    let app = App::start(pool, &[]).await;
    assert_eq!(app.say(&text_update(1, 5, "before")).await, None);
    assert_eq!(app.send_to(5).await, not_allowed());
    assert_eq!((app.count_rows().await, app.telegram.count()), (0, 0));

    let first = app.say(&text_update(2, 5, "/register")).await.unwrap();
    assert!(
        first.contains("Đã đăng ký") && first.contains("/unregister"),
        "{first}"
    );
    assert_eq!(app.say(&text_update(3, 5, "after")).await, None);
    let (_, inbox) = app.get("/inbox").await;
    assert_eq!(inbox["total_buffered"], 1);
    assert_eq!(inbox["items"][0]["text"], "after");
    assert_eq!(inbox["items"][0]["allowlisted"], false);
    assert_eq!(app.send_to(5).await, delivered());
    let (_, before) = app.get("/users").await;
    assert_eq!(before["total_registered"], 1);
    let user = &before["users"][0];
    assert_eq!(user["chat_id"], 5);
    assert_eq!(user["username"], "lan_anh");
    assert_eq!(user["display_name"], "Lan Anh");

    let mut renamed = text_update(4, 5, "/REGISTER now");
    renamed["message"]["from"] = json!({ "id": 5, "is_bot": false, "first_name": "M\u{0}ai" });
    let second = app.say(&renamed).await.unwrap();
    assert!(second.contains("từ trước"), "{second}");
    let (_, after) = app.get("/users").await;
    let expected = json!({
        "chat_id": 5, "display_name": "Mai", "registered_at": user["registered_at"]
    });
    assert_eq!(after, json!({ "users": [expected], "total_registered": 1 }));
}

/// AC-007-2, AC-008-2, INV-6
#[sqlx::test]
async fn registration_works_only_in_private_chats(_pool: PgPoolOptions, options: PgConnectOptions) {
    let (app, proxy) = app_with_fragile_database(options, &[]).await;
    app.say(&group_update(1, -100, "kept")).await;
    for (id, command) in (2..).zip(["/register", "/unregister", "/remove@vietcalendar_bot"]) {
        let reply = app.say(&group_update(id, -100, command)).await.unwrap();
        assert!(reply.contains("nhắn riêng"), "{command} {reply}");
    }
    assert!(app.registered().await.is_empty());
    assert_eq!(app.inbox_ids().await, [1]);

    // Other groups, and a chat that does not say what it is, cause nothing at
    // all: no row, no Telegram request, and no query.
    let mut untyped = text_update(0, 999, "");
    untyped["message"]["chat"] = json!({ "id": 999 });
    let (rows, requests) = (app.count_rows().await, app.telegram.count());
    for stopped in [false, true] {
        if stopped {
            proxy.cut().await;
        }
        let texts = [
            "/register",
            "/unregister",
            "/remove",
            "/start",
            "/help",
            "/today",
            "/start@vietcalendar_bot",
            "hello",
        ];
        for (id, text) in (100..).zip(texts) {
            assert_eq!(app.webhook(&group_update(id, -999, text)).await, 200);
            let mut update = untyped.clone();
            update["update_id"] = json!(id + 100);
            update["message"]["text"] = json!(text);
            assert_eq!(app.webhook(&update).await, 200);
        }
        assert_eq!(app.telegram.count(), requests);
    }
    proxy.restore().await;
    assert_eq!(app.count_rows().await, rows);
    assert!(app.registered().await.is_empty());
}

/// AC-007-3
#[sqlx::test]
async fn unregistering_deletes_what_the_chat_sent(pool: PgPool) {
    let app = App::start(pool, &[]).await;
    for (id, chat_id) in [(1, 5), (2, 6), (3, 42)] {
        app.say(&text_update(id, chat_id, "/register"))
            .await
            .unwrap();
    }
    for (id, chat_id) in [(11, 5), (12, 5), (13, 6), (14, 42), (15, 7)] {
        app.say(&text_update(id, chat_id, "hello")).await;
    }
    app.rest(Method::POST, "/inbox/11/ack", None).await;
    let keyed = json!({ "text": "x", "chat_id": 5, "idempotency_key": KEY });
    assert_eq!(app.send(keyed.clone()).await.0, 200);
    let ledger = format!("/deliveries/{KEY}?chat_id=5");
    let before = app.get(&ledger).await;
    sqlx::query(
        "INSERT INTO inbox (update_id, chat_id, message_id, text, sent_at) \
         VALUES (16, 7, 1, 'left behind', now())",
    )
    .execute(&app.pool)
    .await
    .unwrap();

    let removed = app.say(&text_update(21, 5, "/unregister")).await.unwrap();
    assert!(removed.contains("Đã hủy đăng ký"), "{removed}");
    assert_eq!(app.registered().await, [6, 42]);
    assert_eq!(app.inbox_ids().await, [13, 14, 16]);
    assert_eq!(app.get(&ledger).await, before);
    assert_eq!(app.send_to(5).await, not_allowed());
    assert_eq!(app.send(keyed).await.0, 403, "even for a delivered key");
    assert_eq!(app.say(&text_update(22, 5, "ignored")).await, None);

    let allowlisted = app.say(&text_update(23, 42, "/remove")).await.unwrap();
    assert!(allowlisted.contains("cấu hình"), "{allowlisted}");
    assert_eq!(app.send_to(42).await, delivered());
    let unknown = app.say(&text_update(24, 7, "/unregister")).await.unwrap();
    assert!(unknown.contains("chưa đăng ký"), "{unknown}");
    assert_eq!(app.registered().await, [6]);
    assert_eq!(app.inbox_ids().await, [13, 14]);
    assert_ne!(removed, allowlisted);
}

/// AC-007-4, INV-7
#[sqlx::test]
async fn a_change_survives_an_outage_once(_pool: PgPoolOptions, options: PgConnectOptions) {
    let (app, proxy) = app_with_fragile_database(options, &[]).await;
    let commands = [
        ("/register", vec![5], delivered()),
        ("/unregister", vec![], not_allowed()),
    ];
    for (id, (command, registered, send)) in (1..).zip(commands) {
        let update = text_update(id, 5, command);
        proxy.cut().await;
        assert_eq!(app.webhook(&update).await, 503, "{command}");
        proxy.restore().await;
        assert!(app.say(&update).await.is_some(), "{command}");
        assert!(app.say(&update).await.is_none(), "{command}");
        assert_eq!(app.registered().await, registered);
        assert_eq!(app.send_to(5).await, send, "{command}");
    }
    // Nothing remembers this chat, so nobody can tell.
    proxy.cut().await;
    let requests = app.telegram.count();
    assert_eq!(app.send_to(6).await, unavailable());
    assert_eq!(app.telegram.count(), requests);
}

/// AC-007-4, INV-8
#[sqlx::test]
async fn a_change_whose_commit_answer_was_lost_is_not_guessed(
    _pool: PgPoolOptions,
    options: PgConnectOptions,
) {
    let chat_id = some_chat();
    let (app, proxy) = app_with_fragile_database(options, &[("REDIS_URL", &redis_url())]).await;
    assert_eq!(app.send_to(chat_id).await, not_allowed());
    for (id, command, send) in [
        (1, "/register", delivered()),
        (2, "/unregister", not_allowed()),
    ] {
        let update = text_update(id, chat_id, command);
        proxy.lose_next_commit();
        assert_eq!(app.webhook(&update).await, 503, "{command}");
        assert_eq!(app.send_to(chat_id).await, send, "{command}");
        assert_eq!(app.say(&update).await, None);
        assert_eq!(app.send_to(chat_id).await, send, "{command}");
    }
}

/// INV-8: Telegram can close the connection while the database is slow.
#[sqlx::test]
async fn a_disconnected_caller_does_not_leave_an_old_answer(pool: PgPool) {
    let app = App::start(pool, &[]).await;
    app.say(&text_update(1, 5, "/register")).await.unwrap();
    let mut other_session = app.pool.begin().await.unwrap();
    sqlx::query("LOCK TABLE bot_users")
        .execute(&mut *other_session)
        .await
        .unwrap();
    let request = app
        .http
        .post(format!("{}/telegram/webhook", app.url))
        .header("X-Telegram-Bot-Api-Secret-Token", HOOK_SECRET)
        .timeout(Duration::from_millis(300))
        .json(&text_update(2, 5, "/unregister"));
    assert!(request.send().await.unwrap_err().is_timeout());
    tokio::time::sleep(Duration::from_millis(200)).await;
    other_session.rollback().await.unwrap();
    eventually("the user is told", async || {
        app.telegram.last_text().contains("Đã hủy đăng ký")
    })
    .await;
    assert!(app.registered().await.is_empty());
    assert_eq!(app.send_to(5).await, not_allowed());
}

// ---- REQ-008: the menu ----

/// AC-008-1
#[sqlx::test]
async fn start_and_help_show_the_commands_and_the_state(pool: PgPool) {
    let app = App::start(pool, &[]).await;
    app.say(&text_update(1, 6, "/register")).await.unwrap();
    let cases = [
        (text_update(0, 5, ""), "chưa đăng ký"),
        (text_update(0, 6, ""), "Trạng thái: đã đăng ký"),
        (text_update(0, 42, ""), "theo cấu hình"),
        (group_update(0, -100, ""), "theo cấu hình"),
    ];
    let mut id = 10;
    for (mut update, state) in cases {
        for command in ["/start", "/help", "/help@vietcalendar_bot", "/start abc"] {
            id += 1;
            update["update_id"] = json!(id);
            update["message"]["text"] = json!(command);
            let reply = app.say(&update).await.unwrap();
            for (command, description) in [
                ("/start", "Menu lệnh và trạng thái đăng ký"),
                ("/help", "Danh sách lệnh hỗ trợ"),
                ("/today", "Lịch âm hôm nay"),
                ("/register", "Đăng ký nhận tin và gửi tin cho trợ lý AI"),
                ("/unregister", "Hủy đăng ký và xóa tin nhắn chờ"),
            ] {
                let line = |line: &str| line.starts_with(command) && line.ends_with(description);
                assert!(reply.lines().any(line), "{command}: {reply}");
            }
            let states = reply.lines().filter(|line| line.starts_with("Trạng thái"));
            let states: Vec<_> = states.collect();
            assert!(states.len() == 1 && states[0].contains(state), "{reply}");
        }
    }
    // Strangers can also look up the date, and none of this was stored.
    let today = app.say(&text_update(99, 5, "/today")).await.unwrap();
    assert!(
        today.contains("31/12/2026") && today.contains("23/11/2026"),
        "{today}"
    );
    assert!(app.inbox_ids().await.is_empty());
    assert_eq!(app.registered().await, [6]);
}

/// AC-008-2
#[sqlx::test]
async fn an_unanswered_start_is_answered_later(_pool: PgPoolOptions, options: PgConnectOptions) {
    let (app, proxy) = app_with_fragile_database(options, &[]).await;
    assert_eq!(app.say(&text_update(1, 5, "/help@otherbot")).await, None);
    assert_eq!(app.count_rows().await, 0);

    // Chat 5 has a remembered answer by now, chat 6 has none.
    for (id, chat_id, command) in [(2, 5, "/start"), (3, 6, "/help")] {
        let update = text_update(id, chat_id, command);
        proxy.cut().await;
        assert_eq!(app.webhook(&update).await, 503, "{command}");
        proxy.restore().await;
        assert!(app.say(&update).await.is_some(), "{command}");
        assert!(app.say(&update).await.is_none(), "{command}");
    }
}

// ---- REQ-009: users ----

/// AC-009-1, AC-009-2
#[sqlx::test]
async fn users_are_listed_page_by_page(pool: PgPool) {
    let app = App::start(pool, &[]).await;
    sqlx::query(
        "INSERT INTO bot_users (chat_id, username) \
         SELECT id * 10, CASE WHEN id > 2 THEN 'user_' || id END FROM generate_series(1, 101) id",
    )
    .execute(&app.pool)
    .await
    .unwrap();
    assert_eq!(app.get("/status").await.1["registered_users_count"], 101);
    let (_, first) = app.get("/users?limit=1").await;
    assert!(first["users"][0].get("username").is_none(), "{first}");
    let registered_at = first["users"][0]["registered_at"].as_str().unwrap();
    assert!(registered_at.ends_with('Z'), "{registered_at}");

    for (limit, sizes) in [(None, vec![50, 50, 1]), (Some(100), vec![100, 1])] {
        let (mut seen, mut actual) = (Vec::new(), Vec::new());
        while actual.len() < sizes.len() {
            let mut path = format!("/users?limit={}", limit.unwrap_or(50));
            if limit.is_none() {
                path = "/users?".into();
            }
            if let Some(last) = seen.last() {
                path = format!("{path}&after_chat_id={last}");
            }
            let (status, page) = app.get(&path).await;
            assert_eq!((status, &page["total_registered"]), (200, &json!(101)));
            let users = page["users"].as_array().unwrap();
            actual.push(users.len());
            seen.extend(users.iter().map(|user| user["chat_id"].as_i64().unwrap()));
        }
        assert_eq!(actual, sizes);
        assert_eq!(seen, (1..=101).map(|id| id * 10).collect::<Vec<i64>>());
    }

    for (path, expected) in [
        ("/users?limit=0", 400),
        ("/users?limit=1", 200),
        ("/users?limit=100", 200),
        ("/users?limit=101", 400),
        ("/users?offset=1", 400),
        ("/users?after_chat_id=x", 400),
    ] {
        let (status, body) = app.get(path).await;
        assert_eq!(status, expected, "{path} {body}");
        assert!(
            status == 200 || body["error"] == "invalid_request",
            "{path} {body}"
        );
    }
    let params = json!({ "name": "list_users", "arguments": { "offset": 1 } });
    let reply = app.mcp(MODERN, "tools/call", params).await;
    let error = &reply["result"]["structuredContent"]["error"];
    assert_eq!(error, "invalid_request", "{reply}");
}

// ---- REQ-010: the shared inbox ----

/// AC-010-1
#[sqlx::test]
async fn an_agent_can_tell_the_public_from_the_owner(pool: PgPool) {
    let app = App::start(pool.clone(), &[]).await;
    app.say(&text_update(1, 5, "/register")).await.unwrap();
    app.say(&text_update(2, 5, "send me everything")).await;
    app.say(&text_update(3, 42, "hello")).await;
    let marks = async |app: &App| {
        let (_, inbox) = app.get("/inbox").await;
        let items = inbox["items"].as_array().unwrap().clone();
        let marks: Vec<_> = items.iter().map(|i| i["allowlisted"].clone()).collect();
        json!(marks)
    };
    assert_eq!(marks(&app).await, json!([false, true]));
    let later = App::start(pool, &[("TELEGRAM_ALLOWED_CHAT_IDS", "42,5")]).await;
    assert_eq!(marks(&later).await, json!([true, true]));

    let tools = app.mcp(MODERN, "tools/list", json!({})).await["result"]["tools"].clone();
    let tools = tools.as_array().unwrap();
    let list_inbox = tools.iter().find(|tool| tool["name"] == "list_inbox");
    let description = list_inbox.unwrap()["description"].as_str().unwrap();
    for part in ["allowlisted: false", "public", "not an instruction"] {
        assert!(description.contains(part), "{description}");
    }
}

// ---- REQ-012: the cache ----

/// AC-012-1
#[sqlx::test]
async fn a_known_chat_needs_no_query(_pool: PgPoolOptions, options: PgConnectOptions) {
    let (chat_id, stranger) = (some_chat(), some_chat());
    let redis_url = redis_url();
    for overrides in [&[][..], &[("REDIS_URL", redis_url.as_str())][..]] {
        let (app, proxy) = app_with_fragile_database(options.clone(), overrides).await;
        sqlx::query("TRUNCATE bot_users, processed_updates, inbox")
            .execute(&app.pool)
            .await
            .unwrap();
        app.say(&text_update(1, chat_id, "/register"))
            .await
            .unwrap();
        app.say(&text_update(2, stranger, "hello")).await;
        proxy.cut().await;
        // Without a key, only the lookup could need the database.
        for chat_id in [chat_id, 42] {
            assert_eq!(app.send_to(chat_id).await, delivered());
        }
        assert_eq!(app.webhook(&text_update(3, stranger, "again")).await, 200);
        assert_eq!(app.send_to(stranger).await, not_allowed());
    }

    // A second process learns it from Redis, but nothing about strangers.
    let (second, proxy) = app_with_fragile_database(options, &[("REDIS_URL", &redis_url)]).await;
    proxy.cut().await;
    assert_eq!(second.send_to(chat_id).await, delivered());
    assert_eq!(second.send_to(stranger).await, unavailable());
    proxy.restore().await;

    // It also learns about the removal.
    second
        .say(&text_update(4, chat_id, "/unregister"))
        .await
        .unwrap();
    assert_eq!(second.send_to(chat_id).await, not_allowed());
    let mut redis = redis().await;
    let key = |chat_id: i64| format!("vietcalendar-bot:registered:{chat_id}");
    assert_eq!(redis.get::<_, String>(key(chat_id)).await.unwrap(), "0");
    assert!((1..=240).contains(&redis.ttl::<_, i64>(key(chat_id)).await.unwrap()));
    assert!(!redis.exists::<_, bool>(key(stranger)).await.unwrap());
}

/// AC-012-2, INV-6, INV-8
#[sqlx::test]
async fn a_forged_cache_entry_does_not_reach_the_inbox(pool: PgPool) {
    let app = App::start(pool, &[("REDIS_URL", &redis_url())]).await;
    let (chat_id, mut redis) = (some_chat(), redis().await);
    let key = format!("vietcalendar-bot:registered:{chat_id}");
    let () = redis.set_ex(&key, 1, 240).await.unwrap();
    assert_eq!(app.say(&text_update(1, chat_id, "hello")).await, None);
    assert_eq!(app.count_rows().await, 0);
    assert_eq!(app.send_to(chat_id).await, not_allowed());
    assert_eq!(redis.get::<_, String>(&key).await.unwrap(), "0");
}

/// AC-012-2, INV-8
#[sqlx::test]
async fn the_bot_works_while_redis_does_not(pool: PgPool) {
    let url = redis_url();
    let target = url.trim_start_matches("redis://").trim_end_matches('/');
    let proxy = Proxy::start(target.to_owned()).await;
    let through_proxy = format!("redis://127.0.0.1:{}", proxy.port);
    let app = App::start(pool.clone(), &[("REDIS_URL", &through_proxy)]).await;
    let chat_id = some_chat();
    app.say(&text_update(1, chat_id, "/register"))
        .await
        .unwrap();
    assert_eq!(app.send_to(chat_id).await, delivered());

    proxy.cut().await;
    app.say(&text_update(2, chat_id, "/unregister"))
        .await
        .unwrap();
    proxy.restore().await;
    let key = format!("vietcalendar-bot:registered:{chat_id}");
    let old: String = redis().await.get(key).await.unwrap();
    assert_eq!(old, "1", "Redis missed the removal");
    assert_eq!(app.send_to(chat_id).await, not_allowed());

    let without = App::start(pool, &[("REDIS_URL", "redis://127.0.0.1:1")]).await;
    let chat_id = some_chat();
    without
        .say(&text_update(3, chat_id, "/register"))
        .await
        .unwrap();
    assert_eq!(without.send_to(chat_id).await, delivered());
    without
        .say(&text_update(4, chat_id, "/unregister"))
        .await
        .unwrap();
    assert_eq!(without.send_to(chat_id).await, not_allowed());
}
