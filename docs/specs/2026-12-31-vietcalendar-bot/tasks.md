# Tasks: Agent-agnostic Telegram MCP and REST bridge with VietCalendar lookup

Sources: [spec.md](./spec.md), [design.md](./design.md)

## Task 1: Core models

- [ ] Complete the work and its applicable checks.
- Covers: REQ-002 / AC-002-1, AC-002-2, REQ-005 / AC-005-1
- Files: `Cargo.toml` (new), `.env.example` (new), `src/lib.rs` (new), `src/config.rs` (new), `src/models.rs` (new), `src/error.rs` (new)
- Dependencies: None
- Blocked by: None
- Work: Write failing unit tests in `src/config.rs` and `src/models.rs` first (`rtk cargo test`) verifying zero-token `BotMode::DryRun` resolution (`INV-4`), `DRY_RUN=false` missing-token failure (`AC-002-2`), `LunarDate` 30-day lunar February serialization without `chrono::NaiveDate`, `AppError` HTTP status mapping, and absence of vendor-specific agent crates in `Cargo.toml` (`AC-005-1`), then implement the foundation types.
- Completion evidence: Not executed.

## Task 2: State ledger

- [ ] Complete the work and its applicable checks.
- Covers: REQ-003 / AC-003-1, AC-003-2, REQ-004 / AC-004-1, AC-004-2
- Files: `src/formatter.rs` (new), `src/state.rs` (new)
- Dependencies: Task 1
- Blocked by: None
- Work: Write failing unit tests in `src/formatter.rs` and `src/state.rs` first (`rtk cargo test`) asserting HTML entity escaping, empty/`>4096`-char boundary rejections, `(Absent, Sending, Delivered)` idempotency transitions (`INV-1`, `INV-2`), crash-reload disposal of transient `Sending` claims (`INV-2`), `update_id` deduplication and `100`-entry FIFO eviction (`INV-3`), and allowlist enforcement (`INV-4`), then implement both modules.
- Completion evidence: Not executed.

## Task 3: HTTP clients

- [ ] Complete the work and its applicable checks.
- Covers: REQ-002 / AC-002-1, AC-002-2, REQ-003 / AC-003-1, AC-003-2, REQ-004 / AC-004-1, AC-004-2
- Files: `src/telegram.rs` (new), `src/vietcalendar.rs` (new), `docs/botfather_setup.md` (new)
- Dependencies: Task 1
- Blocked by: None
- Work: Write failing tests against a local `axum` mock HTTP server (`rtk cargo test`) verifying zero socket connections in `BotMode::DryRun` (`INV-4`), `Live` calls for `getMe`, `sendMessage`, `setWebhook`, `getWebhookInfo`, and `deleteWebhook`, upstream Telegram `4xx`/`5xx` error mapping (`INV-2`), and `VietCalendarClient` decoding of `UTC+7` solar/lunar/holiday responses plus timeout fallback, then implement the clients and `@BotFather` setup guide.
- Completion evidence: Not executed.

## Task 4: Server routes

- [ ] Complete the work and its applicable checks.
- Covers: REQ-001 / AC-001-1, AC-001-2, REQ-002 / AC-002-1, AC-002-2, REQ-003 / AC-003-1, AC-003-2, REQ-004 / AC-004-1, AC-004-2, REQ-005 / AC-005-1
- Files: `src/mcp.rs` (new), `src/handlers.rs` (new), `src/main.rs` (new), `src/bin/vietcalendar-bot-mcp.rs` (new), `tests/integration_test.rs` (new), `Dockerfile` (new), `README.md`
- Dependencies: Task 2, Task 3
- Blocked by: None
- Work: Write failing integration tests in `tests/integration_test.rs` first (`rtk cargo test`) covering `stdio` and HTTP MCP (`POST /mcp`, `GET /mcp/sse`, `POST /mcp/message`), constant-time Bearer `401` rejections (`AC-001-2`), `/api/v1/*` and `/swagger-ui` parity, concurrent `idempotency_key` deduplication and failure rollback (`INV-1`, `INV-2`), `POST /telegram/webhook` `/today` and bounded inbox flows (`INV-3`, `INV-4`), and CLI `check` / `webhook` subcommands, then implement handlers, binaries, `Dockerfile`, and `README.md` example workflow updates.
- Completion evidence: Not executed.

## Task 5: Agent hook

- [ ] Complete the work and its applicable checks.
- Covers: REQ-005 / AC-005-2
- Files: `src/agent_connector.rs` (new)
- Dependencies: Task 4
- Blocked by: REQ-005 [PROVISIONAL] (pending owner selection among Muse AI, Claude Duet, and Gemini Agent)
- Work: Blocked until the owner resolves `REQ-005 [PROVISIONAL]` by selecting the target AI agent platform and confirming whether an outbound webhook/session push connector is needed beyond inbound MCP and REST.
- Completion evidence: Not executed.

## Gate 2: traceability and readiness

| Requirement | AC | ADR or rationale | Design | Task | Planned verification | Status / reason |
| --- | --- | --- | --- | --- | --- | --- |
| REQ-001 | AC-001-1 | [ADR-001](./decisions.md#adr-001-vendor-neutral-mcp-and-openapi-bridge-with-dry-run-bootstrap) | [Interfaces](./design.md#interfaces-and-flow) | [Task 4](#task-4-server-routes) | [AC-001-1](./verification.md#ac-001-1-req-001) | PASS — stdio + HTTP/SSE MCP and OpenAPI parity mapped |
| REQ-001 | AC-001-2 | [ADR-001](./decisions.md#adr-001-vendor-neutral-mcp-and-openapi-bridge-with-dry-run-bootstrap) | [Boundaries](./design.md#boundaries-and-recovery) | [Task 4](#task-4-server-routes) | [AC-001-2](./verification.md#ac-001-2-req-001) | PASS — constant-time Bearer 401 check mapped |
| REQ-002 | AC-002-1 | [ADR-001](./decisions.md#adr-001-vendor-neutral-mcp-and-openapi-bridge-with-dry-run-bootstrap) | [Components](./design.md#components) | [Task 1](#task-1-core-models), [Task 3](#task-3-http-clients), [Task 4](#task-4-server-routes) | [AC-002-1](./verification.md#ac-002-1-req-002) | PASS — DryRun preview and CLI onboarding mapped |
| REQ-002 | AC-002-2 | [ADR-001](./decisions.md#adr-001-vendor-neutral-mcp-and-openapi-bridge-with-dry-run-bootstrap) | [Boundaries](./design.md#boundaries-and-recovery) | [Task 1](#task-1-core-models), [Task 3](#task-3-http-clients), [Task 4](#task-4-server-routes) | [AC-002-2](./verification.md#ac-002-2-req-002) | PASS — missing-token fail-fast guard mapped |
| REQ-003 | AC-003-1 | [ADR-002](./decisions.md#adr-002-scale-to-zero-webhook-and-atomic-json-state-ledger) | [Interfaces](./design.md#interfaces-and-flow) | [Task 2](#task-2-state-ledger), [Task 3](#task-3-http-clients), [Task 4](#task-4-server-routes) | [AC-003-1](./verification.md#ac-003-1-req-003) | PASS — HTML card send and idempotency_key dedup mapped |
| REQ-003 | AC-003-2 | [ADR-002](./decisions.md#adr-002-scale-to-zero-webhook-and-atomic-json-state-ledger) | [Boundaries](./design.md#boundaries-and-recovery) | [Task 2](#task-2-state-ledger), [Task 3](#task-3-http-clients), [Task 4](#task-4-server-routes) | [AC-003-2](./verification.md#ac-003-2-req-003) | PASS — allowlist, 4096-char, in-flight conflict, and rollback checks mapped |
| REQ-004 | AC-004-1 | [ADR-002](./decisions.md#adr-002-scale-to-zero-webhook-and-atomic-json-state-ledger) | [Interfaces](./design.md#interfaces-and-flow) | [Task 2](#task-2-state-ledger), [Task 3](#task-3-http-clients), [Task 4](#task-4-server-routes) | [AC-004-1](./verification.md#ac-004-1-req-004) | PASS — webhook /today lookup and FIFO inbox ack flow mapped |
| REQ-004 | AC-004-2 | [ADR-002](./decisions.md#adr-002-scale-to-zero-webhook-and-atomic-json-state-ledger) | [Boundaries](./design.md#boundaries-and-recovery) | [Task 2](#task-2-state-ledger), [Task 3](#task-3-http-clients), [Task 4](#task-4-server-routes) | [AC-004-2](./verification.md#ac-004-2-req-004) | PASS — webhook secret 401, update_id dedup, 100-cap eviction, and upstream fallback mapped |
| REQ-005 | AC-005-1 | [ADR-001](./decisions.md#adr-001-vendor-neutral-mcp-and-openapi-bridge-with-dry-run-bootstrap) | [Components](./design.md#components) | [Task 1](#task-1-core-models), [Task 4](#task-4-server-routes) | [AC-005-1](./verification.md#ac-005-1-req-005) | PASS — vendor-free Cargo.toml and generic example workflow check mapped |
| REQ-005 | AC-005-2 | [ADR-001](./decisions.md#adr-001-vendor-neutral-mcp-and-openapi-bridge-with-dry-run-bootstrap) | [Unresolved](./design.md#dependencies-and-unresolved-design-work) | [Task 5](#task-5-agent-hook) | [AC-005-2](./verification.md#ac-005-2-req-005) | BLOCKED — pending owner selection among Muse AI, Claude Duet, and Gemini Agent |

- Backward scope check: PASS — every component row and task directly serves `REQ-001..REQ-005` with zero unrequested features, and concurrent wave `Task 2` / `Task 3` declare strictly disjoint `- Files:` write-sets.
- Reference and catalog consistency: PASS — all `REQ-001..REQ-005`, `ADR-001..ADR-002`, `AC`, `INV-1..INV-4`, and heading anchors align across `INDEX.md` and all five package documents.
