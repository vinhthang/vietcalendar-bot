# Verification: Self-service Telegram user registration, start command menu, and agent user discovery

Governing specification: [spec.md](./spec.md)

## Planned checks

Automated checks use the mock Telegram and VietCalendar servers, a disposable PostgreSQL 18, and a disposable Redis 7.4. None uses the cluster's databases or a real bot token. "Stopped" means that the test's TCP proxy cuts the connection.

### AC-007-1 (REQ-007)

- Method: From a private chat that is not allowlisted, post text, `/register`, text, and `/register` again with another username and display name, one of them containing a NUL character. Call `send_message` for the chat before and after the first `/register`.
- Expected outcome: The first text is not stored, and the first send fails with `403`. After `/register` the text is in the inbox and the send is `delivered`. The second `/register` changes the names, keeps `registered_at`, and gets a different reply.
- Execution: [Run 8](#run-8--2026-12-31)

### AC-007-2 (REQ-007)

- Method: Post `/register`, `/unregister`, `/remove`, and text from an allowlisted group, another group, and a chat without a type, and text from an unregistered private chat. Call `send_message` for an unregistered chat. Repeat the updates from the other group with PostgreSQL stopped (`INV-6`).
- Expected outcome: Registrations and earlier inbox entries are unchanged. The allowlisted group gets the private-chat reply. The others get `200` with no reply and no row in any table, and the other group's updates still get `200` while PostgreSQL is stopped. The send fails with `403`, with zero Telegram requests and no ledger row.
- Execution: [Run 8](#run-8--2026-12-31)

### AC-007-3 (REQ-007)

- Method: Post `/unregister` and `/remove` from a registered chat with acknowledged and unacknowledged entries, from a registered chat that is also allowlisted, and from an unregistered chat with leftover entries. Another registered chat has entries as well.
- Expected outcome: Each registration is gone. The entries are gone except those of the allowlisted chat and the other chat. The three replies differ, and `deliveries` is unchanged.
- Execution: [Run 8](#run-8--2026-12-31)

### AC-007-4 (REQ-007)

- Method: Stop PostgreSQL before `/register` and before `/unregister`, restore it, and deliver each update again, twice. Repeat with the commit answer lost. Hold the inbox lock from the test, post a text and then `/unregister` from one registered chat, and release the lock once both wait; repeat in the other order (`INV-7`). Call `send_message` for a chat with no cached answer while PostgreSQL is stopped.
- Expected outcome: `503`, then the change takes effect once. After a lost commit answer, the next lookup reads PostgreSQL. In both orders the inbox has no entry from the chat. The send fails with `503` and makes no Telegram request.
- Execution: [Run 8](#run-8--2026-12-31)

### AC-008-1 (REQ-008)

- Method: Post `/start`, `/help`, and `/today` from an unregistered, a registered, and an allowlisted private chat, and from an allowlisted group. Inspect `README.md` and `docs/botfather_setup.md`.
- Expected outcome: `/start` and `/help` name the five commands with the descriptions in `BOT_COMMANDS`, and the state matches the chat. `/today` replies as in the baseline tests. The documents match.
- Execution: [Run 8](#run-8--2026-12-31)

### AC-008-2 (REQ-008)

- Method: Post `/help@otherbot` from an unregistered private chat, and `/start` and `/start@name` from a group that is not allowlisted. Stop PostgreSQL, first with a cached answer for the chat and then without one, post `/start`, restore it, and deliver the update again.
- Expected outcome: No reply, and no `getMe` for the group. `503`, then one reply after the redelivery in both cases.
- Execution: [Run 8](#run-8--2026-12-31)

### AC-008-3 (REQ-008)

- Method: Start `serve` in `live` mode, and run `webhook set` with and without `DRY_RUN=true`, against the mock Telegram server.
- Expected outcome: One `setMyCommands` with the five commands for each start, and one after each `setWebhook`.
- Execution: [Run 8](#run-8--2026-12-31)

### AC-008-4 (REQ-008)

- Method: Let `setMyCommands` fail with `500`, and then never answer, during `serve` and `webhook set`. Call `/health` and send `SIGTERM` while it does not answer. Let `setWebhook` fail. Start `serve` in `dry_run` mode with a token (`INV-4`).
- Expected outcome: `/health` answers and `serve` exits normally without waiting for the call. `webhook set` prints the `setWebhook` result and exits with `0`. One warning is logged without the token. After a failed `setWebhook`, the exit is non-zero and there is no `setMyCommands`. In `dry_run` mode there are zero Telegram requests.
- Execution: [Run 8](#run-8--2026-12-31)

### AC-009-1 (REQ-009)

- Method: Register 101 users, two of them without a username. Read every page with the default and with the largest `limit` over `POST /mcp`, `stdio`, and REST, and remove a user between two pages. Read `tools/list`, `GET /api-docs/openapi.json`, and `get_bot_status`.
- Expected outcome: Six tools. The bodies are equal on all transports, every remaining user appears exactly once in `chat_id` order, and `total_registered` and `registered_users_count` match. The OpenAPI 3.1 document describes the route and both parameters.
- Execution: [Run 8](#run-8--2026-12-31)

### AC-009-2 (REQ-009)

- Method: Call `list_users` without and with a wrong token, with an unknown field and query parameter, with `limit` 0, 1, 100, and 101, with PostgreSQL stopped, and over `stdio` with the service stopped. Call `get_bot_status` with PostgreSQL stopped.
- Expected outcome: `401`, `400`, `400` only for 0 and 101, `503`, and `service_unavailable`. The status has `storage_ok: false` and neither count.
- Execution: [Run 8](#run-8--2026-12-31)

### AC-010-1 (REQ-010)

- Method: Store messages from an allowlisted and a registered chat, and call `list_inbox`. Start the service again with the registered chat added to `TELEGRAM_ALLOWED_CHAT_IDS`. Read the description of `list_inbox`.
- Expected outcome: `allowlisted` is `true` for the first chat only, and for both after the restart. The description warns about public text. The baseline tests for order and `ack_inbox` pass.
- Execution: [Run 8](#run-8--2026-12-31)

### AC-010-2 (REQ-010)

- Method: Fill the inbox to 100 and add one entry, for each case: an acknowledged entry of an allowlisted chat exists; one registered chat floods while an older entry of another registered chat and one of an allowlisted chat wait; two registered chats hold equally many; only allowlisted chats have entries; and a registered chat writes when 100 entries of allowlisted chats wait. Insert 20 entries concurrently at 95 (`INV-9`).
- Expected outcome: Exactly one entry goes: the acknowledged one; the oldest of the flooding chat; the older of the two chats' oldest; the oldest; and the new one. The concurrent inserts leave exactly 100.
- Execution: [Run 8](#run-8--2026-12-31)

### AC-011-1 (REQ-011)

- Method: Run `migrate status` on an empty database, start two `serve` processes on it together, and run `migrate status` again. Add a delivery, a processed update, and an inbox entry, run `migrate undo 1`, and compare the schema with that of migration `0001` alone. On `arm10`, with a disposable PostgreSQL, do the same with the new image and then start the image `sha256:756dadcdf22246f70b5be6672908b36bbaad626c492db65a37331dbc20e886ef`.
- Expected outcome: The status shows both migrations as pending and then as applied once, and changes nothing. After the undo the schemas are equal, the previous image starts, and the three records are still there.
- Execution: [Run 4](#run-4--2026-12-31), [Run 7](#run-7--2026-12-31)

### AC-011-2 (REQ-011)

- Method: Change a recorded checksum, and add a record for a version that does not exist, then run `serve` and `migrate undo`. Run `migrate undo` with an unknown version and with `0`. Run it with a script that fails after its first statement. Run both commands with `DATABASE_URL` unset, empty, and unreachable with a recognizable password.
- Expected outcome: Every command exits non-zero and names the migration, version, or `DATABASE_URL`. The schema and the records are unchanged, and the password is never printed.
- Execution: [Run 4](#run-4--2026-12-31), [Run 8](#run-8--2026-12-31)

### AC-012-1 (REQ-012)

- Method: Count the queries on `bot_users` for repeated text from an unregistered chat and repeated sends to a registered one, within and after 30 seconds, with and without `REDIS_URL`. Start a second process on the same Redis. Register and remove a chat, and look it up after each step.
- Expected outcome: One query in 30 seconds. The second process needs none for the registered chat while the Redis entry lives. Each change is visible to the next request. Redis holds only `vietcalendar-bot:registered:<chat_id>` keys, each with an expiry of at most 240 seconds, and none for a chat that never registered. An allowlisted chat causes no lookup.
- Execution: [Run 8](#run-8--2026-12-31)

### AC-012-2 (REQ-012)

- Method: Use a Redis that is stopped, that does not answer, and that returns an unexpected value, and start `serve` with each. Stop Redis during `/unregister`, restore it at once with the old entry still in it, and look the chat up again before and after the memory entry expires (`INV-8`). Delay a lookup so that it finishes after `/unregister`. Put a false `1` for an unregistered chat into Redis and post a text from it. Start `serve` with `REDIS_URL=http://x` and with a password in an invalid URL.
- Expected outcome: Requests succeed through PostgreSQL, each Redis attempt ends within 100 ms, and a warning is logged. After `/unregister` the chat is never reported as registered. The text of the forged chat is not stored, and the next lookup says "not registered". The invalid URL ends `serve` with an error that names `REDIS_URL` and does not contain its value.
- Execution: [Run 8](#run-8--2026-12-31)

## Execution evidence

Runs 1 to 6 used Rust 1.101, PostgreSQL 18, and Redis 7.4 containers on `oracle10`.

### Run 1 — 2026-12-31

- Checked: Tasks 1 to 3 before the implementation, with stubs for the new functions
- Commands:
  - `cargo test --no-fail-fast`, one process for each test target (exit code: `101`, expected)
- Output excerpt:
  ```text
  test result: FAILED. 63 passed; 21 failed   (unit: 9 cache, 1 config, 9 store, 2 telegram)
  test result: FAILED. 27 passed; 1 failed    (messages_are_listed_and_acknowledged: no `allowlisted`)
  ```
- Result: `FAIL` as expected; the other targets passed.

### Run 2 — 2026-12-31

- Checked: Tasks 1 to 3 (commit `03e6ad9`)
- Commands:
  - `cargo test --no-fail-fast`, one process for each test target (exit code: `0`)
  - `cargo clippy --all-targets -- -D warnings` (exit code: `0`)
  - `cargo audit` (exit code: `0`): no advisories in 307 crates
- Output excerpt:
  ```text
  test result: ok. 84 passed; 0 failed; 0 ignored   (unit)
  test result: ok. 11 passed; 0 failed; 0 ignored   (tests/cli_test.rs)
  test result: ok. 2 passed; 0 failed; 0 ignored    (tests/dependency_policy.rs)
  test result: ok. 28 passed; 0 failed; 0 ignored   (tests/integration_test.rs)
  ```
- Result: The tests of Tasks 1 to 3 pass. No criterion is claimed yet, because the webhook does not use the new functions.

### Run 3 — 2026-12-31

- Checked: Task 4 before the implementation
- Commands:
  - `cargo test --no-fail-fast`, one process for each test target (exit code: `101`, expected)
- Output excerpt:
  ```text
  test result: FAILED. 86 passed; 3 failed    (unit)
  test result: FAILED. 11 passed; 3 failed    (tests/cli_test.rs)
  ```
- Result: `FAIL` as expected; the other targets passed.

### Run 4 — 2026-12-31

- Checked: Task 4 (commit `ac758b9`)
- Commands:
  - `cargo test --no-fail-fast`, one process for each test target (exit code: `0`)
  - `cargo clippy --all-targets -- -D warnings` (exit code: `0`)
  - `cargo audit` (exit code: `0`): no advisories in 307 crates
- Output excerpt:
  ```text
  test result: ok. 89 passed; 0 failed; 0 ignored   (unit)
  test result: ok. 14 passed; 0 failed; 0 ignored   (tests/cli_test.rs)
  test result: ok. 2 passed; 0 failed; 0 ignored    (tests/dependency_policy.rs)
  test result: ok. 28 passed; 0 failed; 0 ignored   (tests/integration_test.rs)
  ```
- Result: AC-011-2 `PASS`. AC-011-1 passes except for the previous image, which Run 7 checks.

### Run 5 — 2026-12-31

- Checked: Task 5 before the implementation
- Commands:
  - `cargo test --no-fail-fast`, one process for each test target (exit code: `101`, expected)
- Output excerpt:
  ```text
  test result: FAILED. 11 passed; 5 failed    (tests/cli_test.rs)
  test result: FAILED. 22 passed; 19 failed   (tests/integration_test.rs)
  ```
- Result: `FAIL` as expected; the other targets passed.

### Run 6 — 2026-12-31

- Checked: Task 5 (commit `526db65`)
- Commands:
  - `cargo test --no-fail-fast`, one process for each test target (exit code: `0`)
  - `cargo clippy --all-targets -- -D warnings` (exit code: `0`)
  - `cargo audit` (exit code: `0`): no advisories in 307 crates
- Output excerpt:
  ```text
  test result: ok. 89 passed; 0 failed; 0 ignored   (unit)
  test result: ok. 16 passed; 0 failed; 0 ignored   (tests/cli_test.rs)
  test result: ok. 2 passed; 0 failed; 0 ignored    (tests/dependency_policy.rs)
  test result: ok. 41 passed; 0 failed; 0 ignored   (tests/integration_test.rs)
  ```
- Result: The tests of Task 5 pass. Run 8 repeats them on the final code.

### Run 7 — 2026-12-31

- Checked: REQ-011 / AC-011-1 with the previous image (image built on `arm10` from commit `526db65`; only test code in `src/` changed afterwards)
- Commands:
  - `podman build -t localhost/vietcalendar-bot:registration .` on `arm10` (exit code: `0`)
  - `bash rollback2.sh` on `arm10`, with a disposable PostgreSQL 18 and Redis 7.4: `migrate status`, serve, add a delivery, updates, and inbox entries, start the image `sha256:756dadcd…` on that database, `migrate undo 1`, compare the schemas, and start that image again (exit code: `0`)
- Output excerpt:
  ```text
  arch=arm64 user=65532
  -- old image without undo:
  error: cannot prepare the database in DATABASE_URL: migration 2 was previously applied but is missing in the resolved migrations
  -- undo:
  {"undone":[2]}
  schemas are equal
  old image starts
  {"status":"delivered","message_id":-1,...}   (the delivery; 2 inbox entries and 3 processed updates also remain)
  ```
- Result: AC-011-1 `PASS`.
- Finding: the inbox also keeps the messages of registered users, which the previous image does not mark as public. `docs/deployment.md` now says to delete them after a rollback.

### Run 8 — 2026-12-31

- Checked: REQ-007..REQ-010, AC-011-2, REQ-012 on the final code (the commit that adds this run; Rust 1.101, PostgreSQL 18, and Redis 7.4 containers on `oracle10`)
- Commands:
  - `cargo test --no-fail-fast`, one process for each test target (exit code: `0`)
  - `cargo clippy --all-targets -- -D warnings` (exit code: `0`)
  - `cargo fmt --check` (exit code: `0`)
  - `cargo audit` (exit code: `0`): no advisories in 307 crates
  - `N/A — manual inspection` of the commands in `README.md` and `docs/botfather_setup.md` against `BOT_COMMANDS`
- Output excerpt:
  ```text
  test result: ok. 89 passed; 0 failed; 0 ignored   (unit)
  test result: ok. 17 passed; 0 failed; 0 ignored   (tests/cli_test.rs)
  test result: ok. 2 passed; 0 failed; 0 ignored    (tests/dependency_policy.rs)
  test result: ok. 41 passed; 0 failed; 0 ignored   (tests/integration_test.rs)
  ```
- Result: AC-007-1..AC-007-4 `PASS`, AC-008-1..AC-008-4 `PASS`, AC-009-1 `PASS`, AC-009-2 `PASS`, AC-010-1 `PASS`, AC-010-2 `PASS`, AC-011-2 `PASS`, AC-012-1 `PASS`, AC-012-2 `PASS`. The automated part of the first criterion of REQ-011 passed again; Run 7 has its other part.
- Differences from the planned methods: all pages of 101 users are read over REST, while `POST /mcp` and `stdio` are compared with REST for single pages. The unexpected Redis value and the lifetimes are checked in `src/cache.rs`, not through `serve`.
- Mutation testing of the changed code (`cargo mutants`, on commit `526db65`): 192 mutants, 140 caught, 7 ended by the time limit because the tests hang on them, 44 unviable, 1 missed. With the assertions added since, a rerun caught both mutants of that expression.

## Real-world observations

No real-world confirmation has been recorded.
