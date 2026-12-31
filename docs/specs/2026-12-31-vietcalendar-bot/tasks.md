# Tasks: Agent-agnostic Telegram MCP and REST bridge with VietCalendar lookup

Sources: [spec.md](./spec.md), [design.md](./design.md)

Tasks run in sequence, because most of them add a module to `src/lib.rs`. Storage tests use `#[sqlx::test]`, which creates and drops databases on the server named by `DATABASE_URL`: point it at a disposable local PostgreSQL 18, never at the cluster.

## Task 1: Core models

- [x] Complete the work and its applicable checks.
- Covers: REQ-001 / AC-001-2, REQ-002 / AC-002-1, AC-002-2, REQ-005 / AC-005-1, REQ-006 / AC-006-2
- Files: `Cargo.toml`, `Cargo.lock`, `.env.example`, `src/lib.rs`, `src/config.rs`, `src/models.rs`, `src/error.rs`, `tests/dependency_policy.rs`
- Dependencies: None
- Blocked by: None
- Work: Write failing tests first for mode resolution across every combination of `TELEGRAM_BOT_TOKEN` (unset, empty, set) and `DRY_RUN` (unset, `true`, `false`, invalid), required and empty secrets, chat list parsing, a lunar February 30 in `LunarDate`, the status and body of each `AppError`, and the direct-dependency allowlist read from `cargo metadata`. Then implement the types.
- Completion evidence: RED: 20 of 21 unit tests panicked on unimplemented functions. GREEN: [Run 1](./verification.md#run-1--2026-12-31). `tests/dependency_policy.rs` passed from the start, so it was checked by removing one allowlist entry, which made it fail.

## Task 2: Storage and rendering

- [x] Complete the work and its applicable checks.
- Covers: REQ-003 / AC-003-1, AC-003-2, AC-003-3, AC-003-4, AC-003-5, REQ-004 / AC-004-3, REQ-006 / AC-006-1
- Files: `src/lib.rs`, `src/formatter.rs`, `src/store.rs`, `migrations/0001_init.sql`
- Dependencies: Task 1
- Blocked by: None
- Work: Write failing tests first for escaping in both formats, the 4096 and 4097 boundary, every delivery transition in `design.md` including a claim aged past 60 seconds and a late result from a replaced claim (`INV-1`, `INV-2`), separation of `dry_run` and `live` keys, concurrent inserts at the 100-entry limit and eviction order (`INV-3`), and running migrations twice. Then implement the renderer and the store.
- Completion evidence: RED: all 25 formatter and store tests failed on unimplemented functions. GREEN: [Run 1](./verification.md#run-1--2026-12-31).

## Task 3: HTTP clients

- [x] Complete the work and its applicable checks.
- Covers: REQ-002 / AC-002-3, REQ-003 / AC-003-3, AC-003-4, REQ-004 / AC-004-1, AC-004-4
- Files: `src/lib.rs`, `src/telegram.rs`, `src/vietcalendar.rs`, `docs/botfather_setup.md`
- Dependencies: Task 2
- Blocked by: None
- Work: Write failing tests first against a local Axum mock for the exact `setWebhook` body, the classification of `200`, `400`, `429` with `retry_after`, `500`, refused connection, timeout, and a connection dropped after the request (`INV-2`), and `get_today_lunar` decoding for a valid result, a JSON-RPC error with HTTP `200`, malformed content, and a 3-second timeout. Then implement both clients and write the registration guide.
- Completion evidence: RED: 12 of 13 client tests failed on unimplemented functions; the other asserts the 3-second constant. GREEN: [Run 1](./verification.md#run-1--2026-12-31).

## Task 4: Server routes

- [x] Complete the work and its applicable checks.
- Covers: REQ-001 / AC-001-1, AC-001-2, AC-001-3, REQ-002 / AC-002-1, REQ-003 / AC-003-1, AC-003-2, AC-003-3, AC-003-4, AC-003-5, REQ-004 / AC-004-1, AC-004-2, AC-004-3, AC-004-4, REQ-006 / AC-006-3
- Files: `src/lib.rs`, `src/service.rs`, `src/mcp.rs`, `src/handlers.rs`, `tests/common/mod.rs`, `tests/integration_test.rs`
- Dependencies: Task 3
- Blocked by: None
- Work: Write failing integration tests first for MCP and REST parity in both protocol eras, authentication, `Host`, and `Origin` rejection, concurrent sends with one key (`INV-1`), unconfirmed and rejected sends (`INV-2`), webhook commands, duplicates, and inbox flow (`INV-3`), zero Telegram requests in `dry_run` and allowlist enforcement (`INV-4`), and loss and return of the database. Then implement the operations, tools, and routes.
- Completion evidence: RED: all 26 integration tests failed against an empty router. GREEN: [Run 1](./verification.md#run-1--2026-12-31).

## Task 5: Agent hook

- [ ] Complete the work and its applicable checks.
- Covers: REQ-005 / AC-005-2
- Files: `src/agent_connector.rs` (new)
- Dependencies: Task 4
- Blocked by: REQ-005 [PROVISIONAL] (pending owner selection among Muse AI, Claude Duet, and Gemini Agent)
- Work: Blocked until the owner resolves `REQ-005 [PROVISIONAL]` by selecting the target AI agent platform and confirming whether an outbound connector is needed beyond inbound MCP and REST.
- Completion evidence: Not executed.

## Task 6: Command line and stdio

- [x] Complete the work and its applicable checks.
- Covers: REQ-001 / AC-001-1, AC-001-2, AC-001-4, REQ-002 / AC-002-2, AC-002-3, AC-002-4, REQ-006 / AC-006-2
- Files: `src/lib.rs`, `src/main.rs`, `src/remote.rs`, `src/mcp.rs`, `src/store.rs`, `tests/cli_test.rs`
- Dependencies: Task 4
- Blocked by: None
- Work: Write failing tests first that run the built binary: `serve` startup failures and their exit codes, `check` and `webhook` against a mock Telegram, and `mcp` over `stdio` against a running service, a stopped service, and a wrong token, with `DATABASE_URL` unset in the `mcp` process (`INV-5`). Then implement the subcommands and the REST client.
- Completion evidence: RED: all 9 command-line tests failed against an empty `main`. GREEN: [Run 1](./verification.md#run-1--2026-12-31).

## Task 7: Container and deployment guide

- [x] Complete the work and its applicable checks.
- Covers: REQ-005 / AC-005-1, REQ-006 / AC-006-1
- Files: `Dockerfile`, `.dockerignore`, `docs/deployment.md`, `README.md`
- Dependencies: Task 6
- Blocked by: None
- Work: Build the image for `linux/arm64` and run it against a disposable PostgreSQL, replacing the container between calls (`INV-5`); a failing test first does not apply to an image build. Write the deployment guide (database and role, Secret keys, environment, `Host` configuration, `arm64` node selector, probes, and webhook activation) and update the README example.
- Completion evidence: A failing test first does not apply to an image build. GREEN: [Run 2](./verification.md#run-2--2026-12-31).

## Task 8: Code review fixes

- [x] Complete the work and its applicable checks.
- Covers: REQ-001 / AC-001-1, AC-001-4, REQ-003 / AC-003-4, REQ-004 / AC-004-1, AC-004-3, REQ-006 / AC-006-2, AC-006-3
- Files: `Cargo.toml`, `Cargo.lock`, `Dockerfile`, `src/main.rs`, `src/models.rs`, `src/remote.rs`, `src/service.rs`, `src/store.rs`, `src/telegram.rs`, `tests/common/mod.rs`, `tests/integration_test.rs`, `tests/cli_test.rs`, `docs/code-review.md`
- Dependencies: Task 7
- Blocked by: None
- Work: Fix every finding in [the review](../../code-review.md), with a failing test first for each change in behavior (`INV-1`, `INV-2`). The dependency upgrade and the pinned base images change no behavior, so `cargo audit` and the image build check them instead.
- Completion evidence: RED: 7 tests failed, each on the reported behavior. GREEN: [Run 3](./verification.md#run-3--2026-12-31).

## Task 9: GitHub Actions

- [x] Complete the work and its applicable checks.
- Covers: REQ-006 / AC-006-1
- Files: `.github/workflows/ci.yml`, `docs/deployment.md`, `README.md`
- Dependencies: Task 8
- Blocked by: None
- Work: Test on an `arm64` runner with a PostgreSQL 18 service, then publish the image to `ghcr.io` from `main` and version tags. A failing test first does not apply to a workflow; its first run on GitHub is the check.
- Completion evidence: [Run 4](./verification.md#run-4--2026-12-31). The first run tested, built, and published the image, and `arm10` pulled it without credentials.

## Task 10: Fleet chart entry

- [x] Complete the work and its applicable checks.
- Covers: REQ-006 / AC-006-1
- Files: `docs/deployment.md`
- Dependencies: Task 9
- Blocked by: None
- Work: In the [`oci` repository](https://github.com/vinhthang/oci/commit/0e8a561), add the bot to the umbrella chart, pinned to the published digest and disabled until its Secret exists, and add the public route. Point the deployment guide at the chart instead of repeating the manifests.
- Completion evidence: RED: 4 of the 30 tests in the three changed `oci` test files failed before the chart, route, and ADR existed. GREEN: all 65 `oci` tests passed at `oci` commit `0e8a561`; see [Run 4](./verification.md#run-4--2026-12-31).

## Gate 2: traceability and readiness

| Requirement | AC | ADR or rationale | Design | Task | Planned verification | Status / reason |
| --- | --- | --- | --- | --- | --- | --- |
| REQ-001 | AC-001-1 | [ADR-001](./decisions.md#adr-001-official-mcp-sdk-instead-of-hand-written-json-rpc) | [Interfaces](./design.md#interfaces-and-flow) | [Task 4](#task-4-server-routes), [Task 6](#task-6-command-line-and-stdio), [Task 8](#task-8-code-review-fixes) | [AC-001-1](./verification.md#ac-001-1-req-001) | PASS — both transports and both protocol eras mapped |
| REQ-001 | AC-001-2 | [Rationale](./decisions.md#architectural-rationale) | [Boundaries](./design.md#boundaries-and-recovery) | [Task 1](#task-1-core-models), [Task 4](#task-4-server-routes), [Task 6](#task-6-command-line-and-stdio) | [AC-001-2](./verification.md#ac-001-2-req-001) | PASS — request and startup checks mapped |
| REQ-001 | AC-001-3 | [ADR-001](./decisions.md#adr-001-official-mcp-sdk-instead-of-hand-written-json-rpc) | [Boundaries](./design.md#boundaries-and-recovery) | [Task 4](#task-4-server-routes) | [AC-001-3](./verification.md#ac-001-3-req-001) | PASS — `Host`, `Origin`, and version checks mapped |
| REQ-001 | AC-001-4 | [Rationale](./decisions.md#architectural-rationale) | [Components](./design.md#components) | [Task 6](#task-6-command-line-and-stdio), [Task 8](#task-8-code-review-fixes) | [AC-001-4](./verification.md#ac-001-4-req-001) | PASS — stdio forwarding failures mapped |
| REQ-002 | AC-002-1 | [Rationale](./decisions.md#architectural-rationale) | [Interfaces](./design.md#interfaces-and-flow) | [Task 1](#task-1-core-models), [Task 4](#task-4-server-routes) | [AC-002-1](./verification.md#ac-002-1-req-002) | PASS — mode resolution and preview mapped |
| REQ-002 | AC-002-2 | [Rationale](./decisions.md#architectural-rationale) | [Interfaces](./design.md#interfaces-and-flow) | [Task 1](#task-1-core-models), [Task 6](#task-6-command-line-and-stdio) | [AC-002-2](./verification.md#ac-002-2-req-002) | PASS — missing-token exits mapped |
| REQ-002 | AC-002-3 | [Rationale](./decisions.md#architectural-rationale) | [Components](./design.md#components) | [Task 3](#task-3-http-clients), [Task 6](#task-6-command-line-and-stdio) | [AC-002-3](./verification.md#ac-002-3-req-002) | PASS — exact Telegram calls mapped |
| REQ-002 | AC-002-4 | [Rationale](./decisions.md#architectural-rationale) | [Components](./design.md#components) | [Task 6](#task-6-command-line-and-stdio) | [AC-002-4](./verification.md#ac-002-4-req-002) | PASS — invalid webhook input mapped |
| REQ-003 | AC-003-1 | [ADR-003](./decisions.md#adr-003-unconfirmed-sends-become-unknown-instead-of-retryable) | [Interfaces](./design.md#interfaces-and-flow) | [Task 2](#task-2-storage-and-rendering), [Task 4](#task-4-server-routes) | [AC-003-1](./verification.md#ac-003-1-req-003) | PASS — send, repeat, force, and both formats mapped |
| REQ-003 | AC-003-2 | [ADR-003](./decisions.md#adr-003-unconfirmed-sends-become-unknown-instead-of-retryable) | [Interfaces](./design.md#interfaces-and-flow) | [Task 2](#task-2-storage-and-rendering), [Task 4](#task-4-server-routes) | [AC-003-2](./verification.md#ac-003-2-req-003) | PASS — validation and in-progress conflict mapped |
| REQ-003 | AC-003-3 | [ADR-003](./decisions.md#adr-003-unconfirmed-sends-become-unknown-instead-of-retryable) | [Interfaces](./design.md#interfaces-and-flow) | [Task 2](#task-2-storage-and-rendering), [Task 3](#task-3-http-clients), [Task 4](#task-4-server-routes) | [AC-003-3](./verification.md#ac-003-3-req-003) | PASS — certain rejection and restore mapped |
| REQ-003 | AC-003-4 | [ADR-003](./decisions.md#adr-003-unconfirmed-sends-become-unknown-instead-of-retryable) | [Interfaces](./design.md#interfaces-and-flow) | [Task 2](#task-2-storage-and-rendering), [Task 3](#task-3-http-clients), [Task 4](#task-4-server-routes), [Task 8](#task-8-code-review-fixes) | [AC-003-4](./verification.md#ac-003-4-req-003) | PASS — unconfirmed outcomes and crash mapped |
| REQ-003 | AC-003-5 | [Rationale](./decisions.md#architectural-rationale) | [Interfaces](./design.md#interfaces-and-flow) | [Task 2](#task-2-storage-and-rendering), [Task 4](#task-4-server-routes) | [AC-003-5](./verification.md#ac-003-5-req-003) | PASS — dry-run and live separation mapped |
| REQ-004 | AC-004-1 | [ADR-002](./decisions.md#adr-002-telegram-webhook-instead-of-long-polling) | [Interfaces](./design.md#interfaces-and-flow) | [Task 3](#task-3-http-clients), [Task 4](#task-4-server-routes), [Task 8](#task-8-code-review-fixes) | [AC-004-1](./verification.md#ac-004-1-req-004) | PASS — commands and lunar decoding mapped |
| REQ-004 | AC-004-2 | [ADR-002](./decisions.md#adr-002-telegram-webhook-instead-of-long-polling) | [Boundaries](./design.md#boundaries-and-recovery) | [Task 4](#task-4-server-routes) | [AC-004-2](./verification.md#ac-004-2-req-004) | PASS — secret, duplicate, and ignored updates mapped |
| REQ-004 | AC-004-3 | [Rationale](./decisions.md#architectural-rationale) | [Interfaces](./design.md#interfaces-and-flow) | [Task 2](#task-2-storage-and-rendering), [Task 4](#task-4-server-routes), [Task 8](#task-8-code-review-fixes) | [AC-004-3](./verification.md#ac-004-3-req-004) | PASS — inbox order, limit, and eviction mapped |
| REQ-004 | AC-004-4 | [ADR-002](./decisions.md#adr-002-telegram-webhook-instead-of-long-polling) | [Boundaries](./design.md#boundaries-and-recovery) | [Task 3](#task-3-http-clients), [Task 4](#task-4-server-routes) | [AC-004-4](./verification.md#ac-004-4-req-004) | PASS — lookup and reply failures mapped |
| REQ-005 | AC-005-1 | [Rationale](./decisions.md#architectural-rationale) | [Components](./design.md#components) | [Task 1](#task-1-core-models), [Task 7](#task-7-container-and-deployment-guide) | [AC-005-1](./verification.md#ac-005-1-req-005) | PASS — dependency allowlist and README example mapped |
| REQ-005 | AC-005-2 | [Rationale](./decisions.md#architectural-rationale) | [Unresolved](./design.md#dependencies-and-unresolved-design-work) | [Task 5](#task-5-agent-hook) | [AC-005-2](./verification.md#ac-005-2-req-005) | BLOCKED — pending owner selection among Muse AI, Claude Duet, and Gemini Agent |
| REQ-006 | AC-006-1 | [Rationale](./decisions.md#architectural-rationale) | [Interfaces](./design.md#interfaces-and-flow) | [Task 2](#task-2-storage-and-rendering), [Task 7](#task-7-container-and-deployment-guide), [Task 9](#task-9-github-actions), [Task 10](#task-10-fleet-chart-entry) | [AC-006-1](./verification.md#ac-006-1-req-006) | PASS — image, migrations, and persistence mapped |
| REQ-006 | AC-006-2 | [Rationale](./decisions.md#architectural-rationale) | [Boundaries](./design.md#boundaries-and-recovery) | [Task 1](#task-1-core-models), [Task 6](#task-6-command-line-and-stdio), [Task 8](#task-8-code-review-fixes) | [AC-006-2](./verification.md#ac-006-2-req-006) | PASS — startup failure without leaking the URL mapped |
| REQ-006 | AC-006-3 | [Rationale](./decisions.md#architectural-rationale) | [Boundaries](./design.md#boundaries-and-recovery) | [Task 4](#task-4-server-routes), [Task 8](#task-8-code-review-fixes) | [AC-006-3](./verification.md#ac-006-3-req-006) | PASS — database loss and recovery mapped |

- Backward scope check: PASS — every component and task serves a listed requirement. `reply_to_message_id` and `message_thread_id` exist so an agent can answer an inbox message where it was written.
- Reference and catalog consistency: PASS — `REQ-001..REQ-006`, `ADR-001..ADR-003`, all 22 criteria, and `INV-1..INV-5` agree across `INDEX.md` and the five documents.
