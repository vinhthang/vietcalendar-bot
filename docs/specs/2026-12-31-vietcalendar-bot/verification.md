# Verification: Agent-agnostic Telegram MCP and REST bridge with VietCalendar lookup

Governing specification: [spec.md](./spec.md)

## Planned checks

Automated checks use a mock Telegram server that counts requests, a mock VietCalendar server, and a disposable PostgreSQL 18. None uses the cluster or a real bot token. They run on `oracle10`, where the PostgreSQL container has no published port.

### AC-001-1 (REQ-001)

- Method: In `tests/integration_test.rs` and `tests/cli_test.rs`, call `tools/list` and each tool over `POST /mcp` and `stdio`, once with `2026-07-28` metadata and once after `initialize` with each of `2025-03-26`, `2025-06-18`, and `2025-11-25`. Compare each result with the matching REST response, and compare the paths in `/api-docs/openapi.json` with the registered `/api/v1/*` routes. Over `stdio`, look up an empty key, `.`, `..`, and a 201-character key.
- Expected outcome: Exactly five tools, equal JSON bodies on every path, and an OpenAPI `3.1.0` document that covers every route. Invalid keys get the same body as over REST.
- Execution: [Run 1](#run-1--2026-12-31), [Run 3](#run-3--2026-12-31)

### AC-001-2 (REQ-001)

- Method: Call `/mcp` and every `/api/v1/*` route with no token, an empty Bearer value, a token of another length, and one with a single changed character. Start `serve` with `MCP_AUTH_TOKEN` unset and empty.
- Expected outcome: `401` with `{ "error": "unauthorized" }`, unchanged tables, and zero Telegram requests; both startups exit non-zero naming `MCP_AUTH_TOKEN`.
- Execution: [Run 1](#run-1--2026-12-31)

### AC-001-3 (REQ-001)

- Method: With a valid token, call `/mcp` with a loopback `Host`, a `Host` in `PUBLIC_HOSTS`, an unlisted `Host`, any `Origin`, and protocol version `1900-01-01`.
- Expected outcome: The first two succeed, the next two return `403`, and the last returns a JSON-RPC error listing the supported versions.
- Execution: [Run 1](#run-1--2026-12-31)

### AC-001-4 (REQ-001)

- Method: Run `vietcalendar-bot mcp` with `DATABASE_URL` unset (`INV-5`), and call a tool with the service stopped, with a wrong token, and then with the service running and a correct token. Answer a `stdio` call with a proxy page and a `4xx` status.
- Expected outcome: `service_unavailable` and `unauthorized` tool errors without the process exiting; the last call succeeds. The proxy refusal is `service_unavailable`.
- Execution: [Run 1](#run-1--2026-12-31), [Run 3](#run-3--2026-12-31)

### AC-002-1 (REQ-002)

- Method: Resolve the mode for every combination of token and `DRY_RUN` in `src/config.rs`. In `dry_run`, with and without a token, call `get_bot_status` and `send_message` (`INV-4`).
- Expected outcome: The documented mode for each combination, `telegram_configured` matching the token, `dry_run_preview` with `message_id: -1`, and zero Telegram requests.
- Execution: [Run 1](#run-1--2026-12-31)

### AC-002-2 (REQ-002)

- Method: With the token unset and then empty, run `serve` with `DRY_RUN=false`, `check`, and each `webhook` subcommand.
- Expected outcome: Every run exits non-zero without a panic, naming `TELEGRAM_BOT_TOKEN` and `docs/botfather_setup.md`.
- Execution: [Run 1](#run-1--2026-12-31)

### AC-002-3 (REQ-002)

- Method: With a token and `DRY_RUN=true`, run `check` and each `webhook` subcommand against the mock Telegram server and inspect the received requests.
- Expected outcome: One request to the documented method each; `setWebhook` carries the URL, the secret, and `allowed_updates: ["message"]`.
- Execution: [Run 1](#run-1--2026-12-31)

### AC-002-4 (REQ-002)

- Method: Run `webhook set` with an `http://` URL, and with a secret that is unset, empty, 257 characters long, and contains a space.
- Expected outcome: Every run exits non-zero naming the invalid input, with zero Telegram requests.
- Execution: [Run 1](#run-1--2026-12-31)

### AC-003-1 (REQ-003)

- Method: Send with a key, repeat it with different text, then repeat with `force: true` (`INV-1`). Send `&`, `<`, and `>` in every field in both formats.
- Expected outcome: `delivered`, then `already_delivered` with the same `message_id` and no new request, then a new `message_id`. Every field is escaped except `text` in `html` format.
- Execution: [Run 1](#run-1--2026-12-31)

### AC-003-2 (REQ-003)

- Method: Send with no chat configured, to a chat outside the list (`INV-4`), and with empty, 4096-character, and 4097-character text. Start two sends with one key against a delayed mock, the second with and without `force` (`INV-1`).
- Expected outcome: `400`, `403`, `400`, success, and `400`; the second concurrent send gets `409` `delivery_in_progress`; the mock receives one request per accepted send.
- Execution: [Run 1](#run-1--2026-12-31)

### AC-003-3 (REQ-003)

- Method: Make the mock answer `400` and `429` with `retry_after`, then refuse connections, for a new key and for a forced send over a delivered key (`INV-2`). Retry each after the mock recovers.
- Expected outcome: `502` with the documented code and `retry_after`; the new key returns to `not_found` and its retry sends; the delivered key keeps its old `message_id`.
- Execution: [Run 1](#run-1--2026-12-31)

### AC-003-4 (REQ-003)

- Method: Make the mock time out, drop the connection after reading the request, and answer `500`; make the database fail after Telegram accepts; and stop the process between claim and result, then age the claim past 60 seconds. After each, read the status and repeat with `force: false` and `force: true` (`INV-1`, `INV-2`). Also finish a send whose claim was already replaced by a forced one. Over `stdio`, lose the service's answer to a send: no answer, a proxy `502` or `504`, a truncated body, and a body that is not JSON. Disconnect the caller and stop the process while Telegram is still answering.
- Expected outcome: Waiting callers get `504`, the status is `unknown`, `force: false` gets `409` with no new request, and `force: true` sends once. The replaced claim changes nothing. A lost `stdio` answer is `delivery_unknown` for a send only. The abandoned send is recorded as `delivered` before the process exits.
- Execution: [Run 1](#run-1--2026-12-31), [Run 3](#run-3--2026-12-31)

### AC-003-5 (REQ-003)

- Method: Send a key in `dry_run`, restart in `live` on the same database, and send it again.
- Expected outcome: The second call makes one Telegram request and returns `delivered`.
- Execution: [Run 1](#run-1--2026-12-31)

### AC-004-1 (REQ-004)

- Method: Post `/start`, `/today`, and `/today@name` updates with a mock calendar result for an ordinary day, a leap month, and lunar February 30. Post both commands addressed to another bot, and one addressed to this bot while `getMe` fails.
- Expected outcome: Replies contain the solar date, lunar date, leap-month status, and holiday status from the mock, HTML-escaped. Commands for another bot get no reply; the last one does.
- Execution: [Run 1](#run-1--2026-12-31), [Run 3](#run-3--2026-12-31)

### AC-004-2 (REQ-004)

- Method: Post with a missing, wrong, and empty secret header, and with the server secret unset. Then post a repeated `update_id` in sequence and concurrently (`INV-3`), an update from a chat outside the list (`INV-4`), a photo, an edited message, and a JSON body that is not an update.
- Expected outcome: `401` for the first group; `200` for the rest, with one effect per `update_id` and none for ignored updates.
- Execution: [Run 1](#run-1--2026-12-31)

### AC-004-3 (REQ-004)

- Method: Store messages, list and acknowledge them twice, acknowledge an unknown ID, and list with limits 0, 1, 100, and 101. Fill the inbox to 100 with and without acknowledged entries, then add one, then add several concurrently (`INV-3`). Post a command addressed to another bot.
- Expected outcome: Oldest-first items with every documented field, `404` for the unknown ID, `400` for limits 0 and 101, the documented eviction order, and never more than 100 rows. That command is stored as a message.
- Execution: [Run 1](#run-1--2026-12-31), [Run 3](#run-3--2026-12-31)

### AC-004-4 (REQ-004)

- Method: Send `/today` while the mock calendar refuses connections, delays past 3 seconds, answers `503`, answers a JSON-RPC error with HTTP `200`, and returns malformed content. Then make the Telegram reply fail.
- Expected outcome: An unavailable notice in the first five cases, a logged failure in the last, and `200` in all.
- Execution: [Run 1](#run-1--2026-12-31)

### AC-005-1 (REQ-005)

- Method: `tests/dependency_policy.rs` compares the direct dependencies from `cargo metadata` with an explicit allowlist. Manual inspection of the `README.md` example workflow.
- Expected outcome: No dependency outside the list and no AI vendor SDK in it; the README workflow uses only documented operations.
- Execution: [Run 1](#run-1--2026-12-31), [Run 3](#run-3--2026-12-31), [Run 5](#run-5--2026-12-31)

### AC-005-2 (REQ-005)

- Method: `tests/dependency_policy.rs` asserts exact equality between `Cargo.toml` direct dependencies and `ALLOWED` and asserts zero substring matches against `VENDOR_NAMES` (verified in Task 1 by removing an allowlist entry to observe failure, in Runs 1 and 3 via `cargo test`, in Run 5 via `Cargo.toml` / `tests/dependency_policy.rs` inspection, and in Run 6 by breaking each rule).
- Expected outcome: Any unallowlisted direct crate or AI vendor SDK crate name fails the policy check.
- Execution: [Run 5](#run-5--2026-12-31), [Run 6](#run-6--2026-12-31)

### AC-006-1 (REQ-006)

- Method: Build the image natively on `arm10` with `podman build`, limited to 2 CPUs and 4 GB, and inspect its architecture and user. Start it against an empty PostgreSQL 18, create a delivery, a processed update, and an inbox entry, then replace the container and read them back (`INV-5`). Inspect the node selector in `docs/deployment.md` and in the rendered `fleet` chart. Build and publish the image with `.github/workflows/ci.yml`, and pull it on `arm10`.
- Expected outcome: The image architecture is `arm64`, the user is not root, both set `kubernetes.io/arch: arm64`, migrations run once, and every record is still present. The published image starts on `arm10`.
- Execution: [Run 2](#run-2--2026-12-31), [Run 4](#run-4--2026-12-31)

### AC-006-2 (REQ-006)

- Method: Start `serve` with `DATABASE_URL` unset, empty, and naming an unreachable host with a recognizable password. Hold a lock that the migrations need.
- Expected outcome: Non-zero exit within 15 seconds, output that names `DATABASE_URL`, and no occurrence of the password. The blocked migration ends with an error naming `DATABASE_URL`.
- Execution: [Run 1](#run-1--2026-12-31), [Run 3](#run-3--2026-12-31)

### AC-006-3 (REQ-006)

- Method: Stop PostgreSQL while `serve` runs, call each operation, the webhook, and `GET /health`, then start it again and repeat a send and the webhook delivery. Lose the answer to the `COMMIT` of a claim, for a new key and for a forced send (`INV-2`).
- Expected outcome: `503` `storage_unavailable` with zero Telegram requests for keyed sends, `503` from the webhook, and `200` from `/health`; both succeed after recovery without restarting `serve`. After a lost claim, the key keeps its earlier state and the next send posts.
- Execution: [Run 1](#run-1--2026-12-31), [Run 3](#run-3--2026-12-31)

## Execution evidence

### Run 1 — 2026-12-31

- Checked: REQ-001..REQ-004, AC-005-1, AC-006-2, AC-006-3 (uncommitted tree on `efec463`; Rust 1.101 and PostgreSQL 18 containers on `oracle10`)
- Commands:
  - `cargo test --no-fail-fast` (exit code: `0`)
  - `cargo clippy --all-targets -- -D warnings` (exit code: `0`)
  - `N/A — manual inspection` of the `README.md` example workflow
- Output excerpt:
  ```text
  test result: ok. 60 passed; 0 failed; 0 ignored   (unit)
  test result: ok. 9 passed; 0 failed; 0 ignored    (tests/cli_test.rs)
  test result: ok. 2 passed; 0 failed; 0 ignored    (tests/dependency_policy.rs)
  test result: ok. 26 passed; 0 failed; 0 ignored   (tests/integration_test.rs)
  ```
- Result: AC-001-1..AC-001-4 `PASS`, AC-002-1..AC-002-4 `PASS`, AC-003-1..AC-003-5 `PASS`, AC-004-1..AC-004-4 `PASS`, AC-005-1 `PASS`, AC-006-2 `PASS`, AC-006-3 `PASS`.
- Mutation testing (`cargo mutants`, slow timeout tests skipped): 227 mutants, 157 caught, 66 unviable, 4 missed. After adding assertions, a rerun filtered to those functions caught all 8 matching mutants.

### Run 2 — 2026-12-31

- Checked: REQ-006 / AC-006-1 (image built on `arm10`; only test code changed afterwards)
- Commands:
  - `podman build --cpu-period 100000 --cpu-quota 200000 --memory 4g -t localhost/vietcalendar-bot:0.1.0 .` (exit code: `0`)
  - `bash persist.sh`: run the image in `dry_run` against an empty PostgreSQL 18, create a delivery, a processed update and an inbox entry, replace the container and read them back (exit code: `0`)
  - `N/A — manual inspection` of the `arm64` node selector in `docs/deployment.md`
- Output excerpt:
  ```text
  arch=arm64 user=65532
  "status":"dry_run_preview"
  "status":"already_delivered"   (after the container was replaced)
  total_buffered=1, processed update 5 present, one applied migration
  ```
- Result: AC-006-1 `PASS`.
- A separate live smoke test printed 29 of 29 checks as passing against real Telegram and the live calendar; see [the report](../../live-test-report.md). Its exit status was not captured, so it is not the pass record for any criterion.

### Run 3 — 2026-12-31

- Checked: REQ-001..REQ-004, AC-005-1, AC-006-2, AC-006-3 (Task 8; Rust 1.101 and PostgreSQL 18 containers on `oracle10`)
- Commands:
  - `cargo test --no-fail-fast` before the fixes (exit code: `101`, expected): 7 failed, 98 passed
  - `cargo test --no-fail-fast`, one process for each test target (exit code: `0`)
  - `cargo clippy --all-targets -- -D warnings` (exit code: `0`)
  - `cargo fmt --check` (exit code: `0`)
  - `cargo audit` (exit code: `0`): no advisories in 298 crates
- Output excerpt:
  ```text
  test result: ok. 64 passed; 0 failed; 0 ignored   (unit)
  test result: ok. 11 passed; 0 failed; 0 ignored   (tests/cli_test.rs)
  test result: ok. 2 passed; 0 failed; 0 ignored    (tests/dependency_policy.rs)
  test result: ok. 28 passed; 0 failed; 0 ignored   (tests/integration_test.rs)
  ```
- Result: AC-001-1..AC-001-4 `PASS`, AC-002-1..AC-002-4 `PASS`, AC-003-1..AC-003-5 `PASS`, AC-004-1..AC-004-4 `PASS`, AC-005-1 `PASS`, AC-006-2 `PASS`, AC-006-3 `PASS`.

### Run 4 — 2026-12-31

- Checked: REQ-006 / AC-006-1 (Tasks 9 and 10; commit `4d463fa`, image `ghcr.io/vinhthang/vietcalendar-bot@sha256:756dadcdf22246f70b5be6672908b36bbaad626c492db65a37331dbc20e886ef`)
- Commands:
  - `.github/workflows/ci.yml` on GitHub, [run 52954601841](https://github.com/vinhthang/vietcalendar-bot/actions/runs/52954601841) (exit code: `0`): "Test and lint" and "Build and publish the image" both succeeded
  - `podman pull` with an empty credentials file, then `podman run --rm --read-only --cap-drop ALL <image> --version` on `arm10` (exit code: `0`)
  - `bash persist.sh` on `arm10` against the published image: the same check as in Run 2 (exit code: `0`)
  - `helm template charts/vinhthang-fleet --set vietcalendarBot.enabled=true` in `oci` (exit code: `0`)
  - `python3 -m pytest tests/` in `oci` (exit code: `0`): 65 passed
- Output excerpt:
  ```text
  vietcalendar-bot 0.1.0
  arch=arm64 user=65532
  "status":"dry_run_preview"
  "status":"already_delivered"   (after the container was replaced)
  total_buffered=1, processed update 5 present, one applied migration
  nodeSelector: kubernetes.io/arch: arm64, kubernetes.io/hostname: arm10
  ```
- Result: AC-006-1 `PASS`. The service was not enabled in the cluster at that point.

### Run 5 — 2026-12-31

- Checked: REQ-005 / AC-005-1, AC-005-2 (commit `5bb3e76`; static inspection of `Cargo.toml`, `tests/dependency_policy.rs`, and `README.md`)
- Command: `python3 -c 'import pathlib, re, tomllib; ... assert declared == allowed; assert not any(v in name for name in allowed for v in vendors); assert "get_today_lunar" in readme and "send_message" in readme; ...'` (exit code: `0`)
- Output excerpt:
  ```text
  dependency_policy_ok: 15 crates verified, 0 vendor SDKs, README workflow present
  ```
- Result: AC-005-1 `PASS`, AC-005-2 `PASS`.

### Run 6 — 2026-12-31

- Checked: REQ-005 / AC-005-1, AC-005-2 (code of commit `5bb3e76`, Rust 1.101 on `oracle10`). Run 5 inspected the files but did not record its full command, and no run had shown both failures.
- Commands:
  - `cargo test --locked --test dependency_policy` (exit code: `0`)
  - The same command in a scratch copy with `uuid` removed from `ALLOWED` (exit code: `101`, expected)
  - The same command in a scratch copy with `openai-client` added to `ALLOWED` (exit code: `101`, expected)
- Output excerpt:
  ```text
  test result: ok. 2 passed; 0 failed
  test direct_dependencies_match_the_allowlist ... FAILED   (entry removed)
  openai-client looks like a vendor SDK                     (vendor name added)
  ```
- Result: AC-005-1 `PASS`, AC-005-2 `PASS`.

## Real-world observations

- 2026-12-31: Deployed to the arm10 cluster (`oci` commit `d2abc64`) and used through `https://bot.vinhthang.dev`. `/api/v1/status` reported `live` mode and `storage_ok: true`. Telegram accepted a keyed message, and repeating it returned `already_delivered`. After `webhook set`, Telegram delivered its three pending updates. REST and `/mcp` answered `401` without the token, and so did the webhook with a wrong secret.
- 2026-12-31: The owner confirmed live operation on the arm10 Kubernetes cluster ("the bot is deployed on arm10 k8s, and working now, ... mark the specs as done"), noting that Telegram only exposed `/today` in the command menu and requesting a follow-up delta specification for self-service user registration and the start command menu.
