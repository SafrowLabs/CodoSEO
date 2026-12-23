# Configuration

CodoSEO is configured through environment variables. This page lists every one the code reads. Empty values count as unset. The compose files and `deploy/.env.example` pass the common ones through.

Roles: **web** (`codoseo web`), **worker** (`codoseo worker`), **all** (`codoseo all`, which is web + worker + jobs + scheduler in one process) and **migrate** (`codoseo migrate`). The CLI commands (`crawl`, `check`, `robots`, `redirects`, `diff`, `mcp`) read none of these. "Cloud" means `CODOSEO_MODE=cloud`.

## Core

| Variable | Default | Roles | Cloud | Meaning |
|---|---|---|---|---|
| `DATABASE_URL` | none | web, worker, all, migrate | required | Postgres connection string. Every role exits at startup without it. In the two-container cloud layout the web container may use a separate login role (see [Postgres roles](operations.md#postgres-roles-for-a-shared-server)); the compose file maps `DATABASE_URL_WEB` onto the web container's `DATABASE_URL`. The app itself never reads `DATABASE_URL_WEB`. |
| `CODOSEO_MODE` | `selfhost` | web, worker, all, migrate | set to `cloud` | `selfhost` (also accepts `self-host`, `self_hosted`) or `cloud`. Cloud turns on plan limits, Turnstile, billing, the no-key MCP tier and the refusal to crawl private or internal addresses, and makes `BASE_URL`, `SECRET_KEY` and `SMTP_URL` mandatory. It also selects JSON logs. Any other value is an error. |
| `CODOSEO_BIND` | `0.0.0.0:8080` | web, all (worker and `healthcheck` also read it) | optional | Listen address of the web app (`host:port`). `codoseo web --bind` and `codoseo all --bind` override it. `codoseo healthcheck` takes its default port from it. |
| `BASE_URL` | `http://localhost:<port of CODOSEO_BIND>` | web, worker, all | required | Public address of the app. Used in magic links, OAuth callbacks, alert emails, and for the `Origin` check on every form post. `https` turns on the `Secure` cookie flag. Set it when running behind a reverse proxy. |
| `SECRET_KEY` | built-in development key (a warning is logged) | web, worker, all | required | Derives the key that encrypts stored channel secrets (webhook URLs, SMTP details). Use a long random value (`openssl rand -hex 32`) and keep it: changing it makes stored channel secrets unreadable. |
| `HOSTNAME` | `codoseo-worker` (worker) or `codoseo` (all) | worker, all | optional | Only used to name the worker in logs and the queue (`<hostname>-<pid>`). Docker sets it. |
| `CRAWLER_USER_AGENT` | CodoSEObot (cloud) or `CodoSEO-SelfHosted/1.0` (self-host) | web, worker, all | optional | The `User-Agent` every crawl, check and probe from this deployment sends, in either mode: your own crawler name and a contact URL, for example `Mozilla/5.0 (compatible; ExampleBot/1.0; +https://example.com/bot)`. Requests sent under it are never signed. A value that names CodoSEObot (only the hosted service at codoseo.com may send that name) or holds anything but plain characters stops the process at startup. Set it to the same value for the web and worker roles. A white-label deployment under the [commercial licence](../COMMERCIAL-LICENSE.md) must set it. |

## Email and sign-in

| Variable | Default | Roles | Cloud | Meaning |
|---|---|---|---|---|
| `SMTP_URL` | none | web, worker, all | required | Outgoing mail, for example `smtps://user:pass@smtp.example.com:465`. Unset in self-host mode, sign-in links and alerts are written to the log instead of sent. A value that does not parse stops the process at startup. |
| `MAIL_FROM` | `CodoSEO <hello@codoseo.com>` | web, worker, all | optional | The sender of every email. Change it when self-hosting. |
| `GOOGLE_CLIENT_ID`, `GOOGLE_CLIENT_SECRET` | none | web, all | optional | Enable "Continue with Google". Both are needed. Create a "Web application" OAuth client in Google Cloud with the redirect URI `<BASE_URL>/auth/google/callback`. |
| `GITHUB_CLIENT_ID`, `GITHUB_CLIENT_SECRET` | none | web, all | optional | Enable "Continue with GitHub". Both are needed. The OAuth callback is `<BASE_URL>/auth/github/callback`. |
| `ADMIN_EMAILS` | none | web, worker, all | optional | Comma-separated emails that may open `/admin` in cloud mode. |

## Cloud only

These are read in every long-running role but only take effect in cloud mode (the web role for most of them).

| Variable | Default | Meaning |
|---|---|---|
| `TURNSTILE_SITE_KEY`, `TURNSTILE_SECRET` | none | Cloudflare Turnstile on the forms that send email: the sign-in form and the sign-in card on an audit's report. Both are needed; without them the forms have no challenge. The landing page's audit form never has one. Each form's widget carries a `data-action` (`login`, `unlock`), and a token is only accepted for the form it was solved on, on `BASE_URL`'s host. |
| `TURNSTILE_VERIFY_URL` | `https://challenges.cloudflare.com/turnstile/v0/siteverify` | Verification endpoint. Meant for tests; leave unset. |
| `SES_SNS_TOPIC_ARN` | none | Amazon SES bounce and complaint feedback: the ARN of the SNS topic subscribed to `https://<BASE_URL>/hooks/ses`. Messages from any other topic, or with a bad signature, are refused. See [operations](operations.md#email). |
| `SNS_BASE_URL` | none | Where the SES hook fetches SNS signing certificates and confirms its subscription, instead of `sns.<region>.amazonaws.com`. Meant for tests; leave unset. |
| `LANDING_BADGES` | none | The "Listed on" row on the landing page: the badge snippets directories hand out (`<a href="https://…"><img src="https://…" alt="…" width="…" height="…"></a>`), pasted one after another, in the order to show them. Only each link, picture, alt text and size are used; the rest of the snippet is ignored. Links and pictures must be `https://`, and every picture needs alt text, a width and a height. A snippet that can't be used stops the process at startup, naming the badge. Unset or empty, the row is not shown. Read at startup, so a change takes a restart. |
| `UMAMI_SCRIPT_URL`, `UMAMI_WEBSITE_ID` | none | [Umami](https://umami.is) analytics on the public pages (the landing page, the bot page and the no-signup audit report): the tracker's script URL (`https://.../script.js`) and the website id from Umami. Both are needed; with only one set, analytics stays off and a warning is logged. The tag also sends Core Web Vitals from real visits (`data-performance`), which show under Performance in Umami. Never loaded in self-host mode. |
| `CLIENT_IP_HEADER` | `CF-Connecting-IP` | Request header that carries the visitor's address behind your proxy. Used for per-IP abuse limits. |
| `CODOSEO_BOT_IP` | none | Public IP that crawls come from, shown on the bot page so site owners can allow-list it. |
| `RANKORG_URL` | `https://rankorg.com` | Where RankOrg links point. |
| `MCP_ANON_DAILY_AUDITS` | `200` | Fresh audits that no-key MCP agents may start in any 24 hours, over all of them. Cached and joined audits do not count. A whole number, 0 or more. |
| `MCP_ANON_DAILY_EMAILS` | `200` | Start-monitoring emails the no-key MCP tool may send in any 24 hours. |
| `MCP_SHARED_CLIENTS` | `claude-user,chatgpt,openai-mcp` | Comma-separated, case-insensitive fragments of the `User-Agent` of hosted connectors that call from shared servers. Per-IP limits are not applied to them, since everyone behind the connector shares an address. |
| `DODO_API_KEY`, `DODO_WEBHOOK_SECRET`, `DODO_PRODUCT_LITE`, `DODO_PRODUCT_PRO` | none | Billing through Dodo Payments. All four are needed; with some but not all set, billing stays off and a warning is logged. `DODO_WEBHOOK_SECRET` is the `whsec_...` value from Dodo. `DODO_PRODUCT_LITE` is the product for Lite ($9 a month) and `DODO_PRODUCT_PRO` the one for Pro ($19 a month); the two must differ, or billing stays off. `DODO_PRODUCT_AGENCY` is no longer read: a server that still sets it logs a warning at startup. Before Lite existed, `DODO_PRODUCT_PRO` held the $9 product, so move that value to `DODO_PRODUCT_LITE` and put the $19 product (the old `DODO_PRODUCT_AGENCY`) in `DODO_PRODUCT_PRO`. |
| `DODO_ENV` | `test` | `test` or `live`; picks the Dodo API host. |
| `DODO_API_URL` | derived from `DODO_ENV` | Overrides the API URL. Must be `https` (`http` only for localhost). Meant for tests. |

In self-host mode the plan limits do not apply (no caps on sites, no API quota; crawls are bounded at 100,000 pages and 24 hours), there is no billing, and `/mcp` accepts keyed requests only.

## Jobs and scheduler

| Variable | Default | Roles | Meaning |
|---|---|---|---|
| `CODOSEO_SCHEDULER` | on | web, all | `off` stops this process from running the scheduler. The scheduler ticks once a minute: it enqueues due crawls, cleanup and inactivity emails. Several schedulers can run at once (due work is claimed with row locks), so this is only for turning it off on an extra web container. In the cloud layout the web container runs it. |
| `SCHEDULER_HEARTBEAT_URL` | none | web, all | A URL that gets a GET after every successful scheduler tick, for a dead-man's-switch monitor. An invalid URL is logged and ignored. |
| `CODOSEO_STOP_BUDGET_SECS` | `10` | worker, all | Seconds between SIGTERM and the platform's kill (Docker's `stop_grace_period`, or the platform's stop timeout). The worker hands its crawl or list check back to the queue inside it; see [Shutdown](#shutdown). Set it a few seconds under the stop timeout: the compose files and the Coolify template use `stop_grace_period: 75s` and `70`. A whole number from `8` to `600`; outside that it is clamped, and anything else is ignored (the worker logs it). |
| `RETENTION_DAYS_SELFHOST` | `365` | worker, all | Days of crawl history a self-hosted install keeps; the daily cleanup deletes older crawls. A whole number. |

### Shutdown

On SIGTERM every role stops taking new work. What happens to work in flight, with
`CODOSEO_STOP_BUDGET_SECS` unset (10) or set to `N` (a few seconds under the stop timeout):

| Work in flight | Earlier versions | Unset (10) | Set to `N` |
|---|---|---|---|
| Crawl still fetching pages | Up to 60 s to finish (it never does), then left `running`; queued again 45 to 75 s later by the stale sweep | Up to 4 s, then handed back to the queue at once (by 8 s); the next worker starts it again | The same, 4 s then handed back |
| Crawl past its pages (AI bot fetches, saving its results) | Up to 60 s to finish, then left to the stale sweep | Up to 4 s to finish, then handed back (by 8 s) and run again | Up to `N` - 6 s to finish, then handed back by `N` - 2 s |
| List check | Up to 60 s to finish, then left to the stale sweep, which fails it the second time | Up to 4 s, then handed back (by 8 s), its attempt unchanged | Up to `N` - 6 s, then handed back |
| Job (emails, alerts, digests, AI rechecks), rendered sample page, scheduler tick | Finished, however long it takes | The same | The same |

A crawl or list check that is handed back is not counted as a failure: only a worker that is
killed outright (out of memory, a host restart, a stop timeout shorter than the budget) is
counted, and a crawl fails only after its worker dies three times in a row at the same point, or
ten times in all. With the variable unset, the step back from earlier versions is time: a crawl
that is saving its results, and a list check, get about 4 s instead of a nominal 60 s (which a
stop timeout shorter than 60 s cut short anyway, with the work left for the stale sweep). Either
is run again if that is not enough, without counting against it. Set the variable to your
platform's stop timeout less 5 s (the compose files: 70 with `stop_grace_period: 75s`) to give
them the time.

## AI access probes

After each monitored crawl the worker fetches a few important pages as the AI search and user-fetch bots (the synthetic fetch probes; see [ai-access.md](ai-access.md)).

| Variable | Default | Roles | Meaning |
|---|---|---|---|
| `CODOSEO_PROBE_FROM` | `hello@codoseo.com` | worker, all | The `From` header on every probe request and its baseline. An empty value is ignored, and an invalid one (anything but visible ASCII and spaces) is logged and ignored. The CLI (`codoseo probe`, `crawl --probes`) and the local MCP server's `probe_ai_fetch` read it too, with the same warning, and report the `from` actually sent. |
| `CODOSEO_PROBE_URLS` | `5` | web, worker, all | Pages probed per crawl on a self-hosted install (plan `self_hosted`), at most `10`. `0` turns the probes off for the whole install: the worker sends none, and the web app shows the switch under **Site policy** disabled and says on the AI access screen that fetch checks are turned off on this install. Set it to the same value for the web and worker roles. Cloud plans keep their own caps (Free 1, Lite 3, Pro 5). An invalid value is ignored (the worker logs it). |

## Logging, metrics and error reporting

| Variable | Default | Roles | Meaning |
|---|---|---|---|
| `CODOSEO_LOG_FORMAT` | `json` in cloud, `text` otherwise | web, worker, all, migrate | `json` or `text`. Logs go to stderr. |
| `RUST_LOG` | `info,sqlx=warn` | web, worker, all, migrate | Standard `tracing` filter, for example `debug` or `codoseo_web=debug,info`. |
| `CODOSEO_METRICS_BIND` | none (no metrics endpoint) | web, worker, all | Address for the internal Prometheus listener, for example `0.0.0.0:9090`. Serves `/metrics` only and never on the public port. Do not expose it publicly. |
| `SENTRY_DSN` | none | web, worker, all, migrate | Report panics and errors to Sentry. Nothing is sent without it. An invalid DSN is logged and ignored. |
| `SENTRY_ENVIRONMENT` | the value of `CODOSEO_MODE`, or `selfhost` | same | Environment name attached to Sentry events. |

## Anonymous usage data

Self-hosted installs only: once a day the scheduler sends the version, platform and rough counts to codoseo.com. [telemetry.md](telemetry.md) lists everything in it.

| Variable | Default | Roles | Meaning |
|---|---|---|---|
| `CODOSEO_TELEMETRY` | on | web, all | `off` stops it. Any value other than `on`, `1`, `true` or `yes` counts as `off`. The owner can also turn it off under **Account**. |
| `DO_NOT_TRACK` | none | web, all | The [cross-tool opt-out](https://consoledonottrack.com). Any value other than `0`, `false`, `no` or `off` stops it, whatever `CODOSEO_TELEMETRY` says. |

## Web Bot Auth (signed crawler requests)

Off unless `CODOSEO_BOT_SIGNING_KEY` is set. Set it on the web app and the worker with the same value. How to make a key, rotate it and test it is in [web-bot-auth.md](web-bot-auth.md).

| Variable | Default | Roles | Meaning |
|---|---|---|---|
| `CODOSEO_BOT_SIGNING_KEY` | none | web, worker | One or more Ed25519 private keys (PKCS#8, base64 DER or PEM), comma separated, at most 4. The first signs every request sent as CodoSEObot; all are published at `/.well-known/http-message-signatures-directory`. Needs a public https `BASE_URL` without a username or password (self-hosted, localhost is accepted for a trial). Only https requests are signed. Empty means off. A malformed value (or a `BASE_URL` keys can't be published under) does not stop the app: signing stays off and the container logs an error line saying why. Check a key first with `codoseo bot-key check`, and after deploying confirm the `Web Bot Auth: signing is on` log line or that the directory URL answers 200. Keep it secret. |

## Rendered JavaScript sample

Off unless `CODOSEO_RENDER_CDP_URL` is set. `CODOSEO_RENDER_CDP_URL`, `CODOSEO_RENDER_TOKEN` and `CODOSEO_RENDER_PROXY` go on the web app and the worker with the same values; the browser and the render gateway have their own. Every variable, the deploy file and the switch-on checklist are in [rendering.md](rendering.md).

## Page speed

Off unless `CODOSEO_PSI_KEY` is set. Set the key on the web app and the worker alike: the web app shows the feature, the worker runs the tests. The whole feature is described in [pagespeed.md](pagespeed.md).

| Variable | Default | Roles | Meaning |
|---|---|---|---|
| `CODOSEO_PSI_KEY` | none | web, worker, all | A Google PageSpeed Insights API key. Set, the main pages of every monitored crawl are tested with PageSpeed Insights (Free the home page on mobile, Lite 5 pages on mobile, Pro 10 on mobile and desktop) and the audit shows a Page speed section. `codoseo all`, `worker` and `web` take `--psi-key` instead. Never logged. |
| `CODOSEO_PSI_DAILY_BUDGET` | `20000` | worker, all | Calls to the API the whole install may make per UTC day, retries included. Keep it under the key's quota (25,000 a day by default). A whole number from 1. |
| `CODOSEO_PSI_ACCOUNT_DAILY` | `300` | worker, all | Calls one account may make per UTC day, so one account can't use up the install's budget. A Pro account's 10 sites crawled daily need 200. A whole number from 1. |
| `CODOSEO_PSI_PAGES` | `10` | worker, all | Main pages tested per crawl on a self-hosted install (plan `self_hosted`), 1 to 20. Cloud plans keep their own. |
| `CODOSEO_PSI_ENDPOINT` | Google's `runPagespeed` URL | worker, all | Where the API is called. Meant for tests against a stand-in server; leave unset. The key is sent to it. |

## Not read by the app

`POSTGRES_PASSWORD`, `CODOSEO_VERSION`, `CODOSEO_PORT` and `CODOSEO_IMAGE` appear in the compose files and `.env.example` only. Compose uses them to build the image name, the port mapping and the database password.
