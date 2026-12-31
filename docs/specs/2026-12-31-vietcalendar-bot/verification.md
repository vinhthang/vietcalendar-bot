# Verification: Agent-agnostic Telegram MCP and REST bridge with VietCalendar lookup

Governing specification: [spec.md](./spec.md)

## Planned checks

### AC-001-1 (REQ-001)

- Method: Integration tests in `tests/integration_test.rs` exercising JSON-RPC 2.0 `initialize`, `ping`, `tools/list`, and `tools/call` (`get_bot_status`, `send_message`, `get_delivery_status`, `list_inbox`, `ack_inbox`) across in-process `stdio` framing, `POST /mcp`, and `GET /mcp/sse` + `POST /mcp/message`, plus parity checks against `/api/v1/*`, `GET /health`, and `/api-docs/openapi.json`.
- Expected outcome: Both MCP transports and REST routes return matching `200 OK` / JSON-RPC result payloads and valid OpenAPI 3.0 tool/route schemas.
- Execution: Not run.

### AC-001-2 (REQ-001)

- Method: Integration tests in `tests/integration_test.rs` sending requests without `Authorization` and with wrong-length / single-bit-flipped Bearer tokens to `/mcp`, `/mcp/sse`, `/mcp/message`, and `/api/v1/messages`, while verifying `GET /health` remains accessible.
- Expected outcome: Every unauthenticated or mismatched protected route returns `401 Unauthorized` with `{ "error": "unauthorized" }` and records zero state mutations or mock Telegram hits.
- Execution: Not run.

### AC-002-1 (REQ-002)

- Method: Unit and integration tests in `src/config.rs`, `src/telegram.rs`, and `tests/integration_test.rs` booting with `TELEGRAM_BOT_TOKEN` unset (`INV-4`) to invoke `get_bot_status` and `send_message`, plus CLI handler tests against a local mock Telegram HTTP server for `check` (`getMe`) and `webhook set|info|delete`.
- Expected outcome: Unconfigured startup enters `mode: "dry_run"`, returns rendered message previews with synthetic IDs and zero outbound Telegram HTTP calls (`INV-4`), and CLI onboarding commands succeed against the mock Telegram API when a token is provided.
- Execution: Not run.

### AC-002-2 (REQ-002)

- Method: Unit and CLI tests in `src/config.rs` and `tests/integration_test.rs` invoking startup with `DRY_RUN=false` and running `check` and `webhook set` with `TELEGRAM_BOT_TOKEN` unset or empty.
- Expected outcome: Each invocation fails fast with a non-zero exit / typed `ConfigError` explicitly naming `TELEGRAM_BOT_TOKEN` and `docs/botfather_setup.md` without panicking.
- Execution: Not run.

### AC-003-1 (REQ-003)

- Method: Unit and integration tests in `src/formatter.rs`, `src/state.rs`, and `tests/integration_test.rs` sending HTML/card messages (`title`, `header`, `text` containing `&`, `<`, `>`, `footer`) with `idempotency_key: "daily-poem:2026-12-31"` (`force: false` twice, then `force: true`) to an allowlisted `chat_id` (`INV-1`, `INV-4`), reloading `STATE_FILE` between calls.
- Expected outcome: First call delivers escaped HTML (`<= 4096` chars) and persists `message_id`; second call (`force: false`) returns `already_delivered` with zero new mock Telegram hits (`INV-1`); third call (`force: true`) dispatches once and updates the persisted `message_id`.
- Execution: Not run.

### AC-003-2 (REQ-003)

- Method: Unit and concurrency tests in `src/formatter.rs`, `src/state.rs`, and `tests/integration_test.rs` testing unallowlisted `chat_id` (`INV-4`), empty and `4097`-char messages, two concurrent `send_message` tasks sharing `(chat_id, idempotency_key)` against a delayed mock Telegram endpoint (`INV-1`), upstream `500` failure rollback, and simulated crash reload discarding `Sending` state (`INV-2`).
- Expected outcome: Rejections return `403`, `400`, `409`, and `502` respectively; concurrent duplicate callers never trigger two upstream sends (`INV-1`); failed or crashed sends leave zero phantom `Delivered` entries (`INV-2`).
- Execution: Not run.

### AC-004-1 (REQ-004)

- Method: Integration tests in `tests/integration_test.rs` posting signed `X-Telegram-Bot-Api-Secret-Token` updates to `POST /telegram/webhook` for `/start`, `/today` (backed by a mock `VIETCALENDAR_URL` returning a 30-day lunar February `LunarDate` and holiday flag), and user text messages followed by `list_inbox` and `ack_inbox` (`INV-3`, `INV-4`).
- Expected outcome: `/today` decodes `LunarDate` without panic and replies with escaped `UTC+7` solar/lunar details; allowlisted user messages appear in `list_inbox` and mark acknowledged on `ack_inbox`.
- Execution: Not run.

### AC-004-2 (REQ-004)

- Method: Unit and integration tests in `src/state.rs` and `tests/integration_test.rs` testing missing/invalid `X-Telegram-Bot-Api-Secret-Token`, duplicate `update_id` replay (`INV-3`), unallowlisted `chat_id` webhook delivery (`INV-4`), `101` sequential inbox messages (`MAX_INBOX_SIZE = 100`, `INV-3`), and mock `VIETCALENDAR_URL` `503`/timeout on `/today`.
- Expected outcome: Bad webhook secrets return `401 Unauthorized`; duplicate `update_id`s and unallowlisted chats return `200 OK` with zero side effects; item `101` evicts the oldest entry leaving `100` items; upstream `/today` failure returns `200 OK` with a graceful fallback reply.
- Execution: Not run.

### AC-005-1 (REQ-005)

- Method: Automated manifest/dependency inspection test in `tests/integration_test.rs` reading `Cargo.toml` and `README.md` to verify zero vendor-specific `Muse AI`, `Claude Duet`, or `Gemini Agent` dependencies and presence of the generic example workflow documentation.
- Expected outcome: `Cargo.toml` contains only vendor-neutral HTTP/MCP/serialization crates and `README.md` documents the generic `vinhthang.dev` + `send_message` example workflow.
- Execution: Not run.

### AC-005-2 (REQ-005)

- Method: Blocked pending REQ-005 [PROVISIONAL] resolution.
- Expected outcome: Deferred until owner selects `Muse AI`, `Claude Duet`, or `Gemini Agent` and defines any required outbound connector contract.
- Execution: Blocked pending REQ-005 [PROVISIONAL] resolution.

## Execution evidence

No checks have been executed.

## Real-world observations

No real-world confirmation has been recorded.
