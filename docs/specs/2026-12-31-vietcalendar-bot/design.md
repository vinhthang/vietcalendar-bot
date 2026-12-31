# Design: Agent-agnostic Telegram MCP and REST bridge with VietCalendar lookup

Sources: [spec.md](./spec.md), [decisions.md](./decisions.md)

## Components

| Requirement / AC | Path and symbol | Responsibility / change |
| --- | --- | --- |
| REQ-002 / AC-002-1, AC-002-2, REQ-005 / AC-005-1 | `Cargo.toml` (new), `.env.example` (new), `src/lib.rs` (new), `src/config.rs` (new), `src/models.rs` (new), `src/error.rs` (new) | Define lean Rust crate dependencies (`axum`, `tokio`, `reqwest`, `serde`, `serde_json`, `chrono`, `clap`, `utoipa`, `tracing`), `BotMode` (`DryRun` vs. `Live`) startup resolution, `LunarDate` (`day`, `month`, `year`, `is_leap` without `chrono::NaiveDate`), and `AppError` JSON responses. |
| REQ-003 / AC-003-1, AC-003-2, REQ-004 / AC-004-1, AC-004-2 | `src/formatter.rs` (new), `src/state.rs` (new) | Escape Telegram HTML (`&`, `<`, `>`), render optional `title`/`header`/`footer` card framing within `4096` characters, and manage `RwLock<BotState>` (`(Absent, Sending, Delivered)` idempotency ledger + `100`-entry `update_id`-deduplicated FIFO inbox) with write-temp-and-rename `STATE_FILE` snapshots. |
| REQ-002 / AC-002-1, AC-002-2, REQ-003 / AC-003-1, AC-003-2, REQ-004 / AC-004-1, AC-004-2 | `src/telegram.rs` (new), `src/vietcalendar.rs` (new), `docs/botfather_setup.md` (new) | Implement concrete `TelegramClient` (`DryRun` preview vs. `Live` HTTP `getMe`, `sendMessage`, `setWebhook`, `getWebhookInfo`, `deleteWebhook`), `VietCalendarClient` querying `VIETCALENDAR_URL` for `UTC+7` `/today` lunar data, and `@BotFather` registration runbook. |
| REQ-001 / AC-001-1, AC-001-2, REQ-002 / AC-002-1, AC-002-2, REQ-003 / AC-003-1, AC-003-2, REQ-004 / AC-004-1, AC-004-2, REQ-005 / AC-005-1 | `src/mcp.rs` (new), `src/handlers.rs` (new), `src/main.rs` (new), `src/bin/vietcalendar-bot-mcp.rs` (new), `tests/integration_test.rs` (new), `Dockerfile` (new), `README.md` | Wire JSON-RPC 2.0 MCP tools (`get_bot_status`, `send_message`, `get_delivery_status`, `list_inbox`, `ack_inbox`) across `stdio`, `POST /mcp`, and `GET /mcp/sse`, constant-time Bearer auth middleware, OpenAPI `/api/v1/*` + `/swagger-ui`, `POST /telegram/webhook`, CLI subcommands (`serve`, `mcp`, `check`, `webhook`), and container image. |
| REQ-005 / AC-005-2 | `src/agent_connector.rs` (new) | Reserved seam for vendor-specific outbound agent notification once owner selects `Muse AI`, `Claude Duet`, or `Gemini Agent` (`BLOCKED` pending `REQ-005 [PROVISIONAL]`). |

## Interfaces and flow

### Core MCP Tools and REST Mapping

| MCP Tool (`tools/call`) | OpenAPI REST Route | Input Contract | Output Contract |
| --- | --- | --- | --- |
| `get_bot_status` | `GET /api/v1/status` (and public `GET /health`) | `{}` | `{ mode: "dry_run" \| "live", telegram_configured: bool, allowed_chats_count: usize, inbox_pending: usize, vietcalendar_url: String }` |
| `send_message` | `POST /api/v1/messages` | `{ chat_id?: i64, text: String, format?: "plain" \| "html", title?: String, header?: String, footer?: String, reply_to_message_id?: i64, message_thread_id?: i64, idempotency_key?: String, force?: bool }` | `{ status: "delivered" \| "dry_run_preview" \| "already_delivered", chat_id: i64, message_id: i64, rendered_text: String, idempotency_key?: String }` |
| `get_delivery_status` | `GET /api/v1/deliveries/{key}?chat_id=...` | `{ idempotency_key: String, chat_id?: i64 }` | `{ status: "delivered" \| "sending" \| "not_found", message_id?: i64, delivered_at?: String }` |
| `list_inbox` | `GET /api/v1/inbox?include_acked=false&limit=50` | `{ include_acked?: bool, limit?: usize }` | `{ items: Vec<InboxItem>, total_buffered: usize }` |
| `ack_inbox` | `POST /api/v1/inbox/{update_id}/ack` | `{ update_id: i64 }` | `{ update_id: i64, acknowledged: bool }` |

### Stateful Invariants and Transition Matrix

- INV-1: For any `(chat_id, idempotency_key)` currently in `Sending` or `Delivered` state, `send_message` with `force == false` never opens or sends an outbound Telegram `sendMessage` request (`Sending` returns `409 Conflict` / JSON-RPC `-32009`; `Delivered` returns idempotent `already_delivered` with the recorded `message_id`).
- INV-2: Failed outbound Telegram `sendMessage` calls (`4xx`, `5xx`, or network timeout) roll an in-flight `Sending` claim back to `Absent` (or restore the previous `Delivered(old_id)` record when a `force == true` overwrite fails), and loading `STATE_FILE` after a mid-transition crash drops transient `Sending` claims so retries never deadlock.
- INV-3: Every inbound Telegram `update_id` on `POST /telegram/webhook` is processed at most once, and `inbox.len() <= 100` (`MAX_INBOX_SIZE`) holds after every insertion by evicting the oldest entry (preferring acknowledged items first, then oldest FIFO).
- INV-4: When `BotMode::DryRun` is active, zero outbound Telegram Bot API HTTP requests are made; across both `DryRun` and `Live` modes, only `chat_id`s present in `TELEGRAM_ALLOWED_CHAT_IDS` may receive outbound messages or append to `inbox`.

| State (`(chat_id, key)` / `update_id`) | Event | Next State | Observable Effect |
| --- | --- | --- | --- |
| `Absent` | `send_message(force=false \| true)` (allowlisted, valid bounds) | `Sending(None)` | Acquire per-key in-memory claim; dispatch `Live` Telegram `sendMessage` or synthesize `DryRun` preview. |
| `Sending(prior)` | `send_message(force=false \| true)` (concurrent duplicate) | `Sending(prior)` | Reject immediately with `409 Conflict` / JSON-RPC `-32009` (`INV-1`); zero duplicate upstream calls. |
| `Sending(_)` | `delivery_ok(msg_id)` | `Delivered(msg_id)` | Persist snapshot atomically (`*.tmp` + `rename` to `STATE_FILE`) and return `delivered` / `dry_run_preview`. |
| `Sending(prior)` | `delivery_err(upstream_err)` | `Absent` or `Delivered(prior_id)` | Release claim (`INV-2`), skip snapshot write, return `502 Bad Gateway` / JSON-RPC `-32052`. |
| `Sending(prior)` | `process_crash_reload` | `Absent` or `Delivered(prior_id)` | Only committed `Delivered` records exist in `STATE_FILE` (`INV-2`); subsequent retry proceeds cleanly. |
| `Delivered(msg_id)` | `send_message(force=false)` | `Delivered(msg_id)` | Return `already_delivered` with `msg_id` (`INV-1`); zero upstream calls. |
| `Delivered(old_id)` | `send_message(force=true)` | `Sending(Some(old_id))` | Claim overwrite slot and dispatch fresh delivery; updates to `Delivered(new_id)` only on `delivery_ok`. |
| `Webhook::Unseen` | `POST /telegram/webhook` (`/today`, valid secret, allowlisted) | `Webhook::Seen` | Query `VIETCALENDAR_URL`, decode `LunarDate`, reply (or preview in `DryRun`), record `update_id` (`INV-3`). |
| `Webhook::Unseen` | `POST /telegram/webhook` (user text, valid secret, allowlisted) | `Webhook::Seen` | Evict oldest if `inbox.len() == 100`, push `InboxItem { acked: false }`, persist snapshot (`INV-3`, `INV-4`). |
| `Webhook::Seen` | `POST /telegram/webhook` (duplicate `update_id`) | `Webhook::Seen` | Return `200 OK` immediately without duplicate reply or inbox insertion (`INV-3`). |

## Boundaries and recovery

- **HTTP Auth & Webhook Secret Verification:** Compare `Authorization: Bearer` against `MCP_AUTH_TOKEN` and `X-Telegram-Bot-Api-Secret-Token` against `TELEGRAM_WEBHOOK_SECRET` using constant-time byte comparison (`subtle` or fixed-length XOR accumulator) so timing side channels do not leak token prefixes; return `401 Unauthorized` on mismatch.
- **Pre-`@BotFather` Startup Guard:** `BotConfig::from_env()` enters `BotMode::DryRun` automatically when `TELEGRAM_BOT_TOKEN` is unset and `DRY_RUN` is unset or `true`. Setting `DRY_RUN=false` or running `vietcalendar-bot check` / `vietcalendar-bot webhook ...` without `TELEGRAM_BOT_TOKEN` returns a descriptive `ConfigError::MissingTelegramToken` referencing `docs/botfather_setup.md`.
- **HTML & Length Safety:** Escape `&`, `<`, and `>` in `title`, `header`, `footer`, and plain-mode `text` (while validating tag balance or escaping untrusted fragments in `html` card wrappers) and verify `rendered_text.chars().count() <= 4096` before acquiring any `Sending` claim.
- **Upstream `vinhthang.dev` Degradation on `/today`:** Use a bounded `3s` HTTP timeout against `VIETCALENDAR_URL`; if unreachable or non-`200`, send a polite degraded status message (when in `Live` mode) and return `200 OK` to Telegram so webhook delivery does not enter an exponential retry loop.

## Dependencies and unresolved design work

- `REQ-005 [PROVISIONAL]` (`AC-005-2`): Outbound agent notification protocol remains intentionally unimplemented until the owner chooses among `Muse AI`, `Claude Duet`, and `Gemini Agent`. Inbound MCP (`stdio`, `/mcp`, `/mcp/sse`) and OpenAPI (`/api/v1/*`) cover agent-initiated control without blocking `REQ-001..REQ-004`.
