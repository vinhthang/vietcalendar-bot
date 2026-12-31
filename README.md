# VietCalendar-Bot (`vietcalendar-bot`)

Agent-agnostic **Telegram Model Context Protocol (MCP) & OpenAPI REST Bridge** built in Rust (`Axum` + `Tokio`), designed to pair with **VietCalendar** on `vinhthang.dev`.

> [!NOTE]
> **Current Lifecycle State: `Phase A — Planning`**
> Specification package [`docs/specs/2026-12-31-vietcalendar-bot/spec.md`](docs/specs/2026-12-31-vietcalendar-bot/spec.md) has passed normative and design readiness gates (`Status: Planning`). Phase B Rust implementation has not been executed yet.

---

## Architecture Highlights

- **Vendor-Neutral Agent Control (`MCP` + `REST`):** Any MCP- or HTTP-capable AI agent (`Muse AI`, `Claude Duet`, `Gemini Agent`, Claude Desktop, Codex, Antigravity) can attach `vietcalendar-bot` via `stdio` (`vietcalendar-bot-mcp`), remote HTTP (`POST /mcp`, `GET /mcp/sse`), or OpenAPI 3.0 REST (`/api/v1/*`).
- **Pre-`@BotFather` `DryRun` Mode:** Starts cleanly before Telegram bot registration is completed (`TELEGRAM_BOT_TOKEN` unset), validating chat allowlists, HTML escaping, `4096`-character bounds, and `idempotency_key` deduplication locally with rendered message previews.
- **Generic Idempotent Messaging:** `send_message` accepts an optional `idempotency_key` (for example, `"daily-poem:2026-12-31"` or `"holiday-reminder:2027-01-01"`) so scheduled agent runs never double-post.
- **Scale-to-Zero Telegram Webhook & Built-In `/today`:** `POST /telegram/webhook` handles `/start` and `/today` (querying `VIETCALENDAR_URL` on `vinhthang.dev` for today's Vietnam `UTC+7` solar/lunar date and holiday flag) and buffers allowlisted user messages into a bounded FIFO inbox (`list_inbox` / `ack_inbox`).

---

## Planned Environment Configuration

| Variable | Required | Default | Description |
| :--- | :---: | :--- | :--- |
| `PORT` | No | `8080` | HTTP bind port (`0.0.0.0:$PORT`, Cloud Run compatible). |
| `DRY_RUN` | No | Auto (`true` if token unset) | Run without calling live Telegram APIs (`true` / `false`). |
| `TELEGRAM_BOT_TOKEN` | Live mode only | Unset | Bot token issued by `@BotFather`. |
| `TELEGRAM_CHAT_ID` | No | Unset | Default target chat/channel ID when `chat_id` is omitted. |
| `TELEGRAM_ALLOWED_CHAT_IDS` | Yes (for sends) | Empty | Comma-separated allowlist of permitted Telegram chat IDs. |
| `TELEGRAM_WEBHOOK_SECRET` | Webhook mode | Unset | Secret verified against `X-Telegram-Bot-Api-Secret-Token`. |
| `MCP_AUTH_TOKEN` | HTTP mode | Required on `serve` | Bearer token protecting HTTP `/mcp*` and `/api/v1/*`. |
| `VIETCALENDAR_URL` | No | `https://vietcalendar.vinhthang.dev` | Upstream `vietcalendar` base URL for built-in `/today` lookup. |
| `STATE_FILE` | No | `data/state.json` | Atomic JSON snapshot path for delivery ledger and bounded inbox. |

---

## Example End-to-End Agent Workflow: Daily Lunar Poem

`vietcalendar-bot` stays domain-generic; creative workflows live in your chosen AI agent:

1. **Query Lunar Context:** Your AI agent calls `get_today_lunar` (and optionally `get_year_holidays`) on your `vinhthang.dev` `vietcalendar` MCP server.
2. **Compose Content:** The agent writes a Vietnamese poem or daily reflection tailored to that lunar date and any holiday.
3. **Publish Idempotently:** The agent calls `send_message` on `vietcalendar-bot` with `title`, `text`, `format: "html"`, and `idempotency_key: "daily-poem:2026-12-31"`, preventing duplicate posts across retries.

---

## Specifications & Governance

- Feature Catalog: [`docs/specs/INDEX.md`](docs/specs/INDEX.md)
- Active Package: [`docs/specs/2026-12-31-vietcalendar-bot/spec.md`](docs/specs/2026-12-31-vietcalendar-bot/spec.md)
- Repository Guidelines: [`GEMINI.md`](GEMINI.md)
