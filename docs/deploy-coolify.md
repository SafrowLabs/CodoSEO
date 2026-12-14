# Deploying on Coolify

Two ways to run CodoSEO on [Coolify](https://coolify.io): the one-click self-host template (web app, worker and scheduler in one container, with its own Postgres), and the two-container layout (separate web and worker against a Postgres you run yourself). Nothing here needs more than a domain and a Coolify server.

## Self-host template

`deploy/coolify/template.yml` is a Coolify service template: a `codoseo` container running `all`, and a `postgres:18-alpine` container with a persistent volume.

1. In Coolify, create a **Docker Compose** service (or add the template to your Coolify templates) and paste the contents of `deploy/coolify/template.yml`.
2. Coolify generates the secrets from the template's magic variables: the database password (`SERVICE_PASSWORD_POSTGRES`) and `SECRET_KEY` (`SERVICE_BASE64_64_SECRETKEY`). It also assigns a domain (`SERVICE_FQDN_CODOSEO_8080`) and routes it to container port 8080; `BASE_URL` is set from that domain. If `BASE_URL` comes out empty after the import, set it to the service's public URL by hand.
3. Optional settings appear as environment variables on the service: `SMTP_URL`, `MAIL_FROM`, `ADMIN_EMAILS`, `GITHUB_CLIENT_ID`, `GITHUB_CLIENT_SECRET`, `GOOGLE_CLIENT_ID`, `GOOGLE_CLIENT_SECRET`, `RETENTION_DAYS_SELFHOST`. See [configuration.md](configuration.md).
4. Deploy, open the domain and sign in. The first account becomes the owner.

The image is `ghcr.io/safrowlabs/codoseo:latest`. To pin a version, edit the tag in the compose file. The container applies migrations when it starts, so a redeploy with a new tag upgrades the database. Back up the Postgres volume (or run `pg_dump`) before upgrading; see [operations.md](operations.md#backups).

## Two containers against your own Postgres

`deploy/compose.cloud.yml` is the layout the hosted codoseo.com uses, and it works for any larger deployment:

| Service | Command | Purpose | Limits |
|---|---|---|---|
| `migrate` | `migrate` | One-shot: applies pending migrations, then exits. | none |
| `web` | `web` | The web app, REST API and MCP endpoint. Runs the scheduler. | 384 MB, 0.5 CPU |
| `worker` | `worker` | Claims crawls and background jobs from the Postgres queue. | 1.5 GB, 1.5 CPU |

Both `web` and `worker` depend on `migrate` completing successfully, so one deploy does the right thing: migrate, then (re)start both. There is no Postgres in this file; point `DATABASE_URL` at a database you run elsewhere.

### Steps

1. Create the database and roles. `deploy/postgres-role.sql` makes a `codoseo` role (worker and migrations) and a `codoseo_web` role (web, with a 5 s `statement_timeout`), and caps their connections at 15 together. Run it as a superuser; see [operations.md](operations.md#postgres-roles-for-a-shared-server) for how to run it.
2. Create a Docker Compose resource in Coolify from `deploy/compose.cloud.yml`.
3. Set the environment variables:
   - Required: `DATABASE_URL` (as the `codoseo` role), `BASE_URL` (the public `https://` address), `SECRET_KEY` (`openssl rand -hex 32`), `SMTP_URL`.
   - Recommended: `DATABASE_URL_WEB` (as `codoseo_web`; the web container falls back to `DATABASE_URL` when it is unset), `MAIL_FROM`, `ADMIN_EMAILS`, `CLIENT_IP_HEADER` if your proxy uses something other than `CF-Connecting-IP`, `CODOSEO_BOT_IP`, and `CODOSEO_BOT_SIGNING_KEY` (the same value on both containers) to sign crawler requests ([web-bot-auth.md](web-bot-auth.md)).
   - Optional: the Turnstile, MCP limit, Dodo billing, Sentry and logging variables. [configuration.md](configuration.md) lists them all.
4. Attach your domain to the `web` service on port 8080. The compose file declares `expose` for 8080 and 9090 and publishes no host ports; Coolify's proxy reaches the container over the Docker network.
5. Deploy. `docker compose up -d` and a Coolify redeploy both run `migrate` first.

### Auto-deploy from main

Every merge to `main` that touches the app goes live without Coolify building anything, the way
Coolify's [GitHub Actions guide](https://coolify.io/docs/applications/ci-cd/github/actions)
describes: `.github/workflows/deploy.yml` builds one `linux/amd64` image, pushes it to ghcr.io as
`:main` and `:sha-<short>` (plus `:latest` until the first stable release takes it over), then
calls the resource's deploy webhook. Coolify pulls `:main` (the
services have `pull_policy: always`), runs `migrate` and restarts `web` and `worker`. Changes that
touch only docs or other workflows don't deploy. The marketing page at `/` is part of the app
(`crates/web/templates/landing/`), so changing it deploys like any other app change.

One-time setup:

1. Keep the resource on `deploy/compose.cloud.yml` and set `CODOSEO_VERSION=main` on it.
2. Turn **Auto Deploy off** on the resource; GitHub Actions decides when to deploy, after the image
   exists.
3. Enable API access (Settings, Advanced) and create an API token with only the **Deploy**
   permission (Keys & Tokens, API Tokens). Deploy can trigger, restart and stop deployments; it can't
   read secrets or change configuration. Leave the API IP allowlist empty: GitHub's runners have no
   fixed addresses.
4. Add two repository secrets (Settings, Secrets and variables, Actions): `COOLIFY_WEBHOOK`, the
   Deploy webhook URL from the resource's Webhooks tab, and `COOLIFY_TOKEN`.

Rollback: set `CODOSEO_VERSION` on the resource to an earlier `sha-…` tag and deploy. The ghcr.io
package is public; if it ever goes private, log the Coolify server's Docker in to ghcr.io. Releases
(all architectures, binaries, crates, npm, Homebrew) stay with `release.yml`, run by hand.

### Behaviour worth knowing

- **Worker memory.** The worker budgets crawl memory as 70% of its cgroup limit (it falls back to 1 GB when no limit is readable), so keep `mem_limit` accurate. A crawl whose page cap does not fit the budget is failed rather than risking an out-of-memory kill.
- **Shutdown.** The service has `stop_grace_period: 75s` and `CODOSEO_STOP_BUDGET_SECS=70`. On SIGTERM the worker stops claiming work, hands a crawl that is still fetching pages back to the queue within seconds (the next container picks it up), and lets a crawl that is saving its results finish within the budget. If your stop timeout is different, set `CODOSEO_STOP_BUDGET_SECS` a few seconds under it (see [configuration.md](configuration.md)).
- **Health.** `web` has a health check (`codoseo healthcheck`, which probes `/readyz`); `worker` has none, because it serves no HTTP. Watch the worker through metrics ([operations.md](operations.md)).
- **Metrics.** `CODOSEO_METRICS_BIND` defaults to `0.0.0.0:9090` in this file. Scrape `web:9090` and `worker:9090` from inside the Docker network; do not publish 9090 or route the domain to it.
- **Logs.** Cloud mode writes JSON lines to stderr; Coolify shows them in the service log.
- **Scaling.** Run more workers by raising the `worker` replica count (or adding another worker service) against the same database. Run extra web containers with `CODOSEO_SCHEDULER=off`.
- **Rendered JavaScript sample.** Off by default. It adds a headless browser and a render gateway to this resource; see [rendering.md](rendering.md#coolify-for-the-owner) for the steps and what is not yet verified on Coolify.
