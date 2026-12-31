# Live test report, 2026-12-31

## Verdict

The `arm64` image built on `arm10` and passed all 29 live checks against the real Telegram Bot API (`@vietlunar_bot`) and the live `vietcalendar` service. It is ready to publish and deploy. It is not deployed, and Telegram has no webhook set.

## What ran

| Item | Value |
| --- | --- |
| Image | `localhost/vietcalendar-bot:0.1.0`, ID `cdbc055f5db7`, 68 MB, `linux/arm64`, user `65532` |
| Build | `podman build` on `arm10`, capped at 2 CPUs and 4 GB, 6 min 40 s |
| Bot container | Read-only root, all capabilities dropped, `no-new-privileges`, 128 MB limit |
| Database | Temporary PostgreSQL 18 container. The cluster database was not used. |
| Upstreams | `api.telegram.org`, `https://vietcalendar.vinhthang.dev` |

The source was the uncommitted working tree on top of `efec463`. Only test code changed after the image was built.

## Results

| Area | Checked | Result |
| --- | --- | --- |
| Image and startup | `arm64`, non-root, empty database, healthy in 0.1 s | Pass |
| Access | Status reports `live`; no token gives `401` | Pass |
| Telegram | `check`; plain and HTML messages; a reply to a received message | Pass |
| Duplicates | Repeating a key returns `already_delivered` and posts nothing | Pass |
| Rejections | Malformed HTML gives `502 telegram_rejected` with Telegram's reason; a chat outside the list gives `403` | Pass |
| Incoming | The bot's two real updates accepted; `/today` answered from the live calendar; the plain message stored once and acknowledged | Pass |
| MCP | Five tools over HTTP; a send over `stdio` | Pass |
| Restart | `SIGTERM` exits 0 in 0.2 s; deliveries, inbox and processed updates survive a new container | Pass |
| Database outage | `503` without posting, `/health` stays `200`, recovers without a restart | Pass |
| Secrets | Neither token nor database password appears in the logs | Pass |

Memory use was about 2 MB as reported by `podman stats`, against the 128 MB limit.

The calendar returned solar date 31/12/2026, lunar date 23/11/2026, not a holiday.

## Please look at the chat

Telegram accepting a message does not show how it looks. The chat should hold six messages from the bot:

1. A greeting, answering `/start`.
2. `Hôm nay` with `Dương lịch: 31/12/2026`, `Âm lịch: 23/11/2026`, `Ngày lễ: Không`.
3. `Kiểm thử trực tiếp 1/4`, showing `a < b & c > d` literally.
4. `Kiểm thử trực tiếp 2/4`, with italic and bold text.
5. `Kiểm thử trực tiếp 3/4`, as a reply to `hello`.
6. `Kiểm thử trực tiếp 4/4`.

## Not tested live

- **Telegram calling the webhook.** This needs a public HTTPS hostname. The test fetched the real updates with `getUpdates` and posted them to the container itself. The `/today` update was made by the test.
- **Unconfirmed sends** (timeout or `5xx`). Real Telegram cannot be made to fail on demand; automated tests cover this against a mock.
- **Kubernetes:** the manifest in `docs/deployment.md`, the in-cluster calendar address, and the cluster database.
- **Groups and forum topics.** Only a private chat was used.

## Automated tests

- 97 tests pass on `oracle10`, and clippy reports no warnings. None of them uses a real token.
- Mutation testing made 227 deliberate breaks: 157 were caught, 66 did not compile, and 4 were missed. Tests were added for those 4, and a rerun caught them.

## Before going live

1. **Revoke the bot token** with `/revoke` in `@BotFather`, because it was pasted into a chat. Put the new one only in the cluster Secret.
2. Publish the image, then follow [deployment.md](deployment.md).
3. After `webhook set`, Telegram will deliver the two messages used here again if they are less than 24 hours old, so the bot will answer `/start` once more.

The temporary containers, network and token file on `arm10` were removed. The image and build cache remain there.
