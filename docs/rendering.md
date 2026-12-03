# Rendered JavaScript sample

After a monitored crawl, CodoSEO can render a few of the site's key pages in headless Chrome and
compare each one with its HTML as served. The audit then shows a "JavaScript rendering" card, and
the URL explorer a "Rendered" tab on those pages. The card's findings cover changes to the title,
H1, canonical, meta robots and main text, internal links that appear only after JavaScript runs,
pages that are an empty app shell until JavaScript runs, and blocked resources.

It is a sample, not a rendered crawl. Nothing about it changes a crawl's scores or sends alerts.

The feature is off unless `CODOSEO_RENDER_CDP_URL` is set on the web app and the worker. With it
unset, no sample is queued, no page shows the card or the tab, and none of the sample's tables
is read.

## Limits per plan

| Plan | Pages rendered per crawl |
|---|---|
| Free | none (the card offers the upgrade) |
| Lite | 10 |
| Pro | 20 |
| Self-hosted | 20 |

The pages are the crawl's key pages that are indexable HTML pages robots.txt allows, in order of
importance. Quick (no-signup) audits never get a sample. One page renders at a time across all
workers. Pro samples go before Lite ones, except that a Lite sample waiting 10 minutes counts
as Pro. Accounts take turns page by page. A sample not finished within 6 hours expires; the next
crawl queues a new one.

Each page has 90 seconds in all: 15 seconds for its HTML as served, 30 seconds to render. It
gets its own browser context with no cookies or storage, and a proxy credential that allows
150 connections and 15 MiB. If 3 pages of a sample time out or crash the browser, the rest of the
sample is skipped.

## How it is deployed

Three pieces, in `deploy/compose.render.yml`, added to the two-container cloud stack:

```
docker compose -f deploy/compose.cloud.yml -f deploy/compose.render.yml up -d
```

- **browser.** Headless Chromium (`deploy/render-browser`): `chromedp/headless-shell` pinned by
  digest (Chromium 159.0.8154.34 at the time of writing) under a small watchdog. It is on the
  `render` network only. That network is `internal` (no route out) with its gateway mode set to
  `isolated` (the host has no address on it). The browser runs as `nobody`, with no
  capabilities, a read-only root, a 512 MB tmpfs `/tmp`, 1 GB of memory, 1 CPU and at most 512
  processes.
- **gateway.** The app image in the `render-gateway` role, on both networks. Its proxy listens
  on the render network only, as `render-proxy:3128`. It is the browser's only way out, and it
  checks every connection against the cloud address policy. Its CDP relay listens on the app's
  network only, as `render-relay:9223`. The worker reaches the browser through it, with the
  shared token.
- **web and worker.** They get the three render variables.

The browser's flags send everything through the gateway's proxy, including DNS (the proxy
resolves names). WebRTC may not send UDP outside the proxy. QUIC, DNS prefetching, background
networking and component updates are off. The browser uses `/tmp` instead of `/dev/shm`. The
popup blocker stays on.

The browser runs with `--no-sandbox`. Chromium's sandbox needs user namespaces, which Docker's
default seccomp profile refuses to an unprivileged container. Started without it, the pinned
browser stops with "No usable sandbox!". The alternatives are a custom seccomp profile or
`SYS_ADMIN`, and neither belongs in a plain Compose or Coolify deploy. The container is the
sandbox instead: no root, no capabilities, `no-new-privileges`, a read-only root, process and
memory limits, and a network whose only way out is the gateway.

### The watchdog

A page can lock the whole browser up, for example by changing its title as fast as it can. The
gateway can't fix that, and the worker can only give up on the page. So the browser image's
entrypoint (`watchdog.sh`) runs Chromium in its own process group and asks its DevTools endpoint
for `/json/version` every 5 seconds. After 3 probes in a row get no answer within 5 seconds, it
kills the browser's whole process group and starts a fresh one with an empty profile. That takes
about 30 seconds from the hang. It needs no Docker socket and no restart policy. The image's
healthcheck runs the same probe.

The worker sees the browser go away. The page it was rendering fails and counts toward its
sample's limit of 3. The next page waits for the browser to answer its probe again, backing off
from 30 seconds to 5 minutes, and is not counted against while it waits.

## Variables

### Web app and worker (the same values on both)

| Variable | Meaning |
|---|---|
| `CODOSEO_RENDER_CDP_URL` | The gateway's relay, `ws://render-relay:9223`. Set: the feature is on. Unset or empty: off. In `compose.render.yml` it defaults to `ws://render-relay:9223`; set it to an empty value to turn the feature off without removing the services. |
| `CODOSEO_RENDER_TOKEN` | The shared secret, at least 32 characters (`openssl rand -hex 32`). The worker signs each page's proxy credential with it and derives the relay's bearer token from it. The same value goes on the gateway. |
| `CODOSEO_RENDER_PROXY` | The gateway's proxy as the browser reaches it: `http://render-proxy:3128`. |

On the worker, the feature also sets 64 MiB of the crawl memory budget aside for the render.
If the URL is set but the token or the proxy is missing, the worker logs an error and runs with
the feature off.

### Gateway (`render-gateway` role)

| Variable | Default | Meaning |
|---|---|---|
| `CODOSEO_RENDER_TOKEN` | required | The same secret as on the app. |
| `CODOSEO_RENDER_CHROME` | required | The browser's DevTools address: `browser:9222`. |
| `CODOSEO_MODE` | cloud policy | `cloud` (or unset): the browser reaches only public addresses. `selfhost`: private addresses too, as the self-hosted crawler does. |
| `BASE_URL` | none | The app's public URL; its host is never reached. |
| `CODOSEO_RENDER_PROXY_BIND` | `0.0.0.0:3128` | Where the proxy listens: `ip:port`, or `name:port`, resolved at start. The compose file uses `render-proxy:3128`, an alias the gateway has on the render network only. |
| `CODOSEO_RENDER_RELAY_BIND` | `127.0.0.1:9223` | Where the relay listens, in the same form. The compose file uses `render-relay:9223`, an alias the gateway has on the app's network only. |
| `CODOSEO_RENDER_CDP_SESSIONS` | `1` | DevTools sessions at once, 1 to 16. Keep 1: renders sharing a browser share its process. For more renders at once, run more browser and gateway pairs. |
| `CODOSEO_RENDER_DENY` | none | More addresses or ranges never reached, comma-separated, IPv4 and IPv6. Set it to the origin server's own public addresses (see below). |

The gateway always refuses its own addresses, the browser's address and `BASE_URL`'s host. In
the cloud policy it also refuses every private, loopback, link-local (cloud metadata included),
shared and reserved range.

#### `CODOSEO_RENDER_DENY`

A page must not reach the server's other services through the server's own public address,
for example the Coolify dashboard, SSH, or Traefik answering for another host name. List every
public address of the server running the stack, IPv4 and IPv6:

```
CODOSEO_RENDER_DENY=203.0.113.10,2001:db8:1234::/64
```

To find them, run `ip -4 addr` and `ip -6 addr` on the server, or check the server's page in
Coolify and at the hosting provider. The addresses above are documentation examples, not ours.
A denied IPv4 address is denied in its IPv6 spellings too.

### Browser (`deploy/render-browser`)

| Variable | Default | Meaning |
|---|---|---|
| `RENDER_PROXY` | required | The gateway's proxy, `http://render-proxy:3128`. |
| `WATCHDOG_INTERVAL` | `5` | Seconds between probes. |
| `WATCHDOG_TIMEOUT` | `5` | Seconds a probe may take. |
| `WATCHDOG_FAILURES` | `3` | Failed probes in a row before a restart. |
| `RENDER_BROWSER_FLAGS` | none | Extra Chromium flags, appended. |

## Sizing

| Service | Memory limit | CPUs | Seen in testing |
|---|---|---|---|
| browser | 1 GB | 1 | 120 MB idle; 450 MB at the peak of a page flooding the browser |
| gateway | 256 MB | 0.5 | under 10 MB |
| worker | unchanged | unchanged | 64 MiB of its crawl budget set aside; the whole app process stayed at 53 to 65 MB while rendering |

Real pages took 1.0 to 4.4 seconds each (median about 2 seconds), so one browser renders about
1,500 pages an hour at most. A Pro crawl's sample of 20 pages takes under 2 minutes when nothing
else waits.

## Switch-on checklist

1. Docker 28 or newer on the server: the render network's `isolated` gateway mode needs it.
   Check it with `docker version`. On an older Docker the network still has no route out, but
   the host keeps an address on it that answers the browser on every port the host listens on.
2. Generate the token: `openssl rand -hex 32`.
3. Find the server's public addresses for `CODOSEO_RENDER_DENY`.
4. Deploy with `compose.render.yml`, with `CODOSEO_RENDER_TOKEN` and `CODOSEO_RENDER_DENY` set.
5. Check the logs:
   - gateway: `render gateway listening` with a proxy address on the render network and a
     relay address on the app's network;
   - browser: `render-browser: browser started`;
   - worker: `rendered sample on` with `relay=render-relay:9223`.
6. Crawl a site on a Pro account. When the crawl ends, the worker logs `rendered sample queued`,
   then one `render: page done` per page.
7. Open that site's audit page. The "JavaScript rendering" card shows the sample. A sampled page
   in the URL explorer has the "Rendered" tab.

## Switching it off

Set `CODOSEO_RENDER_CDP_URL` to an empty value on the web app and the worker and redeploy them.
No new samples are queued, and the card and the tab disappear. Samples already queued stay in
the database until they expire; nothing renders them. Then stop or remove the browser and
gateway services. To switch it back on, restore the variable and redeploy: the next crawl of
each site queues a sample.

## Known limits

- One render at a time per browser. The queue is fair across accounts, but a busy hour can make
  a sample wait. A sample still waiting after 6 hours expires.
- A page can still load the browser enough to slow its own render. The watchdog restarts a
  browser that stops answering entirely.
- A navigation that fails at the gateway's proxy is explained by the gateway. A refused address
  fails the page; a dead or silent server fails it and counts toward the sample's limit; a
  failure the gateway can't explain gives the page back for another try. A DNS outage on the
  gateway reads as "the name did not resolve", so it fails pages instead of retrying them.
- Service workers, shared workers and popups are policed or blocked. WebSockets and WebRTC get
  no way out except through the proxy.
- The browser runs without Chromium's own sandbox (see above).

## Coolify, for the owner

Plain steps. Items marked *unverified* have not been tried on Coolify yet; check them on the
first deploy.

**Before you start.** The CodoSEO resource on Coolify runs `deploy/compose.cloud.yml`. Rendering
adds two services to that same resource: `browser` and `gateway`.

1. **Add the services.** Open the CodoSEO resource and edit its compose file. Copy in the
   `browser` and `gateway` services and the `networks:` block from `deploy/compose.render.yml`.
   Add the three render variables to the `web` and `worker` services' environment. (Coolify
   takes one compose file, so the add-on file can't be layered on top as with plain Docker
   Compose.) *Unverified:* that Coolify keeps the `render` network internal and isolated, and
   leaves the gateway's two network aliases in place. If it attaches every service to its own
   network, the browser would have a way out that skips the gateway. Check it in step 5 before
   relying on it.
2. **Build the browser image.** The `browser` service builds from `deploy/render-browser`.
   *Unverified:* that Coolify builds it from the repository for this resource. If it can't,
   build and push the image once
   (`docker build -t ghcr.io/safrowlabs/codoseo-render-browser:159 deploy/render-browser`, then
   `docker push`) and use that `image:` instead of `build:`.
3. **Set the variables** on the resource:
   - `CODOSEO_RENDER_TOKEN`: a new random value (`openssl rand -hex 32`). Keep it secret.
   - `CODOSEO_RENDER_DENY`: the server's public IPv4 and IPv6 addresses, comma-separated.
   - Leave `CODOSEO_RENDER_CDP_URL` unset. The compose file fills in `ws://render-relay:9223`.
4. **Deploy** the resource.
5. **Check it is isolated.** In Coolify's terminal for the `browser` container, run:
   `bash -c 'exec 3<>/dev/tcp/8.8.8.8/53' && echo OPEN || echo blocked`. It must print
   `blocked`. If it prints `OPEN`, turn the feature off (below) and report it.
6. **Check it works.** Crawl a site on a Pro account. When the crawl is done, open the site's
   audit page and look for the "JavaScript rendering" card. It shows progress first, then the
   rendered pages and any findings. In the logs, the worker prints `render: page done` once per
   page.
7. **To turn it off:** set `CODOSEO_RENDER_CDP_URL` to an empty value on the resource and
   redeploy. The card disappears and nothing new is queued. You can then remove the `browser`
   and `gateway` services.
