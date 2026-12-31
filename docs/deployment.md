# Deploy to the arm10 cluster

`vietcalendar-bot` runs as one pod on the `arm64` node, next to PostgreSQL. All state is in PostgreSQL, so the pod needs no volume.

## 1. Build and publish the image

Build on an `arm64` machine. On `arm10`, limit the build, because it shares the node with PostgreSQL and the Kubernetes control plane:

```bash
podman build --cpu-period 100000 --cpu-quota 200000 --memory 4g \
  -t ghcr.io/vinhthang/vietcalendar-bot:<version> .
podman push ghcr.io/vinhthang/vietcalendar-bot:<version>
```

In GitHub Actions, use an `arm64` runner such as `ubuntu-24.04-arm`. The `vietcalendar` workflow builds `amd64` on `ubuntu-latest`, and that image does not start on `arm10`.

## 2. Create the database

Connect to the server as its superuser, for example with `kubectl -n data exec -it deploy/postgres-primary -- psql -U <superuser>`:

```sql
CREATE ROLE vietcalendar_bot LOGIN;
\password vietcalendar_bot
CREATE DATABASE vietcalendar_bot OWNER vietcalendar_bot;
```

Generate the password with `openssl rand -hex 32`, since other characters may need percent-encoding in the URL. The service creates and upgrades its own tables at startup.

## 3. Create the Secrets

| Secret | Key | Value |
| --- | --- | --- |
| `postgres-secret` | `VIETCALENDAR_BOT_DATABASE_URL` | `postgres://vietcalendar_bot:<password>@postgres.data.svc:5432/vietcalendar_bot` |
| `vietcalendar-bot-secret` | `MCP_AUTH_TOKEN` | `openssl rand -hex 32`. Agents send it as the Bearer token. |
| `vietcalendar-bot-secret` | `TELEGRAM_WEBHOOK_SECRET` | `openssl rand -hex 32` |
| `vietcalendar-bot-secret` | `TELEGRAM_BOT_TOKEN` | From [@BotFather](botfather_setup.md). Leave the key out to run in `dry_run` mode. |

## 4. Add the workload to the `fleet` chart

```yaml
apiVersion: apps/v1
kind: Deployment
metadata:
  name: vietcalendar-bot
  namespace: apps
  labels: { app: vietcalendar-bot }
spec:
  replicas: 1
  strategy: { type: Recreate }
  selector:
    matchLabels: { app: vietcalendar-bot }
  template:
    metadata:
      labels: { app: vietcalendar-bot }
    spec:
      nodeSelector:
        kubernetes.io/arch: arm64
      containers:
        - name: vietcalendar-bot
          image: ghcr.io/vinhthang/vietcalendar-bot:<version>
          ports:
            - { name: http, containerPort: 8080 }
          env:
            - name: DATABASE_URL
              valueFrom:
                secretKeyRef: { name: postgres-secret, key: VIETCALENDAR_BOT_DATABASE_URL }
            - name: VIETCALENDAR_URL
              value: http://vietcalendar.apps.svc:8087
            - name: PUBLIC_HOSTS
              value: <public-host>
            - name: TELEGRAM_ALLOWED_CHAT_IDS
              value: "<chat-id>,<chat-id>"
            - name: TELEGRAM_CHAT_ID
              value: "<default-chat-id>"
          envFrom:
            - secretRef: { name: vietcalendar-bot-secret }
          readinessProbe:
            httpGet: { path: /health, port: http }
          livenessProbe:
            httpGet: { path: /health, port: http }
            periodSeconds: 20
          resources:
            requests: { cpu: 10m, memory: 32Mi }
            limits: { memory: 128Mi }
          securityContext:
            runAsNonRoot: true
            allowPrivilegeEscalation: false
            readOnlyRootFilesystem: true
            capabilities: { drop: [ALL] }
---
apiVersion: v1
kind: Service
metadata:
  name: vietcalendar-bot
  namespace: apps
spec:
  type: NodePort
  selector: { app: vietcalendar-bot }
  ports:
    - { name: http, port: 8080, targetPort: http }
```

`/health` does not check the database, so a PostgreSQL restart does not restart the bot. `GET /api/v1/status` reports `storage_ok`.

## 5. Expose it

Route a public HTTPS hostname to the Service, as for `vietcalendar.vinhthang.dev`.

- List that hostname in `PUBLIC_HOSTS`, without `https://`. Otherwise `/mcp` answers `403` to every remote client. If an agent runs inside the cluster, also list the name it uses, such as `vietcalendar-bot.apps.svc`.
- Do not put a login page such as `central-oauth2-proxy` in front of it. Telegram and the agent cannot sign in, and every route that changes anything already checks a secret.

## 6. Check it

```bash
curl https://<public-host>/health
curl -H "Authorization: Bearer $MCP_AUTH_TOKEN" https://<public-host>/api/v1/status
```

Then activate Telegram from inside the pod, which already has the settings:

```bash
kubectl -n apps exec deploy/vietcalendar-bot -- /usr/local/bin/vietcalendar-bot check
kubectl -n apps exec deploy/vietcalendar-bot -- /usr/local/bin/vietcalendar-bot webhook set https://<public-host>/telegram/webhook
kubectl -n apps exec deploy/vietcalendar-bot -- /usr/local/bin/vietcalendar-bot webhook info
```

After changing `TELEGRAM_WEBHOOK_SECRET`, restart the pod and run `webhook set` again. Until then every update gets `401`, and Telegram retries it.

## Connect an agent

- **Remote MCP:** `https://<public-host>/mcp` with the header `Authorization: Bearer <MCP_AUTH_TOKEN>`.
- **Local MCP over stdio:** run `vietcalendar-bot mcp` with `BOT_URL=https://<public-host>` and `MCP_AUTH_TOKEN`. It forwards to the service and needs no database access.
- **REST:** `https://<public-host>/swagger-ui/` documents `/api/v1/*`.

## When a delivery is `unknown`

Telegram did not confirm the message, or the pod stopped before recording the answer. Look in the chat. If the message is missing, repeat the call with the same `idempotency_key` and `force: true`. If it is there, do nothing: the key stays `unknown` and is never sent again by itself.
