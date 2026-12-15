# Page speed and Core Web Vitals

After each crawl of a monitored site, CodoSEO tests the site's main pages with [Google PageSpeed Insights](https://developers.google.com/speed/docs/insights/v5/about). PageSpeed Insights runs Lighthouse on Google's own servers and adds what the Chrome UX Report knows about real Chrome visits. CodoSEO runs no browser for this: it calls the PageSpeed Insights API (v5, `runPagespeed`) and stores what comes back.

The feature is off unless the install has a PageSpeed Insights API key (`CODOSEO_PSI_KEY`, [below](#switching-it-on)). Without one, nothing of it shows: no section on the audit, no tests, no alert kinds, and the API and MCP say it is off.

## What is tested

| Plan | Pages per crawl | Devices |
|---|---|---|
| Free | The home page | Mobile |
| Lite | 5 main pages | Mobile |
| Pro | 10 main pages | Mobile and desktop |
| Self-hosted | 10 main pages (`CODOSEO_PSI_PAGES` sets 1 to 20) | Mobile and desktop |

Only signed-in users' monitored sites are tested. The no-signup audit never is, and neither is a crawl the site refused (a 401, 403 or challenge).

**Main pages** are picked from the crawl, the same way every time:

1. The home page (the crawl's start address, or the page it redirects to on the same site).
2. Then the other pages, taking turns between the site's top-level sections (`/blog/...`, `/docs/...`, and the root's own pages such as `/pricing`): the most linked page of each section first, sections in the order of their most linked page, then each section's second most linked, and so on. Pages in one section usually share a template, so this covers more templates than taking the most linked pages alone.

Only pages that answered 200 with HTML, are indexable and are on the crawled site are taken. Ties are broken on the URL.

## What each test shows

The **Page speed** section of the site audit sits below Accessibility:

- **Lighthouse**, a lab test by Google: the four category scores (Performance, Accessibility, Best Practices, SEO; 90 and up good, 50 to 89 needs improvement, under 50 poor) and the lab metrics (Largest Contentful Paint, Cumulative Layout Shift, Total Blocking Time, First Contentful Paint, Speed Index). A lab test runs once on an emulated phone (or desktop) and network, so its scores move a little from run to run.
- **Core Web Vitals** of real users over the last 28 days, from the Chrome UX Report: LCP, INP and CLS at the 75th percentile, with Google's rating, for the page and for the whole site, next to the lab values. Google's thresholds: LCP 2.5 s, INP 200 ms, CLS 0.1 for good; 4 s, 500 ms and 0.25 for poor. A lab test has no visitor, so it has no INP.
- When the Chrome UX Report has too few visits to the page and the site, the section says there is no real-user data yet. With data for the site but not the page, the site's is shown and labelled so.
- **Top fixes**: Lighthouse's suggestions across the mobile tests, the ones that most pages need first, each with its largest estimated saving.
- **Every tested page** and device, with its four scores, LCP, CLS and TBT and a pass or fail on the Core Web Vitals. A page's verdict uses its own real-user data when Google has enough, else the lab test. A page that could not be tested says why, in plain words (for example, Lighthouse could not load it, or the day's budget was used).

The **speed score** of a crawl is the mean mobile Performance score of its tested pages. It is drawn in the score trend beside the other scores and never changes the SEO health score, the GEO score or Overall ([scores](scores.md)).

## Quota and reuse

The PageSpeed Insights API allows 25,000 calls a day per key by default. CodoSEO keeps under it:

- A test of the same page and device under **24 hours** old is reused instead of calling the API again, so a manual crawl soon after another spends nothing. The audit marks reused results.
- An install-wide **daily budget** (`CODOSEO_PSI_DAILY_BUDGET`, 20,000 by default) and a **per-account daily cap** (`CODOSEO_PSI_ACCOUNT_DAILY`, 300 by default) count every call, retries included, per UTC day. One account can't use up the shared quota. A test past either limit fails with a plain message and the next crawl tries again.
- A call that takes too long (90 s), or answers 429 or 5xx, is tried twice more with a growing pause. A test never fails or slows a crawl: the crawl is finished before its tests are queued.
- A newer crawl replaces an unfinished run: its untested pages say so. A run not finished within 24 hours is closed.

## Alerts

Two change kinds, routed like any other change through the alert rules (Settings, Alerts) and the weekly digest:

- `speed_vital_failed` (**Core Web Vital failing**, instant by default): a vital of a main page passed and now fails.
- `speed_performance_dropped` (**Performance score dropped**, digest by default): the Performance score fell 10 points or more.

Lab tests vary, so one bad test never alerts: the two newest tests of the page and device must both agree against the test before them (both fail the vital that passed, on the same source; or both score at least 10 points lower). The drop is told once: the next test compares with a test that already failed. A reused result is the same test, not a second opinion.

## In the API and MCP

`GET /api/v1/sites/{site}/pagespeed` and the keyed MCP tool `get_page_speed` return the site's newest run: `crawl_id`, `status`, `speed_score` and per test the `url`, `strategy`, `status`, `fetched_at`, `reused`, `scores`, `lab`, `field_url`, `field_origin`, `vitals`, `opportunities` and `error` ([api.md](api.md), [mcp.md](mcp.md)).

## Switching it on

1. In Google Cloud, enable the **PageSpeed Insights API** for a project and create an API key (APIs & Services, Credentials). Restrict the key to that API.
2. Set `CODOSEO_PSI_KEY` on the web app and the worker (or pass `--psi-key` to `codoseo all`, `codoseo worker` and `codoseo web`). The web app needs it to show the feature, the worker to run the tests.
3. Restart. The worker logs `page speed on`; the next crawl of each monitored site queues its tests.

Optional: `CODOSEO_PSI_DAILY_BUDGET`, `CODOSEO_PSI_ACCOUNT_DAILY`, and on a self-hosted install `CODOSEO_PSI_PAGES` ([configuration](configuration.md#page-speed)). Unsetting the key switches the feature off again; stored results stay in the database but are not shown.
