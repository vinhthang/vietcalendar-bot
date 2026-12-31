# Code review: vietcalendar-bot at `d5c07a9`

Reviewed on 2026-12-31 against `docs/specs/2026-12-31-vietcalendar-bot/`.

Two passes:

- **First pass, a self-review.** The reviewer also wrote the code.
- **Second pass, an independent read** by a reviewer who did not write the code. It re-read the whole of `src/`, re-ran the checks on `oracle10`, and re-checked every first-pass finding against the code. Items marked *Second pass* are its additions or corrections.

## Resolution

Every finding below was fixed on 2026-12-31, after this review. The rest of this document describes `d5c07a9` and is unchanged.

| Finding | Fix |
| --- | --- |
| P1: lost answers over stdio | `src/remote.rs`: a send whose answer is lost is `delivery_unknown` |
| Unverified: unused claim blocks the key | Confirmed by a test that loses the answer to `COMMIT`. `src/store.rs` now releases the unused claim |
| Shutdown loses a send's outcome | `src/service.rs`, `src/main.rs`: shutdown waits for abandoned sends |
| Invalid keys over stdio | `src/remote.rs` checks the key first |
| Commands for other bots | `src/service.rs` compares the name with the bot's own |
| Migrations without a limit | `src/store.rs`: 30 seconds |
| `zip` advisories | `utoipa` 6 and `utoipa-swagger-ui` 10; `cargo audit` reports none |
| Unpinned base images | `Dockerfile` pins both digests |

## 1. Verdict

**Changes Requested: 1 blocking finding (P1).** The second pass agrees and found no further blocking issues.

## 2. Blocking

### P1: the stdio client can report a posted message as `service_unavailable`

`src/remote.rs:58-73`

`vietcalendar-bot mcp` turns every answer it cannot read into `service_unavailable`, including answers that arrive after the service has posted the message:

| Failure between `mcp` and the service | What the agent is told | Reproduced |
| --- | --- | --- |
| A proxy answers `502` after the service delivered | `service_unavailable`, `it answered 502 Bad Gateway` | Yes, message was posted |
| `200` with a truncated body | `service_unavailable`, `unexpected answer` | Yes, message was posted |
| No answer within 30 seconds, or connection lost | `service_unavailable`; only the message text says it may have been posted | No, read only |

`response.bytes().await.unwrap_or_default()` on line 66 also discards the read error.

- **Broken invariant:** an unconfirmed send is reported as unknown (the owner's decision behind `AC-003-4`). Here an agent is told the service is unavailable, and a retry without an `idempotency_key` posts twice. A retry with the same key is safe.
- **Exposure:** `docs/deployment.md` tells agents to use `BOT_URL=https://<public-host>`, so a proxy sits in this path.
- **Fix:** for `send_message`, return `delivery_unknown` for a send error that is not a connect error, an unreadable or undecodable `2xx`, and a `5xx` without a service error body. Say to retry with the same key. Keep `service_unavailable` for connect failures and `4xx` pages (`AC-001-4`). Log the read error.
- **Missing tests:** `tests/cli_test.rs` covers only a refused connection and a wrong token. Add the proxy `502`, truncated body, and timeout cases.
- **Second pass:** confirmed by reading `src/remote.rs:58-73` and `tests/cli_test.rs`. The second pass did not reproduce it again.

## 3. Unverified

- `src/store.rs:113-133`, P2 if confirmed: if the 5-second limit or a lost connection hits after PostgreSQL has committed a claim, the row stays `sending` although Telegram was never called. The caller gets `503` (correctly, nothing was sent), but the key then reads `delivery_in_progress` and later `delivery_unknown`, so that post is skipped unless forced. This errs toward not sending. A fault-injection test that cuts the connection after `COMMIT` would settle it. *Second pass:* the code reads this way (`bounded` wraps the whole `try_claim`, including `tx.commit()`). Still not reproduced.

## 4. Advisory (P2)

- **`cargo audit` reports 6 advisories in `zip` 3.0.0**, one of them critical (`RUSTSEC-2026-0367`, `-0368`, `-0369`, `-0429`, `-0545`, `-0548`). `zip` is only a build dependency of `utoipa-swagger-ui` 9.0.2 and is not in the shipped binary. Its build script reads the vendored Swagger UI archive, which `Cargo.lock` pins, unless `SWAGGER_UI_DOWNLOAD_URL` points elsewhere, and this project does not set it. Fix: `utoipa-swagger-ui` 10 resolves to `zip` 9.10.1, but it also moves to `utoipa` 6, a major upgrade that was not tried. *Second pass:* not re-run; `cargo-audit` is not installed on `oracle10`.
- **Shutdown can lose a send's outcome** (`src/main.rs:95-111`, `src/service.rs:99-104`). The send task is detached, so graceful shutdown waits for it only while its caller stays connected. Reproduced: the caller disconnected, `SIGTERM` arrived, `serve` exited `0` after 0.00 s with Telegram 3 seconds from answering, and the posted message stayed `sending`. The design allows 15 seconds. It is P2 because the key ends as `unknown` and is never resent by itself. Fix: have each send task hold a channel sender and wait for the channel to close within `SHUTDOWN_LIMIT`.
- **Invalid keys differ over stdio** (`src/remote.rs:76-88`). For `get_delivery_status` with `""` or `".."`, `POST /mcp` answers `invalid_request` and stdio answers `service_unavailable` (`404`). Reproduced. This breaks the parity in `AC-001-1`, for invalid input only. Fix: validate the key before building the URL.
- **Commands for other bots are answered** (`src/service.rs:366-368`). `/today@otherbot` matches, because the name after `@` is ignored. This needs a group where the bot sees all messages, which `docs/botfather_setup.md` (Groups) suggests for collecting them. Read only.
- **Migrations have no time limit** (`src/store.rs:86-91`). The 10-second limit covers connecting. A held migration lock would block startup before the port opens. Read only.
- **Base images are not pinned by digest** (`Dockerfile:2,17`).
- *Second pass, new:* **A command reply is cancelled with its webhook request** (`src/service.rs:287-306`). `record_update` commits before the reply is sent, and the reply goes through `self.send` in the request future, not through the spawned `send_message`. If Telegram drops the webhook connection, or `SIGTERM` arrives, while the calendar lookup (up to 3 s) or the Telegram call (up to 10 s) is running, the future is dropped. The update already counts as processed, so Telegram's redelivery is ignored and the user never gets a reply. Nothing is posted twice, and the comment on line 305 accepts at-most-once replies, so this is P2. Fix: spawn the reply the same way `send_message` does, so it outlives the request. Read only.
- *Second pass, new:* **A chat setup that rejects everything starts without warning** (`src/config.rs:152-189`). In `live` mode, an empty `TELEGRAM_ALLOWED_CHAT_IDS`, or a `TELEGRAM_CHAT_ID` that is not in it, passes startup. Then every send without `chat_id` gets `403 chat_not_allowed` and every webhook update is dropped silently. The first sign is a failing scheduled post. Fix: refuse to start when `TELEGRAM_CHAT_ID` is not in the allowlist, and log a warning when the allowlist is empty in `live` mode. Read only.

## 5. Checks run

### Second pass

Run on `oracle10` (Linux `x86_64`, `cargo 1.94.0`), on a copy made with `git archive d5c07a9` in `~/review/vietcalendar-bot-d5c07a9`, against a throwaway `postgres:18` container on loopback. Nothing was run on the author's Mac.

| Check | Result |
| --- | --- |
| `cargo fmt --check` | Passed |
| `cargo clippy --locked --all-targets -- -D warnings` | Passed |
| `cargo test --locked --no-fail-fast` | 97 passed, 0 failed, 0 ignored (60 unit, 9 CLI, 2 dependency policy, 26 integration) |
| `cargo audit` | Not run: `cargo-audit` is not installed on `oracle10` |
| Reproductions | None. The findings above rest on reading the code |

*Correction:* the first pass listed `oracle10` as `arm64`. It is `x86_64` (`uname -a`), so neither pass exercised the `arm64` image on `oracle10`.

### First pass

Run on `oracle10` against PostgreSQL 18, without rewriting the tree.

| Check | Result |
| --- | --- |
| `cargo fmt --check` | Passed |
| `cargo clippy --all-targets -- -D warnings` | Passed |
| `cargo test --no-fail-fast` | 97 passed, 0 failed, 0 ignored (60 unit, 9 CLI, 2 dependency policy, 26 integration) |
| `cargo audit` (303 crates) | **Failed:** 6 advisories, all in `zip` 3.0.0, a build-only dependency (see Advisory) |
| Search for stubs, ignored tests, and discarded errors | No stubs or ignored tests. The one discarded error that matters is in the P1 finding; `src/service.rs:306` discards a result that `send` has already logged for Telegram failures |
| Every test function contains an assertion (text search) | Yes |
| Reproductions against a throwaway database, script outside the repository | P1 and two P2 items reproduced. A request to an existing route without a token returns `401`, including a wrong method |

Not run in either pass:

- Mutation testing. It ran during development, not in this review.
- The arm64 image build and the live Telegram test. They ran before this review on the same sources; see `docs/live-test-report.md`.
- Telegram calling the webhook over public HTTPS, and a Kubernetes deployment. Neither exists yet.

## 6. Scope

Base: the whole tree at `d5c07a9` on `feat/vietcalendar-bot`.

- **First pass, read in full:** all of `src/` except its test modules, `migrations/0001_init.sql`, `Cargo.toml`, `Dockerfile`, `.dockerignore`, `.env.example`, `README.md`, `docs/deployment.md`, `docs/botfather_setup.md`, `spec.md`, and `design.md`. **Read in part:** `tests/cli_test.rs` and the unit tests in `src/telegram.rs`.
- **Second pass, read in full:** all of `src/`, including its test modules, `tests/cli_test.rs`, `tests/common/mod.rs`, `migrations/0001_init.sql`, `Cargo.toml`, `Dockerfile`, `.dockerignore`, and `.env.example`. **Searched only:** `tests/integration_test.rs` (test names), `docs/live-test-report.md`, `docs/deployment.md`, and the spec package.
- **Not read by either pass:** `Cargo.lock`, `tests/dependency_policy.rs` (the first pass did not re-read it), and `decisions.md`, `tasks.md`, and `verification.md` in full.
- **Assumed:** Telegram's Bot API, the `vietcalendar` service, and `sqlx`, `reqwest`, `axum` behave as documented. Host matching in `rmcp` 3.17.1 was read in the first pass; an allowed host without a port matches any port, as the deployment guide relies on.
