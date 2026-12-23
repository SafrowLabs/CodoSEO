# CodoSEO

**Know the moment your SEO breaks.**

[![crates.io](https://img.shields.io/crates/v/codoseo)](https://crates.io/crates/codoseo)
[![Downloads](https://img.shields.io/crates/d/codoseo)](https://crates.io/crates/codoseo)
[![License: AGPL-3.0](https://img.shields.io/crates/l/codoseo)](https://www.gnu.org/licenses/agpl-3.0.html)
[![CI](https://github.com/SafrowLabs/CodoSEO/actions/workflows/ci.yml/badge.svg)](https://github.com/SafrowLabs/CodoSEO/actions/workflows/ci.yml)

CodoSEO is a fast, polite, open-source SEO crawler and site auditor written in Rust. It crawls a site, runs **120 SEO checks** across response health, indexability, on-page factors, headings, content, links, URLs, security headers, structured data and rich results, and more (115 on every crawl, 5 more that a site policy turns on) plus **9 AI & GEO checks** and **9 accessibility checks** (138 in all), scores the SEO side 0-100, and compares each crawl with the one before so a regression shows up the day it ships. It comes in four forms:

- **A CLI** for one-off audits and CI gates (`codoseo crawl`, `codoseo diff`).
- **A local MCP server** (`codoseo mcp`) so an AI agent such as Claude Code can audit sites from your machine.
- **A web app** with scheduled crawls, a URL explorer, change tracking and email, Slack, Discord and webhook alerts. Self-host it with Docker, or use the hosted version at [codoseo.com](https://codoseo.com).
- **A REST API and a hosted MCP server** at codoseo.com for your monitored sites: read health and AI access, queue a crawl, and fix, recheck, snooze or accept AI access incidents.

It also watches **AI access**: whether OpenAI, Anthropic, Google, Perplexity and the other AI crawlers can reach your site, and whether your pages' own controls keep them out of AI answers. The hosted service judges this from robots.txt and page directives alone and never sends another bot's user agent; a self-hosted install or the CLI can also run a synthetic fetch check that requests a few pages with the AI bots' documented user agents, to catch a CDN or firewall that turns them away. It also checks that your important pages' content is in their HTML as served, since GPTBot, ClaudeBot and PerplexityBot don't run JavaScript (Vercel and MERJ, 2024), and reports on your `/llms.txt` (informational, never scored). Every finding says how to fix it (a robots.txt snippet, a ticket or a coding-agent prompt to copy), can be rechecked without a crawl: a fix seen by a recheck is verified after the operator's wait (documented where they publish it), and a crawl that no longer sees the problem resolves it directly; incidents can be snoozed or accepted and exported as CSV or JSON. See [docs/ai-access.md](docs/ai-access.md).


<p align="center">
  <a href="https://assets.codoseo.com/media/codoseo-promo.mp4"><img src="https://assets.codoseo.com/media/codoseo-promo-poster.jpg" alt="Watch the 55-second CodoSEO demo: a daily audit catches a broken page, alerts you, and the fix lands" width="820"></a><br>
  <sub><b>55-second demo</b>: a daily audit catches what broke, alerts you, and the fix lands. <a href="https://assets.codoseo.com/media/codoseo-promo.mp4">Play</a> · <a href="https://codoseo.com/#video">on codoseo.com</a></sub>
</p>

<table>
  <tr>
    <td width="50%"><a href="docs/images/site-audit/site-audit-light.png"><img src="docs/images/site-audit/site-audit-light.png" alt="The site audit: Overall, SEO and GEO scores, the ranked fix list and the score trend"></a><br><b>Site audit</b>: Overall, SEO and GEO scores, one ranked fix list, the score trend</td>
    <td width="50%"><a href="docs/images/site-graph/bubble-map.png"><img src="docs/images/site-graph/bubble-map.png" alt="The bubble map: every page as a bubble, joined to the page the crawler found it from"></a><br><b>Bubble map</b>: the whole site at a glance, coloured by indexability</td>
  </tr>
  <tr>
    <td width="50%"><a href="docs/images/site-graph/crawl-tree.png"><img src="docs/images/site-graph/crawl-tree.png" alt="The crawl tree: pages by clicks from the home page"></a><br><b>Crawl tree</b>: how many clicks it takes to reach each page</td>
    <td width="50%"><a href="docs/images/site-graph/folder-tree.png"><img src="docs/images/site-graph/folder-tree.png" alt="The folder tree: the URL folders with page counts and problems"></a><br><b>Folder tree</b>: the site folder by folder, with what to fix in each</td>
  </tr>
  <tr>
    <td width="50%"><a href="docs/images/site-graph/ai-reach.png"><img src="docs/images/site-graph/ai-reach.png" alt="AI reach: robots.txt and CDN to each AI crawler to the answer engines"></a><br><b>AI reach</b> (GEO): which AI answers can read your site, and why not</td>
    <td width="50%"><a href="docs/images/site-graph/llms-txt.png"><img src="docs/images/site-graph/llms-txt.png" alt="The llms.txt tree: title, sections and links, with format checks and a suggested edit"></a><br><b>llms.txt</b> (GEO): your file as a tree, format checks and a suggested edit</td>
  </tr>
</table>

It respects `robots.txt` and the full `Crawl-delay`, stops on a `401`, `403` or bot challenge, waits out `Retry-After`, and ships as one static binary. AGPL-3.0.

CodoSEO is built by SafrowLabs, the team behind RankOrg.

---

## Install

```sh
# Homebrew (macOS, Linux)
brew install safrowlabs/codoseo/codoseo

# npm: downloads the release binary for your platform
npx codoseo --help

# Cargo (needs Rust 1.88 or newer)
cargo install codoseo

# Docker: the image's default command runs the web app; any CLI command works too
docker run --rm ghcr.io/safrowlabs/codoseo crawl https://example.com
```

Prebuilt binaries for Linux (static musl, x86_64 and aarch64), macOS (Intel and Apple Silicon) and Windows are on the [releases page](https://github.com/SafrowLabs/CodoSEO/releases), each with a `.sha256` file. Release assets are named `codoseo-vX.Y.Z-<target>.tar.gz`.

---

## Quick start

```sh
# Audit a site and print a table report
codoseo crawl https://example.com

# Save as JSON for diffing later
codoseo crawl https://example.com --format json -o audit.json

# Inspect one page
codoseo check https://example.com/about

# Compare two audits
codoseo diff baseline.json audit.json
```

**Example report (Markdown output):**

```
# CodoSEO report for https://example.com/

- **Health score:** 84 / 100
- **Checks:** 106 of 115 checks passed
- **Accessibility score:** 87 / 100 (7 of 10 checks passed)
- **Stop reason:** Completed

## Critical (1)

| Check                        | Slug       | Affected | Examples                        |
|------------------------------|------------|----------|---------------------------------|
| Page returns a 4xx error     | http_4xx   | 1 page   | https://example.com/old-page   |

## Warning (2)

| Check                        | Slug              | Affected | Examples                        |
|------------------------------|-------------------|----------|---------------------------------|
| Page links to a broken URL   | links_to_broken   | 1 page   | https://example.com/contact    |
| Page is served over HTTP     | not_https         | 3 pages  | https://example.com/ …         |

## Summary

- **Pages:** 142 (138 indexable)
- **Status:** 2xx 138 · 3xx 3 · 4xx 1 · 5xx 0
- **Click depth:** 0: 1 · 1: 12 · 2: 87 · 3: 42
- **Avg response:** 210 ms
- **Duration:** 28 s
```

---

## Commands

| Command | Description |
|---|---|
| `codoseo crawl <URL>` | Crawl a site, run the 115 standard SEO checks (plus the 5 site policy checks a policy turns on) and the 9 AI & GEO checks, print a report |
| `codoseo check <URL>` | Inspect one page: fields, raw HTML content, redirect chain, page-level issues |
| `codoseo robots <URL>` | Show the site's `robots.txt`, test whether CodoSEObot may fetch a path and what it says to each AI bot |
| `codoseo bots` | List the AI crawlers, fetchers and control tokens CodoSEO knows (`--format json` prints the public registry file) |
| `codoseo bot-key check` | Check a Web Bot Auth signing key before setting `CODOSEO_BOT_SIGNING_KEY`: prints its key id and public JWK, never the private key ([docs/web-bot-auth.md](docs/web-bot-auth.md)) |
| `codoseo probe <URL>` | Synthetic check: fetch one page as each AI search and user-triggered bot with its documented user agent and compare with CodoSEObot (`--bots` for a subset; `crawl --probes` does it for up to 5 pages) |
| `codoseo llms-txt <URL>` | Fetch the site's `/llms.txt` and check it against the llmstxt.org format and Lighthouse's audit (`--format table\|json\|markdown`). Informational, never scored; exits 2 if robots.txt disallows it |
| `codoseo redirects <URL>` | Follow a URL's redirect chain hop by hop |
| `codoseo check-list <FILE>` | List mode: check exactly the addresses a file lists (one per line, or a `.csv` file's first column; `-` reads stdin), follow each one's redirects and say whether it lands on a live, indexable page. Links on the pages are not followed. For checking a migration: list the old addresses |
| `codoseo diff <BEFORE> <AFTER>` | Compare two saved JSON audits; surface new issues and regressions |
| `codoseo policy init\|validate\|export\|import` | The [site policy](docs/policy.md) file, `codoseo.toml`: write a starting file, check one, or move a monitored site's policy to and from the hosted app |
| `codoseo mcp` | Run the local MCP server over stdio, for AI agents (see [MCP for AI agents](#mcp-for-ai-agents)) |
| `codoseo web` | Serve the web app (see [Web app and self-hosting](#web-app-and-self-hosting)) |
| `codoseo worker` | Claim and run crawls from the Postgres queue |
| `codoseo all` | Self-hosting in one process: apply migrations, then run the web app, a worker and the scheduler |
| `codoseo migrate` | Apply pending Postgres migrations |
| `codoseo healthcheck` | Probe `/readyz` and exit 0 if healthy (used by the container health check) |

### Flags

**`crawl`**

| Flag | Default | Description |
|---|---|---|
| `--max-pages N` | 500 | Stop after N pages |
| `--max-time SECS` | 600 | Stop after N seconds |
| `--rps N` | 5 | Requests per second (1–50) |
| `--exclude PATTERNS` | none | Never fetch URLs whose path matches one of these patterns, e.g. `/search,/cart/*` (`*` matches anything, `/` included; repeatable or comma-separated). Skipped URLs don't count against `--max-pages` |
| `--include PATTERNS` | none | Only fetch URLs whose path matches one of these patterns, e.g. `/blog/*`; the start address is always fetched |
| `--max-depth N` | no limit | Follow links at most N clicks from the start page (1 to 100); pages listed in the sitemap are still fetched |
| `--strip-param NAMES` | none | Drop these query parameters from every URL so variants are one page, e.g. `utm_*,sort,color` |
| `--strip-all-params` | off | Drop every query string from URLs |
| `--subdomains` | off | Also crawl the hosts below the start host (`blog.example.com` when starting from `example.com` or `www.example.com`); each host's robots.txt is read first |
| `--basic-auth USER:PASS` | none | HTTP basic auth for a site behind a password (a staging site, say). Sent only to the start host, its `www.` twin and, with `--subdomains`, the hosts below it; never to another site, never across a redirect to another host, never over plain `http` when the start address is `https`. Set `CODOSEO_BASIC_AUTH=USER:PASS` instead to keep it out of your shell history |
| `--header 'Name: value'` | none | A request header for the site, such as a preview bypass token (`x-vercel-protection-bypass: ...`); repeatable, up to 5. Sent where `--basic-auth` is. `Host`, `Authorization`, `User-Agent`, `Proxy-*`, `Sec-*` and other framing headers are refused |
| `--ignore-robots` | off | Fetch the pages robots.txt disallows (a staging site that blocks every robot). robots.txt is still read, and the report still lists every page it would block (`blocked_by_robots`, `robots_blocks_site`) so you know what to change before launch |
| `--user-agent STRING` | CodoSEO-CLI | The user agent sent to the site's own hosts; link checks on other sites keep CodoSEO-CLI |
| `--format table\|json\|md\|csv\|sarif\|github` | table | Output format (`sarif`: SARIF 2.1.0 for code scanning; `github`: GitHub Actions annotations) |
| `-o FILE` | — | Write output to a file |
| `--save FILE` | — | Also write the report to FILE in the format its extension names (`.json`, `.sarif`, `.md`, `.csv`, `.txt`); repeatable |
| `--fail-on GATES` | — | Exit 1 when a gate fails: `critical`, `warning`, `geo`, `geo:critical\|warning\|notice` or an AI access finding kind such as `bots_blocked:search` (comma-separated; see [docs/ci.md](docs/ci.md)) |
| `--baseline AUDIT.json` | — | Count only what is new or worse since this earlier audit |
| `--probes` | off | Also fetch up to 5 important pages as each AI search and user-triggered bot (synthetic) |
| `--policy FILE` | `./codoseo.toml` if present | Apply this [site policy](docs/policy.md) file: its SEO rules, check thresholds and exceptions, and its AI rules for AI access; the audit keeps its hash and report |
| `--no-policy` | — | Ignore `./codoseo.toml` |

**`check`**

| Flag | Default | Description |
|---|---|---|
| `--format table\|json` | table | Output format |
| `--policy FILE`, `--no-policy` | `./codoseo.toml` if present | Validate the policy file and apply its check thresholds to the page |

**`robots`**

| Flag | Default | Description |
|---|---|---|
| `--path PATH` | — | Test whether this path is allowed |
| `--format table\|json` | table | Output format |

**`bots`**

| Flag | Default | Description |
|---|---|---|
| `--format table\|json` | table | `json` is the registry file exactly as published at `/ai-bots.json` |

**`redirects`**

| Flag | Default | Description |
|---|---|---|
| `--format table\|json` | table | Output format |

**`check-list`**

| Flag | Default | Description |
|---|---|---|
| `--base URL` | none | The site that paths such as `/old-page` belong to; without it, lines that are only a path are skipped (and listed on stderr) |
| `--csv` | off | Read the file as CSV (first column) whatever its name; a `.csv` file always is |
| `--max-urls N` | 10000 | Most addresses to check (up to 50,000); later lines are skipped |
| `--max-time SECS` | 600 | Stop after N seconds; addresses not reached are reported as not checked |
| `--rps N` | 5 | Requests per second (1 to 50) |
| `--ignore-robots` | off | Fetch addresses robots.txt disallows (otherwise they are reported as blocked) |
| `--format table\|json\|csv` | table | Output format |
| `-o FILE` | stdout | Write output to a file |

Lines that can't be checked (not a web address, a duplicate, over the limit) are listed on stderr with the reason. Each address gets a verdict: OK, redirects to a live page, redirect chain of N hops, redirects to an error, broken, loop, too many redirects, blocked by robots.txt, could not be fetched, or not checked.

```sh
codoseo check-list old-urls.txt --base https://example.com --format csv -o migration.csv
```

**`diff`**

| Flag | Default | Description |
|---|---|---|
| `--format table\|json\|md` | table | Output format |
| `--fail-on critical\|warning` | — | Exit 1 if threshold is reached |

Run `codoseo <command> --help` for the full flag list.

---

## The 120 SEO checks

Every crawl runs the 115 standard checks below; the 5 [site policy checks](#site-policy) run when the site policy declares their rule. Every crawled page is evaluated against these checks. Severity: **C** = Critical · **W** = Warning · **N** = Notice.

### Response

| Check | Severity | Slug |
|---|---|---|
| Page returns a 4xx error | C | `http_4xx` |
| Page returns a 5xx error | C | `http_5xx` |
| Page could not be fetched | C | `fetch_failed` |
| Redirect loop or too many redirects | C | `redirect_loop` |
| Redirect chain has 2 or more hops | W | `redirect_chain` |
| URL redirects to another URL | N | `redirected` |

### Indexability

| Check | Severity | Slug |
|---|---|---|
| robots.txt blocks the whole site | C | `robots_blocks_site` |
| Page is blocked by robots.txt | W | `blocked_by_robots` |
| Canonical URL does not return 200 | W | `canonical_to_non200` |
| Page is set to noindex | N | `noindex` |
| Page points to a different canonical URL | N | `canonicalised` |
| Canonical URL is missing | N | `canonical_missing` |
| Page has more than one canonical tag | N | `canonical_multiple` |
| Page has canonical tags that point to different URLs | N | `canonical_conflicting` |
| Canonical URL is relative | N | `canonical_relative` |
| Canonical URL has a # fragment | N | `canonical_fragment` |
| Canonical tag is outside the page head | N | `canonical_outside_head` |
| HTTP header and HTML name different canonicals | N | `canonical_header_mismatch` |
| Canonical points to a page with its own canonical elsewhere | N | `canonical_chain` |
| Page has more than one rel next or rel prev | N | `pagination_multiple` |
| Rel next or prev points to a broken or noindex page | N | `pagination_to_broken` |
| Paginated page is canonicalised to the first page | N | `pagination_canonical_to_first` |
| Page is set to nofollow | N | `nofollow_page` |
| Page is set to noarchive | N | `noarchive` |
| Page is set to nosnippet | N | `nosnippet` |
| Page is set to max-snippet:0 | N | `max_snippet_zero` |
| Page's unavailable_after date has passed | N | `unavailable_after_past` |
| Page reloads itself with a meta refresh | N | `meta_refresh` |
| Page redirects with a meta refresh | N | `meta_refresh_redirect` |
| Robots meta tag is outside the page head | N | `robots_meta_outside_head` |
| Robots meta tag and X-Robots-Tag header disagree | N | `robots_conflict` |

### On-Page

| Check | Severity | Slug |
|---|---|---|
| Title is missing | W | `title_missing` |
| Page has more than one title | W | `title_multiple` |
| Title is used on other pages | W | `title_duplicate` |
| Meta description is missing | W | `description_missing` |
| Meta description is used on other pages | W | `description_duplicate` |
| H1 heading is missing | W | `h1_missing` |
| Title is over 60 characters | N | `title_too_long` |
| Title is under 30 characters | N | `title_too_short` |
| Meta description is over 160 characters | N | `description_too_long` |
| Meta description is under 70 characters | N | `description_too_short` |
| Page has more than one H1 | N | `h1_multiple` |
| H1 is used on other pages | N | `h1_duplicate` |
| Title is over 561 pixels wide | N | `title_too_wide` |
| Meta description is over 985 pixels wide | N | `description_too_wide` |
| Title is the same as the H1 | N | `title_same_as_h1` |
| Page has more than one meta description | N | `description_multiple` |
| Title is outside the page head | N | `title_outside_head` |
| Meta description is outside the page head | N | `description_outside_head` |
| H1 is over 70 characters | N | `h1_too_long` |
| H2 heading is missing | N | `h2_missing` |
| Page has the same H2 headings as another page | N | `h2_duplicate` |
| H2 is over 70 characters | N | `h2_too_long` |
| Headings skip a level or come before the H1 | N | `headings_out_of_order` |

### Content

| Check | Severity | Slug |
|---|---|---|
| Page content duplicates another page | W | `content_duplicate` |
| Page content is nearly the same as another page | N | `near_duplicate` |
| Page has under 200 words | N | `thin_content` |
| Page has a broken image | W | `broken_images` |
| Images are missing alt text | N | `images_missing_alt` |

### Links

| Check | Severity | Slug |
|---|---|---|
| Page links to a broken URL | W | `links_to_broken` |
| Page has no internal links pointing to it | W | `orphan` |
| Page links to a redirecting URL | N | `links_to_redirect` |
| Page has no internal links out | N | `no_internal_outlinks` |
| Page has nofollow internal links | N | `nofollow_internal_links` |
| Page links to a broken page on another site | N | `links_to_broken_external` |
| Page is more than 3 clicks from the homepage | N | `deep_page` |

### Technical

| Check | Severity | Slug |
|---|---|---|
| HTTPS page loads HTTP resources | W | `mixed_content` |
| Page is served over HTTP | W | `not_https` |
| Page loads a broken script or stylesheet | W | `broken_resources` |
| An address of the home page doesn't lead to the site | W | `home_variant_broken` |
| Response took over 1 second | N | `slow_response` |
| URL has uppercase letters | N | `url_uppercase` |
| URL has underscores | N | `url_underscores` |
| URL has spaces | N | `url_spaces` |
| URL has non-ASCII characters | N | `url_non_ascii` |
| URL has repeated slashes | N | `url_repeated_slashes` |
| URL repeats part of its path | N | `url_repeated_path` |
| URL is over 115 characters | N | `url_too_long` |
| Indexable URL has query parameters | N | `url_parameters` |
| Internal search results page can be indexed | N | `url_internal_search` |
| Internal URL has tracking parameters | N | `url_tracking_parameters` |
| HTTPS page has no Strict-Transport-Security header | N | `hsts_missing` |
| Page has no Content-Security-Policy | N | `csp_missing` |
| Page has no X-Content-Type-Options: nosniff header | N | `content_type_options_missing` |
| Page has no X-Frame-Options header | N | `frame_options_missing` |
| Page has no Referrer-Policy | N | `referrer_policy_missing` |
| Form sends what is typed into it over plain HTTP | N | `insecure_form` |
| Link opens another site in a new tab without noopener | N | `unsafe_cross_origin_links` |
| Page uses protocol-relative addresses (//) | N | `protocol_relative_urls` |

### Sitemap

| Check | Severity | Slug |
|---|---|---|
| Page is in the sitemap but not 200 | W | `sitemap_non200` |
| Page is in the sitemap but noindex | W | `sitemap_noindex` |
| Indexable page is not in the sitemap | N | `not_in_sitemap` |
| Page is in the sitemap but canonicalised | N | `sitemap_canonicalised` |
| Site has no sitemap | N | `sitemap_missing` |

### Social & Schema

| Check | Severity | Slug |
|---|---|---|
| JSON-LD does not parse | W | `jsonld_invalid` |
| Open Graph title or image is missing | N | `og_missing` |
| Hreflang has an invalid language or region code | W | `hreflang_invalid_code` |
| Hreflang points to a page that is broken, redirected or not indexable | W | `hreflang_to_broken` |
| Hreflang target doesn't link back | W | `hreflang_no_return` |
| Hreflang has no entry for the page itself | N | `hreflang_missing_self` |
| Structured data uses a type Schema.org doesn't have | N | `schema_type_unknown` |
| Structured data uses a property its type doesn't have | N | `schema_property_unknown` |
| Rich result markup is missing a required property | N | `rich_result_missing_required` |
| Rich result markup is missing a recommended property | N | `rich_result_missing_recommended` |
| Structured data can't be read as written | N | `structured_data_unreadable` |
| Hreflang has no x-default entry | N | `hreflang_x_default_missing` |
| Hreflang lists one language for two URLs | N | `hreflang_duplicate` |
| Hreflang language differs from the page's html lang | N | `hreflang_lang_mismatch` |
| Hreflang target uses a different language for itself | N | `hreflang_return_code_mismatch` |
| Open Graph url, type or description is missing | N | `og_incomplete` |
| Open Graph URL differs from the canonical | N | `og_url_mismatch` |
| Page repeats an Open Graph tag | N | `og_duplicate` |
| X (Twitter) card tag is missing | N | `twitter_card_missing` |
| X (Twitter) card type is not valid | N | `twitter_card_invalid` |
| Open Graph image is relative or not HTTPS | N | `og_image_insecure` |

### URLs, security headers, titles and headings

These are all Notices, the lowest severity, and use the length and width limits common across SEO tools.

- **URLs** look at the address of each HTML page that answered 200. Upper case, underscores, spaces, non-ASCII letters, `//` and a repeated run of folders (`/page/page/`, `/a/b/a/b/`; a date like `/2024/12/12/` is not one) are read from the path only, never the query or the host. `url_too_long` counts the whole address. `url_parameters` and `url_internal_search` only flag pages search engines can index: a filtered page canonicalised to the clean one, or a search page set to noindex, is handled as it should be, and pagination alone (`?page=2`) is fine. Internal search means `?s=`, `?q=`, `?query=`, `?search=`, `?keyword(s)=` or a `/search/` path with a term after it. `url_tracking_parameters` means `utm_*`, `gclid`, `fbclid`, `msclkid` and similar on an address your own links or sitemap lead to (not the address a crawl started from).
- **Security headers** are read from each HTML page's response: `Strict-Transport-Security` with a `max-age` above 0 (HTTPS pages only), `Content-Security-Policy` (or its `<meta http-equiv>`), `X-Content-Type-Options: nosniff`, `X-Frame-Options` (a `frame-ancestors` rule in the CSP header counts instead) and `Referrer-Policy` (or `<meta name="referrer">`). `insecure_form` is a form on an HTTP page or one whose action is an `http://` address; `unsafe_cross_origin_links` is a `target="_blank"` link to another origin without `rel="noopener"` or `noreferrer`; `protocol_relative_urls` is a link, image, script, stylesheet or embed address starting with `//` (`dns-prefetch` and `preconnect` hints are left out). Only presence is kept, as a few bits per page; no header is stored.
- **Titles and descriptions**: widths are measured like the URL explorer's SERP preview (Arial 20 px titles, 14 px descriptions). `title_outside_head` and `description_outside_head` mean the tag comes after the body has started (after a visible element or text), where a browser no longer puts it in the head.
- **Headings**: `h2_missing` only asks indexable pages. `h2_duplicate` compares a page's whole list of H2s, so a template's standard section (the same first H2 on every post) is not a duplicate. `headings_out_of_order` is a skipped level (H1 then H3) or a heading before the H1; a page with no H1 at all is left to `h1_missing`.

A crawl stored before these checks existed shows none of them, and the weekly digest and the audit's "new" marks treat them as new checks, not new issues, the first week they run.

### Structured data and rich results

The five structured data checks read every HTML page's JSON-LD, Microdata and RDFa (see [docs/structured-data.md](docs/structured-data.md)). Types and properties are checked against the Schema.org vocabulary (version 30.1, built in, nothing fetched while crawling), the way Google's parser reads them (letter case doesn't matter). Items for a Google rich result (article, breadcrumb, product snippet, merchant listing, review snippet, organization, local business, event, recipe, video, job posting, software app, course, discussion forum, Q&A, profile page, employer rating) are checked against the properties Google's documentation requires and recommends; the rich result checks only judge indexable pages. Features Google has retired (FAQ, How-to, sitelinks search box and others) are not checked. The URL explorer's **Structured data** tab lists each item on a page with what is wrong in plain words, a **Rich results** filter finds the pages with each feature, and the site audit counts the pages that are eligible. All five are Notices. `jsonld_invalid` is unchanged: it still means a JSON-LD block doesn't parse.

### Canonicals, hreflang, pagination, social tags and robots directives

These 29 checks are all Notices. They read the raw HTML and the response headers in the same pass as everything else; nothing extra is fetched (no image is downloaded) and nothing new is stored but a few bits per page.

- **Canonicals**: `canonical_multiple` is two or more `<link rel="canonical">` naming the same URL, `canonical_conflicting` two or more naming different ones (the first still counts as the page's canonical). `canonical_relative` is an address without a scheme and host (`/page`); a `//host/page` address is left to `protocol_relative_urls`. `canonical_outside_head` means the tag comes after the body has started. A canonical in the HTTP `Link` header (`Link: <https://example.com/a>; rel="canonical"`) is read too: it is the page's canonical when the HTML has none, and `canonical_header_mismatch` flags a header and HTML that disagree. `canonical_chain` is a canonical to a page of the crawl whose own canonical points elsewhere. A canonical to a redirect is `canonical_to_non_200`.
- **Hreflang**: `hreflang_x_default_missing` asks every page with hreflang for an `x-default` entry. `hreflang_duplicate` is one code (any letter case) for two different URLs. `hreflang_lang_mismatch` compares the page's own entries with `<html lang>` by language only (`en-GB` and `en` agree). `hreflang_return_code_mismatch` is a page that names another under a code that page doesn't use for itself. Hreflang alternates in the HTTP `Link` header are used when the HTML lists none. A target that is noindex or canonicalised is `hreflang_to_broken`.
- **Pagination** reads `<link rel="next">` and `<link rel="prev">` (having them is fine and flags nothing). `pagination_to_broken` only judges targets the crawl fetched. `pagination_canonical_to_first` is a page with a rel prev whose canonical is the first page of the series (a page with a rel next and no rel prev); a view-all canonical is not flagged.
- **Social** checks judge indexable pages. `og_incomplete` asks a page that has an Open Graph title and image for `og:url`, `og:type` and `og:description`. `og_duplicate` is `og:title`, `og:description`, `og:url` or `og:type` twice (`og:image` may repeat). `twitter_card_invalid` accepts `summary`, `summary_large_image`, `app` and `player`. `og_image_insecure` is a relative `og:image`, or an `http://` one on an HTTPS page.
- **Directives** are read from the meta robots tag, the `X-Robots-Tag` header and the `googlebot` meta tag, as `noindex` is. `nofollow_page` is `nofollow` or `none` for the whole page; `none` is not a separate check, since it already shows as `noindex` and `nofollow_page`. `noarchive`, `nosnippet`, `max_snippet_zero` and `unavailable_after_past` only judge pages that are not noindex; the date counts as passed when it is over a day before the crawl. `meta_refresh` is a refresh that reloads the page, `meta_refresh_redirect` one that sends to another URL. `robots_conflict` is a meta tag and header that say opposite things (`index` and `noindex`, `follow` and `nofollow`).

### Links to other sites, images, scripts and stylesheets

`links_to_broken_external`, `broken_images` and `broken_resources` come from a pass after the page crawl: each distinct link to another site, image, script and stylesheet gets one request (free plan 300, paid plans 2,000 to 5,000, CLI 2,000 per crawl). Only an answer that plainly means gone is reported: 404 or 410 anywhere, any other 4xx or 5xx on your own host except 401, 403 and 429, or a host that does not exist. A 403, 429 or timeout from another site is not reported, since many sites turn crawlers away while serving visitors. These requests do not count toward the page limit. The page view lists each dead address, and `--format json` carries them as `broken_targets`.

### Home page addresses

`home_variant_broken` looks at the other three addresses of the home page (`http` and `https`, with and without `www.`), one request each per crawl. An address that answers should end, after its redirects, on the address the site uses. One that answers with an error, or serves its own copy without redirecting, fails the check. An address that does not answer at all (no DNS record for `www.`, say) is not reported.

### Near-duplicate pages

`near_duplicate` finds pages that say nearly the same thing with a few words changed, such as town or product pages copied from one another. While a page streams in, its main text (menus, the page header and footer and side panels left out) is read as runs of three words, and each run is hashed into a 64-bit fingerprint (SimHash); the text itself is never stored. Two pages count as near duplicates when their fingerprints differ in 6 bits or fewer, which is where pages sharing about nine in ten of their three-word runs land. Only live, indexable HTML pages with at least 100 words of main text take part. A pair is left out when the two are exact copies (that is `content_duplicate`), when one names the other as its canonical or both name the same one, and when one lists the other as an hreflang alternate. It is a Notice. A crawl stored before this check existed has no fingerprints, so it shows none.

### Site policy

The [site policy](docs/policy.md) can also change the standard checks: its **check thresholds** set the limits (title and description length, the word count of a thin page, the slow page time, redirect hops, whether missing alt text is checked), and its **exceptions** take a check off the health score for pages matching a pattern (the issue stays listed, marked as excepted).

Five more checks run only when the site policy declares the rule behind them; they then count toward the health score and the checks total like the others.

| Check | Severity | Slug |
|---|---|---|
| Must-work page doesn't answer 200 or isn't indexable | C | `must_work_failed` |
| Page doesn't use the policy's preferred address | W | `policy_address` |
| Page is indexed differently from the policy | W | `policy_index_mismatch` |
| Kept out by robots.txt only, so search engines can still index it | N | `policy_keep_out_partial` |
| URL with an ignored parameter doesn't canonicalise to the clean URL | N | `policy_param_canonical` |

## The 9 AI & GEO checks

Next to the SEO checks, every crawl runs 9 AI & GEO checks, one per kind of [AI access](docs/ai-access.md) finding: 120 + 9 = 129 checks in all (124 on a crawl whose site policy turns on no policy check). They are judged against your intent (which bots you want in or out) and are **not part of the health score**, which stays SEO-only. In CI, `--fail-on geo` (or a single kind) can still fail a build on them ([docs/ci.md](docs/ci.md)).

| Check | Slug |
|---|---|
| robots.txt answers 5xx or 429, so bots stay out | `robots_unavailable` |
| AI search or answer bots you want are blocked by robots.txt | `bots_blocked` |
| Bots you want kept out can still crawl | `bots_not_blocked` |
| Page markup keeps pages out of an engine's AI answers | `answers_restricted` |
| A synthetic fetch with a bot's user agent is blocked, challenged or diverted | `fetch_blocked` |
| Important pages are an empty app shell in the HTML as served | `content_missing` |
| An adopted llms.txt stopped serving | `llms_txt_unavailable` |
| robots.txt declares no Content Signals (`Content-Signal: search=yes, ai-input=yes, ai-train=no`), advisory | `content_signals_missing` |
| The home page has no Markdown version for AI agents (`Accept: text/markdown`), advisory | `markdown_unavailable` |

The two advisory checks are Notices that never alert and that `--fail-on geo` leaves out; they count in the [GEO score](docs/scores.md) as Recommended checks.

## The 9 accessibility checks

Every crawl also runs 9 automated accessibility checks on each page's HTML as served, before any script runs. They find some common problems, and each names the [WCAG 2.2](https://www.w3.org/TR/WCAG22/) level AA success criterion it relates to. They can't tell you a site is accessible: colour contrast, keyboard use, focus order in practice and much more need a browser or a person, so a manual review is still needed.

They are **not part of the health score**. With the SEO check `images_missing_alt` they make up a separate **accessibility score** ([docs/scores.md](docs/scores.md#accessibility)), shown in its own section of the site audit and the CLI reports. All are Notices.

| Check | WCAG 2.2 | Slug |
|---|---|---|
| Page language is not set (`<html>` has no `lang`) | 3.1.1 Language of Page | `a11y_lang_missing` |
| Viewport stops visitors from zooming (`user-scalable=no`, or `maximum-scale` under 2) | 1.4.4 Resize Text | `a11y_zoom_disabled` |
| Form field has no label (no `<label>`, `aria-label`, `aria-labelledby` or `title`; a placeholder doesn't count) | 1.3.1, 4.1.2 | `a11y_field_unlabelled` |
| Link has no text a screen reader can read (no text, `aria-label`, `title` or image alt text) | 2.4.4, 4.1.2 | `a11y_link_unnamed` |
| Button has no text a screen reader can read | 4.1.2 Name, Role, Value | `a11y_button_unnamed` |
| Iframe has no title | 4.1.2 Name, Role, Value | `a11y_iframe_untitled` |
| Label or ARIA reference points at a repeated id (`<label for>`, `aria-labelledby`, `aria-describedby`) | 1.3.1 Info and Relationships | `a11y_duplicate_id_ref` |
| Element has a tabindex above 0 | 2.4.3 Focus Order | `a11y_tabindex_positive` |
| ARIA role is not a valid role (not in WAI-ARIA 1.2, DPUB-ARIA or Graphics ARIA) | 4.1.2 Name, Role, Value | `a11y_role_invalid` |

Elements a visitor can't reach are left out: inside `<template>`, `<script>` and `<noscript>`, and inside elements with `hidden`, `aria-hidden="true"` or an inline `display:none` or `visibility:hidden`. Iframes sized 0 or 1 pixel are left out too. A stylesheet can hide more, which only a browser knows, so a check may miss a problem; they are written so that they rarely report one that isn't there. Each page keeps a few of the elements it found (as short markup such as `<a href="/cart">`), which the audit and its downloads show. Data tables without header cells are not checked yet: telling a data table from a layout table needs more than the raw HTML.

---

## CI integration

### Fail on critical issues

```sh
codoseo crawl https://example.com --format json -o audit.json --fail-on critical
```

Exit codes: `0` success · `1` fail-on threshold reached · `2` usage error or crawl could not start (unreachable, blocked, or `robots.txt` disallows the whole site).

### Fail on SEO and GEO regressions only

```sh
codoseo crawl https://example.com --fail-on critical,geo --baseline before.json \
  --save codoseo.sarif --save after.json
```

`geo` fails on the regressions that take a site out of AI answers: robots.txt answering 5xx, an AI search bot newly blocked, `nosnippet`/`noarchive` added, raw HTML content missing. With `--baseline` only what is new since that audit fails the build. Every gate, the SARIF layout and the GitHub Action are in [docs/ci.md](docs/ci.md).

### Catch regressions between deploys

```sh
# Save a baseline before your deploy
codoseo crawl https://example.com --format json -o before.json

# After deploy, audit again and diff
codoseo crawl https://example.com --format json -o after.json
codoseo diff before.json after.json --fail-on critical
```

`diff` reports new and resolved issues, score changes, and URL-level changes (added, removed, status change, title change, redirect chain changes, robots rule changes). If either crawl stopped early, `diff` notes that and skips new/removed URL comparisons.

### GitHub Action

```yaml
- uses: SafrowLabs/CodoSEO@<release commit SHA> # vX.Y.Z
  with:
    url: https://example.com/
    fail-on: critical,geo
    baseline: codoseo-baseline.json
- uses: github/codeql-action/upload-sarif@24c54180a607b1449ed407dd24f251e4e9147c8d # v4.38.3
  if: always()
  with:
    sarif_file: codoseo.sarif
```

The action installs the release binary (checksum verified), annotates the run and writes SARIF and the audit for the next baseline. A full workflow, with the baseline kept from `main`, is in [examples/github-action/codoseo.yml](examples/github-action/codoseo.yml); inputs and outputs are in [docs/ci.md](docs/ci.md#github-action).

---

## Audit file format

`crawl --format json` writes an **audit file**: the full report (health score, per-check counts, failing examples) plus a snapshot of every crawled page. `diff` reads two audit files and computes the delta.

- `format_version`: `1` — `diff` rejects any other version
- Audits written by a later `0.0.x` release that adds new checks still load; counts for unknown checks are skipped
- `ai_access` (optional): `{ report, findings }` for [AI access](docs/ai-access.md), judged under the default intent, or under the AI rules of the [site policy](docs/policy.md) file the run read. Audits without it still load and diff
- `policy` (optional): `{ file, hash, policy, report }` when a policy file was read. Adding it left `format_version` at `1`
- `excluded` (optional, in the report): `{ pages, counts }`, the pages and check counts the site policy's exceptions and kept-out pages take out of the health score. Absent when nothing is excluded
- `accessibility` (CLI JSON output only, not read back): the accessibility score with its per-check breakdown, drawn from the report's counts
- `issues` on each snapshot page: the checks it fails, one bit per check ID. A number while every set bit is below 64 (as every audit so far); an array of up to four 64-bit words, lowest first, once a check with ID 64 or more fails. Both forms load
- `url_hash` and similar fields are unsigned 64-bit integers — treat them as opaque IDs; JavaScript and `jq` can lose precision on them

### Health score

The score is 0–100 and reads only the SEO checks: the 115 standard ones and the site policy checks the policy turns on (never the accessibility checks, which have a [score of their own](docs/scores.md#accessibility)). Each check carries a weight proportional to its severity (critical > warning > notice) and the fraction of affected pages. A site where every page fails every check scores 0; a site with no failures scores 100. The site audit's **Fix these, in order** list puts failing SEO checks and AI access issues in one list, ranked by severity on the open [SVSS](docs/svss.md) scale: a 0-10 score per issue, like CVSS for security bugs, shown as `9.8 Critical` (every check's score is in [docs/svss-scores.md](docs/svss-scores.md)). Issues with the same score are ordered by the health score points fixing each one alone would give back (`codoseo_checks::points_regained`).

---

## Crawler behaviour

The hosted service crawls as CodoSEObot: `Mozilla/5.0 (compatible; CodoSEObot/1.0; +https://codoseo.com/bot)`, or its phone variant when a site's owner picks it (before December 2026 it sent `CodoSEObot/0.1 (+https://codoseo.com/bot)`; robots.txt groups and rules that match on `CodoSEObot` cover every one). The CLI and the local MCP server send `CodoSEO-CLI/1.0`, a self-hosted server `CodoSEO-SelfHosted/1.0` and the rendered sample's headless browser `CodoSEO-Render/1.0`: never CodoSEObot, never signed. Every one of them reads the `CodoSEObot` group of robots.txt. It:

- Fetches and obeys `robots.txt` before starting the crawl, and before a link check on another site (only the CLI's `--ignore-robots`, for a site you own, skips it; the hosted service never does)
- Keeps to the whole `Crawl-delay`; a site asking for more than 60 seconds is not crawled rather than crawled faster
- Stops at the first `401`, `403` or bot challenge, and sends that host nothing more in that run, under any user agent
- Waits out the whole `Retry-After` on `429` and `503` (stopping when it asks for more than 60 seconds), and slows down
- Refuses to crawl private/internal IP ranges (SSRF protection)
- Caps HTML bodies at 5 MB and does not download non-HTML resources
- Writes crawl progress to stderr, only when stderr is a terminal

The hosted service also signs every CodoSEObot request with [Web Bot Auth](docs/web-bot-auth.md) so sites can verify them; the CLI and self-hosted servers send their own names and never sign as CodoSEObot. Cloudflare lists the hosted CodoSEObot as a [verified bot](https://radar.cloudflare.com/bots/directory/codoseobot), so sites behind Cloudflare can recognise it.

---

## MCP for AI agents

### Local server

`codoseo mcp` runs an [MCP](https://modelcontextprotocol.io) server over stdio, so an agent can crawl and audit sites from your machine. No account and no cloud calls; unlike the hosted version, private and internal addresses are allowed.

```sh
# Claude Code
claude mcp add codoseo -- codoseo mcp

# Without installing the binary
claude mcp add codoseo -- npx -y codoseo mcp
```

Any other client that takes a stdio command (Cursor, Claude Desktop, ...) needs the same two pieces, for example in `mcp.json`:

```json
{ "mcpServers": { "codoseo": { "command": "codoseo", "args": ["mcp"] } } }
```

Tools: `audit_site`, `get_audit`, `get_issue_urls`, `get_page`, `check_page`, `check_robots`, `check_ai_access`, `check_llms_txt`, `check_redirects`, `compare_audits`, `get_policy` (reads a [site policy](docs/policy.md) file), `probe_ai_fetch` (a synthetic check: fetches one page as each AI search and user-triggered bot and compares with CodoSEObot, with a remedy for each finding). Audits are cached as JSON under your user cache directory (`~/.cache/codoseo/audits/` on Linux, `~/Library/Caches/codoseo/audits/` on macOS).

### Hosted server (codoseo.com)

Add the connector `https://codoseo.com/mcp` in claude.ai (Settings, Connectors), or in Claude Code:

```sh
claude mcp add --transport http codoseo https://codoseo.com/mcp
```

With no key it gives agents free audits of public sites (`quick_audit`, `get_audit`, `get_issue_urls`, `start_monitoring`). With an API key from **Settings, API keys** it gives them your monitored sites, with 17 tools: health, issues, pages, changes, AI access and its incidents, crawls, and the site policy (`get_policy`, `preview_policy`, `compare_policy`, `set_policy`):

```sh
claude mcp add --transport http codoseo https://codoseo.com/mcp --header "Authorization: Bearer cdo_..."
```

Details, JSON config and the tool list are in [docs/mcp.md](docs/mcp.md); the same data is available over REST ([docs/api.md](docs/api.md)).

### Plugin, skill and registry

This repository is also a Claude Code plugin marketplace: `/plugin marketplace add SafrowLabs/CodoSEO`, then `/plugin install codoseo@codoseo` gives Claude Code the local MCP server and the [`codoseo-audit`](skills/codoseo-audit/SKILL.md) Agent Skill (run an audit, read the findings, copy the fixes). [`server.json`](server.json) is the MCP Registry entry. Configs for Codex, Cursor and other clients are in [docs/agents.md](docs/agents.md).

---

## Web app and self-hosting

The web app lets you add sites, run crawls, and work through them in a URL explorer (filters for status, indexability, content type and every check; a SERP preview; inlinks; reconstructed headers), a site audit (Overall, SEO and GEO scores, one ranked fix list across SEO and AI with a fix prompt for each issue, the score trend, which AI products can reach your pages, then response codes, response time, crawl depth and issues by area), and a changes view that compares each crawl with the one before. It can crawl on a schedule and alert you by email, Slack, Discord or webhook. After a migration or a redesign, **Check a list of URLs** (on the Crawls page) takes the old addresses, pasted or as a `.txt` or `.csv` file, and shows where each one ends up: the redirect chain with each hop's status, whether it lands on a live, indexable page, and the page's issues, with a CSV download. A list check is not a crawl: it fetches exactly the listed addresses (no query parameter stripped) on the site's own hosts, at the site's crawl speed and under its robots.txt and access settings (its pages to skip and keep to don't apply), and never changes the audit, scores, changes or alerts. It counts as a manual crawl against the plan's allowance, and each site keeps its last 10. It runs on Postgres and needs nothing else: no Redis, and its pages load nothing from outside (fonts and scripts are bundled).

![The site audit: the Overall, SEO and GEO score cards, the ranked fix list, the score trend and the AI bots table](docs/images/site-audit/site-audit-light.png)

More: [dark theme](docs/images/site-audit/site-audit-dark.png), [on a phone](docs/images/site-audit/site-audit-mobile.png), [after the first crawl](docs/images/site-audit/site-audit-first-light.png). Or open the [live demo](https://codoseo.com/demo): the site audit of a sample site with the fix for each AI access issue, read-only and without sign-up (cloud only; its data is a fixture compiled into the app, so it never crawls).

The **site graph** draws the latest crawl nine ways. For SEO: a crawl tree (clicks from the home page), a folder tree, a bubble map, the sitemap against the crawl, click depth, broken links and redirect chains, and what changed since the last crawl. For GEO: your `/llms.txt` as a tree with format checks and a suggested edit, and AI reach, from robots.txt and your CDN to each AI crawler to the answer engines it feeds.

![The site graph's depth view: pages per click depth, depth by folder and deep pages worth a link from a hub](docs/images/site-graph/depth.png)

More: [crawl tree](docs/images/site-graph/crawl-tree.png), [folder tree](docs/images/site-graph/folder-tree.png), [bubble map](docs/images/site-graph/bubble-map.png) ([dark](docs/images/site-graph/bubble-map-dark.png)), [llms.txt](docs/images/site-graph/llms-txt.png), [AI reach](docs/images/site-graph/ai-reach.png).

Self-host with Docker Compose in three commands:

```sh
curl -fsSL https://raw.githubusercontent.com/SafrowLabs/CodoSEO/main/deploy/compose.selfhost.yml -o compose.yml
printf 'SECRET_KEY=%s\nPOSTGRES_PASSWORD=%s\n' "$(openssl rand -hex 32)" "$(openssl rand -hex 24)" > .env
docker compose up -d
```

Then open <http://localhost:8080>. The first account to sign in becomes the owner. Sign-in uses magic links; without an email server (`SMTP_URL`) the link is printed in the container log (`docker compose logs codoseo`).

Once a day a self-hosted install sends anonymous usage data: its version, platform and rough counts, never a domain, URL or email. Turn it off under **Account** or with `CODOSEO_TELEMETRY=off`; [docs/telemetry.md](docs/telemetry.md) shows everything that is sent. The command-line tool sends none.

### Hosted plans

Self-hosting has no plan caps (the limits are settings you can raise). The hosted version at [codoseo.com](https://codoseo.com) has three plans:

| | Free | Lite | Pro |
|---|---|---|---|
| Price | $0 | $9 a month | $19 a month |
| Monitored sites | 1 | 5 | 10 |
| Pages per crawl | 500 | 5,000 | 10,000 |
| Crawl time limit | 10 minutes | 1 hour | 2 hours |
| Scheduled crawls | weekly | daily | daily |
| Manual crawls | 1 a week | 5 a day | unlimited, 1 running per site |
| Alerts | email | email, Slack, Discord, webhook | email, Slack, Discord, webhook |
| History | 30 days | 1 year | 1 year |
| API and MCP calls a day | 100 | 1,000 | 5,000 |
| AI incident rechecks a day | 3 | 20 | 60 |
| Backlinks watched per site | none | 100 | 500 |

Need more than Pro? Write to [contact@codoseo.com](mailto:contact@codoseo.com).

### Running without Docker

Without Docker, run everything in one process against any Postgres:

```sh
DATABASE_URL=postgres://localhost/codoseo codoseo all
```

- [docs/self-hosting.md](docs/self-hosting.md): install, email, GitHub sign-in, reverse proxy, upgrades, backups
- [docs/configuration.md](docs/configuration.md): every environment variable
- [docs/telemetry.md](docs/telemetry.md): the anonymous usage data a self-hosted install sends, and how to turn it off
- [docs/deploy-coolify.md](docs/deploy-coolify.md): Coolify template and the two-container layout
- [docs/operations.md](docs/operations.md): logs, metrics, health checks, upgrades
- [docs/mcp.md](docs/mcp.md) and [docs/api.md](docs/api.md): agent access, and the [deploy webhook](docs/api.md#deploy-webhook) that rechecks a monitored site after each deploy
- [docs/structured-data.md](docs/structured-data.md): structured data (JSON-LD, Microdata, RDFa), the Schema.org checks and the Google rich result rules, with their sources
- [docs/ai-access.md](docs/ai-access.md): AI access monitoring, the synthetic fetch checks, content in raw HTML, llms.txt, fixing and rechecking incidents, the intent model and the public AI bot registry
- [docs/pagespeed.md](docs/pagespeed.md): page speed and Core Web Vitals of each crawl's main pages with Google PageSpeed Insights (needs an API key): what is tested per plan, field and lab data, quota, alerts
- [docs/backlinks.md](docs/backlinks.md): the backlink monitor: which pages are opened and how often, what each result means, when a link counts as lost, alerts
- [docs/web-bot-auth.md](docs/web-bot-auth.md): signed crawler requests (Web Bot Auth): the key variable, making and rotating a key, the key directory, testing
- [RELEASING.md](RELEASING.md): how releases are cut

Keyboard: <kbd>⌘K</kbd> command palette and URL search, <kbd>G</kbd> then <kbd>E</kbd>/<kbd>A</kbd>/<kbd>C</kbd>/<kbd>H</kbd>/<kbd>I</kbd> to switch screens, <kbd>J</kbd>/<kbd>K</kbd> to move through rows, <kbd>/</kbd> to filter, <kbd>[</kbd> to collapse the sidebar, <kbd>?</kbd> for the full list.

---

## Project layout

The project is a Cargo workspace:

```
crates/
  core/       — shared types: URLs, page records, check IDs, audit format
  crawler/    — fetcher, robots.txt, sitemaps, politeness, crawl loop
  checks/     — the 119 SEO check definitions, scoring, site-wide analysis
  diff/       — audit comparison engine
  geo/        — AI bot registry (CC0 data), robots.txt verdicts, AI access report and findings
  mcp/        — MCP server: the 12 local tools and the hosted tools, over rmcp
  policy/     — the site policy: codoseo.toml, validation, evaluation against a crawl
  store/      — Postgres: migrations, crawl and jobs queues, queries for the web app
  web/        — the web app: axum routes, askama templates, htmx, bundled assets
  app/        — CLI (the `codoseo` binary)
  testkit/    — shared test helpers (not published to crates.io)
```

Each library crate is published to [crates.io](https://crates.io/crates/codoseo) independently so you can embed the crawler or checks in your own Rust project.

---

## Contributing

Issues and pull requests are welcome. Contributors sign the [Contributor Licence Agreement](CLA.md) once (a bot asks on your first pull request), keep the copyright in their code, and are not paid. See [CONTRIBUTING.md](CONTRIBUTING.md) for how to run the checks and the tests.

## Sponsors

CodoSEO is sponsored by [RankOrg](https://rankorg.com/?utm_source=codoseo&utm_medium=github&utm_campaign=codoseo_readme), which finds what your buyers search for, then writes and publishes the blog posts that bring them in from Google and AI search.

Want to sponsor CodoSEO or be featured? Email [contact@codoseo.com](mailto:contact@codoseo.com).

---

## License

CodoSEO is dual-licensed:

- **Free and open source** under the [AGPL-3.0](LICENSE): use it, self-host it and modify it. If you run a modified version as a public service, publish your changes under the AGPL-3.0.
- **White-label commercial licence** for running CodoSEO as your own branded SaaS while keeping your changes private.

### Do you need a commercial licence?

| How you use CodoSEO | Licence |
| --- | --- |
| Personal use, learning, research | AGPL-3.0 (free) |
| Internal use by you or your team, including audits for your own clients, where nobody outside your team uses the software | AGPL-3.0 (free) |
| Running CodoSEO as a public service **and publishing any changes you make** under AGPL-3.0 | AGPL-3.0 (free) |
| Running a modified version as a SaaS or web app **while keeping your changes private** | **Commercial** |
| White-labelling CodoSEO under your own brand without publishing your source code | **Commercial** |

Not sure which applies to you? Email [contact@codoseo.com](mailto:contact@codoseo.com).

### White-label pricing

One-time payment, one brand, 12 months of updates:

| Tier | Service Revenue per 12 months | Price (one-time) |
| --- | --- | --- |
| Starter | up to USD 50,000 | USD 1,500 |
| Growth | up to USD 500,000 | USD 5,000 |
| Unlimited | No cap | USD 10,000 |

Terms: [COMMERCIAL-LICENSE.md](COMMERCIAL-LICENSE.md). Questions and answers: [docs/licensing.md](docs/licensing.md) and [codoseo.com/license](https://codoseo.com/license). To buy, email [contact@codoseo.com](mailto:contact@codoseo.com). Hosted version: [codoseo.com](https://codoseo.com).

Copyright © 2026 CodoSEO.
