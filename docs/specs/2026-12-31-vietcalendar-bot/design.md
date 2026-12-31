# Design: Agent-agnostic Telegram MCP and REST bridge with VietCalendar lookup

Sources: [spec.md](./spec.md), [decisions.md](./decisions.md)

## Components

| Requirement / AC | Path and symbol | Responsibility / change |
| --- | --- | --- |
| REQ-001 / AC-001-2, REQ-002 / AC-002-1, AC-002-2, REQ-005 / AC-005-1, REQ-006 / AC-006-2 | `Cargo.toml`, `Cargo.lock`, `.env.example`, `src/lib.rs`, `src/config.rs`, `src/models.rs`, `src/error.rs`, `tests/dependency_policy.rs` | Declare all dependencies once (`axum`, `tokio`, `rmcp`, `sqlx`, `reqwest`, `serde`, `serde_json`, `time`, `clap`, `utoipa`, `utoipa-swagger-ui`, `subtle`, `uuid`, `tracing`, `tracing-subscriber`). `time` replaces `chrono`, which is unmaintained (`RUSTSEC-2026-0543`). Resolve and validate configuration, define shared types including `LunarDate`, and map `AppError` to one JSON error body. |
| REQ-003 / AC-003-1..AC-003-5, REQ-004 / AC-004-3, REQ-006 / AC-006-1 | `src/formatter.rs`, `src/store.rs`, `migrations/0001_init.sql` | Render and measure messages. Own every SQL statement: delivery claims, processed updates, and the inbox. |
| REQ-002 / AC-002-3, REQ-003 / AC-003-3, AC-003-4, REQ-004 / AC-004-1, AC-004-4 | `src/telegram.rs`, `src/vietcalendar.rs`, `docs/botfather_setup.md` | Call the Telegram Bot API and classify each result as accepted, rejected, unreachable, or unconfirmed. Call `get_today_lunar` and decode its nested JSON. Document bot registration. |
| REQ-001 / AC-001-1..AC-001-3, REQ-003 / AC-003-1..AC-003-5, REQ-004 / AC-004-1..AC-004-4, REQ-006 / AC-006-3 | `src/service.rs`, `src/mcp.rs`, `src/handlers.rs`, `tests/common/mod.rs`, `tests/integration_test.rs` | `service.rs` implements the five operations once. `mcp.rs` exposes them as `rmcp` tools, and `handlers.rs` as REST routes plus the webhook, `/health`, and OpenAPI. |
| REQ-001 / AC-001-2, AC-001-4, REQ-002 / AC-002-2..AC-002-4, REQ-006 / AC-006-2 | `src/main.rs`, `src/remote.rs`, `tests/cli_test.rs` | Subcommands `serve` (default), `mcp`, `check`, and `webhook set\|info\|delete`. `remote.rs` is the REST client used by `mcp`. |
| REQ-005 / AC-005-1, REQ-006 / AC-006-1 | `Dockerfile`, `.dockerignore`, `docs/deployment.md`, `README.md` | Non-root `linux/arm64` image, cluster setup steps for the owner including the `arm64` node selector, and the example agent workflow. |
| REQ-006 / AC-006-1 | `.github/workflows/ci.yml` | On an `arm64` runner, lint and test every push to `main`, version tag, and pull request. Except for pull requests, publish the image to `ghcr.io` and check its architecture and user. |
| REQ-005 / AC-005-2 | `src/agent_connector.rs` (new) | `BLOCKED` pending `REQ-005 [PROVISIONAL]`; not created until the owner selects a vendor. |

`service.rs`, `store.rs`, `formatter.rs`, and `models.rs` do not import `mcp.rs`, `handlers.rs`, or `main.rs`.

## Interfaces and flow

### Configuration

| Variable | Used by | Rule |
| --- | --- | --- |
| `DATABASE_URL` | `serve` | Required. Never logged. |
| `MCP_AUTH_TOKEN` | `serve`, `mcp` | Required, non-empty. |
| `PUBLIC_HOSTS` | `serve` | Comma-separated `Host` values accepted on `/mcp` besides loopback. Default empty. |
| `TELEGRAM_BOT_TOKEN`, `DRY_RUN` | `serve`, `check`, `webhook` | Empty token counts as unset, like every empty or whitespace-only value. `DRY_RUN` accepts `true`, `false`, or unset; anything else is a configuration error. Token set and `DRY_RUN` unset means `live`. |
| `TELEGRAM_ALLOWED_CHAT_IDS`, `TELEGRAM_CHAT_ID` | `serve` | Comma-separated integers; an unparsable entry is a configuration error, and an empty list rejects every chat. The default chat is checked against the same list. |
| `TELEGRAM_WEBHOOK_SECRET` | `serve`, `webhook set` | Unset or empty: every webhook request gets `401`. |
| `VIETCALENDAR_URL` | `serve` | Default `https://vietcalendar.vinhthang.dev`. |
| `TELEGRAM_API_URL` | `serve`, `check`, `webhook` | Default `https://api.telegram.org`. Tests point it at a mock; it also allows a self-hosted Bot API server. |
| `BOT_URL` | `mcp` | Base URL of the running service. Default `http://127.0.0.1:8080`. |
| `PORT` | `serve` | Default `8080`. |

### Operations

| Tool | REST route | Input | Output |
| --- | --- | --- | --- |
| `get_bot_status` | `GET /api/v1/status` | `{}` | `{ mode: "dry_run" \| "live", telegram_configured, allowed_chats_count, storage_ok, inbox_pending?, vietcalendar_url }` |
| `send_message` | `POST /api/v1/messages` | `{ text, chat_id?, format?: "plain" \| "html", title?, header?, footer?, reply_to_message_id?, message_thread_id?, idempotency_key?, force? }` | `{ status: "delivered" \| "dry_run_preview" \| "already_delivered", chat_id, message_id, rendered_text?, idempotency_key? }` |
| `get_delivery_status` | `GET /api/v1/deliveries/{key}?chat_id=` | `{ idempotency_key, chat_id? }` | `{ status: "delivered" \| "sending" \| "unknown" \| "not_found", message_id?, delivered_at? }` |
| `list_inbox` | `GET /api/v1/inbox?include_acked=false&limit=50` | `{ include_acked?, limit? }` | `{ items: InboxItem[], total_buffered }` |
| `ack_inbox` | `POST /api/v1/inbox/{update_id}/ack` | `{ update_id }` | `{ update_id, acknowledged: true }` |

- `InboxItem` is `{ update_id, chat_id, message_id, message_thread_id?, sender_id?, sender_name?, text, sent_at, acked }`.
- `total_buffered` counts every inbox row, and `inbox_pending` counts the unacknowledged ones. Requests with unknown fields are rejected, so a misspelled `idempotency_key` cannot silently disable duplicate protection.
- `rendered_text` is omitted for `already_delivered`. `idempotency_key` is 1–200 characters without control characters, and not `.` or `..`, which a URL path cannot carry. The key identifies one post per chat, so posting to several topics of one chat needs a key per topic.
- `GET /health` returns `{ "status": "ok" }` and nothing else. `/swagger-ui` and `/api-docs/openapi.json` are public.
- Messages are sent with `parse_mode: "HTML"`: bold `title`, then `header`, `text`, and `footer`, separated by blank lines, omitting absent parts.

### Errors

REST returns the status with `{ "error": "<code>", "message": "<detail>" }`. MCP returns the same body as a tool result with `isError: true`, so the agent's model can read it; JSON-RPC errors are used only for protocol faults such as an unknown tool. The `401` body is `{ "error": "unauthorized" }`.

Over `stdio`, the answer from the service can also be lost on the way, usually because of a proxy. For `send_message`, a lost connection, an unreadable `2xx`, or a `5xx` that is not from the service becomes `delivery_unknown`, because the message may have been posted. `service_unavailable` means that nothing was sent: the connection failed, or a proxy refused with a `4xx`. The other operations always report `service_unavailable`.

| Status | Codes |
| --- | --- |
| `400` | `invalid_request` (including undecodable JSON bodies) |
| `401`, `403`, `404` | `unauthorized`, `chat_not_allowed`, `not_found` |
| `409` | `delivery_in_progress`, `delivery_unknown` |
| `502` | `telegram_rejected`, `telegram_unreachable` (with `retry_after` when Telegram gives one) |
| `503`, `504` | `storage_unavailable`, `delivery_unknown` |

### Storage

`serve` runs the embedded `sqlx` migrations at startup. All times come from the database clock.

```sql
CREATE TABLE deliveries (
  mode            text        NOT NULL CHECK (mode IN ('dry_run', 'live')),
  chat_id         bigint      NOT NULL,
  idempotency_key text        NOT NULL,
  status          text        NOT NULL CHECK (status IN ('sending', 'delivered', 'unknown')),
  prior_status    text        CHECK (prior_status IN ('delivered', 'unknown')),
  message_id      bigint,
  claim_id        uuid        NOT NULL,
  claimed_at      timestamptz NOT NULL,
  delivered_at    timestamptz,
  PRIMARY KEY (mode, chat_id, idempotency_key)
);
CREATE TABLE processed_updates (
  update_id   bigint      PRIMARY KEY,
  received_at timestamptz NOT NULL DEFAULT now()
);
CREATE TABLE inbox (
  update_id         bigint      PRIMARY KEY,
  chat_id           bigint      NOT NULL,
  message_id        bigint      NOT NULL,
  message_thread_id bigint,
  sender_id         bigint,
  sender_name       text,
  text              text        NOT NULL,
  sent_at           timestamptz NOT NULL,
  acked_at          timestamptz
);
```

### Keyed send

1. Validate chat, text, and limits. Nothing is written on failure.
2. Claim: insert the row as `sending` with a new `claim_id`, or lock the existing row and apply the table below. Commit before contacting Telegram.
3. In a task that outlives the caller's connection, so a disconnect cannot hide the outcome, call `sendMessage` with a 5-second connect limit and a 10-second total limit. In `dry_run` mode, skip the call and use `message_id: -1`.
4. Record the result with `UPDATE` or `DELETE` restricted to this `claim_id`.

If step 2 fails, the claim may still have been committed with only the answer lost. The service then releases that `claim_id` once, within 2 seconds, so an unused claim does not block the key.

A `sending` row whose `claimed_at` is more than 60 seconds old counts as `unknown` wherever it is read, so a crash needs no cleanup job. A send without a key skips the ledger and does not need the database.

### Invariants and transitions

- INV-1: For one `(mode, chat_id, idempotency_key)`, at most one claim is active, and with `force: false` no Telegram request starts while the row is `sending`, `delivered`, or `unknown`.
- INV-2: The claim is committed before the Telegram request starts, and it is released only when Telegram certainly did not accept the message: a `4xx` answer, a connection that was never established, or a request that was never started because claiming failed.
- INV-3: Each `update_id` takes effect at most once, and the inbox holds at most 100 rows after every commit, including concurrent ones.
- INV-4: In `dry_run` mode, `serve` sends no Telegram request. In both modes, only allowlisted chats receive messages or appear in the inbox.
- INV-5: Only `serve` opens a database connection, and no durable state exists outside PostgreSQL.

| State | Event | Next state | Effect |
| --- | --- | --- | --- |
| `Absent` | `send_message` | `Sending` | Insert the claim, then call Telegram or build the preview. |
| `Sending` (up to 60 s old) | `send_message`, any `force` | `Sending` | `409` `delivery_in_progress`; no Telegram call (`INV-1`). |
| `Sending` | Telegram accepts | `Delivered(new_id)` | Store `message_id` and `delivered_at`; return `delivered` or `dry_run_preview`. |
| `Sending` | `4xx`, or never connected | `Absent`, or the prior state after a forced send | Delete the row or restore `prior_status`; return `502` (`INV-2`). |
| `Sending` | Timeout, lost connection, or `5xx` | `Unknown` | Return `504` `delivery_unknown`. |
| `Sending` | The claim's `COMMIT` answer is lost | `Absent`, or the prior state after a forced send | Release the unused claim; return `503`. If the release fails too, the key reads as `unknown` after 60 s (`INV-2`). |
| `Sending` | Telegram accepts, but recording fails | `Sending`, then `Unknown` after 60 s | Log the `message_id`; return `504` `delivery_unknown`. |
| `Sending` | Crash at any point | `Unknown` after 60 s | No action needed; later calls read it as `unknown`. |
| `Delivered(id)` | `send_message`, `force: false` | `Delivered(id)` | `already_delivered` with `id`; no Telegram call (`INV-1`). |
| `Unknown` | `send_message`, `force: false` | `Unknown` | `409` `delivery_unknown`; no Telegram call (`INV-1`). |
| `Delivered(id)`, `Unknown` | `send_message`, `force: true` | `Sending` with `prior_status` | New `claim_id`; a late result from the earlier claim matches no row and is ignored. |
| Update not seen | Text message | Seen | One transaction, under the lock described below: record `update_id`, insert the inbox row, and evict above 100. |
| Update not seen | `/start` or `/today` | Seen | Record `update_id` and commit, then reply. A crash before the reply loses that reply, and the user can ask again. |
| Update seen | Same `update_id`, including concurrently | Seen | The primary key rejects the insert; `200` with no effect (`INV-3`). |

The inbox transaction takes a PostgreSQL advisory lock, because two concurrent inserts could otherwise each count 100 rows and leave 101. Every transaction that records an update also deletes `processed_updates` rows older than 7 days.

## Boundaries and recovery

- **Bearer and webhook secrets:** Compared with `subtle` in constant time. The Bearer check runs before `rmcp`, so an unauthenticated `/mcp` request always gets `401`. There is no CORS layer.
- **Unsupported MCP versions:** `rmcp` answers with plain text when only the `MCP-Protocol-Version` header names the version, so `handlers.rs` replaces that answer with the JSON-RPC error. An `initialize` request that proposes an unknown version is negotiated to a supported one, as the protocol requires.
- **MCP server settings:** `legacy_session_mode: false` and `json_response: true`, so older clients work without server-side sessions; loopback plus `PUBLIC_HOSTS` as allowed hosts; and `enforce_origin_validation` with an empty list, which rejects every `Origin`.
- **Webhook answers:** `401` for a bad secret; `503` only when an update from an allowlisted chat could not be recorded; `200` for everything else, including bodies that are not a recognizable text message.
- **Calendar lookup:** 3-second total limit. The result is decoded from `result.content[0].text`; a JSON-RPC `error` arrives with HTTP `200` and counts as a failure.
- **Commands for other bots:** `/today@name` is answered only when `name` is this bot's username, ignoring case; otherwise the message is stored like any other text. The service learns its username with one `getMe` call when it first needs it. If that call fails, or in `dry_run` mode, it answers any name.
- **Database:** Startup waits up to 10 seconds for a connection and up to 30 seconds for the migrations, then exits. At runtime the pool waits up to 3 seconds for a connection before returning `503`, and reconnects by itself. Connection errors are reported without the URL.
- **Shutdown:** On `SIGTERM`, stop accepting requests and allow 15 seconds for those in progress, including sends whose callers have disconnected. Any send cut off after that becomes `Unknown`.
- **Kubernetes probes:** `GET /health` does not check the database, so a PostgreSQL restart does not restart the bot.

## Dependencies and unresolved design work

- `REQ-005 [PROVISIONAL]` (`AC-005-2`): The outbound agent notification protocol stays undesigned until the owner chooses among `Muse AI`, `Claude Duet`, and `Gemini Agent`. It does not block the other requirements.
- Before activation, the owner provides the database and role, the Secret keys, and the public route, then enables the service in the `fleet` chart, as described in `docs/deployment.md`.
