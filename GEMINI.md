# VietCalendar-Bot Project Guidelines for Antigravity AI

Primary architectural rules and domain invariants for `vietcalendar-bot`, the Telegram companion service to `vietcalendar` (`vinhthang.dev`).

---

## 1. Specification-First Governance (`docs/specs/`)

Before modifying HTTP routes, MCP tool schemas, webhook contracts, or state persistence:

1. Inspect [`docs/specs/INDEX.md`](docs/specs/INDEX.md) and the active specification package under `docs/specs/`.
2. Keep `vietcalendar-bot` **agent-agnostic and workflow-generic**:
   - Never hardcode single-use workflow schemas (such as daily poetry) into core MCP tool names, REST paths, or state structs. Workflows like a daily lunar poem are examples executed by external agents (`Muse AI`, `Claude Duet`, `Gemini Agent`) composing `vietcalendar` + `vietcalendar-bot`.
   - Never add vendor-specific AI agent SDK dependencies to the core crate (`REQ-005`); `tests/dependency_policy.rs` enforces this.

---

## 2. Core Domain & Operational Invariants

1. **Lunar Date Representation (`vietcalendar` Compatibility):**
   - **NEVER** store or validate Vietnamese lunar dates with `chrono::NaiveDate` (lunar month 2 can have 30 days, which panics or fails Gregorian validation).
   - Use a dedicated `LunarDate { day: i32, month: i32, year: i32, is_leap: bool }` struct when decoding `vietcalendar` payloads from `vinhthang.dev`.

2. **Pre-BotFather `DryRun` Bootstrap:**
   - The service must start and pass all local MCP/REST checks when `TELEGRAM_BOT_TOKEN` is unset (defaulting to `DryRun` mode unless `DRY_RUN=false` is explicitly enforced).
   - Never require live Telegram credentials in unit or integration tests; inject a local mock HTTP server.
   - Tests need a disposable PostgreSQL 18 and Redis 7.4. Never point `DATABASE_URL` or `REDIS_URL` at the cluster when running tests, because `#[sqlx::test]` creates and drops databases and the cache tests write keys.

3. **Axum HTTP Error Discipline:**
   - Never return `Result<Json<T>, String>` from Axum handlers.
   - Map all errors through `AppError` into explicit HTTP status codes (`400`, `401`, `403`, `404`, `409`, `502`, `503`, `504`) with JSON `{ "error": "<code>", "message": "<detail>" }` payloads (`401` carries only `error`).

4. **Timezone & Safety Boundaries:**
   - Anchor default calendar day lookups (`/today`) to Vietnam Indochina Time (`UTC+7`).
   - Accept `send_message` and inbox writes only for chats that are in `TELEGRAM_ALLOWED_CHAT_IDS` or registered with `/register` (`INV-6`). Check a registration again in the transaction that stores a message (`INV-7`); a cached answer alone is never enough for the inbox. Enforce constant-time Bearer token comparison on HTTP `/mcp` and `/api/v1/*`, and `X-Telegram-Bot-Api-Secret-Token` verification on `POST /telegram/webhook`.

5. **Database Migrations:**
   - Change the schema only through a new `migrations/<version>_<name>.up.sql` with a `.down.sql`. Never edit a released migration; add its checksum to `released_migrations_are_unchanged` in `src/store.rs`.

6. **Simple Rust (`@matklad` Minimalism):**
   - Prefer concrete `struct`s and closed `enum`s with exhaustive `match` over `Arc<dyn Trait>` indirection.
   - Enable only minimal required `Cargo.toml` features and forbid `.unwrap()` / `.expect()` in request paths.
