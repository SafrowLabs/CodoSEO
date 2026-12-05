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

Before every page the browser is restarted: a new process with an empty profile. The browser
is shared by every worker, so no worker can know what the last page in it was. The gateway
checks that the browser it then reaches really is a new one. This adds 0.5 to 0.8 seconds per
page. Without a fresh browser, nothing renders: the page goes back to the queue.

## How it is deployed

Three pieces, in `deploy/compose.render.yml`, added to the two-container cloud stack:

```
docker compose -f deploy/compose.cloud.yml -f deploy/compose.render.yml up -d
```

- **browser.**
  - Headless Chromium (`deploy/render-browser`): `chromedp/headless-shell` pinned by digest
    (Chromium 159.0.8154.34 at the time of writing), under a small watchdog.
  - It runs with Chromium's own sandbox (see below).
  - It is on the `render` network only. That network is `internal` (no route out), with its
    gateway mode set to `isolated` (the host has no address on it).
  - Two users, so code that escapes the browser can't touch what watches it:
    - The container starts as root, with every capability dropped but `SETUID`, `SETGID` and
      `KILL`.
    - The entrypoint at once becomes the supervisor's user (10001), which keeps only those
      three.
    - The browser runs as another user (10002), with no capabilities.
    - The browser's user can't signal, trace or replace the supervisor or its socat listeners,
      can't write the supervisor's state, and can't take its ports. All checked on the real
      stack.
  - Read-only root. Limits: a 512 MB tmpfs `/tmp`, 1 GB of memory, 1 CPU, at most 512
    processes. `init: true` reaps orphans.
  - DevTools (`:9222`) and the watchdog's control port (`:9224`) accept connections from the
    gateway's address only.
- **gateway.**
  - The app image in the `render-gateway` role, on both networks.
  - Its proxy listens on the render network only, as `render-proxy:3128`. It is the browser's
    only way out, and it checks every connection against the cloud address policy.
  - Its CDP relay listens on the app's network only, as `render-relay:9223`. The worker reaches
    the browser through it, with the shared token, and asks it for a fresh browser when needed.
  - Its healthcheck is `codoseo healthcheck --tcp render-relay:9223`, a TCP probe of the relay.
    The image is distroless, so the app binary does the probe.
- **web and worker.** They get the three render variables.

Each network alias (`render-proxy`, `render-relay`) must be on one network only. A listener
binds the address its alias resolves to, so an alias on both networks would open the relay to
the browser, or the proxy to the app's network.

The browser's flags send everything through the gateway's proxy, including DNS (the proxy
resolves names). WebRTC may not send UDP outside the proxy. QUIC, DNS prefetching, background
networking and component updates are off. The browser uses `/tmp` instead of `/dev/shm`. The
popup blocker stays on.

### Chromium's sandbox

Chromium puts each renderer in its own user, PID and network namespaces. Docker's default seccomp
profile refuses the system calls for that to an unprivileged container. Without help, the browser
stops with "No usable sandbox!".

The fix is `deploy/render-browser/chrome-sandbox.json`, set on the service as
`security_opt: seccomp=./render-browser/chrome-sandbox.json`. It is Docker's default profile
(moby/profiles, commit `9ee3204`, November 2026), plus one rule that allows `clone`, `unshare`,
`setns` and `chroot`. The browser still runs as its own user with no capabilities.

Tested on this setup (Linux 6.18, Docker 29.8.2, no AppArmor, unprivileged user namespaces
allowed, `user.max_user_namespaces` 31839):

- with the profile, the renderer and zygote processes run in their own user and PID namespaces;
- without it, the browser stops at start with "No usable sandbox!".

A host that turns unprivileged user namespaces off breaks the sandbox even with the profile:
Debian's `kernel.unprivileged_userns_clone=0`, or on Ubuntu 23.10 and later (24.04 included)
`kernel.apparmor_restrict_unprivileged_userns=1`, which is Ubuntu's default. Check with
`sysctl kernel.apparmor_restrict_unprivileged_userns kernel.unprivileged_userns_clone` on the
server; the browser's log then shows "No usable sandbox!".

**The trade-off, honestly.** The profile allows `clone`, `unshare`, `setns` and `chroot` with
no argument filter. Code that has already escaped Chromium's renderer sandbox can then create
user namespaces itself, and reach the kernel code paths an unprivileged user namespace opens:
namespaced networking and filesystem code, which has had privilege-escalation bugs. `mount`,
`bpf`, `keyctl` and the rest of Docker's default denials stay closed, and the container's user
has no capabilities outside its own namespaces. Keep the host kernel patched (the provider's
security updates, applied within days). Without the profile, though, Chromium has no sandbox at
all, which is worse.

The stronger option is gVisor: install `runsc` on the server and add `runtime: runsc` to the
browser service. The whole container then runs on gVisor's user-space kernel, and the host
kernel is out of reach. This has not been tested with this stack.

**`RENDER_SANDBOX=off`** is the fallback, for a platform that can't apply the profile. The
browser then runs with `--no-sandbox`, and the container is the only boundary. A page that
exploits the browser is then not kept from the next account's pages: there is no isolation
between accounts. It is not for a hosted multi-customer deployment. The watchdog logs a
`WARNING:` line at every browser start while it is off, and a hint when the browser keeps
exiting at start.

### The watchdog

The browser image's entrypoint (`watchdog.sh`) keeps the browser answering.

- **Probe.** Every 5 seconds it asks DevTools for `/json/version`.
- **Restart.** After 3 probes in a row get no answer within 5 seconds, it starts a fresh browser
  with an empty profile. In testing that took about 18 seconds from the hang.
  - First it freezes every process of the browser's user, again and again until a pass finds
    none still running, so none can fork its way out. Then it kills them all.
  - Nothing a page started survives the browser it came from, even with `setsid` or a renamed
    process. Tested on the real stack.
  - Then it deletes everything the browser's user left: its whole home (profile, NSS database,
    font cache, config) and every file it owns under `/tmp` and `/dev/shm`. It makes the home
    again, empty and 0700. The same happens before every recycle.
  - It needs no Docker socket and no restart policy.
  - On every probe pass it checks the sockets listening on 9222 and 9224 belong to its own user
    and that both listeners are its children. If one died, something else listens there, or the
    gateway's address changed, it kills the browser's user before listening again, then starts
    a fresh browser. So no process of the browser's user exists while the ports are free.
  - The image's healthcheck runs the same probe.
- **Recycle.** On the control port, the gateway (and only the gateway) can ask for a fresh
  browser. The worker asks before every page.
  - The request waits in the supervisor's own directory, which the browser's user can't read or
    write.
  - The supervisor answers "ok" only once the new browser answered `/json/version`.
  - The gateway then checks that the browser's id in `/json/version` changed; if it didn't, the
    recycle failed.
  - A recycle took 0.5 to 0.8 seconds on the real stack.
- **Version log.** At start, and once a day, it logs the browser version, the day the digest was
  pinned and the day the image was built:
  `render-browser: browser Chromium 159.0.8154.34, pinned 2026-12-03, image built 2026-12-03`.
  When the pin is older than 21 days, it adds a `WARNING:` line. Alert on that line.

When the browser stops answering, the worker sees the browser go away:

- the page it was rendering fails and counts toward its sample's limit of 3;
- the next page waits for the browser to answer its probe again, backing off from 30 seconds to
  5 minutes, and is not counted against while it waits;
- if the worker can't get a fresh browser, the page goes back to the queue uncounted, in the
  same way.

### Keeping the browser current

Rebuild the browser image on every Chromium stable release, and at least every two weeks:

1. `docker buildx imagetools inspect chromedp/headless-shell:latest` gives the current index
   digest. `docker run --rm --entrypoint /headless-shell/headless-shell <image>@<digest>
   --version` gives its Chromium version.
2. In `deploy/render-browser/Dockerfile`, replace the digest in `FROM` and set
   `RENDER_BROWSER_PINNED` to today's date. Update the version in the comment.
3. Run the real-browser tests against the new binary. Copy it out of the image
   (`docker create`, then `docker cp <container>:/headless-shell .`), then run
   `CODOSEO_TEST_CHROMIUM=<path>/headless-shell/headless-shell cargo test -p codoseo-render
   --test chromium -- --ignored --test-threads=1`. These tests matter most each time:
   - `an_idle_session_lives_on_its_pings`: a quiet DevTools session survives on the 15 s pings;
   - `service_and_shared_workers_and_popups_are_policed`: shared workers and popups make no
     request, including through a fresh iframe's window. Headless-shell never registers the
     test's service worker, so this test fails there on its service-worker checks. Its negative
     checks must still hold (the site sees only `/workers`). The service-worker policing itself
     was verified on full Chromium only;
   - `children_popups_and_later_navigations_get_the_pages_rules`;
   - `a_page_giving_up_on_its_requests_still_renders` and
     `answers_to_requests_the_page_gave_up_on` (the browser's refusal texts);
   - `the_gateway_says_why_a_tunnel_failed`.
4. Rebuild and redeploy the browser service.
5. After deploying, run `render-isolation-check` again (see the checklist).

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
| `CODOSEO_RENDER_CONTROL` | the browser's host, port 9224 | The watchdog's control port, for recycling the browser. |
| `CODOSEO_RENDER_PROBE_NAME`, `CODOSEO_RENDER_PROBE_NAME_2` | `BASE_URL`'s host, `dns.google` | Names known to resolve. When a page's name can't be looked up, the gateway looks these up too: if either resolves, the failure is the page's; only if both fail is the gateway's resolver in trouble. `none` turns one off. |
| `CODOSEO_MODE` | cloud policy | `cloud` (or unset): the browser reaches only public addresses. `selfhost`: private addresses too, as the self-hosted crawler does. |
| `BASE_URL` | none | The app's public URL; its host is never reached. |
| `CODOSEO_RENDER_PROXY_BIND` | `0.0.0.0:3128` | Where the proxy listens: `ip:port`, or `name:port`, resolved at start. The compose file uses `render-proxy:3128`, an alias the gateway has on the render network only. |
| `CODOSEO_RENDER_RELAY_BIND` | `127.0.0.1:9223` | Where the relay listens, in the same form. The compose file uses `render-relay:9223`, an alias the gateway has on the app's network only. |
| `CODOSEO_RENDER_CDP_SESSIONS` | `1` | DevTools sessions at once, 1 to 16. Keep 1: renders sharing a browser share its process. For more renders at once, run more browser and gateway pairs. |
| `CODOSEO_RENDER_DENY` | required in the cloud policy | More addresses or ranges never reached, comma-separated, IPv4 and IPv6: the server's own public addresses (see below). The gateway refuses to start in the cloud policy without it. `none` is accepted only for a server with no public address of its own, and logs a warning at every start. |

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

Take them from the hosting provider's panel for the server, or ask an IP echo service from the
server itself: `curl -4 https://icanhazip.com` and `curl -6 https://icanhazip.com`. Don't use
`ip addr`: behind the provider's NAT it shows private addresses, not the public ones. The
addresses above are documentation examples, not ours. A denied IPv4 address is denied in its
IPv6 spellings too.

### Browser (`deploy/render-browser`)

| Variable | Default | Meaning |
|---|---|---|
| `RENDER_PROXY` | required | The gateway's proxy, `http://render-proxy:3128`. |
| `RENDER_GATEWAY_HOST` | `render-proxy` | The gateway's name on the render network. Only its address may use DevTools and the control port. If it does not resolve at start, the browser does not start. |
| `RENDER_SANDBOX` | `on` | `on`: Chromium's sandbox (needs the seccomp profile). `off`: `--no-sandbox`: no isolation between accounts if a page exploits the browser, not for a hosted multi-customer deployment; a warning at every start. |
| `WATCHDOG_INTERVAL` | `5` | Seconds between probes (a whole number). |
| `WATCHDOG_TIMEOUT` | `5` | Seconds a probe may take. |
| `WATCHDOG_FAILURES` | `3` | Failed probes in a row before a restart. |
| `RENDER_BROWSER_MAX_AGE_DAYS` | `21` | Warn when the pinned browser is older than this. |
| `RENDER_BROWSER_FLAGS` | none | Extra Chromium flags, split on spaces (no quoting, no globbing). |

## Sizing

| Service | Memory limit | CPUs | Seen in testing |
|---|---|---|---|
| browser | 1 GB | 1 | 120 MB idle; 450 MB at the peak of a page flooding the browser |
| gateway | 256 MB | 0.5 | under 10 MB |
| worker | unchanged | unchanged | 64 MiB of its crawl budget set aside; the whole app process stayed at 53 to 65 MB while rendering |

Real pages took 1.0 to 4.4 seconds each (median about 2 seconds). A fresh browser before
each page adds 0.5 to 0.8 seconds. So one browser renders about 1,300 pages an hour at most. A
Pro crawl's sample of 20 pages takes under 2 minutes when nothing else waits.

## Switch-on checklist

Before `CODOSEO_RENDER_CDP_URL` is set anywhere, every item holds.

**The server**

1. Docker 28 or newer (`docker version`, the Server line). The render network's `isolated`
   gateway mode needs it. On an older Docker the network still has no route out, but the host
   keeps an address on it that answers the browser on every port the host listens on.
2. The host kernel is patched (the provider's security updates applied), and unprivileged user
   namespaces are allowed:
   `sysctl kernel.apparmor_restrict_unprivileged_userns kernel.unprivileged_userns_clone`
   shows 0 for the first and 1 (or nothing) for the second.

**The browser**

3. Chromium's sandbox is on and verified on the production host. `RENDER_SANDBOX` is unset or
   `on`, the browser's log shows no "No usable sandbox!", and no `RENDER_SANDBOX=off` warning.
   The next hardening step, when the server can take it, is gVisor (`runtime: runsc` on the
   browser service; see "Chromium's sandbox").
4. The browser's digest is less than two weeks old, with no age `WARNING:` in its log. It is
   bumped at least every two weeks ("Keeping the browser current").

**The network**

5. `docker network inspect <project>_render --format '{{.Internal}} {{json .Options}}'` prints
   `true` and `"com.docker.network.bridge.gateway_mode_ipv4":"isolated"`.
6. The isolation check passes, with the server's public addresses and the app's container
   addresses:
   `docker compose exec browser render-isolation-check --public 203.0.113.10 2001:db8:1234::1
   --services 172.20.0.5 172.20.0.6 172.20.0.7 172.20.0.8 --gateway <render network gateways>`.
   - Get the container addresses with
     `docker inspect -f '{{range .NetworkSettings.Networks}}{{.IPAddress}} {{end}}' <container>`
     for Postgres, web, worker and the gateway. Get the render network's gateways with
     `docker network inspect -f '{{range .IPAM.Config}}{{.Gateway}} {{end}}' <project>_render`
     (with the isolated mode it prints `invalid IP` or nothing: then leave `--gateway` out). The script also tries
     the IPv4 and IPv6 default routes and the subnet's .1.
   - It tries the app's services by name and by address, the gateway's other ports, the
     internet over IPv4 and IPv6, cloud metadata, the network's gateway, and each given address.
     The ports are 22, 80, 443, 2375, 2376, 5432, 6001, 6002, 8000, 8080 and 9090, plus the app's
     own ports for the containers. A refused connection counts as open, since something
     answered.
   - It also checks that the container has exactly one network interface, and that the
     container's capability bounding set is exactly `CAP_SETUID`, `CAP_SETGID` and `CAP_KILL`:
     the line `ok capability bounding set 00000000000000e0`. It reads PID 1's set, so it checks
     the container's own whichever user `docker exec` runs it as.
   - It prints one line per target, then `PASS` only if every target is blocked and the
     gateway's proxy is reachable.
   - On any `OPEN` or `FAIL`: stop and remove the browser and gateway services (below), not
     just the variable, and find out why before trying again.
7. The relay listens on the app's network only, and each alias is on one network only. The
   gateway's log line `render gateway listening` shows the proxy on a render-network address and
   the relay on an app-network address.

**The settings**

8. `CODOSEO_RENDER_DENY` lists the server's public addresses (the gateway refuses to start
   without it in the cloud policy), and `BASE_URL` is set on the gateway.
9. One worker connection per browser: `CODOSEO_RENDER_CDP_SESSIONS=1` on the gateway (the
   default). For more renders at once, add browser and gateway pairs, not sessions.
10. Nothing in the app trusts requests from the gateway's egress address: pages fetched through
    it come from the internet, like any visitor.

**Alerts**

11. Alerts are set on these log lines:
    - the browser's `the browser stopped answering: restarting it` (watchdog restarts);
    - the worker's `render: the browser could not be recycled` (recycle failures);
    - `render: the renderer was unavailable` and `render: backing off` (repeated give-backs);
    - every `WARNING:` line from the browser (an old browser, the sandbox off);
    - the gateway's resolver warning `the gateway's resolver did not answer`.

**Then**

12. Set `CODOSEO_RENDER_TOKEN` on the web app, worker and gateway, and deploy with
    `compose.render.yml`. Check the logs:
    - browser: the version line, then `open to <the gateway's address> only` and `browser
      started`;
    - worker: `rendered sample on` with `relay=render-relay:9223`.
13. Crawl a site on a Pro account. When the crawl ends, the worker logs `rendered sample queued`,
    then `render: fresh browser` and `render: page done` for each page.
14. Open that site's audit page. The "JavaScript rendering" card shows the sample. A sampled page
    in the URL explorer has the "Rendered" tab.

## Switching it off

Set `CODOSEO_RENDER_CDP_URL` to an empty value on the web app and the worker, and redeploy them.

- No new samples are queued, and the card and the tab disappear.
- Samples already queued stay in the database until they expire; nothing renders them.

Then stop or remove the browser and gateway services. If an isolation check failed, remove them:
`docker compose rm -sf browser gateway`, or delete them from the resource on Coolify.

To switch it back on, restore the variable and redeploy. The next crawl of each site queues a
sample.

## Known limits

- **One render at a time per browser.** The queue is fair across accounts, but a busy hour can
  make a sample wait. A sample still waiting after 6 hours expires.
- **Load.** A page can still load the browser enough to slow its own render. The watchdog
  restarts a browser that stops answering entirely.
- **Failures at the gateway's proxy.** The gateway explains each one:

  | Gateway saw | Outcome |
  |---|---|
  | a refused address, or a name that does not exist | the page fails |
  | a dead or silent server | the page fails and counts toward the sample's limit |
  | a name that can't be looked up while the gateway's own resolver answers for a known-good name (a page pointing at servers that answer SERVFAIL or never answer) | the page fails |
  | the gateway's own resolver failing (both known-good names too) | the page goes back for another try (at most 3 times) without counting toward the sample's limit, and the queue pauses 15 seconds |
  | every lookup slot of the gateway taken | as the gateway being busy: the page goes back and the loop backs off |
  | anything the gateway can't explain | the page goes back for another try, at most 3 times, and the loop backs off |
- **Workers and popups.** Popups are blocked, and shared workers can't be created. Service
  workers are policed when the browser runs them, but that is verified on full Chromium (154)
  only: headless-shell 159 never registered the test site's service worker.
  WebSockets and WebRTC have no way out except through the proxy.

## Coolify, for the owner

Plain steps. Items marked *unverified* have not been tried on Coolify yet; check them on the
first deploy.

**Before you start.** The CodoSEO resource on Coolify runs `deploy/compose.cloud.yml`. Rendering
adds two services to that same resource: `browser` and `gateway`.

1. **Check Docker.** In the server's terminal (Coolify, Servers, your server, Terminal), run
   `docker version`. The Server version must be 28 or newer. If it is older, stop here: update
   Docker first.
2. **Add the services.** The resource reads its compose file from the repository, so nothing
   is edited by hand: point the resource at the combined file.
   - On the resource's configuration page, set **Base directory** to `/deploy` and **Docker
     compose location** to `/compose.cloud-render.yml`. That one file is `compose.cloud.yml`
     plus `compose.render.yml`, merged (Coolify takes one compose file, so the two can't be
     layered as with plain Docker Compose). The base directory makes the file's relative
     paths, the browser's build folder and its seccomp profile, resolve next to it.
   - To go back, set them to `/` and `/deploy/compose.cloud.yml` again and redeploy.
   - If the deploy fails on the seccomp profile's path (the platform started the containers
     without the repository beside the compose file), copy
     `deploy/render-browser/chrome-sandbox.json` to the server once, for example to
     `/etc/codoseo/chrome-sandbox.json`, and set `RENDER_SECCOMP_PROFILE` to that path.
   - *Unverified:* that Coolify keeps the `render` network internal and isolated, leaves the
     gateway's two network aliases in place, and applies the seccomp profile, `init: true`,
     `user: "0:0"` and `cap_add`. Steps 6 and 7 check the first two. For the sandbox, the
     browser's log must not show "No usable sandbox!" or a `RENDER_SANDBOX=off` warning. For the
     two users, the browser must start at all: the entrypoint refuses to run without root and
     those capabilities.
3. **Build the browser image.** The `browser` service builds from `deploy/render-browser`.
   *Unverified:* that Coolify builds it from the repository for this resource. If it can't,
   build and push the image once
   (`docker build -t ghcr.io/safrowlabs/codoseo-render-browser:159 deploy/render-browser`, then
   `docker push`) and use that `image:` instead of `build:`.
4. **Set the variables** on the resource:
   - `CODOSEO_RENDER_TOKEN`: a new random value (`openssl rand -hex 32`). Keep it secret.
   - `CODOSEO_RENDER_DENY`: the server's public IPv4 and IPv6 addresses, comma-separated. Take
     them from the hosting provider's panel, or run `curl -4 https://icanhazip.com` and
     `curl -6 https://icanhazip.com` in the server's terminal.
   - Leave `CODOSEO_RENDER_CDP_URL` unset. The compose file fills in `ws://render-relay:9223`.
5. **Deploy** the resource.
6. **Check the network.** In the server's terminal, run `docker network ls`, find the network
   whose name ends in `_render`, and run
   `docker network inspect <that name> --format '{{.Internal}} {{json .Options}}'`. It must
   show `true` and `"com.docker.network.bridge.gateway_mode_ipv4":"isolated"`.
7. **Check it is isolated.** First note the app's container addresses: in the server's
   terminal, for each of the Postgres, web, worker and gateway containers, run
   `docker inspect -f '{{range .NetworkSettings.Networks}}{{.IPAddress}} {{end}}' <container>`.
   Then, in Coolify's terminal for the `browser` container, run `render-isolation-check` with
   the server's public addresses and those container addresses, for example
   `render-isolation-check --public 203.0.113.10 2001:db8:1234::1 --services 172.20.0.5
   172.20.0.6 172.20.0.7 172.20.0.8`. If
   `docker network inspect -f '{{range .IPAM.Config}}{{.Gateway}} {{end}}' <the _render network>`
   prints any address (not `invalid IP`), add `--gateway` and those addresses. The output must include
   `ok capability bounding set 00000000000000e0`, and the last line must be `PASS`.
8. **If step 6 or 7 fails** (any `OPEN`, or `FAIL`): delete the `browser` and `gateway`
   services from the resource and redeploy. Clearing a variable is not enough. Then report what
   it printed.
9. **Check it works.** Crawl a site on a Pro account. When the crawl is done, open the site's
   audit page and look for the "JavaScript rendering" card. It shows progress first, then the
   rendered pages and any findings. In the logs, the worker prints `render: page done` once per
   page.
10. **Keep the browser current.** The browser's log warns when its version is more than 21 days
    old. When it does, update the image (see "Keeping the browser current") and run step 7
    again.
11. **To turn it off:** set `CODOSEO_RENDER_CDP_URL` to an empty value on the resource and
    redeploy. The card disappears and nothing new is queued. You can then remove the `browser`
    and `gateway` services.
