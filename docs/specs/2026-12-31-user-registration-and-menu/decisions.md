# Decisions: Self-service Telegram user registration, start command menu, and agent user discovery

Governing specification: [spec.md](./spec.md)

## Architectural rationale

- Governs: REQ-007, REQ-008, REQ-009, REQ-010

These choices were settled by the owner during `/grill-me` (2026-12-31) or follow from them:

- **Open registration in private chats only (`REQ-007`).** Owner selection. There is no passcode, approval queue, or admin screen, and group members cannot switch a shared chat on or off. The cost is that strangers can use the bot and write to the agent's inbox, which `REQ-010` bounds.
- **Registered chats are added to `TELEGRAM_ALLOWED_CHAT_IDS`, not a replacement for it (`REQ-007`).** Owner selection. The cluster configuration and allowlisted groups keep working.
- **`/unregister` clears the inbox unless the chat is allowlisted (`REQ-007`).** Owner selection. `deliveries` and `processed_updates` stay, because duplicate protection depends on them.
- **`setMyCommands` and a text menu (`REQ-008`).** Owner selection. Telegram makes `/command` tappable in any message, so no `callback_query` handling is needed.
- **Read-only `list_users` (`REQ-009`).** Owner selection. Consent is given and withdrawn only in Telegram. The list is paged because open registration has no upper bound, and adding a limit after release would change the contract.
- **`allowlisted` on each inbox entry (`REQ-010`).** The agent acts on inbox text and holds the Bearer token, so it must be able to tell the owner's messages from public ones. No other operation reveals which chats are allowlisted.

## ADR-004: Registration lookups through memory and Redis, with PostgreSQL as the authority

- Governs: REQ-007, REQ-012
- State: Accepted
- Context and constraints: The webhook and `send_message` must decide whether a chat is allowlisted or registered. The service runs as one pod next to PostgreSQL. The cluster's Redis is shared, has no password, and never evicts.
- Viable options:
  1. **Option A (no cache):** Query `bot_users` by primary key each time.
  2. **Option B (memory only):** Keep answers in the process for 30 seconds.
  3. **Option C (memory and Redis):** Option B, plus a Redis entry of 4 minutes for registered chats.
- Decision: **Option C**, chosen by the owner. Memory absorbs repeated messages, above all from strangers. Redis keeps the answers across restarts and is ready for a second replica.
- Costs and risks:
  - Redis becomes an optional dependency: one crate (`redis` 1.8.6), one setting, and a Redis service in the tests. With one replica it saves only the lookups after a restart.
  - A cached answer can be out of date. `INV-8` limits when, and `INV-7` keeps it away from the inbox.
  - Any pod in the cluster can write to this Redis, so a forged entry could make a chat a valid target for up to 5 minutes. The caller still needs the Bearer token.
- Rejected alternatives: Option A costs a query for each stranger's message. Option B alone gives the same result with one replica, but the owner asked for both levels; leaving `REDIS_URL` unset selects it.
- Inversion bound: Redis lookups with a p99 at or above that of the PostgreSQL primary-key lookup, both measured from the pod. Then Redis adds only risk, and Option B is better.
- Affected components: `src/cache.rs` (new), `src/service.rs`, `src/config.rs`.

## ADR-005: Eviction order instead of a quota for each chat

- Governs: REQ-010
- State: Accepted
- Context and constraints: The inbox holds 100 entries for all chats, and `list_inbox` can return all of them in one call. With open registration, one sender can fill it.
- Viable options:
  1. **Option A (eviction order):** Keep one inbox of 100. Remove acknowledged entries first, then entries of the public chat that holds the most, and entries of allowlisted chats last.
  2. **Option B (quota for each chat):** Keep up to 20 entries for each registered chat and 100 for the allowlisted ones.
- Decision: **Option A**. It changes the `ORDER BY` of one statement. The total stays at 100, so an agent still sees everything in one call, and nothing changes while only allowlisted chats write.
- Costs and risks: When 100 unacknowledged entries of allowlisted chats fill the inbox, a public message is dropped at once. Several colluding accounts can push out other public users' messages, but never those of an allowlisted chat.
- Rejected alternatives: Option B has no upper bound on the total, since anyone can register, so `list_inbox` would also need paging.
- Inversion bound: More than 100 unacknowledged entries between two agent polls in normal use.
- Affected components: `src/store.rs`.

## ADR-006: Embedded `sqlx` migrations with undo scripts instead of Liquibase

- Governs: REQ-011
- State: Accepted
- Context and constraints: The owner asked for "something like liquidbase". The service already embeds `sqlx` migrations, which record a version, checksum, and time in `_sqlx_migrations`, reject an edited migration, and lock the database while they run. Listing and undoing changes is missing. The image is distroless, and the container root filesystem is read-only.
- Viable options:
  1. **Option A (`sqlx`):** Write new migrations as `.up.sql` and `.down.sql` pairs, and add `migrate status` and `migrate undo` to the CLI.
  2. **Option B (Liquibase):** Move the schema to a Liquibase changelog and run the `liquibase` image as an init container before the service.
- Decision: **Option A**. It gives the parts of Liquibase that this service needs (a changelog, checksums, history, a lock, status, and rollback) with the current dependency. The schema and the code that needs it stay in one image, so they cannot be deployed apart.
- Costs and risks: Undo scripts are written by hand and need their own tests. Undoing must happen before the older image is deployed, because `sqlx` does not start on an unknown migration. There is no command that previews SQL; the scripts in `migrations/` are the preview.
- Rejected alternatives: Option B adds a second image (about 103 MB compressed for `arm64`, version 5.0.1), an init container, and a second copy of the credentials. It also replaces the schema setup that `serve` and every `#[sqlx::test]` rely on, and `_sqlx_migrations` would have to be converted.
- Inversion bound: A second application that changes the same database, or a rule that someone other than the service must review and apply schema changes.
- Affected components: `migrations/`, `src/store.rs`, `src/main.rs`.

## Gate 1: normative review

| Check | Status | Evidence / required correction |
| --- | --- | --- |
| Codebase grounding | PASS | Read all of `src/`, `migrations/0001_init.sql`, and the affected tests at `5bb3e76`, and `sqlx` 0.9.1's `migrator.rs`. Started the deployed image on a disposable PostgreSQL 18 before and after a migration `0002`, and ran the current and the proposed eviction statements there. Inspected the cluster's Redis read-only. |
| Attributable intent and explicit scope | PASS | Quotes the owner's requests and lists the five `/grill-me` selections. `REQ-010` is marked as derived from decisions 1 and 2. `REQ-011` and `REQ-012` quote requests made during the review. Approval queues, group registration, rate limits, and Liquibase itself are under `Non-goals`. |
| Observable requirements and meaningful acceptance criteria | PASS | `REQ-007..REQ-012` each have success and boundary criteria with exact statuses, codes, and limits, including concurrent `/unregister`, redelivery after an outage, a full inbox, a failed undo, and a Redis outage. |
| Assumptions and owner-deferred questions are explicit | PASS | Seven reversible assumptions are listed in `spec.md`. No question is deferred. |
| Architectural rationale respects requirements | PASS | Owner selections are in the rationale. `ADR-004..ADR-006` each compare workable options and give a measurable inversion bound. |
| IDs, references, and revision route are consistent | PASS | The parent package has been tested, so this is a linked delta with `Changes` and `Previous contract` on every requirement that alters it; `REQ-012` is an addition. It was never approved, so it is amended in place: `REQ-007..REQ-009` and `ADR-004` keep their IDs, and `REQ-010..REQ-012`, `ADR-005`, and `ADR-006` are new. `INDEX.md` matches. |
