# VietCalendar-Bot (`vietcalendar-bot`)

Agent-agnostic **Telegram Model Context Protocol (MCP) & OpenAPI REST Bridge** built in Rust (`Axum` + `Tokio`), designed to pair with **VietCalendar** on `vinhthang.dev`.

> [!NOTE]
> **Current Lifecycle State: `Verified`**
> The baseline [specification](docs/specs/2026-12-31-vietcalendar-bot/spec.md) is implemented, verified, and running on the `arm10` Kubernetes cluster (`https://bot.vinhthang.dev`). A follow-up delta specification for self-service user registration and the command menu is in `In-Progress` at [`docs/specs/2026-12-31-user-registration-and-menu/spec.md`](docs/specs/2026-12-31-user-registration-and-menu/spec.md).
>
> [![CI](https://github.com/vinhthang/vietcalendar-bot/actions/workflows/ci.yml/badge.svg)](https://github.com/vinhthang/vietcalendar-bot/actions/workflows/ci.yml)

---

## Architecture Highlights

- **Vendor-Neutral Agent Control (`MCP` + `REST`):** Any MCP- or HTTP-capable AI agent (`Muse AI`, `Claude Duet`, `Gemini Agent`, Claude Desktop, Codex, Antigravity) can attach `vietcalendar-bot` via remote MCP (`POST /mcp`), `stdio` (`vietcalendar-bot mcp`, which forwards to the running service), or OpenAPI 3.1 REST (`/api/v1/*`).
- **Pre-`@BotFather` `DryRun` Mode:** Starts cleanly before Telegram bot registration is completed (`TELEGRAM_BOT_TOKEN` unset), validating chat allowlists, HTML escaping, `4096`-character bounds, and `idempotency_key` deduplication locally with rendered message previews.
- **Generic Idempotent Messaging:** `send_message` accepts an optional `idempotency_key` (for example, `"daily-poem:2026-12-31"` or `"holiday-reminder:2027-01-01"`) so a retried agent run does not post twice. If Telegram never confirms a send, the key is reported as `unknown` and is sent again only with `force: true`.
- **PostgreSQL State on Kubernetes:** Delivery records, processed updates, and the inbox live in PostgreSQL on the owner's arm10 cluster, so they survive restarts and redeployments.
- **Telegram Webhook & Built-In `/today`:** `POST /telegram/webhook` handles `/start` and `/today` (querying `VIETCALENDAR_URL` on `vinhthang.dev` for today's Vietnam `UTC+7` solar/lunar date and holiday flag) and buffers allowlisted user messages into a bounded FIFO inbox (`list_inbox` / `ack_inbox`).

---

## Environment Configuration

| Variable | Required | Default | Description |
| :--- | :---: | :--- | :--- |
| `DATABASE_URL` | `serve` | Unset | PostgreSQL connection URL for all durable state. |
| `PORT` | No | `8080` | HTTP bind port (`0.0.0.0:$PORT`). |
| `PUBLIC_HOSTS` | For remote MCP | Empty | Comma-separated hostnames accepted on `/mcp` besides loopback. |
| `BOT_URL` | No | `http://127.0.0.1:8080` | Service that `vietcalendar-bot mcp` forwards to. |
| `DRY_RUN` | No | Auto (`true` if token unset) | Run without calling live Telegram APIs (`true` / `false`). |
| `TELEGRAM_BOT_TOKEN` | Live mode only | Unset | Bot token issued by `@BotFather`. |
| `TELEGRAM_CHAT_ID` | No | Unset | Default target chat/channel ID when `chat_id` is omitted. |
| `TELEGRAM_ALLOWED_CHAT_IDS` | Yes (for sends) | Empty | Comma-separated allowlist of permitted Telegram chat IDs. |
| `TELEGRAM_WEBHOOK_SECRET` | For the webhook | Unset | Secret verified against `X-Telegram-Bot-Api-Secret-Token`; while unset, every webhook request is rejected. |
| `TELEGRAM_API_URL` | No | `https://api.telegram.org` | Telegram Bot API base URL, for tests or a self-hosted server. |
| `MCP_AUTH_TOKEN` | `serve`, `mcp` | Unset | Bearer token protecting `/mcp` and `/api/v1/*`. |
| `VIETCALENDAR_URL` | No | `https://vietcalendar.vinhthang.dev` | Upstream `vietcalendar` base URL for built-in `/today` lookup. |

---

## Commands

| Command | Purpose |
| :--- | :--- |
| `vietcalendar-bot` or `vietcalendar-bot serve` | Run the HTTP service. |
| `vietcalendar-bot mcp` | Offer the MCP tools over `stdio`, forwarding to the service at `BOT_URL`. |
| `vietcalendar-bot check` | Verify the bot token with Telegram. |
| `vietcalendar-bot webhook set <url>`, `info`, `delete` | Manage the Telegram webhook. |

See [Register the Telegram bot](docs/botfather_setup.md) and [Deploy to the arm10 cluster](docs/deployment.md).

---

## Development

Tests create and drop databases on the server in `DATABASE_URL`, so use a disposable PostgreSQL 18, never the cluster:

```bash
docker run -d --rm --name bot-test-db -e POSTGRES_PASSWORD=test -p 127.0.0.1:55432:5432 postgres:18-alpine
DATABASE_URL=postgres://postgres:test@127.0.0.1:55432/postgres cargo test
cargo clippy --all-targets -- -D warnings
```

GitHub Actions runs the same checks on `arm64`, then publishes the image from `main` and from version tags.

---

## Example End-to-End Agent Workflow: Daily Lunar Poem

`vietcalendar-bot` stays domain-generic; creative workflows live in your chosen AI agent:

1. **Query Lunar Context:** Your AI agent calls `get_today_lunar` (and optionally `get_year_holidays`) on your `vinhthang.dev` `vietcalendar` MCP server.
2. **Compose Content:** The agent writes a Vietnamese poem or daily reflection tailored to that lunar date and any holiday.
3. **Publish Idempotently:** The agent calls `send_message` on `vietcalendar-bot` with `title`, `text`, `format: "html"`, and `idempotency_key: "daily-poem:2026-12-31"`, preventing duplicate posts across retries.

---

## Specifications & Governance

- Feature Catalog: [`docs/specs/INDEX.md`](docs/specs/INDEX.md)
- Verified Baseline Package: [`docs/specs/2026-12-31-vietcalendar-bot/spec.md`](docs/specs/2026-12-31-vietcalendar-bot/spec.md)
- Active Delta Package: [`docs/specs/2026-12-31-user-registration-and-menu/spec.md`](docs/specs/2026-12-31-user-registration-and-menu/spec.md)
- Repository Guidelines: [`GEMINI.md`](GEMINI.md)
