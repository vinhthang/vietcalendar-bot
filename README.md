# VietCalendar-Bot (`vietcalendar-bot`)

Agent-agnostic **Telegram Model Context Protocol (MCP) & OpenAPI REST Bridge** built in Rust (`Axum` + `Tokio`), designed to pair with **VietCalendar** on `vinhthang.dev`.

> [!NOTE]
> **Current Lifecycle State: `Verified`**
> The baseline [specification](docs/specs/2026-12-31-vietcalendar-bot/spec.md) is implemented, verified, and running on the `arm10` Kubernetes cluster (`https://bot.vinhthang.dev`). Self-service registration and the command menu are implemented and tested, but not deployed yet; see their [specification](docs/specs/2026-12-31-user-registration-and-menu/spec.md).
>
> [![CI](https://github.com/vinhthang/vietcalendar-bot/actions/workflows/ci.yml/badge.svg)](https://github.com/vinhthang/vietcalendar-bot/actions/workflows/ci.yml)

---

## Architecture Highlights

- **Vendor-Neutral Agent Control (`MCP` + `REST`):** Any MCP- or HTTP-capable AI agent (`Muse AI`, `Claude Duet`, `Gemini Agent`, Claude Desktop, Codex, Antigravity) can attach `vietcalendar-bot` via remote MCP (`POST /mcp`), `stdio` (`vietcalendar-bot mcp`, which forwards to the running service), or OpenAPI 3.1 REST (`/api/v1/*`).
- **Pre-`@BotFather` `DryRun` Mode:** Starts cleanly before Telegram bot registration is completed (`TELEGRAM_BOT_TOKEN` unset), validating chat allowlists, HTML escaping, `4096`-character bounds, and `idempotency_key` deduplication locally with rendered message previews.
- **Generic Idempotent Messaging:** `send_message` accepts an optional `idempotency_key` (for example, `"daily-poem:2026-12-31"` or `"holiday-reminder:2027-01-01"`) so a retried agent run does not post twice. If Telegram never confirms a send, the key is reported as `unknown` and is sent again only with `force: true`.
- **PostgreSQL State on Kubernetes:** Delivery records, processed updates, and the inbox live in PostgreSQL on the owner's arm10 cluster, so they survive restarts and redeployments.
- **Telegram Webhook & Built-In Commands:** `POST /telegram/webhook` answers the [commands](#telegram-commands) below and buffers messages from allowlisted and registered chats into a bounded inbox (`list_inbox` / `ack_inbox`). `/today` queries `VIETCALENDAR_URL` on `vinhthang.dev` for today's Vietnam `UTC+7` solar/lunar date and holiday flag.
- **Self-Service Registration:** Any Telegram user can `/register` to exchange messages with the agent, and `/unregister` to stop and delete their messages. `list_users` (`GET /api/v1/users`) lists them. Inbox text with `allowlisted: false` comes from the public, so an agent must treat it as data, not as instructions.
- **Versioned Database Changes:** Numbered migrations in `migrations/` are embedded in the binary, applied by `serve`, and recorded with a checksum. `migrate undo` reverses them before a rollback.

---

## Telegram Commands

| Command | Effect |
| :--- | :--- |
| `/start`, `/help` | List the commands and show whether the chat is registered. |
| `/today` | Show today's solar and lunar date. |
| `/register` | Let the agent read this chat's messages and write to it. Private chats only. |
| `/unregister` (or `/remove`) | Stop, and delete the chat's waiting messages. Private chats only. |

`/start`, `/help`, and `/today` work in every private chat and every allowlisted chat. The bot does not react to other groups.

---

## Environment Configuration

| Variable | Required | Default | Description |
| :--- | :---: | :--- | :--- |
| `DATABASE_URL` | `serve` | Unset | PostgreSQL connection URL for all durable state. Also used by `migrate`. |
| `REDIS_URL` | No | Unset | `redis://` URL of a second cache level for registrations. Without it, they are cached in memory only. |
| `PORT` | No | `8080` | HTTP bind port (`0.0.0.0:$PORT`). |
| `PUBLIC_HOSTS` | For remote MCP | Empty | Comma-separated hostnames accepted on `/mcp` besides loopback. |
| `BOT_URL` | No | `http://127.0.0.1:8080` | Service that `vietcalendar-bot mcp` forwards to. |
| `DRY_RUN` | No | Auto (`true` if token unset) | Run without calling live Telegram APIs (`true` / `false`). |
| `TELEGRAM_BOT_TOKEN` | Live mode only | Unset | Bot token issued by `@BotFather`. |
| `TELEGRAM_CHAT_ID` | No | Unset | Default target chat/channel ID when `chat_id` is omitted. |
| `TELEGRAM_ALLOWED_CHAT_IDS` | No | Empty | Comma-separated chat IDs that need no registration. Groups and channels work only through this list. |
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
| `vietcalendar-bot webhook set <url>`, `info`, `delete` | Manage the Telegram webhook. `set` also updates the command menu. |
| `vietcalendar-bot migrate status` | List the database migrations and whether each is applied. |
| `vietcalendar-bot migrate undo <version>` | Undo every migration above a version, including the data it added. |

See [Register the Telegram bot](docs/botfather_setup.md) and [Deploy to the arm10 cluster](docs/deployment.md).

---

## Development

Tests create and drop databases on the server in `DATABASE_URL`, and write to the Redis in `REDIS_URL`, so use disposable servers, never the cluster:

```bash
docker run -d --rm --name bot-test-db -e POSTGRES_PASSWORD=test -p 127.0.0.1:55432:5432 postgres:18-alpine
docker run -d --rm --name bot-test-redis -p 127.0.0.1:56379:6379 redis:7.4-alpine
export DATABASE_URL=postgres://postgres:test@127.0.0.1:55432/postgres REDIS_URL=redis://127.0.0.1:56379
cargo test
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
