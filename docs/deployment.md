# Deploy to the arm10 cluster

`vietcalendar-bot` runs as one pod on the `arm64` node, next to PostgreSQL. All state is in PostgreSQL, so the pod needs no volume. Redis is optional and holds only cached registrations.

## 1. Choose an image

GitHub Actions (`.github/workflows/ci.yml`) tests every push to `main` and publishes an `arm64` image to `ghcr.io/vinhthang/vietcalendar-bot`:

| Tag | Source |
| --- | --- |
| `sha-<commit>` | Each push to `main` or version tag |
| `latest` | The newest push to `main` |
| `<version>` | A Git tag such as `v0.1.0`, published as `0.1.0` |

Use a version, `sha-<commit>`, or the digest from the run summary, so that a restart cannot change the version. To release one:

```bash
git tag v0.1.0 && git push origin v0.1.0
```

The nodes have no registry credentials, so the package must be public.

## 2. Create the database

Connect to the server as its superuser, for example with `kubectl -n data exec -it deploy/postgres-primary -- psql -U <superuser>`:

```sql
CREATE ROLE vietcalendar_bot LOGIN;
\password vietcalendar_bot
CREATE DATABASE vietcalendar_bot OWNER vietcalendar_bot;
```

Generate the password with `openssl rand -hex 32`, since other characters may need percent-encoding in the URL. The service creates and upgrades its own tables at startup, as described in [Database changes](#database-changes).

## 3. Create the Secret

The pod reads every credential from one Secret, `vietcalendar-bot-secrets` in namespace `apps`. The chart never renders it.

| Key | Required | Value |
| --- | --- | --- |
| `DATABASE_URL` | Yes | `postgres://vietcalendar_bot:<password>@postgres.data.svc.cluster.local:5432/vietcalendar_bot` |
| `MCP_AUTH_TOKEN` | Yes | `openssl rand -hex 32`. Agents send it as the Bearer token. |
| `TELEGRAM_WEBHOOK_SECRET` | For the webhook | `openssl rand -hex 32` |
| `TELEGRAM_BOT_TOKEN` | No | From [@BotFather](botfather_setup.md). Leave the key out to run in `dry_run` mode. |
| `TELEGRAM_ALLOWED_CHAT_IDS` | No | Comma-separated chat IDs that need no `/register`. |
| `TELEGRAM_CHAT_ID` | No | The default chat. |
| `REDIS_URL` | No | `redis://redis-master.data.svc.cluster.local:6379`. With one replica it only saves lookups after a restart. Every pod in the cluster can write to this Redis, so another one could make a chat a valid target of `send_message` for up to 5 minutes, but not put messages into the inbox. |

Put them in a file outside any repository, one `KEY=value` per line without quotes, then:

```bash
kubectl -n apps create secret generic vietcalendar-bot-secrets --from-env-file=<file>
```

## 4. Load the public route

`bot.vinhthang.dev` is in [`caddy/Caddyfile`](https://github.com/vinhthang/oci/blob/main/caddy/Caddyfile) of the `oci` repository. The Caddyfile is not deployed by a push, so run `scripts/gitops-sync.sh` there.

- The route has no login page, because Telegram and agents cannot sign in. Every route that changes anything already checks a secret.
- `/mcp` answers `403` for any host that is not in `PUBLIC_HOSTS`. The chart lists `bot.vinhthang.dev` and `vietcalendar-bot.apps.svc.cluster.local` (`vietcalendarBot.publicHosts`).

## 5. Enable it in the `fleet` chart

The Deployment and Service are in the [`vinhthang-fleet` chart](https://github.com/vinhthang/oci/blob/main/charts/vinhthang-fleet/templates/apps/vietcalendar-bot.yaml) of the `oci` repository. They run one replica on port `8089` (NodePort `30025`) with this node selector, because the image is `arm64` only:

```yaml
nodeSelector:
  kubernetes.io/arch: arm64
  kubernetes.io/hostname: arm10
```

In `charts/vinhthang-fleet/values.yaml`, set `vietcalendarBot.enabled: true` and push to `main`. **A push to `main` of `oci` deploys the whole fleet.** To update the bot later, change `vietcalendarBot.image.tag` and `digest` the same way; the chart uses the digest.

`/health` does not check the database, so a PostgreSQL restart does not restart the bot. `GET /api/v1/status` reports `storage_ok`.

## 6. Check it

```bash
curl https://bot.vinhthang.dev/health
curl -H "Authorization: Bearer $MCP_AUTH_TOKEN" https://bot.vinhthang.dev/api/v1/status
```

Then activate Telegram from inside the pod, which already has the settings:

```bash
kubectl -n apps exec deploy/vietcalendar-bot -- /usr/local/bin/vietcalendar-bot check
kubectl -n apps exec deploy/vietcalendar-bot -- /usr/local/bin/vietcalendar-bot webhook set https://bot.vinhthang.dev/telegram/webhook
kubectl -n apps exec deploy/vietcalendar-bot -- /usr/local/bin/vietcalendar-bot webhook info
```

After changing `TELEGRAM_WEBHOOK_SECRET`, restart the pod and run `webhook set` again. Until then every update gets `401`, and Telegram retries it.

## Database changes

Each change is a new pair of files in `migrations/`: `<version>_<name>.up.sql` and `<version>_<name>.down.sql`. Never edit a released one, not even a comment, because the service refuses a database whose recorded checksums differ. `tests` in `src/store.rs` pin the checksums, and check that every undo script restores the schema before it.

`serve` applies pending migrations at startup. To see them:

```bash
kubectl -n apps exec deploy/vietcalendar-bot -- /usr/local/bin/vietcalendar-bot migrate status
```

### Roll back a release that added a migration

The previous image does not start while the database has a migration that it does not know. For the release that added migration `2` (registered users):

1. If the registrations matter, save them, because the undo deletes them:

   ```bash
   kubectl -n data exec deploy/postgres-primary -- pg_dump -U <superuser> --data-only -t bot_users vietcalendar_bot > bot_users.sql
   ```

2. Undo the migration with the **new** image, which has the script:

   ```bash
   kubectl -n apps exec deploy/vietcalendar-bot -- /usr/local/bin/vietcalendar-bot migrate undo 1
   ```

3. Deploy the previous digest at once. Until it runs, requests that need registrations return `503`, and Telegram redelivers those updates.
4. Messages that registered users sent stay in the inbox, and the previous image does not mark them as public. Before an agent reads the inbox again, delete them:

   ```sql
   DELETE FROM inbox WHERE chat_id NOT IN (<TELEGRAM_ALLOWED_CHAT_IDS>);
   ```

If the new pod restarts between steps 2 and 3, it applies the migration again, so repeat step 2. If the new image does not stay up, run step 2 in a one-off pod with the new image and the same Secret.

## Connect an agent

- **Remote MCP:** `https://bot.vinhthang.dev/mcp` with the header `Authorization: Bearer <MCP_AUTH_TOKEN>`.
- **Local MCP over stdio:** run `vietcalendar-bot mcp` with `BOT_URL=https://bot.vinhthang.dev` and `MCP_AUTH_TOKEN`. It forwards to the service and needs no database access.
- **REST:** `https://bot.vinhthang.dev/swagger-ui/` documents `/api/v1/*`.

## When a delivery is `unknown`

Telegram did not confirm the message, or the pod stopped before recording the answer. Look in the chat. If the message is missing, repeat the call with the same `idempotency_key` and `force: true`. If it is there, do nothing: the key stays `unknown` and is never sent again by itself.
