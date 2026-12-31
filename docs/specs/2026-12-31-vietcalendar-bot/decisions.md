# Decisions: Agent-agnostic Telegram MCP and REST bridge with VietCalendar lookup

Governing specification: [spec.md](./spec.md)

## Architectural rationale

- Governs: REQ-001, REQ-002, REQ-003, REQ-004, REQ-005

`vietcalendar-bot` mirrors the Rust (`Axum 0.8` + `Tokio` + `Clap` + `Utoipa`) operational baseline of `/Users/thanghoang/github/vietcalendar` so both services build, containerize, and deploy identically behind `vinhthang.dev`. Because the AI agent platform (`Muse AI`, `Claude Duet`, `Gemini Agent`) and `@BotFather` registration are not finalized yet, the architecture separates settled, vendor-neutral Telegram MCP/REST primitives and `DryRun` onboarding from the `[PROVISIONAL]` vendor connector (`REQ-005`).

## ADR-001: Vendor-neutral MCP and OpenAPI bridge with dry-run bootstrap

- Governs: REQ-001, REQ-002, REQ-005
- State: Proposed
- Context and constraints: The owner has not selected the controlling AI agent yet (`Muse AI`, `Claude Duet`, or `Gemini Agent`), has not registered the bot with `@BotFather` yet, and clarified that daily lunar poetry is only one example use case.
- Viable options:
  1. **Option A (Generic Dual-Transport MCP + OpenAPI Bridge with `DryRun` Mode):** Expose generic messaging/inbox primitives over MCP (`stdio` + HTTP `/mcp` + `/mcp/sse`) and OpenAPI 3.0 REST (`/api/v1/*`), boot in zero-token `DryRun` mode when `TELEGRAM_BOT_TOKEN` is absent, and defer vendor-specific outbound hooks under `REQ-005 [PROVISIONAL]`.
  2. **Option B (Embedded-Agent Workflow Bot):** Embed an OpenAI/Gemini LLM client, internal cron scheduler, and poem-specific endpoints directly inside `vietcalendar-bot`.
- Decision: Select **Option A**. Keeping `vietcalendar-bot` as a pure, authenticated Telegram MCP + OpenAPI bridge with `DryRun` mode allows immediate local validation before `@BotFather` setup and works out-of-the-box with any MCP-capable (`Claude Duet`, `Gemini Agent`, Desktop/CLI agents) or OpenAPI/HTTP-capable (`Muse AI`, webhook/tool runners) agent without rewriting routes per workflow.
- Costs and risks: Requires an external agent or scheduler to trigger creative recurring posts (such as a daily poem), and requires explicit Bearer token authentication (`MCP_AUTH_TOKEN`) on exposed HTTP endpoints.
- Rejected alternatives: **Option B** couples the binary to one LLM API format, forces code edits when switching from daily poems to holiday alerts or custom digests, and breaks local startup prior to `@BotFather` and LLM credential provisioning.
- Inversion bound: If the owner permanently settles on a single headless deployment where no external agent exists and sub-second autonomous AI replies are required 24/7 inside a single container, embedding a direct LLM HTTP client inside `vietcalendar-bot` would outperform the external-agent bridge.
- Affected components: `src/mcp.rs`, `src/handlers.rs`, `src/config.rs`, `src/telegram.rs`, `src/main.rs`, `src/bin/vietcalendar-bot-mcp.rs`.

## ADR-002: Scale-to-zero webhook and atomic JSON state ledger

- Governs: REQ-003, REQ-004
- State: Proposed
- Context and constraints: `vietcalendar` targets scale-to-zero containers (Google Cloud Run `--min-instances 0`, Fly.io, or lightweight VPS Docker) and requires duplicate-send protection (`idempotency_key`) plus a bounded `100`-message webhook inbox without heavy native C dependencies.
- Viable options:
  1. **Option A (`POST /telegram/webhook` + In-Memory `RwLock` with Atomic JSON File Snapshot):** Receive inbound updates via secret-verified HTTP webhook and persist delivery keys plus bounded FIFO inbox state via temp-file write + POSIX `rename` (`STATE_FILE`).
  2. **Option B (Background `getUpdates` Long-Polling + Embedded SQLite):** Run a persistent background polling loop and store deliveries/inbox rows in `rusqlite` (`libsqlite3-sys`).
- Decision: Select **Option A**. HTTP webhooks wake scale-to-zero Cloud Run instances cleanly on `/today` or user messages, while `serde_json` write-temp-and-rename avoids C toolchain/FFI bloat, keeps compile times fast per Simple Rust rules, and supports both volume-backed VPS persistence and ephemeral stateless containers.
- Costs and risks: Full-snapshot JSON writes are `O(N)` in stored keys, and single-file state assumes a single active writer instance (`max-instances=1` when persistence is relied upon).
- Rejected alternatives: **Option B** (`getUpdates` polling) stalls or prevents scale-to-zero on Cloud Run and conflicts with webhook delivery, while SQLite adds unnecessary FFI complexity for a bounded `100`-item inbox and compact idempotency map.
- Inversion bound: If deployment scales horizontally past `1` concurrent writer instance (`max-instances > 1`) or retained idempotency/inbox history exceeds `10,000` records (`>5 MB` per snapshot write), a shared network store (Redis/Postgres) or WAL-mode SQLite on a dedicated single-node volume replaces the atomic JSON snapshot.
- Affected components: `src/state.rs`, `src/handlers.rs`, `src/vietcalendar.rs`.

## Gate 1: normative review

| Check | Status | Evidence / required correction |
| --- | --- | --- |
| Codebase grounding | PASS | Inspected `/Users/thanghoang/github/vietcalendar` (`Cargo.toml`, `src/main.rs`, `src/mcp.rs`, `src/models.rs`, `GEMINI.md`) and verified greenfield repo `/Users/thanghoang/github/vietcalendar-bot`. |
| Attributable intent and explicit scope | PASS | `REQ-001..REQ-005` trace directly to owner prompts and clarifications (generic tools, pre-BotFather dry-run, `/today` via `vinhthang.dev`, poem as example only, explicit `Non-goals`). |
| Observable requirements and meaningful acceptance criteria | PASS | `REQ-001..REQ-004` each specify deterministic EARS success and boundary/failure ACs (`AC-001-1..AC-004-2`), and `REQ-005` defines settled `AC-005-1` plus scoped `AC-005-2 [PROVISIONAL]`. |
| Assumptions and owner-deferred questions are explicit | PASS | Reversible defaults (`VIETCALENDAR_URL`, `STATE_FILE`) and owner-deferred agent choice (`Muse AI` / `Claude Duet` / `Gemini Agent` in `REQ-005 [PROVISIONAL]`) are explicitly recorded with zero `TODO` markers. |
| Architectural rationale respects requirements | PASS | `ADR-001` and `ADR-002` govern `REQ-001..REQ-005` with concrete viable options, tradeoffs, and numeric/topological Inversion Bounds without overriding any requirement. |
| IDs, references, and revision route are consistent | PASS | Fresh greenfield allocation `REQ-001..REQ-005` and `ADR-001..ADR-002` synchronized between `docs/specs/INDEX.md`, `spec.md`, and `decisions.md`. |
