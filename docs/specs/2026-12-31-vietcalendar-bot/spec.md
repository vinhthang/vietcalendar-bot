# Agent-agnostic Telegram MCP and REST bridge with VietCalendar lookup

- Feature ID: 2026-12-31-vietcalendar-bot
- Type: new feature
- Status: Planning
- First entered In-Testing: Never
- Related specifications: None

## Problem and source intent

The owner requested a new Rust Telegram bot project (`vietcalendar-bot`) initialized in `/Users/thanghoang/github/vietcalendar-bot` with formal specifications first:

- Initial prompt: "I want to build a telegram bot, that could connect to one of my ai agent, the bot will do this job: connect to my viet calendar mcp server to get the vietnamese lunar date, then the agent will post a poem for that day, we will have a specs to this project, init it on my github folder"
- Topology clarification: "the agent likely will be on it own, I will connect later, the agent will control both of the telegram bot, and connect to vietcalendar on my vinhthang.dev for the lunar date"
- Scope refinement: "the agent is not yet clear, it could be muse ai, claude duet, gemini agent. The telegram bot setup or register is not done. The daily poet is an example"

Accordingly, `vietcalendar-bot` must serve as a general-purpose, vendor-neutral Telegram MCP and REST control bridge (with pre-`@BotFather` dry-run support and a built-in `/today` lunar lookup against `vinhthang.dev`), treating daily lunar poetry strictly as one example workflow driven by a future external agent.

## Repository grounding

`/Users/thanghoang/github/vietcalendar-bot` is a newly initialized greenfield Git repository paired with the inspected sibling service `/Users/thanghoang/github/vietcalendar` (`vietcalendar-rs` v0.1.0):

- `vietcalendar/Cargo.toml` and `vietcalendar/src/main.rs` establish the suite baseline: Rust (`Axum 0.8`, `Tokio`, `Clap`, `Serde`, `Chrono`, `Utoipa` Swagger UI on `/swagger-ui`), dynamic `$PORT` binding (`8080` default), and dual execution targets (`serve` HTTP daemon plus `stdio` MCP binary).
- `vietcalendar/src/mcp.rs` implements JSON-RPC 2.0 (`protocolVersion: "2024-11-05"`) over `stdio`, direct `POST /mcp`, and SSE (`GET /mcp/sse` + `POST /mcp/message?sessionId=...`), exposing `get_today_lunar` and `get_year_holidays` anchored to `UTC+7`.
- `vietcalendar/src/models.rs` and `vietcalendar/GEMINI.md` enforce two suite-wide invariants: never store lunar dates in `chrono::NaiveDate` (use `LunarDate { day, month, year, is_leap }`), and never return `Result<Json<T>, String>` from Axum handlers (use typed `AppError` JSON responses).

## Non-goals

- Hardcoding poem-specific MCP tool names, REST endpoints, or persistence records into `vietcalendar-bot`.
- Embedding an LLM client, prompt router, or internal cron scheduler inside `vietcalendar-bot`.
- Re-implementing Jean Meeus solar-to-lunar astronomical conversion locally (owned by `vietcalendar` on `vinhthang.dev`).
- Requiring a live `@BotFather` token or outbound internet access to build, run unit/integration tests, or exercise local `DryRun` previews.

## Requirements

### REQ-001: Vendor-neutral dual-transport MCP and OpenAPI REST control surface

- Source intent: Owner architecture selection ("Expose an MCP server (HTTP /mcp, /mcp/sse, and stdio with Bearer auth — matching vietcalendar) + REST API") and agent-agnostic clarification ("the agent is not yet clear, it could be muse ai, claude duet, gemini agent").
- Statement: THE `vietcalendar-bot` service SHALL expose identical generic Telegram control operations (`get_bot_status`, `send_message`, `get_delivery_status`, `list_inbox`, `ack_inbox`) over `stdio` MCP JSON-RPC 2.0, Bearer-authenticated HTTP MCP (`POST /mcp`, `GET /mcp/sse`, `POST /mcp/message`), and Bearer-authenticated OpenAPI 3.0 REST routes (`/api/v1/*`), alongside unauthenticated `GET /health` and `/swagger-ui`.
- AC-001-1 — Success: JSON-RPC 2.0 `initialize`, `ping`, `tools/list`, and `tools/call` requests return schema-valid responses over both `stdio` and authenticated HTTP `/mcp` / `/mcp/sse`, and match the behavior and OpenAPI 3.0 schema of `/api/v1/*` and `GET /health`.
- AC-001-2 — Boundary/failure: IF an HTTP request to `/mcp`, `/mcp/sse`, `/mcp/message`, or `/api/v1/*` omits `Authorization: Bearer` or supplies a token mismatching `MCP_AUTH_TOKEN` (compared in constant time), THEN `vietcalendar-bot` SHALL return `401 Unauthorized` with `{ "error": "unauthorized" }` without mutating state or invoking Telegram.

### REQ-002: Pre-BotFather dry-run mode and Telegram onboarding CLI

- Source intent: Owner constraint ("The telegram bot setup or register is not done").
- Statement: WHEN `TELEGRAM_BOT_TOKEN` is unset (unless `DRY_RUN=false` is explicitly configured) or `DRY_RUN=true`, THE `vietcalendar-bot` service SHALL operate in `dry_run` mode and provide CLI onboarding subcommands (`check` and `webhook set|info|delete`) for post-`@BotFather` activation.
- AC-002-1 — Success: In `dry_run` mode, `get_bot_status` reports `mode: "dry_run"` and `telegram_configured: false`, `send_message` validates inputs and returns the rendered message preview with a deterministic synthetic `dry_run` message identifier and zero outbound Telegram HTTP calls, and once a token is supplied `check` and `webhook set|info|delete` invoke Telegram `getMe`, `setWebhook`, `getWebhookInfo`, and `deleteWebhook`.
- AC-002-2 — Boundary/failure: IF `DRY_RUN=false` is set or `check` / `webhook` subcommands are invoked while `TELEGRAM_BOT_TOKEN` is missing or empty, THEN `vietcalendar-bot` SHALL exit or fail fast with a non-zero diagnostic naming `TELEGRAM_BOT_TOKEN` and referencing the `@BotFather` setup guide without panicking.

### REQ-003: Generic allowlisted messaging and idempotent delivery ledger

- Source intent: Owner requirement that external agents publish daily or on-demand updates safely ("The daily poet is an example") with duplicate-delivery protection and chat allowlisting.
- Statement: WHEN `send_message` is invoked via MCP or REST, THE `vietcalendar-bot` service SHALL validate the target `chat_id` against `TELEGRAM_ALLOWED_CHAT_IDS`, format plain text or escaped Telegram HTML (with optional `title`, `header`, and `footer` card sections), enforce `idempotency_key` deduplication across an atomic JSON state ledger, and dispatch via Telegram `sendMessage` in `live` mode (or preview in `dry_run` mode).
- AC-003-1 — Success: A valid `send_message` call to an allowlisted `chat_id` escapes HTML (`&`, `<`, `>`), delivers (or previews in `dry_run` mode) a message of at most `4096` characters, persists `(chat_id, idempotency_key)` when `idempotency_key` is provided, returns `already_delivered` with the existing `message_id` and zero extra Telegram API calls when repeated with `force: false`, and re-sends while updating the stored `message_id` when `force: true`.
- AC-003-2 — Boundary/failure: IF `chat_id` is absent from `TELEGRAM_ALLOWED_CHAT_IDS`, rendered text is empty or exceeds `4096` characters, an identical `(chat_id, idempotency_key)` send is currently in flight (`force: false`), or Telegram returns an HTTP/API error, THEN `vietcalendar-bot` SHALL reject the call (`403`, `400`, `409`, or `502` / JSON-RPC error) and release any in-flight claim without persisting a `delivered` record.

### REQ-004: Scale-to-zero Telegram webhook, built-in today lunar lookup, and bounded inbox

- Source intent: Owner selection of scale-to-zero Telegram webhook handling (`/start`, `/today` via `vinhthang.dev`, and bounded MCP inbox buffering for external agents).
- Statement: WHEN Telegram posts an update to `POST /telegram/webhook` with a valid `X-Telegram-Bot-Api-Secret-Token`, THE `vietcalendar-bot` service SHALL reply to `/start` and `/today` (querying `VIETCALENDAR_URL` for Vietnam `UTC+7` solar/lunar date and holiday status) for allowlisted chats, and buffer other allowlisted text messages into an `update_id`-deduplicated bounded FIFO inbox (`MAX_INBOX_SIZE = 100`) accessible via `list_inbox` and `ack_inbox`.
- AC-004-1 — Success: Valid webhook requests for `/today` decode `LunarDate` (`day`, `month`, `year`, `is_leap`) and holiday status from `VIETCALENDAR_URL` without using `chrono::NaiveDate` for lunar fields and send an escaped HTML reply; non-command messages from allowlisted chats are stored once per `update_id` and transition cleanly upon `ack_inbox`.
- AC-004-2 — Boundary/failure: IF `X-Telegram-Bot-Api-Secret-Token` is missing or invalid, THEN `POST /telegram/webhook` SHALL return `401 Unauthorized`; IF `update_id` was already processed, `chat_id` is unallowlisted, `inbox` exceeds `100` entries, or `VIETCALENDAR_URL` fails during `/today`, THEN `vietcalendar-bot` SHALL respectively no-op (`200 OK`), ignore the unallowlisted chat (`200 OK`), evict the oldest inbox item, or send a graceful degraded notice (`200 OK`) so Telegram does not retry-storm.

### REQ-005: Vendor-specific outbound AI agent connector [PROVISIONAL]

- Source intent: Owner deferral ("the agent is not yet clear, it could be muse ai, claude duet, gemini agent").
- Open question: Which concrete AI agent platform (`Muse AI`, `Claude Duet`, or `Gemini Agent`) will be selected, and does it require an outbound push/webhook adapter beyond `vietcalendar-bot`'s inbound MCP and OpenAPI REST interfaces?
- Owner deferral: Deferred by owner during 2026-12-31 planning review ("the agent is not yet clear, it could be muse ai, claude duet, gemini agent").
- Blocked scope: `AC-005-2` and `Task 5` (any vendor-specific outbound callback client, auth handshake, or agent plugin manifest).
- Statement: WHERE no specific AI agent vendor has been selected yet, THE `vietcalendar-bot` service SHALL keep its core runtime free of vendor-specific agent SDKs while reserving a future outbound agent notification seam.
- AC-005-1 — Success: `Cargo.toml` and core runtime modules contain zero vendor-specific `Muse AI`, `Claude Duet`, or `Gemini Agent` dependencies, and `README.md` documents how any MCP/REST agent executes an example workflow (such as a daily lunar poem using `vinhthang.dev` + `send_message`).
- AC-005-2 — Deferred [PROVISIONAL]: Outbound event push or native connector packaging for the chosen agent runtime (`Muse AI`, `Claude Duet`, or `Gemini Agent`); blocked until owner selects the target agent.

## Assumptions and owner-deferred questions

- Reversible assumption: Default `VIETCALENDAR_URL` points to `https://vietcalendar.vinhthang.dev` and queries `POST /mcp` (`get_today_lunar`) with fallback to `GET /`, configurable via environment variable.
- Reversible assumption: `STATE_FILE` defaults to `data/state.json` using write-temp-and-rename persistence, and supports ephemeral in-memory operation when `STATE_FILE` is set to empty/`none` on stateless Cloud Run deployments.
- Owner-deferred question: Concrete AI agent vendor selection (`Muse AI` vs. `Claude Duet` vs. `Gemini Agent`) — see [REQ-005](#req-005-vendor-specific-outbound-ai-agent-connector-provisional).

## Approvals and lifecycle history

No approval or lifecycle transition has been recorded yet.
