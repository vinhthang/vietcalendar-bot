# Decisions: Agent-agnostic Telegram MCP and REST bridge with VietCalendar lookup

Governing specification: [spec.md](./spec.md)

## Architectural rationale

- Governs: REQ-001, REQ-002, REQ-003, REQ-004, REQ-005, REQ-006

These choices were fixed by the owner or by the environment, so they have no ADR:

- **External agent, no embedded LLM or scheduler.** The owner stated that "the agent likely will be on it own" and has not chosen a vendor. The service therefore offers generic operations over MCP and REST, and contains no vendor-specific agent SDK (`REQ-005`), leaving vendor-specific outbound push connectors as a non-goal.
- **PostgreSQL on the arm10 cluster.** Owner decision. It replaces the earlier JSON snapshot file, which lost state on container replacement and let two processes overwrite each other.
- **`arm64`-only image.** Owner decision. The cluster also has an `amd64` node, `amd11`, so the pod needs a node selector. A second architecture would add a Rust build to every release without real failover, because PostgreSQL runs only on `arm10`. The `vietcalendar` workflow sets no build platform and so produces `amd64` on `ubuntu-latest`; it cannot be copied unchanged. `.github/workflows/ci.yml` therefore tests and builds on the `arm64` runner `ubuntu-24.04-arm`.
- **`stdio` forwards to the service.** PostgreSQL is a `ClusterIP` Service, so a process on the owner's laptop cannot reach it. `vietcalendar-bot mcp` calls the REST API with the Bearer token instead, which also keeps database credentials inside the cluster and makes a second binary unnecessary.
- **Mode is part of the delivery key.** Without it, a preview made before `@BotFather` registration would block the first real post with the same key.
- **Rust, Axum, Tokio, Clap, and Utoipa** follow `vietcalendar`, so both services build and run the same way. Utoipa emits OpenAPI 3.1. This service uses Utoipa 6, because the Swagger UI crate for Utoipa 5 builds with a `zip` version that has six security advisories.

## ADR-001: Official MCP SDK instead of hand-written JSON-RPC

- Governs: REQ-001
- State: Accepted
- Context and constraints: The agent is unknown, so the server must work with clients on the current stateless revision (`2026-07-28`) and with older clients that open with `initialize`. `vietcalendar` hand-writes the `2024-11-05` protocol in `src/mcp.rs`.
- Viable options:
  1. **Option A (`rmcp`, the official Rust SDK, 3.17.1 inspected):** Its Streamable HTTP and `stdio` servers handle both protocol eras, version errors, and `Host`/`Origin` validation. It has no HTTP+SSE server.
  2. **Option B (hand-written JSON-RPC, extending the `vietcalendar` pattern):** No new dependency, full control, and able to serve `/mcp/sse`.
- Decision: **Option A**. The five tools need nothing beyond the protocol, and Option B would mean implementing and maintaining two eras of version negotiation, required headers, and origin checks by hand.
- Costs and risks: `rmcp` released 12 versions between 2026-10-26 and 2026-12-28, so it is pinned through `Cargo.lock`. It accepts only loopback `Host` values by default, so `PUBLIC_HOSTS` must name the public hostname or every remote call fails with `403`.
- Rejected alternatives: Option B's one unique capability, `/mcp/sse`, was dropped by the owner.
- Inversion bound: Two breaking `rmcp` major upgrades forced on this service within 12 months, or a connected agent needing a protocol revision that `rmcp` does not serve.
- Affected components: `src/mcp.rs`, `src/main.rs`, `Cargo.toml`.

## ADR-002: Telegram webhook instead of long polling

- Governs: REQ-004
- State: Accepted
- Context and constraints: The owner chose a webhook when the target was a scale-to-zero container. The service now runs continuously on Kubernetes, which makes long polling workable, so the choice needs a reason that still holds.
- Viable options:
  1. **Option A (`POST /telegram/webhook`):** Telegram pushes updates to a public HTTPS URL, checked by a secret header.
  2. **Option B (`getUpdates` long polling):** A background loop pulls updates. It needs no public URL or webhook secret, but Telegram allows only one consumer per token.
- Decision: **Option A**, keeping the owner's choice. An agent outside the cluster needs the same public hostname for `/mcp`, so the webhook adds one route rather than new exposure, and there is no background loop to supervise.
- Costs and risks: `/telegram/webhook` is reachable from the internet, so it rejects every request while the secret is unset. Telegram retries any non-2xx answer; the service relies on that only when it cannot record an update.
- Rejected alternatives: Option B adds a long-lived task and a stored offset, and could conflict with a second pod during a rollout.
- Inversion bound: If the bot has no public HTTPS hostname when the owner is ready to activate it (for example, because the agent runs inside the cluster), long polling becomes the simpler option.
- Affected components: `src/handlers.rs`, `src/telegram.rs`, `src/main.rs`.

## ADR-003: Unconfirmed sends become unknown instead of retryable

- Governs: REQ-003
- State: Accepted
- Context and constraints: Telegram's `sendMessage` has no idempotency parameter. After a timeout, a `5xx`, or a crash, the service cannot tell whether the message was posted.
- Viable options:
  1. **Option A (at most once):** Record the claim before sending. Anything not confirmed or certainly rejected becomes `unknown` and is sent again only with `force: true`.
  2. **Option B (at least once):** Release the claim on any failure so that the next retry sends.
- Decision: **Option A**, chosen by the owner. A duplicate post is visible to everyone in the chat and cannot be prevented afterwards, while a missed post can be resent once someone looks.
- Costs and risks: A post can be missing until the agent or owner acts on `unknown`. The status is therefore explicit in every response and in `get_delivery_status`.
- Rejected alternatives: Option B is simpler, with no extra state, but turns every ambiguous failure into a possible duplicate.
- Inversion bound: More than 1 in 100 keyed sends in a month ending as `unknown`; at that rate missed posts cost more than occasional duplicates.
- Affected components: `src/service.rs`, `src/store.rs`, `src/telegram.rs`.

## Gate 1: normative review

| Check | Status | Evidence / required correction |
| --- | --- | --- |
| Codebase grounding | PASS | Read `vietcalendar` (`Cargo.toml`, `Cargo.lock`, `src/main.rs`, `src/mcp.rs`, `src/handlers.rs`, `src/models.rs`, `GEMINI.md`), called its live `GET /` and `get_today_lunar`, inspected the arm10 cluster read-only, and read the source of `rmcp` 3.17.1, `sqlx` 0.9.1, and `utoipa` 5.5.0. |
| Attributable intent and explicit scope | PASS | Each requirement quotes the owner or names the owner's recorded selection. Deployment steps the owner performs are listed under `Non-goals`. |
| Observable requirements and meaningful acceptance criteria | PASS | `REQ-001..REQ-004` and `REQ-006` each have a success criterion and boundary criteria with exact statuses and error codes, including unset secrets, missing defaults, and unconfirmed sends. `REQ-005` pairs settled dependency-allowlist verification (`AC-005-1`) with unallowlisted/vendor-SDK failure enforcement (`AC-005-2`). |
| Assumptions and owner-deferred questions are explicit | PASS | Six reversible assumptions are listed in `spec.md`; the owner descoped vendor-specific outbound connectors into `Non-goals` on 2026-12-31. |
| Architectural rationale respects requirements | PASS | Owner-fixed choices are in the rationale. `ADR-001..ADR-003` each compare two workable options and give a measurable inversion bound. |
| IDs, references, and revision route are consistent | PASS | The package was never tested or approved, so it is amended in place: `REQ-001..REQ-005` keep their IDs, `REQ-006` and `ADR-003` are new, and the still-`Proposed` `ADR-001` and `ADR-002` are refined. `INDEX.md` matches. |
