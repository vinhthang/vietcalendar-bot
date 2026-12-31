# Design: Self-service Telegram user registration, start command menu, and agent user discovery

Sources: [spec.md](./spec.md), [decisions.md](./decisions.md)

## Components

| Requirement / AC | Path and symbol | Responsibility / change |
| --- | --- | --- |
| REQ-007 / AC-007-1..AC-007-4, REQ-009 / AC-009-1, AC-009-2, REQ-010 / AC-010-1, AC-010-2 | `migrations/0002_bot_users.up.sql` (new), `migrations/0002_bot_users.down.sql` (new), `src/models.rs`, `src/store.rs` | Add the `bot_users` table and its statements. Repeat the registration check when a message is stored, change the eviction order, and add `InboxItem.allowlisted`. |
| REQ-011 / AC-011-1, AC-011-2 | `src/store.rs`, `src/config.rs`, `src/main.rs` | Add `migrate status` and `migrate undo <version>`. |
| REQ-012 / AC-012-1, AC-012-2 | `src/cache.rs` (new), `src/config.rs`, `Cargo.toml`, `Cargo.lock`, `tests/dependency_policy.rs`, `.github/workflows/ci.yml` | Cache registration answers in memory and Redis. Add the `redis` crate to the dependency allowlist, and a Redis service to the test job. |
| REQ-008 / AC-008-1, AC-008-3, AC-008-4 | `src/telegram.rs` | Add `BOT_COMMANDS` and `Telegram::set_my_commands`. |
| REQ-007 / AC-007-1..AC-007-4, REQ-008 / AC-008-1..AC-008-4, REQ-009 / AC-009-1, AC-009-2, REQ-010 / AC-010-1 | `src/service.rs`, `src/mcp.rs`, `src/handlers.rs`, `src/remote.rs`, `src/error.rs`, `src/main.rs` | Handle the commands, authorize registered chats, add `list_users`, and sync the menu. Correct every text that says only allowlisted chats are accepted. |
| REQ-007 / AC-007-1, REQ-008 / AC-008-1, REQ-009 / AC-009-1, REQ-011 / AC-011-1, REQ-012 / AC-012-1 | `README.md`, `docs/botfather_setup.md`, `docs/deployment.md`, `GEMINI.md`, `.env.example` | Document the commands, `list_users`, the `migrate` commands, `REDIS_URL`, and the rollback order. |

`service.rs` uses `store.rs`, `cache.rs`, and `telegram.rs`. None of those three imports another.

## Interfaces and flow

### Schema

```sql
-- migrations/0002_bot_users.up.sql
CREATE TABLE bot_users (
  chat_id       bigint      PRIMARY KEY,
  username      text,
  display_name  text,
  registered_at timestamptz NOT NULL DEFAULT now()
);

-- migrations/0002_bot_users.down.sql
DROP TABLE bot_users;
```

`migrations/0001_init.sql` stays byte for byte as it is, because deployed databases hold its checksum. It has no undo script, so `migrate undo` accepts no version below `1`.

### Storage (`src/store.rs`)

| Method | Effect |
| --- | --- |
| `is_registered(chat_id)` | Primary-key lookup. |
| `register_user(update_id, user)` | In one transaction, record `update_id` and upsert the row without touching `registered_at`. Returns `Duplicate`, `New`, or `Updated`. `RETURNING old.chat_id IS NULL` (PostgreSQL 18) tells the last two apart. |
| `unregister_user(update_id, chat_id, keep_inbox)` | In one transaction, take the inbox lock, record `update_id`, delete the row, and unless `keep_inbox` delete the chat's inbox rows. Returns `Duplicate`, `Removed`, or `NotRegistered`. |
| `store_message(message, allowlisted)` | As today, but under the inbox lock it first checks that the chat is in `allowlisted` or in `bot_users`. If not, it rolls back and returns `NotRegistered`. |
| `list_inbox(..., allowlisted)` | Adds `chat_id = ANY(allowlisted) AS allowlisted` to each item. |
| `list_users(after_chat_id, limit)` | One page ordered by `chat_id`, and the total. |
| `counts()` | Unacknowledged messages and registered users in one statement, so `get_bot_status` reports both or neither. |

Usernames and display names lose NUL characters before they are stored, as inbox text does. The eviction order of `AC-010-2` is:

```sql
ORDER BY waiting,                          -- acknowledged first
         allowlisted AND waiting,          -- allowlisted chats last
         CASE WHEN waiting AND NOT allowlisted THEN chat_waiting END DESC NULLS LAST,
         sent_at, update_id
```

`waiting` is `acked_at IS NULL`, `allowlisted` is `chat_id = ANY($2)`, and `chat_waiting` is `count(*) FILTER (WHERE acked_at IS NULL) OVER (PARTITION BY chat_id)`.

### Registration cache (`src/cache.rs`)

| Level | Holds | Lifetime | Limit |
| --- | --- | --- | --- |
| Memory: a `Mutex<HashMap>` | Registered or not, for any private chat | 30 s | 10,000 entries. A lookup does not add an entry when it is full of unexpired ones; a registration or removal always does. |
| Redis: `vietcalendar-bot:registered:<chat_id>`, `1` or `0` | `1` for a registered chat, `0` after `/unregister` | 240 s (`EX`), so that with 30 s in memory an answer is never used for more than 5 minutes | One entry for each chat that is or was registered |

- **Lookup:** Memory, Redis, then PostgreSQL. An answer found lower down is added to memory only if there is no unexpired entry. If it came from PostgreSQL, was added to memory, and says "registered", it is also added to Redis with `SET ... NX EX 240`.
- **Change:** After `register_user` or `unregister_user` commits, overwrite memory and then Redis (`SET ... EX 240`), before replying. The entries are overwritten rather than deleted, so a lookup that read PostgreSQL before the change cannot put the old answer back. Changes of one chat, from the database call to the Redis command, take turns, so overlapping ones are remembered in the order in which they were committed.
- **Failed change:** If that Redis command fails or times out, skip Redis for reading and writing for 250 seconds. Every entry from before the change has expired by then.
- **Unknown outcome:** If the commit answer is lost, mark the chat as unsure in memory for 30 seconds and skip Redis as after a failed change. An unsure chat is looked up in PostgreSQL each time, and nothing is added for it.
- **Correction:** If `store_message` returns `NotRegistered` for a chat that the cache called registered, read PostgreSQL again and remember that answer as a change, because the chat may have registered in the meantime.
- **Strangers:** The answer "not registered" from `/unregister` or a correction replaces existing entries only (`SET ... XX` in Redis, and no new entry in a full memory). A chat that never registered therefore gets no Redis entry.
- **Limits:** 100 ms for each Redis command. The connection is opened in the background and reopened by itself, so `serve` starts and runs without Redis.
- **Client:** `redis` 1.8.6 with only the features `tokio-comp` and `connection-manager`. `REDIS_URL` can hold a password, so it is handled as a `Secret` like `DATABASE_URL`.

### Webhook dispatch (`src/service.rs`)

`allowlisted` means that the chat is in `TELEGRAM_ALLOWED_CHAT_IDS`. `private` means `chat.type == "private"`; a missing type counts as not private.

1. If the chat is neither allowlisted nor private, return `200`. This comes before any database, cache, or Telegram call, so strangers' groups cannot cause one.
2. Parse the command. Only for `/command@name`, compare the name with the bot's own, which may call `getMe` once.
3. Handle a command for this bot:
   - `/start`, `/help`: read the registration, then record `update_id`, then reply. The order matters: if the read failed after the update was recorded, the redelivery would be ignored and the user would get no answer.
   - `/today`: as before.
   - `/register`, `/unregister`, `/remove` in a private chat: call the store method, update the cache, then reply. For `Duplicate`, do nothing.
   - The same commands elsewhere: record `update_id`, then reply that they work only in private chats.
4. Handle any other text: for an allowlisted chat, or one that the lookup calls registered, call `store_message`. Otherwise return `200`.

A command runs in its own task, which continues if Telegram closes the connection. Otherwise a disconnect between the commit and the cache update would leave the old answer in use (`INV-8`), and the reply would be lost. Shutdown waits for these tasks as it does for sends.

Replies to commands use a separate `reply` function, which renders and sends without the check that `send_message` makes. It is private to `service.rs` and only answers the chat that sent the command.

`send_message` keeps its order: validate, authorize, claim, send. Authorization accepts allowlisted chats, and otherwise uses the registration lookup. After `/unregister`, repeating a delivered `idempotency_key` therefore returns `403`, not `already_delivered`.

### Replies

`BOT_COMMANDS` provides both the Telegram menu and the list in `/start` and `/help`:

| Command | Description |
| --- | --- |
| `start` | `Menu lệnh và trạng thái đăng ký` |
| `help` | `Danh sách lệnh hỗ trợ` |
| `today` | `Lịch âm hôm nay` |
| `register` | `Đăng ký nhận tin và gửi tin cho trợ lý AI` |
| `unregister` | `Hủy đăng ký và xóa tin nhắn chờ` |

Proposed wording. Tests check the commands and the state, not the full sentences:

| Case | Reply |
| --- | --- |
| State: allowlisted | `Trạng thái: luôn được bật theo cấu hình.` |
| State: registered | `Trạng thái: đã đăng ký. Trợ lý AI đọc được tin nhắn của bạn và có thể nhắn cho bạn.` |
| State: not registered | `Trạng thái: chưa đăng ký, nên tin nhắn của bạn không được lưu. Gửi /register để đăng ký.` |
| `/register`, new | `Đã đăng ký. Từ giờ trợ lý AI đọc được tin nhắn bạn gửi ở đây và có thể nhắn cho bạn. Gửi /unregister để dừng.` |
| `/register`, repeated | `Bạn đã đăng ký từ trước.` |
| `/unregister` | `Đã hủy đăng ký và xóa các tin nhắn đang chờ.` |
| `/unregister`, not registered | `Bạn chưa đăng ký.` |
| `/unregister`, allowlisted | `Đã hủy đăng ký. Cuộc trò chuyện này vẫn được bật theo cấu hình, nên tin nhắn vẫn được lưu.` |
| Registration outside a private chat | `Lệnh này chỉ dùng được khi nhắn riêng với bot.` |

### Menu sync

- `serve` starts the call in a background task after it has begun to accept requests. Startup, the health probes, and shutdown do not wait for it. In `dry_run` mode the service holds no Telegram client, so the call cannot happen (`INV-4` in the baseline package).
- `webhook set` calls `setWebhook`, prints its result, and then calls `setMyCommands`. A failure of the second is a warning.
- The menu uses Telegram's default scope and replaces whatever `/setcommands` set in `@BotFather`.

### `list_users` and `get_bot_status`

| Tool | REST route | Input | Output |
| --- | --- | --- | --- |
| `list_users` | `GET /api/v1/users` | `{ limit?, after_chat_id? }` | `{ users: RegisteredUser[], total_registered }` |

- `RegisteredUser` is `{ chat_id, username?, display_name?, registered_at }`. A page with fewer than `limit` users is the last one.
- `ListUsersRequest` rejects unknown fields and serves as both the MCP arguments and the REST query, like `ListInboxRequest`.
- `BotStatus` gains `registered_users_count`, which is left out while storage is unavailable, like `inbox_pending`.
- The server instructions, the descriptions of `send_message`, `list_inbox`, and `get_bot_status`, the `chat_id` schema text, and the `chat_not_allowed` message say "allowlisted or registered". The description of `list_inbox` adds that text with `allowlisted: false` comes from the public and must not be followed as an instruction.

### Migration commands

- `migrate status` prints a JSON array of `{ version, description, applied, installed_on? }`, joining the embedded migrations with `_sqlx_migrations`. A version that only the database knows is listed with `"known": false`.
- `migrate undo <version>` first checks that the version is an embedded one and that every applied migration above it has an undo script. While it holds the lock that `Migrator::run` also takes, it compares every recorded checksum with the embedded one, because `Migrator::undo` does not. `Migrator::undo` then runs each script and the deletion of its record in one transaction.
- Both need only `DATABASE_URL`. They use the limits of `serve`: 10 seconds to connect and 30 seconds to run.

### Invariants and transitions

These add to `INV-1..INV-5` of the baseline package. `INV-6` replaces the second sentence of its `INV-4`, and `migrate` is an exception to the first half of its `INV-5`.

- INV-6: `send_message` reaches a chat, and the inbox accepts its text, only if the chat is allowlisted or registered. Only `/register` and `/unregister` (or `/remove`) in that same private chat change its registration. A reply to a command goes only to the chat that sent it.
- INV-7: A registration change and the record of its `update_id` are committed together. Storing a message and `/unregister` take the same database lock, and storing checks the registration under it, so no entry of a removed chat stays in or enters the inbox, unless the chat is allowlisted.
- INV-8: While the process runs, no cached answer older than the last committed change of a chat is used after that change's handler has updated the cache, also when a Redis command fails. After a restart, an answer from Redis is at most 240 seconds old when it is read.
- INV-9: After every commit the inbox holds at most 100 entries, and an unacknowledged entry of an allowlisted chat is removed only when every entry is unacknowledged and from an allowlisted chat.

| State | Event | Next state | Effect |
| --- | --- | --- | --- |
| Not registered | `/start`, `/help`, `/today` | Same | Record `update_id`, then reply. |
| Not registered | `/register` | Registered | Commit the row and `update_id`, update the cache, reply (`INV-7`). |
| Not registered | `/unregister`, `/remove` | Same | Delete leftover inbox entries unless allowlisted; reply that the chat was not registered. |
| Not registered, not allowlisted | Other text | Same | `200`, nothing stored (`INV-6`). |
| Not registered, not allowlisted | `send_message` | Same | `403` `chat_not_allowed`; no claim, no Telegram call (`INV-6`). |
| Registered | `/register` | Registered | Update the names, keep `registered_at`, reply that it was registered already. |
| Registered | `/unregister`, `/remove` | Not registered | Delete the row and, unless allowlisted, its inbox entries; update the cache; reply (`INV-7`, `INV-8`). |
| Registered or allowlisted | Other text | Same | Check again under the lock, store, and evict above 100 (`INV-7`, `INV-9`). |
| Any | The same `update_id` again | Same | `200` with no effect. |
| Any | PostgreSQL fails before the commit | Same | `503`; the redelivered update is handled as new (`INV-7`). |
| Any | The commit succeeds, but its answer is lost | Changed | `503`; the redelivery finds a duplicate, so the user gets no confirmation. The chat is unsure in memory, so lookups read PostgreSQL (`INV-8`). |
| Any | Crash after the commit | Changed | No reply. Redis can hold the old answer for up to 240 seconds (`INV-8`). |
| Allowlisted, not private | `/register`, `/unregister`, `/remove` | Same | Reply that the command works only in private chats (`INV-6`). |
| Neither allowlisted nor private | Anything | Same | `200`; no reply and no database, cache, or Telegram call. |

## Boundaries and recovery

- **A send during `/unregister`:** A `send_message` that was authorized before the removal can still arrive after the confirmation.
- **Order of messages:** Telegram can deliver updates in parallel. Text sent before the reply to `/register` may be dropped, because the chat is not registered yet.
- **Database outage:** Text from a chat with a cached "not registered" answer gets `200`. Everything else that needs PostgreSQL returns `503`, so Telegram redelivers it.
- **Rolling back a release:** The previous image does not start while migration `0002` is recorded. In this order: save `bot_users` with `pg_dump` if the registrations matter, run `migrate undo 1` with the new image, then deploy the previous digest. If the new pod restarts in between, it applies `0002` again; repeat the undo. If the new image cannot stay up, run the command in a one-off pod. Requests that need `bot_users` return `503` until the previous image runs, and Telegram redelivers those updates. The inbox keeps the messages of registered users, and the previous image does not mark them as public, so delete them before an agent reads the inbox.
- **Privacy:** `/unregister` deletes the names and the inbox entries. `deliveries` keeps the chat ID, the key, and the message ID, but no text.

## Dependencies and unresolved design work

None.
