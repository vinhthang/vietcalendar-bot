# Tasks: Self-service Telegram user registration, start command menu, and agent user discovery

Sources: [spec.md](./spec.md), [design.md](./design.md)

Storage tests create and drop databases on `DATABASE_URL`, and cache tests write to `REDIS_URL`. Run them only against disposable servers (on `oracle10` or in GitHub Actions), never against the cluster. A cache test without `REDIS_URL` fails; it is not skipped.

Tasks 1, 2, and 3 have separate write-sets and can run in parallel. Tasks 4 to 6 follow in order. New enum variants and `BotStatus` fields belong to Task 5, because they do not compile until `service.rs` and `remote.rs` handle them.

## Task 1: Users and shared inbox in PostgreSQL

- [x] Complete the work and its applicable checks.
- Covers: REQ-007 / AC-007-1, AC-007-3, AC-007-4, REQ-009 / AC-009-1, REQ-010 / AC-010-1, AC-010-2
- Files: `migrations/0002_bot_users.up.sql` (new), `migrations/0002_bot_users.down.sql` (new), `src/models.rs`, `src/store.rs`, `src/service.rs`, `tests/integration_test.rs`
- Dependencies: None
- Blocked by: None
- Work: Write failing `#[sqlx::test]` tests first for registering, repeating, and removing a user with their duplicate updates; a lost commit answer; a message that waits for the inbox lock while `/unregister` runs, in both orders (`INV-7`); each branch of the eviction order and concurrent inserts (`INV-9`); paging through `list_users`; and `allowlisted` in `list_inbox`. Then add the migration and the store methods. In `service.rs`, change only the calls to `store_message` and `list_inbox`. Update the inbox bodies that `tests/integration_test.rs` expects.
- Completion evidence: RED: [Run 1](./verification.md#run-1--2026-12-31), 9 storage tests and the inbox bodies failed. GREEN: [Run 2](./verification.md#run-2--2026-12-31). `counts()` replaced `pending()`, so `service.rs` calls it from this task on.

## Task 2: Telegram command menu client

- [x] Complete the work and its applicable checks.
- Covers: REQ-008 / AC-008-3, AC-008-4
- Files: `src/telegram.rs`
- Dependencies: None
- Blocked by: None
- Work: Write failing tests first against the mock server in `src/telegram.rs`: `set_my_commands` posts exactly the five commands, and its errors do not contain the token. Then add `BOT_COMMANDS` and `Telegram::set_my_commands`.
- Completion evidence: RED: [Run 1](./verification.md#run-1--2026-12-31), both client tests failed. GREEN: [Run 2](./verification.md#run-2--2026-12-31).

## Task 3: Registration cache

- [x] Complete the work and its applicable checks.
- Covers: REQ-012 / AC-012-1, AC-012-2
- Files: `Cargo.toml`, `Cargo.lock`, `src/lib.rs`, `src/cache.rs` (new), `src/config.rs`, `tests/dependency_policy.rs`, `.github/workflows/ci.yml`
- Dependencies: None
- Blocked by: None
- Work: Write failing tests first with paused time and a real Redis for lifetimes, the entry limit, and the order memory, Redis, PostgreSQL; a slow lookup that finishes after a change; a failed and a slow Redis command during a change, followed by the 250-second pause; an unsure chat (`INV-8`); and an invalid `REDIS_URL`. Then add the `redis` crate, the cache, and the setting, and a Redis 7.4 service to the CI test job. Run `cargo audit` on the new lockfile.
- Completion evidence: RED: [Run 1](./verification.md#run-1--2026-12-31), all 9 cache tests and the `REDIS_URL` test failed. GREEN: [Run 2](./verification.md#run-2--2026-12-31). `redis` was added to the dependency allowlist.

## Task 4: Migration commands

- [x] Complete the work and its applicable checks.
- Covers: REQ-011 / AC-011-1, AC-011-2
- Files: `src/store.rs`, `src/config.rs`, `src/main.rs`, `tests/cli_test.rs`
- Dependencies: Task 1, Task 3
- Blocked by: None
- Work: Write failing tests first for `migrate status` on an empty, a current, and a newer database; `migrate undo 1` followed by `serve`; two processes that start together; an edited and an unknown migration; an unknown version and a version below `1`; a failing undo script; and `DATABASE_URL` errors. Add a test that runs every undo script and compares the schema with the one before, and a test that pins the checksum of each released migration. Then add the commands.
- Completion evidence: RED: [Run 3](./verification.md#run-3--2026-12-31), 6 tests failed. GREEN: [Run 4](./verification.md#run-4--2026-12-31). `Migrator::undo` accepts edited migrations, so `src/store.rs` compares the checksums itself. The checksum pins and the rollback of a failing migration passed from the start.

## Task 5: Commands, authorization, and list_users

- [x] Complete the work and its applicable checks.
- Covers: REQ-007 / AC-007-1, AC-007-2, AC-007-3, AC-007-4, REQ-008 / AC-008-1, AC-008-2, AC-008-3, AC-008-4, REQ-009 / AC-009-1, AC-009-2, REQ-010 / AC-010-1, REQ-012 / AC-012-1, AC-012-2
- Files: `src/models.rs`, `src/service.rs`, `src/mcp.rs`, `src/handlers.rs`, `src/remote.rs`, `src/error.rs`, `src/main.rs`, `tests/common/mod.rs`, `tests/integration_test.rs`, `tests/cli_test.rs`
- Dependencies: Task 1, Task 2, Task 3, Task 4
- Blocked by: None
- Work: Write failing tests first for every command in a private, an allowlisted, and any other chat, with zero requests of any kind for the last (`INV-6`); redelivery after an outage at each step; authorization of `send_message` before and after `/register` and `/unregister`; cache updates by those commands and by a rejected message (`INV-8`); menu sync in both modes, with a Telegram that fails and one that does not answer; and `list_users` over all three transports. Then implement them. These baseline tests assert behavior that this package changes, so update them in the same step: `both_protocol_eras_list_exactly_five_tools`, `openapi_describes_every_route`, `mcp_and_rest_return_the_same_bodies`, `dry_run_previews_without_contacting_telegram`, `ignored_updates_leave_no_trace`, `telegram_commands_ignore_dry_run`, and the tests in `tests/cli_test.rs` that count every Telegram request of a live `serve`. All other baseline tests must pass unchanged.
- Completion evidence: RED: [Run 5](./verification.md#run-5--2026-12-31), 24 tests failed. GREEN: [Run 6](./verification.md#run-6--2026-12-31). Besides the baseline tests listed above, these also assert changed bodies or counts and were updated: `losing_the_database_is_reported_and_recovers`, `requests_without_the_exact_token_change_nothing`, `stdio_returns_the_same_bodies_as_rest`, and `stdio_survives_a_missing_service_and_a_wrong_token`. `serve_runs_and_warns_without_redis` was added afterwards for behavior that already existed, so it was never seen failing.

## Task 6: Documentation

- [x] Complete the work and its applicable checks.
- Covers: REQ-007 / AC-007-1, REQ-008 / AC-008-1, REQ-009 / AC-009-1, REQ-011 / AC-011-1, REQ-012 / AC-012-1
- Files: `README.md`, `docs/botfather_setup.md`, `docs/deployment.md`, `GEMINI.md`, `.env.example`
- Dependencies: Task 5
- Blocked by: None
- Work: Document the commands, automatic menu sync in place of `/setcommands`, `list_users`, the `migrate` commands, `REDIS_URL`, and the rollback order. `TELEGRAM_ALLOWED_CHAT_IDS` is no longer required for sends. Change the rule in `GEMINI.md` that limits all sends and inbox writes to `TELEGRAM_ALLOWED_CHAT_IDS`, and add one that released migrations are never edited. A failing test first does not apply to documentation.
- Completion evidence: RED does not apply to documentation. Inspected against the code in [Run 8](./verification.md#run-8--2026-12-31). The rollback steps follow [Run 7](./verification.md#run-7--2026-12-31).

## Gate 2: traceability and readiness

| Requirement | AC | ADR or rationale | Design | Task | Planned verification | Status / reason |
| --- | --- | --- | --- | --- | --- | --- |
| REQ-007 | AC-007-1 | [ADR-004](./decisions.md#adr-004-registration-lookups-through-memory-and-redis-with-postgresql-as-the-authority) | [Interfaces](./design.md#interfaces-and-flow) | [Task 1](#task-1-users-and-shared-inbox-in-postgresql), [Task 5](#task-5-commands-authorization-and-list_users), [Task 6](#task-6-documentation) | [AC-007-1](./verification.md#ac-007-1-req-007) | PASS — registration and its effect on inbox and sends mapped |
| REQ-007 | AC-007-2 | [Rationale](./decisions.md#architectural-rationale) | [Dispatch](./design.md#webhook-dispatch-srcservicers) | [Task 5](#task-5-commands-authorization-and-list_users) | [AC-007-2](./verification.md#ac-007-2-req-007) | PASS — other chats, dropped text, and `403` mapped |
| REQ-007 | AC-007-3 | [Rationale](./decisions.md#architectural-rationale) | [Storage](./design.md#storage-srcstorers) | [Task 1](#task-1-users-and-shared-inbox-in-postgresql), [Task 5](#task-5-commands-authorization-and-list_users) | [AC-007-3](./verification.md#ac-007-3-req-007) | PASS — removal, inbox cleanup, and the allowlisted case mapped |
| REQ-007 | AC-007-4 | [ADR-004](./decisions.md#adr-004-registration-lookups-through-memory-and-redis-with-postgresql-as-the-authority) | [Invariants](./design.md#invariants-and-transitions) | [Task 1](#task-1-users-and-shared-inbox-in-postgresql), [Task 5](#task-5-commands-authorization-and-list_users) | [AC-007-4](./verification.md#ac-007-4-req-007) | PASS — outage, redelivery, and concurrent removal mapped |
| REQ-008 | AC-008-1 | [Rationale](./decisions.md#architectural-rationale) | [Replies](./design.md#replies) | [Task 5](#task-5-commands-authorization-and-list_users), [Task 6](#task-6-documentation) | [AC-008-1](./verification.md#ac-008-1-req-008) | PASS — menu text and all three states mapped |
| REQ-008 | AC-008-2 | [Rationale](./decisions.md#architectural-rationale) | [Dispatch](./design.md#webhook-dispatch-srcservicers) | [Task 5](#task-5-commands-authorization-and-list_users) | [AC-008-2](./verification.md#ac-008-2-req-008) | PASS — unanswered commands and redelivery mapped |
| REQ-008 | AC-008-3 | [Rationale](./decisions.md#architectural-rationale) | [Menu sync](./design.md#menu-sync) | [Task 2](#task-2-telegram-command-menu-client), [Task 5](#task-5-commands-authorization-and-list_users) | [AC-008-3](./verification.md#ac-008-3-req-008) | PASS — both callers and the payload mapped |
| REQ-008 | AC-008-4 | [Rationale](./decisions.md#architectural-rationale) | [Menu sync](./design.md#menu-sync) | [Task 2](#task-2-telegram-command-menu-client), [Task 5](#task-5-commands-authorization-and-list_users) | [AC-008-4](./verification.md#ac-008-4-req-008) | PASS — failures, silence, and `dry_run` mapped |
| REQ-009 | AC-009-1 | [Rationale](./decisions.md#architectural-rationale) | [list_users](./design.md#list_users-and-get_bot_status) | [Task 1](#task-1-users-and-shared-inbox-in-postgresql), [Task 5](#task-5-commands-authorization-and-list_users), [Task 6](#task-6-documentation) | [AC-009-1](./verification.md#ac-009-1-req-009) | PASS — six tools, paging, and three transports mapped |
| REQ-009 | AC-009-2 | [Rationale](./decisions.md#architectural-rationale) | [list_users](./design.md#list_users-and-get_bot_status) | [Task 5](#task-5-commands-authorization-and-list_users) | [AC-009-2](./verification.md#ac-009-2-req-009) | PASS — `401`, `400`, `503`, and `stdio` failures mapped |
| REQ-010 | AC-010-1 | [Rationale](./decisions.md#architectural-rationale) | [Storage](./design.md#storage-srcstorers) | [Task 1](#task-1-users-and-shared-inbox-in-postgresql), [Task 5](#task-5-commands-authorization-and-list_users) | [AC-010-1](./verification.md#ac-010-1-req-010) | PASS — field and tool description mapped |
| REQ-010 | AC-010-2 | [ADR-005](./decisions.md#adr-005-eviction-order-instead-of-a-quota-for-each-chat) | [Storage](./design.md#storage-srcstorers) | [Task 1](#task-1-users-and-shared-inbox-in-postgresql) | [AC-010-2](./verification.md#ac-010-2-req-010) | PASS — every branch of the order mapped |
| REQ-011 | AC-011-1 | [ADR-006](./decisions.md#adr-006-embedded-sqlx-migrations-with-undo-scripts-instead-of-liquibase) | [Migration commands](./design.md#migration-commands) | [Task 4](#task-4-migration-commands), [Task 6](#task-6-documentation) | [AC-011-1](./verification.md#ac-011-1-req-011) | PASS — apply, status, undo, and the previous image mapped |
| REQ-011 | AC-011-2 | [ADR-006](./decisions.md#adr-006-embedded-sqlx-migrations-with-undo-scripts-instead-of-liquibase) | [Migration commands](./design.md#migration-commands) | [Task 4](#task-4-migration-commands) | [AC-011-2](./verification.md#ac-011-2-req-011) | PASS — edited, unknown, and failing migrations mapped |
| REQ-012 | AC-012-1 | [ADR-004](./decisions.md#adr-004-registration-lookups-through-memory-and-redis-with-postgresql-as-the-authority) | [Cache](./design.md#registration-cache-srccachers) | [Task 3](#task-3-registration-cache), [Task 5](#task-5-commands-authorization-and-list_users), [Task 6](#task-6-documentation) | [AC-012-1](./verification.md#ac-012-1-req-012) | PASS — both levels, lifetimes, and updates mapped |
| REQ-012 | AC-012-2 | [ADR-004](./decisions.md#adr-004-registration-lookups-through-memory-and-redis-with-postgresql-as-the-authority) | [Cache](./design.md#registration-cache-srccachers) | [Task 3](#task-3-registration-cache), [Task 5](#task-5-commands-authorization-and-list_users) | [AC-012-2](./verification.md#ac-012-2-req-012) | PASS — Redis failures, stale answers, and the setting mapped |

- Backward scope check: PASS — every file, statement, setting, and task serves `REQ-007..REQ-012`.
- Reference and catalog consistency: PASS — `REQ-007..REQ-012`, `ADR-004..ADR-006`, all 16 criteria, and `INV-6..INV-9` agree across `INDEX.md` and the five documents.
