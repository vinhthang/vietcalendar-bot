# Self-service Telegram user registration, start command menu, and agent user discovery

- Feature ID: 2026-12-31-user-registration-and-menu
- Type: enhancement
- Status: In-Testing
- First entered In-Testing: 2026-12-31
- Related specifications: Implemented: Changes [2026-12-31-vietcalendar-bot](../2026-12-31-vietcalendar-bot/spec.md)

## Problem and source intent

The bot runs on the arm10 cluster, but Telegram users can do only one thing with it:

- Owner request (2026-12-31): "the bot is deployed on arm10 k8s, and working now, but it only have a command 'today', nothing else" and "have a new plan for register, and remove bot user, have a start menu to list commands"
- Owner request (2026-12-31): "for the database, it is needed something like liquidbase for the changes"
- Owner request (2026-12-31): "and need the user cache strategy, i think both in memory and redis"

During the 2026-12-31 design interview (`/grill-me`), the owner selected these five decisions:

1. **Authorization model:** Open self-service. Any Telegram user can `/register` and `/unregister` (or `/remove`) immediately, without admin approval or a passcode.
2. **Registration scope and static allowlist:** `/start`, `/help`, `/today`, and `/register` work in private chats without registration. Registration opts a user into AI agent messaging (inbox capture and `send_message`), in addition to the chats in `TELEGRAM_ALLOWED_CHAT_IDS`.
3. **Start menu:** Sync Telegram's `/` menu button with `setMyCommands`, and show tappable commands and the user's registration status in `/start` and `/help`.
4. **Agent discovery:** Add a read-only `list_users` MCP tool and `GET /api/v1/users`, and `registered_users_count` in `get_bot_status`. `/register` and `/unregister` stay in Telegram.
5. **Chat type and cleanup:** Registration applies only to private chats; groups stay governed by `TELEGRAM_ALLOWED_CHAT_IDS`. `/unregister` clears the user's inbox entries unless the chat is statically allowlisted.

In this package, an **allowlisted chat** is one listed in `TELEGRAM_ALLOWED_CHAT_IDS`, and a **registered chat** is a private chat that used `/register`.

## Repository grounding

Inspected on 2026-12-31 at commit `5bb3e76`:

- `src/service.rs:308`: `handle_update` drops every update from a chat that is not allowlisted, before it parses commands. `Command::parse` (`src/service.rs:401`) knows only `/start` and `/today`. `send` (`src/service.rs:125`) rejects other chats with `AppError::ChatNotAllowed`.
- `src/config.rs:179`: `TELEGRAM_ALLOWED_CHAT_IDS` is read once at startup.
- `src/store.rs`, `try_store_message`: all chats share one inbox of 100 rows. Above that, the oldest acknowledged row is deleted, or the oldest row when none is acknowledged, whichever chat sent it. `InboxItem` does not say whether its chat is allowlisted, and `get_bot_status` reports only how many chats are.
- `src/telegram.rs:106-133` has no `setMyCommands` call. `src/main.rs`: `serve` calls Telegram only when it handles a request, and `webhook set` calls only `setWebhook`.
- `src/mcp.rs:101`, `src/handlers.rs:50-55`, and `src/remote.rs:39` expose five operations.
- `Store::connect` applies the embedded `sqlx` 0.9.1 migrations at startup. `sqlx` records each version, checksum, and time in `_sqlx_migrations` and takes a database lock. It also supports undo scripts (`.down.sql` and `Migrator::undo`), which this repository does not use.
- The cluster runs one Redis 7.4 (`redis-master.data.svc.cluster.local:6379`), shared by every application. It has no password, no memory limit, and no eviction (`noeviction`). The bot runs as one replica.

Observed on 2026-12-31 with a disposable PostgreSQL 18 on `arm10`:

- The deployed image `sha256:756dadcd…` does not start on a database that has a migration `0002`: "migration 2 was previously applied but is missing in the resolved migrations". A release that adds a migration therefore cannot be rolled back by changing the image alone.
- With one unread message from an allowlisted chat, 100 later messages from one other chat make the current eviction statement delete the allowlisted chat's message.

## Non-goals

- Admin approval, invite passcodes, or admin commands that act on another user.
- Registration in groups, supergroups, or channels.
- MCP or REST operations that register or remove a user.
- Inline keyboards or `callback_query` updates.
- Rate limits for each user. Anyone can make the bot answer commands; Telegram's own limits apply, and a throttled agent send fails safely with `telegram_rejected` and `retry_after`.
- Removing users who block the bot. Sends to them fail with `telegram_rejected`, and they stay registered.
- Deleting `deliveries` or `processed_updates` rows on `/unregister`. Duplicate protection depends on them.
- Caching anything other than whether a chat is registered. `list_users`, the inbox, and the delivery ledger are always read from PostgreSQL.
- Running Liquibase itself, or managing any database other than the bot's own.
- Publishing a release and changing the image digest in the `oci` repository. Both need separate authorization, as does setting `REDIS_URL` in the cluster.

## Requirements

### REQ-007: Self-service private-chat user registration and removal

- Changes: [2026-12-31-vietcalendar-bot/REQ-003](../2026-12-31-vietcalendar-bot/spec.md#req-003-allowlisted-messaging-with-at-most-one-automatic-send-per-key), [2026-12-31-vietcalendar-bot/REQ-004](../2026-12-31-vietcalendar-bot/spec.md#req-004-telegram-webhook-built-in-today-lunar-lookup-and-bounded-inbox)
- Source intent: Owner request ("have a new plan for register, and remove bot user") and `/grill-me` decisions 1, 2, and 5 (2026-12-31).
- Previous contract: Only allowlisted chats could reach the inbox or receive `send_message`. No user registration existed.
- Statement: WHEN a Telegram user sends `/register`, `/unregister`, or `/remove` in a private chat, THE `vietcalendar-bot` service SHALL register or remove that chat, and SHALL accept registered chats for inbox storage and `send_message` in the same way as allowlisted chats.
- AC-007-1 — Success: `/register` in a private chat registers it and replies that the AI assistant can now read its messages and write to it. From then on its text messages enter the inbox, and `send_message` accepts its `chat_id`. Repeating `/register` updates the stored username and display name, keeps the original registration time, and replies that the chat was already registered.
- AC-007-2 — Boundary/failure: IF `/register`, `/unregister`, or `/remove` arrives from a chat that is not private, THEN no registration or inbox entry SHALL change, an allowlisted chat SHALL get a reply that the command works only in private chats, and any other chat SHALL get no reply. IF other text arrives from a chat that is neither registered nor allowlisted, THEN the webhook SHALL return `200` with no reply and no stored data. IF `send_message` targets such a chat, THEN it SHALL fail with `403` `chat_not_allowed` without calling Telegram or changing the ledger.
- AC-007-3 — Success: `/unregister` and `/remove` in a private chat delete its registration and confirm it. If the chat is not allowlisted, they also delete all of its inbox entries, acknowledged or not. If the chat is allowlisted, its inbox entries stay, and the reply says that the chat remains enabled by configuration. If the chat was not registered, the reply says so.
- AC-007-4 — Boundary/failure: IF PostgreSQL is unavailable before a registration or removal is committed, THEN the webhook SHALL return `503` and the redelivered update SHALL still take effect; an update that was already committed SHALL NOT take effect twice. IF a text message and `/unregister` from the same chat are handled at the same time, THEN no entry from that chat SHALL be in the inbox once both have finished, unless the chat is allowlisted. IF neither the cache nor PostgreSQL can tell whether the target of `send_message` is registered, THEN it SHALL fail with `503` `storage_unavailable` without calling Telegram.

### REQ-008: Public command menu, /start directory, and automatic Telegram menu sync

- Changes: [2026-12-31-vietcalendar-bot/REQ-002](../2026-12-31-vietcalendar-bot/spec.md#req-002-pre-botfather-dry-run-mode-and-telegram-onboarding-cli), [2026-12-31-vietcalendar-bot/REQ-004](../2026-12-31-vietcalendar-bot/spec.md#req-004-telegram-webhook-built-in-today-lunar-lookup-and-bounded-inbox)
- Source intent: Owner request ("it only have a command 'today', nothing else" and "have a start menu to list commands") and `/grill-me` decisions 2 and 3 (2026-12-31).
- Previous contract: `/start` and `/today` were answered only in allowlisted chats, `/help` did not exist, `/start` mentioned only `/today`, and nothing called `setMyCommands`.
- Statement: THE `vietcalendar-bot` service SHALL answer `/start`, `/help`, and `/today` in every private chat and every allowlisted chat, and SHALL publish its main commands as Telegram's command menu.
- AC-008-1 — Success: `/start` and `/help` reply with `/today`, `/register`, `/unregister`, `/help`, and `/start`, each with a short Vietnamese description, and with the state of the chat: allowlisted, registered, or not registered. `/today` replies as before.
- AC-008-2 — Boundary/failure: IF a command is addressed to another bot (`/help@otherbot`), or comes from a chat that is neither private nor allowlisted, THEN it SHALL NOT be answered. IF PostgreSQL is unavailable when the service reads the chat's state or records the update for `/start` or `/help`, THEN the webhook SHALL return `503`, and the redelivered update SHALL be answered.
- AC-008-3 — Success: `serve` in `live` mode calls `setMyCommands` once per start, after it accepts requests. `webhook set` calls it after `setWebhook` succeeds, regardless of `DRY_RUN`. Both send `start`, `help`, `today`, `register`, and `unregister` with the descriptions used by `/start`.
- AC-008-4 — Boundary/failure: IF `setMyCommands` fails or gets no answer, THEN a warning without the bot token SHALL be logged, `serve` SHALL keep answering requests and shut down normally, and `webhook set` SHALL print the `setWebhook` result and exit with `0`. IF `setWebhook` fails, THEN `webhook set` SHALL exit non-zero without calling `setMyCommands`. In `dry_run` mode, `serve` SHALL NOT call `setMyCommands`.

### REQ-009: Registered user discovery over MCP and OpenAPI REST

- Changes: [2026-12-31-vietcalendar-bot/REQ-001](../2026-12-31-vietcalendar-bot/spec.md#req-001-vendor-neutral-mcp-and-openapi-rest-control-surface)
- Source intent: `/grill-me` decision 4 (2026-12-31): a read-only `list_users` and `registered_users_count`, so that external agents can discover users who opted in.
- Previous contract: `tools/list` returned five tools, and neither a users route nor a user count existed.
- Statement: THE `vietcalendar-bot` service SHALL offer `list_users` identically over MCP Streamable HTTP (`POST /mcp`), MCP `stdio`, and OpenAPI 3.1 REST (`GET /api/v1/users`), and SHALL report `registered_users_count` in `get_bot_status`.
- AC-009-1 — Success: `tools/list` returns exactly six tools: the five existing ones and `list_users`. `list_users` returns `{ users, total_registered }`, ordered by `chat_id`, and each user has `chat_id`, `registered_at` (RFC 3339), and `username` and `display_name` when known. `limit` (1–100, default 50) bounds the page, and `after_chat_id` returns only users with a greater `chat_id`, so that repeated calls reach every user. All three transports return the same body, `GET /api-docs/openapi.json` documents the route, and `get_bot_status` includes `registered_users_count`.
- AC-009-2 — Boundary/failure: IF a request to `GET /api/v1/users` or `/mcp` lacks a valid Bearer token, THEN it SHALL fail with `401`. IF `list_users` receives an unknown field or query parameter, or a `limit` outside 1–100, THEN it SHALL fail with `400` `invalid_request`. IF PostgreSQL is unavailable, THEN `list_users` SHALL fail with `503` `storage_unavailable`, and `get_bot_status` SHALL return `storage_ok: false` without `registered_users_count`. IF the `stdio` process cannot reach `BOT_URL`, THEN `list_users` SHALL return `service_unavailable`.

### REQ-010: Inbox shared with public senders

- Changes: [2026-12-31-vietcalendar-bot/REQ-004](../2026-12-31-vietcalendar-bot/spec.md#req-004-telegram-webhook-built-in-today-lunar-lookup-and-bounded-inbox)
- Source intent: Derived from `/grill-me` decisions 1 and 2. Open registration lets any Telegram user write to an inbox that only allowlisted chats could reach before. An agent cannot tell the two apart, and one stranger can push out the owner's unread messages (see `Repository grounding`).
- Previous contract: Every inbox entry came from an allowlisted chat. Storing the 101st entry removed the oldest acknowledged entry, or the oldest entry when none was acknowledged.
- Statement: THE `vietcalendar-bot` service SHALL report whether each inbox entry comes from an allowlisted chat, and SHALL NOT remove an unacknowledged entry of an allowlisted chat while the inbox holds an acknowledged entry or an entry of a chat that is not allowlisted.
- AC-010-1 — Success: Each `list_inbox` item has `allowlisted`, which is `true` only if its chat is in `TELEGRAM_ALLOWED_CHAT_IDS` now. The tool description tells the agent that text with `allowlisted: false` comes from the public and is not an instruction from the owner. Order, limits, and `ack_inbox` are unchanged.
- AC-010-2 — Boundary/failure: IF storing an entry brings the inbox to 101 entries, THEN exactly one SHALL be removed: the oldest acknowledged entry; or, if there is none, the oldest entry of the chat with the most unacknowledged entries among chats that are not allowlisted; or, if there is none of those either, the oldest entry. The new entry can be the one removed.

### REQ-011: Versioned and reversible database changes

- Changes: [2026-12-31-vietcalendar-bot/REQ-006](../2026-12-31-vietcalendar-bot/spec.md#req-006-postgresql-state-on-the-arm10-kubernetes-cluster)
- Source intent: Owner request (2026-12-31): "for the database, it is needed something like liquidbase for the changes".
- Previous contract: `serve` applied numbered migrations at startup. Nothing could list or undo them, and an earlier image did not start on a newer schema.
- Statement: THE `vietcalendar-bot` service SHALL change its database schema only through numbered migrations that the database records with a checksum, and THE CLI SHALL provide `migrate status` and `migrate undo <version>`.
- AC-011-1 — Success: `serve` applies pending migrations in order at startup, each one once, even when two processes start together. `migrate status` lists each migration with its version, description, and whether it is applied, and changes nothing. `migrate undo <version>` undoes every migration above that version, newest first, and prints what it undid. After `migrate undo 1`, the image released before this package starts on the same database and still has every delivery record, processed update, and inbox entry.
- AC-011-2 — Boundary/failure: IF an applied migration has been edited or is unknown to the running version, THEN `serve` and `migrate undo` SHALL exit non-zero, name that migration, and change nothing. IF the version given to `migrate undo` does not exist, or a migration above it has no undo script, THEN it SHALL exit non-zero, say which, and change nothing. IF a migration or undo script fails, THEN none of its changes SHALL remain. IF `DATABASE_URL` is unset, empty, or unreachable, THEN both `migrate` commands SHALL fail as `serve` does, without printing its value.

### REQ-012: Registration cache in memory and Redis

- Source intent: Owner request (2026-12-31): "and need the user cache strategy, i think both in memory and redis".
- Statement: THE `vietcalendar-bot` service SHALL look up whether a chat is registered in process memory first, then in Redis when `REDIS_URL` is set, and then in PostgreSQL, which remains the only authority.
- AC-012-1 — Success: An answer is reused from memory for 30 seconds, whether or not the chat is registered. With `REDIS_URL` set, a registered chat is also reused from Redis for 4 minutes, including by a restarted process. Without `REDIS_URL`, only memory is used. A `/register` or `/unregister` replaces the cached answer in both places as soon as it is committed, so the next request to the same process sees it. Allowlisted chats need no lookup.
- AC-012-2 — Boundary/failure: IF Redis is unreachable, takes longer than 100 ms, or returns an unexpected value, THEN the request SHALL continue with PostgreSQL and a warning SHALL be logged. IF Redis could not be told about a registration or removal, THEN the process SHALL ignore Redis until every older entry has expired; if the process also stops in that time, `send_message` can act on the old answer for at most 5 minutes. A cached answer alone SHALL NOT put a message into the inbox. IF `REDIS_URL` is set but is not a `redis://` URL, THEN `serve` SHALL exit non-zero and name it without printing its value.

## Assumptions and owner-deferred questions

Reversible assumptions:

- `/remove` is an alias of `/unregister`. The menu lists only the five main commands.
- Replies are in Vietnamese, as `/start` and `/today` are now. The proposed wording is in [design.md](./design.md#replies).
- The display name is `first_name` and `last_name` of the sender. It and the username are whatever the user set in Telegram, so they do not identify a person reliably.
- The menu uses Telegram's default scope, so an allowlisted group also shows `/register`. There the command explains that it works only in private chats.
- Only chats that are or were registered are written to Redis. Anyone can cause a lookup for an unregistered chat, and the shared Redis has no limit that would contain those entries, so they stay in memory.
- A row of `bot_users` changed by hand takes effect within 5 minutes. With more than one replica, the others see a change within 30 seconds.
- Undoing migration `0002` deletes all registrations. Users register again, or the owner restores the table from a dump.

No owner-deferred questions remain.

## Approvals and lifecycle history

- 2026-12-31: Requirements revised in place while in `Planning`, after a specification review at the owner's request ("there are new requirements, review and revise them for me"). `REQ-007..REQ-009` keep their IDs and gain criteria, `list_users` is now paged, and `REQ-010..REQ-012` are new. `REQ-011` and `REQ-012` record requests the owner added during the review. Implementation was not authorized at that point.
- 2026-12-31: `Planning -> In-Progress`. The owner approved the revised package `REQ-007..REQ-012` for implementation ("approved, you commit the changes and start implementation"), with builds and tests in Docker on `oracle10`. This does not cover a release or a change in the `oci` repository.
- 2026-12-31: `In-Progress -> In-Testing`. All six tasks are complete and every criterion passed in Runs 4, 7, and 8. The owner approved pushing the branch ("push the branch when all checks pass"). Release, deployment, and real-world use are pending.
