# Agent-agnostic Telegram MCP and REST bridge with VietCalendar lookup

- Feature ID: 2026-12-31-vietcalendar-bot
- Type: new feature
- Status: Verified
- First entered In-Testing: 2026-12-31
- Related specifications: Changed by [2026-12-31-user-registration-and-menu](../2026-12-31-user-registration-and-menu/spec.md)

## Problem and source intent

The owner requested a new Rust Telegram bot project (`vietcalendar-bot`) in `/Users/thanghoang/github/vietcalendar-bot`, specifications first:

- Initial prompt: "I want to build a telegram bot, that could connect to one of my ai agent, the bot will do this job: connect to my viet calendar mcp server to get the vietnamese lunar date, then the agent will post a poem for that day, we will have a specs to this project, init it on my github folder"
- Topology clarification: "the agent likely will be on it own, I will connect later, the agent will control both of the telegram bot, and connect to vietcalendar on my vinhthang.dev for the lunar date"
- Scope refinement: "the agent is not yet clear, it could be muse ai, claude duet, gemini agent. The telegram bot setup or register is not done. The daily poet is an example"
- Storage and hosting decision (2026-12-31): "it is my k8s postgresql database, it will be deployed on my arm10 k8s env"

`vietcalendar-bot` is therefore a vendor-neutral Telegram control bridge, usable before `@BotFather` registration, with a built-in `/today` lunar lookup. It runs on the owner's arm10 Kubernetes cluster and keeps its state in the PostgreSQL database there. Daily lunar poetry is one example workflow driven by an external agent.

## Repository grounding

This repository is greenfield. Facts below were inspected on 2026-12-31.

**Sibling service** (`/Users/thanghoang/github/vietcalendar`, `vietcalendar-rs` v0.1.0):

- Stack: Rust, Axum 0.8, Tokio, Clap, Serde, Chrono, `utoipa` 5.5.0, whose only `OpenApiVersion` is `3.1.0`.
- `src/mcp.rs` hand-writes JSON-RPC for MCP `2024-11-05`. `POST /mcp` returns tool results as a JSON string in `result.content[0].text`, and returns JSON-RPC errors with HTTP `200`.
- `get_today_lunar` yields `solar_date`, `lunar_date { day, month, year, is_leap }`, and `is_vietnam_holiday`. `GET /` yields only `{ dd, mm, yyyy }` plus `leap` when true, so it cannot supply the solar date or holiday status.
- It has no authentication and allows any CORS origin.
- `GEMINI.md` forbids storing lunar dates in `chrono::NaiveDate` and returning `Result<Json<T>, String>` from Axum handlers.

**arm10 cluster** (k3s v1.36.3, read-only inspection):

- Two nodes: `arm10` (`arm64`, control plane) and `amd11` (`amd64`, worker). `vietcalendar` runs on `amd11`; PostgreSQL runs on `arm10`.
- PostgreSQL 18 (`pgvector/pgvector:pg18`) is one replica in namespace `data`, reachable only inside the cluster at `postgres.data.svc:5432` (`ClusterIP`).
- `vietcalendar` is reachable inside the cluster at `vietcalendar.apps.svc:8087`.
- Applications live in namespace `apps`, are installed by the Helm release `fleet` from another repository, and run one replica with the `Recreate` strategy. `umami` reads its `DATABASE_URL` from a key in the Secret `postgres-secret`.

**MCP** (`modelcontextprotocol.io`): the current revision is `2026-07-28`, which replaces the `initialize` handshake with per-request `_meta`. The HTTP+SSE transport is deprecated, and new implementations should not adopt it.

## Non-goals

- Hardcoding poem-specific MCP tool names, REST endpoints, or persistence records.
- Embedding an LLM client, prompt router, or cron scheduler.
- Re-implementing solar-to-lunar conversion (owned by `vietcalendar`).
- Requiring a live `@BotFather` token or outbound internet access to run tests or `dry_run` previews. Tests do need a disposable local PostgreSQL 18.
- The deprecated MCP HTTP+SSE transport (`GET /mcp/sse`, `POST /mcp/message`).
- Creating the database, role, or Secret, loading the public route, and enabling the service in the `fleet` Helm release. These follow `docs/deployment.md` and are not part of the code.
- Vendor-specific outbound event push or native agent connector packaging (Muse AI, Claude Duet, or Gemini Agent); external agents connect inbound over MCP or REST.

## Requirements

### REQ-001: Vendor-neutral MCP and OpenAPI REST control surface

- Current contract: Changed by [2026-12-31-user-registration-and-menu/REQ-009](../2026-12-31-user-registration-and-menu/spec.md#req-009-registered-user-discovery-over-mcp-and-openapi-rest)
- Source intent: Owner selection ("Expose an MCP server (HTTP /mcp, /mcp/sse, and stdio with Bearer auth — matching vietcalendar) + REST API") and "the agent is not yet clear, it could be muse ai, claude duet, gemini agent". On 2026-12-31 the owner chose to drop `/mcp/sse`.
- Statement: THE `vietcalendar-bot` service SHALL expose the operations `get_bot_status`, `send_message`, `get_delivery_status`, `list_inbox`, and `ack_inbox` with identical behavior over MCP Streamable HTTP (`POST /mcp`), MCP `stdio`, and OpenAPI 3.1 REST (`/api/v1/*`), requiring Bearer authentication on `/mcp` and `/api/v1/*`.
- AC-001-1 — Success: `tools/list` returns exactly the five operations, and `tools/call` returns the same JSON body as the matching REST route, over both `POST /mcp` and `stdio`, for clients using `2026-07-28` and for clients that open with `initialize` on `2025-03-26`, `2025-06-18`, or `2025-11-25`. `GET /api-docs/openapi.json` declares `3.1.0` and describes every `/api/v1/*` route.
- AC-001-2 — Boundary/failure: IF a request to `/mcp` or `/api/v1/*` has no Bearer token or one that does not equal `MCP_AUTH_TOKEN` (compared in constant time), THEN the service SHALL return `401` with `{ "error": "unauthorized" }` without changing state or calling Telegram; and IF `MCP_AUTH_TOKEN` is unset or empty, THEN `serve` SHALL exit non-zero naming that variable.
- AC-001-3 — Boundary/failure: IF an authenticated `/mcp` request has a `Host` that is neither loopback nor listed in `PUBLIC_HOSTS`, or carries any `Origin` header, THEN the service SHALL return `403`; and IF it names an unsupported protocol version, THEN the service SHALL return a JSON-RPC error listing the supported versions.
- AC-001-4 — Boundary/failure: IF the `stdio` process cannot reach the service at `BOT_URL` or its token is rejected, THEN each tool call SHALL return a tool error (`service_unavailable` or `unauthorized`), and the process SHALL keep running.

### REQ-002: Pre-BotFather dry-run mode and Telegram onboarding CLI

- Current contract: Changed by [2026-12-31-user-registration-and-menu/REQ-008](../2026-12-31-user-registration-and-menu/spec.md#req-008-public-command-menu-start-directory-and-automatic-telegram-menu-sync)
- Source intent: "The telegram bot setup or register is not done".
- Statement: WHILE `DRY_RUN=true`, or WHILE `TELEGRAM_BOT_TOKEN` is unset or empty and `DRY_RUN` is unset, THE `vietcalendar-bot` service SHALL run in `dry_run` mode and make no Telegram request; and THE CLI SHALL provide `check` and `webhook set|info|delete` for activating the bot after registration.
- AC-002-1 — Success: In `dry_run` mode, `get_bot_status` reports `mode: "dry_run"` and whether a token is configured, and `send_message` applies every validation and returns the rendered message with `status: "dry_run_preview"` and `message_id: -1`, with zero Telegram requests.
- AC-002-2 — Boundary/failure: IF `TELEGRAM_BOT_TOKEN` is unset or empty while `DRY_RUN=false`, or while `check` or a `webhook` subcommand runs, THEN the process SHALL exit non-zero with a message naming `TELEGRAM_BOT_TOKEN` and `docs/botfather_setup.md`, without panicking.
- AC-002-3 — Success: With a token configured and regardless of `DRY_RUN`, `check` calls `getMe`; `webhook set` with an HTTPS URL calls `setWebhook` with that URL, `secret_token` equal to `TELEGRAM_WEBHOOK_SECRET`, and `allowed_updates: ["message"]`; `webhook info` calls `getWebhookInfo`; and `webhook delete` calls `deleteWebhook`.
- AC-002-4 — Boundary/failure: IF `webhook set` runs with a non-HTTPS URL, or with a `TELEGRAM_WEBHOOK_SECRET` that is unset, empty, or outside Telegram's format (1–256 characters of `A-Z a-z 0-9 _ -`), THEN it SHALL exit non-zero naming the invalid input without calling Telegram.

### REQ-003: Allowlisted messaging with at most one automatic send per key

- Current contract: Changed by [2026-12-31-user-registration-and-menu/REQ-007](../2026-12-31-user-registration-and-menu/spec.md#req-007-self-service-private-chat-user-registration-and-removal)
- Source intent: "The daily poet is an example", with duplicate-delivery protection and chat allowlisting. For sends Telegram never confirms, the owner chose on 2026-12-31: "Stop, report unknown (Recommended)".
- Statement: WHEN `send_message` is invoked, THE `vietcalendar-bot` service SHALL validate the target chat and rendered text, durably claim the `idempotency_key` when one is given, and send the message, never sending again for the same mode, chat, and key unless the caller sets `force: true` or Telegram certainly did not accept the earlier attempt.
- AC-003-1 — Success: A valid call to an allowlisted chat returns `delivered` with Telegram's `message_id`. Repeating it with the same key returns `already_delivered` with that `message_id` and makes no Telegram request, even if the text differs. Repeating it with `force: true` sends again and stores the new `message_id`. In `plain` format (the default) all caller text is HTML-escaped; in `html` format `text` is passed through as Telegram HTML while `title`, `header`, and `footer` are still escaped.
- AC-003-2 — Boundary/failure: IF no `chat_id` is given and `TELEGRAM_CHAT_ID` is unset, or the text is empty or longer than 4096 characters, THEN the call SHALL fail with `400`; IF the chat is not in `TELEGRAM_ALLOWED_CHAT_IDS`, `403`; and IF a send for the same key is in progress, `409` `delivery_in_progress` whether or not `force` is set. None of these calls Telegram or changes the ledger.
- AC-003-3 — Boundary/failure: IF Telegram answers with a `4xx` error or the connection is never established, THEN the call SHALL fail with `502` (`telegram_rejected` or `telegram_unreachable`), include Telegram's description and `retry_after` when present, and restore the key to its state before the call, so a retry can send.
- AC-003-4 — Boundary/failure: IF the outcome cannot be confirmed (timeout or lost connection after the request started, a `5xx` answer, a crash, or a failure to record the result), THEN `get_delivery_status` SHALL report `unknown` (after a crash or a failure to record, once 60 seconds have passed since the claim; until then `sending`), a caller still waiting SHALL receive `504` `delivery_unknown`, a repeat with `force: false` SHALL return `409` `delivery_unknown` without calling Telegram, and a repeat with `force: true` SHALL send.
- AC-003-5 — Boundary/failure: IF a key was used in `dry_run` mode, THEN the first `live` call with the same chat and key SHALL still send.

### REQ-004: Telegram webhook, built-in today lunar lookup, and bounded inbox

- Current contract: Changed by [2026-12-31-user-registration-and-menu/REQ-007](../2026-12-31-user-registration-and-menu/spec.md#req-007-self-service-private-chat-user-registration-and-removal), [2026-12-31-user-registration-and-menu/REQ-008](../2026-12-31-user-registration-and-menu/spec.md#req-008-public-command-menu-start-directory-and-automatic-telegram-menu-sync), [2026-12-31-user-registration-and-menu/REQ-010](../2026-12-31-user-registration-and-menu/spec.md#req-010-inbox-shared-with-public-senders)
- Source intent: Owner selection of webhook handling (`/start`, `/today` via `vinhthang.dev`, and bounded MCP inbox buffering for external agents). Its original scale-to-zero premise no longer applies; [ADR-002](./decisions.md#adr-002-telegram-webhook-instead-of-long-polling) re-examines the choice.
- Statement: WHEN Telegram posts an update to `POST /telegram/webhook` with the correct `X-Telegram-Bot-Api-Secret-Token`, THE `vietcalendar-bot` service SHALL act on it at most once, answering `/start` and `/today` in allowlisted chats and storing other text messages from those chats in an inbox of at most 100 entries.
- AC-004-1 — Success: `/today` (with or without an `@name` suffix) replies with the Vietnam (`UTC+7`) solar date, the lunar date including leap-month status, and holiday status from `get_today_lunar` at `VIETCALENDAR_URL`, including a lunar February 30. `/start` replies with a short usage message.
- AC-004-2 — Boundary/failure: IF the secret header is missing or wrong, or `TELEGRAM_WEBHOOK_SECRET` is unset or empty, THEN the webhook SHALL return `401`; and IF the update was already processed, comes from a chat that is not allowlisted, or is not a text message, THEN it SHALL return `200` with no reply and no stored data.
- AC-004-3 — Success: A stored message appears once in `list_inbox`, oldest first, with its chat, message, and sender identifiers, text, and time; `ack_inbox` marks it acknowledged and is repeatable. Storing the 101st entry removes the oldest acknowledged entry, or the oldest entry when none is acknowledged. An unknown `update_id` in `ack_inbox` fails with `404`, and a `limit` outside 1–100 with `400`.
- AC-004-4 — Boundary/failure: IF the calendar lookup fails (no connection, no answer within 3 seconds, a status other than `200`, a JSON-RPC error, or an undecodable result), THEN `/today` SHALL reply that the calendar is unavailable; and IF a reply cannot be sent, THEN the failure SHALL be logged. Both return `200`, so Telegram does not retry.

### REQ-005: Vendor-neutral dependency boundary and workflow documentation

- Source intent: Owner deferral ("the agent is not yet clear, it could be muse ai, claude duet, gemini agent"); on 2026-12-31 the owner descoped vendor-specific outbound push connectors into Non-goals so the crate remains vendor-neutral.
- Statement: THE `vietcalendar-bot` service SHALL contain no vendor-specific AI agent SDK dependencies and SHALL document an agent-neutral workflow example.
- AC-005-1 — Success: The crate's direct dependencies all appear in an explicit allowlist that contains no AI vendor SDK, and `README.md` documents how any MCP or REST agent runs an example workflow (such as a daily lunar poem using `vinhthang.dev` and `send_message`).
- AC-005-2 — Boundary/failure: IF `Cargo.toml` declares a direct dependency outside the allowlist or an allowlist entry matches an AI vendor SDK name, THEN `tests/dependency_policy.rs` SHALL fail.

### REQ-006: PostgreSQL state on the arm10 Kubernetes cluster

- Current contract: Changed by [2026-12-31-user-registration-and-menu/REQ-011](../2026-12-31-user-registration-and-menu/spec.md#req-011-versioned-and-reversible-database-changes)
- Source intent: "it is my k8s postgresql database, it will be deployed on my arm10 k8s env". On 2026-12-31 the owner agreed to build for `arm64` only.
- Statement: THE `vietcalendar-bot` service SHALL run from a `linux/arm64` container image on the `arm64` node of the arm10 cluster and keep all delivery, update, and inbox state in the PostgreSQL database named by `DATABASE_URL`.
- AC-006-1 — Success: The image builds for `linux/arm64` and runs as a non-root user, and `docs/deployment.md` pins the pod with the node selector `kubernetes.io/arch: arm64`. `serve` creates its schema in an empty database, starts unchanged against an existing one, and still has every delivery record, processed update, and inbox entry after the process is replaced.
- AC-006-2 — Boundary/failure: IF `DATABASE_URL` is unset or empty, or the database is not reachable within 10 seconds of startup, THEN `serve` SHALL exit non-zero with a message that names `DATABASE_URL` and does not contain its value.
- AC-006-3 — Boundary/failure: IF the database becomes unavailable while the service is running, THEN keyed `send_message`, `get_delivery_status`, `list_inbox`, and `ack_inbox` SHALL fail with `503` `storage_unavailable` without calling Telegram, the webhook SHALL return `503` for updates it must record so that Telegram redelivers them, and `GET /health` SHALL still return `200`. Service resumes without a restart once the database is back.

## Assumptions and owner-deferred questions

Reversible assumptions:

- The bot uses its own database and role, `vietcalendar_bot`, in the cluster PostgreSQL, with the URL stored in the bot's own Secret, `vietcalendar-bot-secrets`.
- `VIETCALENDAR_URL` defaults to `https://vietcalendar.vinhthang.dev`; on the cluster it is set to `http://vietcalendar.apps.svc:8087`.
- The owner will give the bot a public HTTPS hostname and list it in `PUBLIC_HOSTS`. Telegram webhooks and any agent outside the cluster need it; the build and tests do not.
- `html` text is trusted because only the authenticated agent can send it. Malformed markup is reported by Telegram as `telegram_rejected`; `dry_run` does not detect it.
- The 4096 limit counts characters before escaping in `plain` format and includes markup in `html` format, which is stricter than Telegram's own count.
- Delivery records are kept indefinitely; a daily post adds about 365 rows a year. Processed update IDs are kept for 7 days, against Telegram's 24-hour redelivery window.

## Approvals and lifecycle history

- 2026-12-31: Requirements revised in place while in `Planning`, after a specification review returned 13 blocking findings on commit `efec463`. The owner supplied three decisions: PostgreSQL on the arm10 cluster for state and hosting, dropping `/mcp/sse`, and reporting unconfirmed sends as `unknown`. `REQ-001..REQ-005` keep their IDs, and `REQ-006` is new. Implementation has not been authorized.
- 2026-12-31: `REQ-006` and `AC-006-1` narrowed in place, while in `Planning`, from two image architectures to `linux/arm64` only, as agreed by the owner. The owner also reported having a bot token from `@BotFather`; its value is not recorded in this repository. Implementation has not been authorized.
- 2026-12-31: `Planning -> In-Progress`. The owner replied "approved" to "accept the spec, with code and tests on `oracle10` and the image on `arm10`". This covers `REQ-001..REQ-004`, `AC-005-1`, and `REQ-006` (Tasks 1, 2, 3, 4, 6, and 7). It does not cover `AC-005-2` (Task 5), commits, pushes, publishing, or deployment.
- 2026-12-31: Scope extended without changing any `REQ` or `AC` text. After a [code review](../../code-review.md), the owner asked to "fix the issues in the review file, then push to a new github repository, update the github build ci, so that I could deploy to the arm10 k8s". This authorizes Tasks 8 and 9, commits, the push, and publishing the image from GitHub Actions, so publishing is no longer a non-goal. Deployment stays with the owner. Status remains `In-Progress`.
- 2026-12-31: Scope extended without changing any `REQ` or `AC` text. The owner asked that "the deployment need to be a helm chart from my oci project" and authorized committing and pushing that repository. The chart entry ships disabled; creating the database and Secret and enabling the service stay with the owner. Status remains `In-Progress`.
- 2026-12-31: The owner replied "go ahead" to creating the database and Secret, loading the public route, enabling the chart entry, and setting the webhook. The service was deployed the same day. Status remains `In-Progress` because `AC-005-2` is still deferred.
- 2026-12-31: `In-Progress -> Planning -> In-Progress`. The owner approved ("Proceed") descoping the deferred outbound vendor connector into `Non-goals` and settling `REQ-005` (`AC-005-1`, `AC-005-2`) on the vendor-neutral dependency boundary.
- 2026-12-31: `In-Progress -> In-Testing -> Verified`. All checks passed (Runs 1–5) with `First entered In-Testing` set to `2026-12-31`, and the owner confirmed the live deployment on the arm10 cluster is working ("the bot is deployed on arm10 k8s, and working now, ... mark the specs as done"); see [Real-world observations](./verification.md#real-world-observations).
