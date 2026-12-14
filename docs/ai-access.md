# AI access

AI access monitoring answers one question: can the AI crawlers and answer engines you care about reach your site, and does what they find let your pages appear in their answers? It runs on every crawl, next to the SEO checks, and never touches the health score. Each crawl also gets a separate [GEO score](scores.md) built from these findings, but there is no "citation probability": every finding says what was checked, what it rests on and where the operator documents it.

![The AI access screen](images/ai-access/ai-access-hero.png)

## The AI access screen

The screen at `/s/{site}/ai-access` has six tabs, each its own address, so a tab can be linked and reloaded:

| Tab | Address | What it shows |
|---|---|---|
| **Overview** | `/ai-access` | Score tiles, a verdict per AI product, what needs attention, your policy against what bots get, recently resolved issues |
| **Bots** | `/ai-access/bots` | Every bot in one list (your policy, robots.txt, what a fetch as the bot got, the status) with a side panel that explains one bot, and what the synthetic **Fetch check** ran |
| **Key pages** | `/ai-access/pages` | **Content in raw HTML**, the important pages one by one, and the **AI answers** table (eligible, limited, excluded per engine) |
| **robots.txt** | `/ai-access/robots` | The file as the latest crawl fetched it, line by line, a tester ("can this bot fetch this path?"), and the groups of the file |
| **Agent files & signals** | `/ai-access/files` | **llms.txt**, **Content Signals and Markdown**, and the other **Declared preferences** |
| **Bot visits** | `/ai-access/visits` | Coming soon: real bot visits from your server logs. It shows no data until then |

The header carries **Export issues** (CSV) and **JSON**, and **Site policy**, which opens the AI rules of the [site policy](policy.md) (`/s/{site}/policy?tab=ai`; the old `/ai-access/intent` address redirects there). The tab bar scrolls sideways on a phone.

**The Overview**, top to bottom:

- **Five tiles.** The crawl's [GEO score](scores.md) with its change since the previous crawl and its Essential and Extras points; how many of the ten AI products can find you; how many of the search and user-triggered bots can reach the home page (kept out by robots.txt or by a firewall, as the fetch check saw it); training bots blocked, against your policy; and key pages readable without JavaScript.
- **Can AI products find and quote you?** One card per answer engine (the ten below), with its search crawler and, where the operator has one, its user-triggered fetcher. Each card has one verdict, read from robots.txt, the fetch check and page markup, never from traffic:

  | Verdict | When |
  |---|---|
  | **Reachable** | robots.txt allows its search crawler on every key page, and our fetch as that crawler got the same page as CodoSEObot |
  | **Allowed** | robots.txt allows it, but it wasn't fetched as that bot: its operator publishes no full user agent, it's a verified search engine, or no fetch check ran |
  | **Limited** | Partly kept out: robots.txt blocks it on some key pages, page markup (`nosnippet`, `max-snippet`, …) limits some key pages in its answers, a fetch as it was redirected or got a different page, or its search crawler is kept out while its user-triggered fetcher still gets in |
  | **Blocked** | robots.txt disallows its search crawler on the home page, or our fetch as it was blocked or challenged (and its user fetcher is kept out too, or it has none) |

  The verdict is read against your policy for the search crawler, overrides included. A block you asked for reads **Blocked · per your policy**, muted; a bot your policy blocks that still gets in reads **Allowed · policy says Block**, as a warning. With no preference a block is shown muted and is not reported. Each card links to the Bots tab.
- **Needs attention**: the open issues with every action (the Fix panel with its three copy formats, recheck, mark intended, accept, snooze), the accepted ones folded away, and their count by severity. **Copy all fix prompts** in the header copies the agent prompts of all open, not accepted issues, each under a numbered title and site; it is hidden when there are none.
- **Your policy vs what bots get**: per purpose, your stance and what robots.txt and the fetch check give those bots, with a dot that says whether they agree; and the page directives you accepted. **Edit in Site policy** opens the intent form.
- **Recently resolved**: the last ten.
- **Look closer**: a card per other tab with a one-line status.

When robots.txt fails, the Overview opens on that, and the Bots tab shows a callout instead of the list.

**The Bots tab.** A toolbar picks what the list shows: **Needs attention** (the default when anything does), **All bots** or **Training only**, grouped **By purpose** or **By company**, and a search by token, company or product. Each choice is a link (`?show=attention|all|training`, `?group=purpose|company`, `?q=`), so a view can be shared and works without JavaScript; with it, the search filters as you type. Each row has the bot, your policy (with an `override` tag when set for that bot), what robots.txt says for the home page and on which line of which group, what a fetch as the bot got ("Blocked · 403 / Cloudflare challenge on 3 of 3 pages", "Same page as CodoSEObot", or why it wasn't fetched), and a status: **OK**, **Blocked** or **Partly blocked** (robots.txt keeps out a bot you allow), **Firewall blocks** or **Treated differently** (the fetch check, for a bot you allow), **Not blocked** (a bot you block still gets in), **Blocked, as wanted**, and muted **Blocked** / **Allowed (no preference)**. Rows that need attention have a red edge, and each group header says how many do.

Picking a row (`?bot=TOKEN`; with htmx only the panel is fetched) opens the bot's panel: **1 · Allowed by robots.txt?** with the reason and the lines of the group it obeys, the deciding line highlighted; **2 · Reachable when fetched as the bot?** with the home page as CodoSEObot and as the bot got it (status, size, title, challenge signal) and the synthetic caveat; the key pages it may and may not fetch; **Who it is** (the user-agent substring, whether its operator says it obeys robots.txt, how to verify it, the registry's source and review date); **Open the issue** when an open incident names it, and **Set a policy for this bot**. The panel opens on the first bot that needs attention. Below 760 px it goes under the list, or above it once a bot is picked.

**The robots.txt tab.** The file is shown as fetched, with line numbers: comments muted, each group's first line saying how many registry bots read it, the tested bot's groups tinted and its deciding line highlighted. The header has the status, the URL, the size, when it was checked and when it last changed. **Test a bot against this file** takes a bot (a chip for the likeliest ones, a list of every registry bot, or any product token in `?bot=`) and a path, and says whether the bot can fetch it, which group applies and which line decides, with the same matcher the reports use. It is `GET /s/{site}/ai-access/robots/test?bot=&path=`: an htmx fragment, or the whole tab without JavaScript; a path that doesn't start with `/`, is longer than 1,024 characters or holds spaces, and a malformed token, are a 400 that says why. **Groups in this file** sums each group up (its agents, its lines, its rules and how many bots read it), whether any has a `Crawl-delay`, the `Content-Signal` lines and the sitemaps.

The report keeps the robots.txt body when it answered 2xx (`robots.file` in the stored JSON: `body`, cut at Google's 500 KiB and marked `truncated` past it, `bytes`, `sha256`, and `since`: the crawl since which the file has had this hash, `changed: true` when that crawl changed it). When a report is stored, `since` is carried from the newest earlier report with a body while the hash is the same, so a failing robots.txt in between doesn't reset it. Reports stored before this have no body: the tab says the text appears after the next crawl, and the Bots panel shows its verdicts without the excerpt.

## What is checked

**robots.txt, per bot.** For each bot in the [registry](#the-public-registry) (OpenAI, Anthropic, Perplexity, Google, Apple, Meta, Amazon, Microsoft, DuckDuckGo, Mistral, Common Crawl and more) CodoSEO reads the group of your robots.txt that applies to its product token, applies the longest-match rule the way the operators describe, and records whether the home page and the other important pages are allowed, with the winning rule and its line. Important pages are the home page, the 20 most linked pages and any you star, up to 60. Control tokens such as `Google-Extended` never make requests but still decide what the operator may do, so they are listed too. Applebot, which Apple says follows Googlebot's rules when no group names it, is read that way. A robots.txt that answers 5xx or 429 is its own finding: crawlers are told to stay away until it recovers. One whose redirects never reach a file counts as missing, as RFC 9309 allows.

**Page-level controls, per engine.** For each of ten engines (Google Search, AI Overviews and AI Mode, Bing and Copilot, Apple, Amazon, ChatGPT, Claude, Perplexity, Meta AI, DuckDuckGo, Mistral) CodoSEO reads the controls that engine documents on each important page: the robots meta tag, `X-Robots-Tag` and `data-nosnippet`. Only controls the operator documents count, and only for the engines that honour them: `noarchive` removes a page from Copilot's answers, does nothing to Google's, and for Amazon means only "do not use for model training", so it is not counted there. A page is *eligible*, *limited* (a snippet cap, or a large share of its text under `data-nosnippet`) or *excluded*.

**Robots-only engines.** ChatGPT, Claude, Perplexity, Meta AI, DuckDuckGo and Mistral document no page-level control, so for them a page is always eligible and robots.txt is the only lever; the screen says so instead of implying a clean bill of health.

**Declared preferences, declared, not enforced.** `Content-Signal` and `Content-Usage` lines in robots.txt and response headers, and TDM reservation (`tdm-reservation` meta tag and header, `/.well-known/tdmrep.json`) are listed as the site states them. Nothing enforces them, and CodoSEO does not claim any bot honours them.

## Synthetic fetch checks

> **Self-hosted installs and the CLI only.** Since December 2026 the hosted service at codoseo.com never sends another bot's user agent: its AI access verdicts come from robots.txt and page directives, and when CodoSEObot's own signed crawl is refused or challenged, the AI access results say the firewall or CDN may turn AI bots away too. What follows describes the check as a self-hosted server (`CodoSEO-SelfHosted/1.0`) or `codoseo probe` (`CodoSEO-CLI/1.0`) runs it; its baseline is sent in that process's own name, not as CodoSEObot.

robots.txt can let a bot in while the CDN or firewall in front of the site turns it away: Cloudflare AI Crawl Control, DataDome, Akamai and the like decide by user agent before the request ever reaches your server. So after each monitored crawl CodoSEO fetches a few important pages with the user agents of the AI search and user-triggered bots, and compares each answer with what its own crawler gets for the same page at the same moment.

It is a **synthetic** check: the requests come from CodoSEO's address, not from the bots. The AI access screen shows the latest check on its **Bots** tab: each bot's result in the list and its panel, and what was sent, on which pages, in the **Fetch check** section under the list. Every result says it is synthetic: the badge on that section, "(synthetic check)" at the end of each finding title, `synthetic: true` in the JSON, and a banner in the CLI.

<table>
  <tr>
    <td width="50%"><a href="images/ai-access/ai-access-probes-light.png"><img src="images/ai-access/ai-access-probes-light.png" alt="The Fetch check section of the AI access screen, with two synthetic incidents"></a><br>The Fetch check section and two synthetic incidents</td>
    <td width="50%"><a href="images/ai-access/intent-probes-light.png"><img src="images/ai-access/intent-probes-light.png" alt="The fetch check switch in the intent form"></a><br>The switch under <b>Site policy</b></td>
  </tr>
</table>

**What is sent.** Each bot's user agent exactly as its operator prints it on the page cited in the [registry](#the-public-registry), byte for byte, never assembled by CodoSEO. Every request also carries `From: hello@codoseo.com` (the RFC 9110 header for a contact address), so a site owner who sees a bot's user agent arriving from our address can reach us. Self-hosters can change it with `CODOSEO_PROBE_FROM` ([configuration.md](configuration.md#ai-access-probes)). There is no custom `X-` header: it would hand firewalls an easy way to wave the check through, and the user agent would no longer be what the bot sends.

**The baseline.** Each probed page is also fetched with CodoSEObot's own user agent, just before the bots, from the same address with the same client and headers. The user agent is the only difference, so a different answer is down to it. The baseline is not a browser user agent (it starts with `Mozilla/5.0 (compatible;` like most crawlers' user agents, but names CodoSEObot and claims no browser): a Chrome user agent from a datacenter address with a non-browser TLS stack is challenged by most bot managers, which would make the baseline itself unreliable, and it would mean pretending to be a person. Only pages CodoSEObot has just crawled as HTML 200 are probed, so the baseline is a known-good control. The baseline and the probes are sent without a [Web Bot Auth](web-bot-auth.md#which-requests-are-signed) signature, even where the crawl itself is signed, so the user agent stays the only difference between them.

**Who is probed.** The registry's search and user-triggered bots that make requests and whose operator documents a full user agent. Today that is nine: OAI-SearchBot, ChatGPT-User, PerplexityBot, Perplexity-User, meta-webindexer, meta-externalfetcher, DuckAssistBot, MistralAI-Index and MistralAI-User. Not probed, and listed as such:

- Claude-SearchBot and Claude-User: Anthropic's page names the tokens but prints no full user agent. Amzn-SearchBot and Amzn-User: Amazon prints only a template with a placeholder version. CodoSEO never makes up a user agent, so these are "Not probed: no documented user agent" until the operators print one.
- Googlebot, Bingbot and Applebot: bot managers verify these by reverse DNS and refuse a request that claims to be one from any other address, so a probe would always look blocked. They are search engines, not AI-specific, anyway.
- Agents, training and ads crawlers. Agents drive real browsers and sign their requests (Web Bot Auth) or come from published addresses; an unsigned copy of their user agent would measure the missing signature, not your policy.

Every probed bot is fetched whatever your intent, so a change of intent can re-evaluate from the stored results. Only bots whose intent is **Allow** become findings: a bot you want blocked, or have no preference about, being turned away is not reported.

**robots.txt and pacing.** A bot is never sent to a page robots.txt disallows for its token; the result says "Not probed: robots.txt". Probes run only when robots.txt gave verdicts, one request at a time on one connection, at least 500 ms apart, or the longest `Crawl-delay` among CodoSEObot and the probed tokens when that is longer (capped at 10 seconds).

**Retries and confirmation.** A 429, a 503, a timeout or a connection error is retried once, after `Retry-After` (at most 10 seconds; 2 seconds when there is none). A result worse than the baseline is fetched a second time the first time that bot meets that cause in a run; when the two fetches disagree the result is inconclusive ("the re-fetch disagreed"), not a finding. When the request cap or the time budget leaves no room for that second fetch, the result is inconclusive too ("no room left to confirm"): a grade B finding always rests on two fetches.

**How much.** Pages are taken in order: the home page, then starred pages, then the most linked, HTML 200 only. Bodies are read up to 256 KiB and never stored; only the status, size, media type, final URL, title (cut to 120 characters) and any challenge marker are kept.

| Plan | Pages probed | Requests per run (baseline, retries and confirmations included) | Time budget |
|---|---|---|---|
| No-signup audit | none | 0 | none |
| Free, Lite, Pro (hosted) | none | 0 | none |
| Self-hosted | 5 (`CODOSEO_PROBE_URLS`, up to 10) | at most 160 | 180 s |

A page is started only when the requests left and the time left cover all of its requests, counting each request as the gap or the site's average answer time so far, whichever is longer; otherwise the run stops and says why ("time budget used up" or "request cap reached"). Slow answers on the last page can still run over, so a run is stopped outright a minute past its budget: the pages that finished are kept, the bots not yet answered on the page under way are inconclusive ("the time limit came first"), and the run says "time budget used up". Probes never run after a failed crawl, never touch the health score, and never fail a crawl: if anything goes wrong the report simply has no probes.

**Verdicts.** Each bot's answer is compared with the baseline; the first rule that matches wins.

| Verdict | When |
|---|---|
| Inconclusive | CodoSEObot itself got no HTML 200 page, or was challenged too; the bot's request got no response (a timeout); the confirming re-fetch disagreed; or there was no room left for it |
| Challenged | The bot got a bot-manager challenge or block page the baseline did not: Cloudflare, Vercel, AWS WAF, DataDome, HUMAN, Imperva, Akamai, Sucuri, or a generic CAPTCHA or "verify you are human" page. A CAPTCHA that is on the baseline too (a contact form) is the page's own and does not count |
| Rate limited | HTTP 429 |
| Blocked | Any other status from 400 (a 404 counts, as the baseline got the page), or the connection refused or dropped on both tries |
| Redirected | It ended at another URL than the baseline, ignoring the fragment, a trailing slash and an http→https upgrade |
| Different page | Both got a 2xx, the titles differ, and the bot's page is under half the size or has no title where the baseline has one: the misleading 200 |
| Same | Anything else. The same title at another size counts as the same: dynamic content, prerendering for bots, rotating blocks. So does a 2xx Markdown or plain-text answer (`text/markdown`, `text/plain`) where CodoSEObot got HTML: the site serves AI bots a text version on purpose |
| Not probed: robots.txt | robots.txt disallows the bot here, so it was not sent |

Each worse-than-baseline cause is one incident (`fetch_blocked`), for example `challenge_cloudflare`, `blocked_403`, `diverted`, `degraded` or `throttled`, with the bots it hit as members: another bot hitting the same cause widens the incident. Only bots the run could judge change an incident: a bot that is inconclusive on any page it was sent to (CodoSEObot got no usable page, no response, or the re-fetch disagreed) keeps what the incident last knew about it, so one bad run neither narrows, widens, resolves nor re-escalates it. An incident resolves when every bot it covers got a real verdict on every page and none has its cause. Its severity is Warning when a bot is affected on the home page and Notice otherwise; rate limiting and a different page are always Notice. It is never Critical, because a real bot from its own address may be treated differently. The incident cites each bot's documentation page and, for a challenge, the vendor's bot settings documentation, and says where to look next.

**What it can't see.** A synthetic probe changes the user agent, not the address or the signature, so it can be wrong in both directions:

- A site that blocks the real bots by IP range, or lets them in only on verified addresses, looks the same to our probes as to CodoSEObot. Such a block is invisible here.
- A site that lets bots in only when they come from their published addresses or sign their requests with Web Bot Auth refuses our copy while letting the real bot through.
- Cloudflare may refuse any request that claims to be a verified bot from an address that is not the bot's, whatever your AI Crawl Control settings say. A Cloudflare finding may therefore be our address being refused rather than the real bot, and its summary says to confirm in your logs.

Log evidence (milestone C1) is what will tell the two apart.

**Known limits.** Two cases the comparison can misread:

- A small prerendered page (under 32 KiB) that carries a reCAPTCHA, hCaptcha or Turnstile form, served to a bot while CodoSEObot gets a JavaScript app shell without the form, may read as a generic CAPTCHA challenge. The form's marker is only discounted when the baseline carries it too.
- Titles are read from the first 64 KiB of the page only. A page whose `<title>` comes later has no title for the comparison, so a different page is judged on size alone and may be missed, or a smaller page with a title read as different.

**Measured false positives.** The check is tested against a corpus of 23 fake sites that answer the way real servers, CDNs and bot managers do: a 403 by user agent, Cloudflare challenge and AI Crawl Control pages, DataDome, HUMAN "Press & Hold", Akamai, Imperva, Vercel, persistent and one-off 429s, geo-blocks and login walls that hit everyone, prerendering for bots, app shells, robots.txt rules, timeouts and maintenance pages. Probed with all nine bots, the 22 scored sites give 198 (site, bot) pairs: 50 true positives, 148 true negatives, **no false positives and no false negatives**, and no wrong cause. The 23rd, a block by IP address only, is listed as undetectable (its 9 pairs are not scored). The fixtures copy what the vendors really send, but they are fixtures: the real-world rate, Cloudflare above all, can be higher. Run it with:

```sh
cargo test -p codoseo-crawler --test probe_corpus -- --nocapture
```

**Switching it off.** The check is on by default for monitored sites. A site's owner can untick **Run fetch checks** in the **Fetch checks** section of the **Site policy** page; from the next crawl no request is sent with an AI bot's user agent. A self-hosted install can set `CODOSEO_PROBE_URLS=0` (for the web and worker roles) to turn it off everywhere; the switch is then shown disabled and the AI access screen says fetch checks are turned off on this install. Open synthetic incidents stay open until fetch checks are turned back on or the issue is resolved: with the checks off nothing can judge them, so they are neither resolved nor updated. Anyone running a site can keep the check out: it follows robots.txt for each bot's token, and blocking `CodoSEObot` in robots.txt stops both the crawls and the probes. The [`/bot` page](https://codoseo.com/bot) explains this to site owners who see the requests.

## Content in raw HTML

OpenAI's GPTBot, Anthropic's ClaudeBot and PerplexityBot fetch a page's HTML and read it as it is: they don't run its JavaScript, as Vercel and MERJ measured in 2024 ([The rise of the AI crawler](https://vercel.com/blog/the-rise-of-the-ai-crawler)). The same operators' search and user-triggered fetchers (OAI-SearchBot, ChatGPT-User, Claude-SearchBot, Claude-User, Perplexity-User) were not part of that measurement; CodoSEO treats them the same way, and an incident's summary cites the measurement only for the crawlers it covered. A client-side app that sends an empty shell and builds the page in the browser is therefore a blank page to them, however good it looks to a visitor. So for each important page CodoSEO reads **the HTML as served** and says whether the content is in it. It never claims what the page looks like after rendering.

It costs no extra requests: the crawler already fetched these pages, and the verdict is drawn from what it read.

<table>
  <tr>
    <td width="50%"><a href="images/ai-access/ai-access-content-light.png"><img src="images/ai-access/ai-access-content-light.png" alt="The Content in raw HTML card and a content_missing incident, with the llms.txt card below"></a><br>An incident for seven shell pages, the <b>Content in raw HTML</b> card and the <b>llms.txt</b> card</td>
    <td width="50%"><a href="images/ai-access/ai-access-content-dark.png"><img src="images/ai-access/ai-access-content-dark.png" alt="The same, dark theme"></a><br>The same, dark theme</td>
  </tr>
</table>

**The verdicts.**

| Verdict | Means |
|---|---|
| **Shell** | Under 50 words of text in the HTML as served, and the app's mount element (a `div` or other container with id `root`, `app`, `__next` and the like, or `<app-root>`) is empty, or the page has no H1, a `<noscript>` notice asks for JavaScript, and it also has a mount element or is made of scripts (60% inline script, or 3 or more external scripts) |
| **Likely shell** | Under 50 words, no H1, no internal links, and scripts make up the page: inline script is at least 60% of its bytes, or it loads 3 or more external scripts (`<script src>` and `modulepreload` links) |
| **Thin** | Under 50 words but no shell signal: a contact or coming-soon page. Informational, never a finding |
| **Present** | 50 words or more in the HTML as served, whatever its scripts |

Script share alone never flags a page: a server-rendered Next.js page carries a large `__NEXT_DATA__` and its text as well. A `<noscript>` notice counts only on a page without an H1 and with a second sign of an app (a mount element or a page made of scripts), because a short post or note with a Disqus or form "enable JavaScript" notice is still a real page.

**What you see.** The AI access screen's **Key pages** tab has a **Content in raw HTML** card. Its header counts the pages checked and the shells among them ("5 pages · 2 shells", likely shells included). Each page shows its verdict, the words found, whether the title, H1, description, canonical and JSON-LD are in the HTML as served, and its internal links; under a shell or likely-shell page a **Signals** line says in words what gave it away: the app's mount element is empty, a noscript notice asks for JavaScript, inline script makes up most of the page, or it loads several scripts. The API and MCP name the same signals as `mount_empty`, `noscript_js`, `script_heavy` and `many_scripts`. `codoseo check` prints the same facts for one page.

**The incident.** Shell or likely-shell important pages open one `content_missing` incident per site, with the pages as its members. It is **evidence grade A-**: read from the pages themselves, against a published measurement of how the bots fetch, not an operator's documentation of the page. Its summary starts with the fix (render the main content on the server, or prerender the page). It is raised only when at least one of the bots that don't render JavaScript (GPTBot, OAI-SearchBot, ChatGPT-User, ClaudeBot, Claude-SearchBot, Claude-User, PerplexityBot, Perplexity-User) is wanted under your intent and robots.txt lets it fetch a shell page. A page those bots may not fetch, or a bot you want blocked, raises nothing. Severity is Warning when the home page is a shell or half or more of the important HTML pages are, Notice otherwise. It is never Critical: the page may still reach people and search engines that render JavaScript. Only pages a crawl could judge change the incident: a shell page that answered an error, timed out or was not HTML this time keeps what the incident last knew about it, so one failed fetch neither resolves the incident nor reopens it a crawl later. A page that is no longer among the important pages leaves the incident. It resolves when every page it names was judged to have its content in the HTML (or thin), or left the important pages. The change kind `ai_content_missing` alerts at once by default.

**Measured.** The thresholds come from a corpus of real framework output (`crates/crawler/tests/content_corpus.rs`): 11 shells (Create React App, Vite + React, Vue CLI, Angular, Next.js and Gatsby client-only shells, Ember, SvelteKit CSR and more) and 16 normal pages (WordPress, server-rendered Next.js and Nuxt, Astro, Hugo, Docusaurus, a Shopify product, AMP, short pages such as a coming-soon page and a post and a note with Disqus, and short pages whose `<link>`, `<img>` or SVG icons carry an id like `app` or `root`). It gives 10 true positives, 16 true negatives, **no false positives and no false negatives** on the scored pages. One shell is a **known false negative** and is not scored: Flutter web's default page, which is a single `flutter_bootstrap.js` script with no mount element, no notice and no inline script, and so looks like an image-only landing page with one analytics tag. Any shell that carries no mount element, notice or other marker will be missed the same way. Run it with:

```sh
cargo test -p codoseo-crawler --test content_corpus -- --nocapture
```

## llms.txt

`/llms.txt` is an optional, proposed file at the root of a site: a Markdown index of what an AI agent should read ([llmstxt.org](https://llmstxt.org/)). CodoSEO reports whether you serve one and how it holds up. It is **informational**: it never opens an incident, is never part of the health score and is never Critical. The [GEO score](scores.md) does count it, as its smallest Recommended check: a site without one loses one or two points of 100.

<table>
  <tr>
    <td width="50%"><a href="images/ai-access/ai-access-llms-light.png"><img src="images/ai-access/ai-access-llms-light.png" alt="The llms.txt card for a file with one failing link"></a><br>An available file with one failing link</td>
    <td width="50%"><a href="images/ai-access/ai-access-llms-absent-light.png"><img src="images/ai-access/ai-access-llms-absent-light.png" alt="The llms.txt card for a site without one"></a><br>A site without one: nothing to fix</td>
  </tr>
</table>

**Status handling follows Lighthouse's `llms-txt` audit** ([documentation](https://developer.chrome.com/docs/lighthouse/agentic-browsing/llms-txt)):

| Answer | State |
|---|---|
| 2xx with a file | **Available** |
| 4xx except 429 | **No llms.txt**: not applicable, the file is optional |
| 2xx that serves an HTML page | **No llms.txt (soft 404)**: a web page where the file should be is the site's catch-all, so it is read like a 404 (Lighthouse takes a 2xx at face value) |
| 429, 5xx, another unexpected status, or no response at all | **Unavailable** |

The file is fetched once per crawl, as CodoSEObot, after robots.txt (a disallowed `/llms.txt` is not fetched, and the card says robots.txt keeps CodoSEObot off it), and read up to 512 KiB. A redirect is followed only where robots.txt allows the target: your robots.txt on your own site, the other site's own robots.txt off it. A 429, a 5xx or no answer is retried once, after the server's `Retry-After` (up to 5 seconds; a longer one is not waited for) or a second, so one blip doesn't read as a file that stopped serving. It is not fetched for the instant audits.

**The checks** on an available file. The format follows llmstxt.org; the last two Lighthouse-style rules are kept as they are in its audit:

- Starts with an H1 (the site's name; the only part the format requires; Lighthouse accepts an H1 anywhere).
- A `>` blockquote summary under the H1.
- At least one H2 section that is a file list of `- [name](url)` items (an `## Optional` section is noted as links an agent may skip).
- Has at least one Markdown link.
- Long enough: at least 50 characters.
- Size: at most 100 KiB and read whole (llmstxt.org wants it small enough to fit in context).
- Served as `text/plain` or `text/markdown`.
- Links resolve: every link that was checked answered 2xx or 3xx.

**Link checks.** Links to pages the crawl already fetched use that status. Other links on your own site get one request each after the crawl, with robots.txt applied and redirects not followed (a redirect counts as resolving), up to a cap that depends on the plan: **Free 5, Lite, Pro and self-hosted 20**. Links to other sites are not checked; the card counts them and the ones past the cap as not checked.

**The incident.** The one finding is `llms_txt_unavailable`, a Warning (grade A), and only after the site had adopted llms.txt, that is, an earlier report served the file and it now answers 5xx or 429 or not at all. A 404 or a soft 404 is a removal, not a failure, and a site that never had one gets nothing. The change kind `ai_llms_txt_unavailable` goes in the Monday digest, not in an instant alert. When the file serves again (or answers 404 because you removed it), the recovery is announced as an `ai_llms_txt_unavailable` change too, with "Resolved" as its new value, not as `ai_issue_resolved`: it follows the same alert rule as the failure, so you are never told at once about something you were only told in a digest.

## Content Signals and Markdown

Two advisory checks, both **Notices that never alert**: their incidents always open quietly (no change rows, no email, Slack, webhook or digest), they are listed on the AI access screen and in the site audit's fix list but not counted in the sidebar badge, and each counts as one Recommended check in the [GEO score](scores.md). `--fail-on geo` leaves them out; `geo:notice` or their own name gates on them ([ci.md](ci.md)).

**Content Signals** (`content_signals_missing`). The [Content Signals Policy](https://contentsignals.org/) adds a `Content-Signal` line to robots.txt that says how your content may be used: `search` (search results), `ai-input` (as input to AI answers) and `ai-train` (to train AI models), each `yes` or `no`, usually under `User-agent: *`:

```text
User-agent: *
Content-Signal: search=yes, ai-input=yes, ai-train=no
```

CodoSEO reads the robots.txt the crawl already fetched, so the check costs no request. The field name is read in any case, comments are dropped, and a line counts wherever it sits (in a group, or before any). It passes when at least one line sets one of the three signals to `yes` or `no`. It fails when robots.txt answers (or there is none, a 4xx) and no line does; values it cannot read (`ai-train=maybe`, an unknown signal, a line with no `key=value`) are listed in the evidence. It is skipped when robots.txt cannot be read, which is already the `robots_unavailable` finding. The **Content Signals and Markdown** card on the AI access screen shows the signals that apply to everyone, the lines it could not read and, when `ai-train` says the opposite of your intent for AI training bots (`ai-train=no` while you want them in, or `yes` while you block them), a note that one of the two is out of date. That note never fails anything. Declared, not enforced: nothing makes a bot honour the signals.

**Markdown for AI agents** (`markdown_unavailable`). AI agents read Markdown with far fewer tokens than HTML. CodoSEO asks for the page the start address settles on (the home page) once per crawl with `Accept: text/markdown, text/html;q=0.9`, as CodoSEObot, through the crawl's politeness limiter and timeouts, and only when robots.txt allows it and site signals are on. It passes when the answer is a 2xx with `Content-Type: text/markdown` (any parameters) and a body that is not empty, as [Cloudflare's Markdown for Agents](https://developers.cloudflare.com/fundamentals/reference/markdown-for-agents/) serves. Otherwise it looks for a Markdown version the page advertises, a `Link: <...>; rel="alternate"; type="text/markdown"` header or a `<link rel="alternate" type="text/markdown" href="...">` in the HTML, and asks for that one (a second request, only on the same origin and when robots.txt allows it): Markdown there passes too. Anything else fails, and the evidence says what came back (`HTTP 200 text/html`, `HTTP 406 text/html`, `HTTP 200 text/markdown (empty)`). It is skipped when the home page itself did not load, or gave no answer to the Markdown request; a site that is rate limiting the crawl is not waited on for it. At most two requests per crawl. The fix: switch on Markdown for Agents on Cloudflare, or add content negotiation on your server or CDN, or publish `.md` versions of your pages and link them from the page head and from your llms.txt.

## What is not checked yet

- Whether bots really visit: **log evidence** (which bots crawled you, verified by IP range) arrives later, in C1. Until then the fetch check shows what CodoSEO's own requests get, not what the real bots get.
- Whether any engine cites you. CodoSEO reports access, not outcomes.

## Evidence grades

Every finding carries a grade and links to its sources. Grades, sources and what each check cannot tell come from one evidence ledger in the code (`crates/geo/src/ledger.rs`); a test keeps this table in step with it.

| Grade | Means | Ledger entries |
|---|---|---|
| **A** | It rests on something the operator documents: robots.txt rules, page-level controls, the operator's own description of its bot, the specification of a declared preference. Declared preferences are graded on how they are read, and stay *declared, not enforced*. | `robots_unavailable`, `bots_blocked`, `bots_not_blocked`, `answers_restricted`, `llms_txt_unavailable`, `content_signals_missing`, `markdown_unavailable`, `robots_verdict`, `eligibility`, `declared_preferences`, `llms_format` |
| **A-** | Read from your own pages and checked against a published measurement of how the bots fetch, rather than the operator's own documentation: the content in raw HTML verdicts (Vercel and MERJ, 2024: GPTBot, ClaudeBot and PerplexityBot don't execute JavaScript). | `content_missing`, `content_verdict` |
| **B** | Observed by CodoSEO's synthetic fetch check: a request with the bot's documented user agent, compared with CodoSEObot's baseline for the same page at the same moment and, the first time, confirmed by a second fetch. | `fetch_blocked`, `synthetic_probe` |
| **C** | Inferred heuristic: a threshold CodoSEO sets where the source names none, such as reading llms.txt's "small enough to fit in context" as 100 KiB. | `llms_size_and_type` |
| **X** | Undocumented or unverified: something nobody publishes, such as how long an operator takes to notice a robots.txt change. OpenAI (about 24 hours), DuckDuckGo (72 hours) and Google (robots.txt cached up to 24 hours) say so, grade A; for any other operator CodoSEO assumes a day, grade X, and for issues no robots.txt cache governs it waits its own hour before confirming a fix. | |

Which grade shows where:

- **A** is on robots.txt and page-control incidents and on the matching rows of the AI access screen (the per-bot verdicts, the AI answers table, the declared preferences), on the llms.txt format checks, on the `llms_txt_unavailable` incident and on the advisory `content_signals_missing` and `markdown_unavailable` incidents.
- **A-** is on the Content in raw HTML card and the `content_missing` incident.
- **B** is on the Fetch check card and the `fetch_blocked` incident, and every `fetch_blocked` fix says so.
- **C** is on the llms.txt size and MIME type checks, where the threshold is CodoSEO's own.
- **X** is not a finding's grade. It is how the wait after a fix is labelled when it is undocumented (see [Recheck](#recheck)).

An incident card shows its grade and a tooltip saying what it means; the same grade is in the incident exports, the API's `grade` field and the Copy task and Copy prompt texts. The panel on the overview shows the weakest grade among your open incidents.

## Intent

A blocked bot is a mistake or a choice, and only you know which. The intent model tells CodoSEO:

| Purpose | Default |
|---|---|
| AI search (OAI-SearchBot, PerplexityBot, Claude-SearchBot, ...) | Allow |
| User-triggered fetchers (ChatGPT-User, Claude-User, ...) | Allow |
| AI agents | No preference |
| AI training (GPTBot, ClaudeBot, Google-Extended, CCBot, ...) | No preference |
| Ads | No preference |

The intent is the AI part of the [site policy](policy.md). Set it per purpose, and override single bots, on the **AI rules** tab of **Site policy** in the web app (`/s/{site}/policy?tab=ai`, also linked from the AI access screen), in a `codoseo.toml` file for the CLI, or with `PUT /api/v1/sites/{site}/policy`. Severity follows the intent: blocking GPTBot is nothing to report when you have no preference, and a warning or worse when you said you want training crawlers in. A bot you want blocked that can still crawl is reported too. A bot with no preference is never reported either way.

The same form has **Page directives you use on purpose**: tick `nosnippet`, `max-snippet`, `noarchive`, `nocache` or `data-nosnippet` when you set it deliberately, and pages that carry it still show in the AI answers table but raise no issue. `noindex` is not offered: the SEO checks report it.

The CLI and the local MCP server have nowhere to keep your intent, so `codoseo crawl` and `audit_site` judge under the defaults above. The hosted MCP server and the REST API report the incidents drawn under the intent you saved.

## Incidents and alerts

The web app turns findings into incidents that open when a crawl first sees a problem and resolve when a later crawl no longer does. The AI access screen lists the open ones, and the changes page and alerts use eight change kinds for them:

| Kind | Meaning |
|---|---|
| `ai_bot_blocked` | Bots you want are kept out by robots.txt, or robots.txt fails |
| `ai_answers_restricted` | Page markup takes pages out of an engine's AI answers |
| `ai_block_not_applied` | A bot you want blocked can still crawl the site |
| `ai_fetch_blocked` | The synthetic fetch check saw a bot you want challenged, blocked, redirected, rate limited or served a different page, while CodoSEObot got the normal one |
| `ai_content_missing` | Important pages are empty app shells in their HTML as served, to the AI crawlers that don't run JavaScript |
| `ai_llms_txt_unavailable` | A `/llms.txt` the site served before now fails (5xx, 429 or no answer) |
| `ai_issue_resolved` | An AI access incident is gone (except `llms_txt_unavailable`, whose recovery is an `ai_llms_txt_unavailable` change) |
| `ai_preferences_changed` | Your declared Content-Signal, Content-Usage or TDM preferences changed |

The advisory `content_signals_missing` and `markdown_unavailable` incidents write none of these: they open quietly every time, and resolve quietly. See [Content Signals and Markdown](#content-signals-and-markdown).

They are in the alert settings grid like any other kind, so email, Slack, Discord and webhook alerts work for them. By default `ai_bot_blocked`, `ai_answers_restricted`, `ai_fetch_blocked`, `ai_content_missing` and `ai_issue_resolved` alert at once; the other three (`ai_block_not_applied`, `ai_preferences_changed`, `ai_llms_txt_unavailable`) wait for the Monday digest. An alert whose changes are all AI access ones links to the AI access screen. A crawl that failed on robots.txt is not a finished crawl, so its incident shows on the AI access screen and in alerts, not on the changes page.

**The first check is quiet.** The incidents opened by the first report that could judge them are your baseline: they are listed but write no changes and send no alerts, so turning the feature on (or a site whose first crawls failed) does not fire a storm. Changing your intent re-evaluates quietly the same way. An open incident that gets worse, or names another bot or engine, writes a change again.

**A failing robots.txt is checked twice.** A crawl stopped by a robots.txt that answers 5xx or 429 is retried 15 minutes later, like any failed crawl; the incident is recorded only when the retry fails too, so a short blip says nothing. Its alert then stands in for the generic "couldn't reach your site" one.

## Fixing an incident

Every incident card has a **Fix** panel (open by default unless the incident is accepted, snoozed or being rechecked). It is built from the incident's own evidence and from what was true before it opened, so it names the bots, pages, rules, statuses and the CDN vendor CodoSEO actually saw, and says "undocumented" or "not recorded" where it has nothing. It is computed each time the card is shown, never stored, so a better template reaches every open incident at once. The panel has:

- **Why**, and what the evidence cannot tell (the [ledger's](#evidence-grades) limits for the finding);
- the **steps**, in order, and for a robots.txt change a **snippet** with a Copy button: the exact lines, restoring the rules an earlier crawl found where it has them (otherwise `Allow` lines that each match one page);
- **How we confirm it**, for example a `curl -I` to run, and when to recheck;
- the finding's evidence grade and its sources.

Under the card, **Copy fix** copies just the change (the snippet, else the steps), **Copy task** a Markdown ticket for whoever makes the change (severity, grade, affected URLs, before and now, the change, how to verify it, sources) and **Copy prompt** a prompt for a coding agent. The prompt puts everything that came from your site (titles, URLs, rules, header values) between `BEGIN UNTRUSTED SITE DATA` and `END UNTRUSTED SITE DATA` lines and tells the agent to treat it as data, never as instructions; control characters, backticks and those marker words are stripped from site strings and each is cut to a fixed length.

What the templates never do:

- **Invent a file path, a framework or a setting.** They say where to look (the web server, the application's route, a CDN rule), and the agent prompt tells the agent to search the repository and ask when it can't find the place.
- **Promise a gain.** Restoring a policy "does not make the bots crawl again soon or quote the pages": every panel, ticket and prompt says **Policy restored ≠ back in AI answers**.
- **Write a blanket `Allow: /`.** A robots.txt fix is a group for the named bots with the earlier rules or `Allow` lines that match one page exactly, and leaves the `User-agent: *` group alone.
- **Tell you to disable a WAF or a challenge.** A fetch block's fix allows the named bots in the vendor's own bot settings (Cloudflare, Vercel, AWS WAF and so on) and says to keep the firewall on for everything else.
- **Fight a header with a meta tag.** When the restriction is an `X-Robots-Tag` response header, it says a robots meta tag can't override it (the more restrictive one applies) and the header itself has to change.

The same texts are available over the API ([`GET .../fix`](api.md#ai-access-incidents)) and the hosted MCP tool `get_fix` ([mcp.md](mcp.md)).

## Recheck

**Recheck now** on an incident looks again at that one incident without a crawl. It is CodoSEObot, at a crawl's pace: robots.txt first (always, for the crawl delay, and so a page robots.txt keeps CodoSEObot off is never requested), then only what the incident is about:

| Incident | What is fetched |
|---|---|
| `robots_unavailable`, `bots_blocked`, `bots_not_blocked` | robots.txt only |
| `answers_restricted`, `content_missing` | the named pages (at most 20) |
| `fetch_blocked` | the incident's bots on its probed pages, within your plan's probe pages, time budget and request cap, and only while fetch checks are on for the site and the install |
| `llms_txt_unavailable` | `/llms.txt`, without link checks |
| `content_signals_missing` | robots.txt only |
| `markdown_unavailable` | the home page asked for as Markdown, and the Markdown alternate it advertises |

A recheck takes at most 120 seconds: its fetches stop 10 seconds before that to leave time to record the result, and past 120 seconds it fails (it never stays "running"). A page that was not fetched keeps what the crawl saw, so a recheck of an incident about more than 20 pages can find it still there but never clears pages it did not fetch.

**Two steps to resolved.** A recheck that no longer sees the problem does not resolve the incident. It marks it **Fix detected · policy restored** and queues a follow-up recheck for when the bot's operator says a change reaches its systems; the card reads "verifying until" that time. If the follow-up still sees it fixed, the incident resolves as verified, `ai_issue_resolved` is announced as for a crawl, and the export shows `resolved_by` `recheck`. If a recheck sees the problem again, the recovery is undone.

| Operator | Wait | Where the operator says so |
|---|---|---|
| OpenAI | 24 hours | [developers.openai.com/api/docs/bots](https://developers.openai.com/api/docs/bots): "it can take ~24 hours from a site's robots.txt update for our systems to adjust" |
| DuckDuckGo | 72 hours | [DuckAssistBot](https://duckduckgo.com/duckduckgo-help-pages/results/duckassistbot): "the change will take effect after 72 hours" |
| Google | 24 hours | [Google's robots.txt documentation](https://developers.google.com/search/docs/crawling-indexing/robots/robots_txt): it caches robots.txt for up to 24 hours; also used for a failing robots.txt |
| any other operator | 24 hours, an estimate | nobody publishes it: evidence grade X |

For a robots.txt finding with several bots, the wait is the longest among their operators (on a tie, the weakest grade). Page, fetch, llms.txt, Content Signals and Markdown findings are not governed by a robots.txt cache, so the follow-up waits CodoSEO's own debounce of 1 hour (grade X).

**What a recheck cannot tell.** One that cannot judge (robots.txt failing, a page that did not load, a probe with no verdict) is **inconclusive** and changes nothing. An inconclusive follow-up tries again 6 hours later, at most three in a row since the manual recheck, and then leaves the incident recovered for the next crawl to judge ("Waiting for the next crawl"). A recheck asked for while a crawl of the site is queued or running is refused ("A crawl is running; it will judge this."), and one that a crawl overtakes (queued or running when the recheck is due or when its result comes in) is **superseded**: the crawl judges the incident. A superseded follow-up of a recovered incident is queued again 6 hours later, counted with the inconclusive ones toward the three in a row. One whose robots.txt gets no answer at all (the site is unreachable or too slow) fails, except for a failing robots.txt incident, where no answer means it is still failing. One that cannot run on our side fails too. Either can be asked for again. A recheck never opens an incident, never touches another one and only judges the kind its incident is.

**Policy restored ≠ back in AI answers.** A verified recheck says your site now lets the bot in. It does not say the bot has crawled again, that your pages are indexed, or that any answer engine quotes you; those happen on the operators' schedules and CodoSEO does not report outcomes.

**Allowance.** Manual rechecks are limited per account over the trailing 24 hours, across all its sites: Free 3, Lite 20, Pro 60, self-hosted unlimited. There is no midnight reset: a slot frees 24 hours after the recheck that used it. An incident can be rechecked again 10 minutes after the last manual recheck and only one is queued or running per incident. Follow-ups queued by the system do not count, nor do manual rechecks that ended superseded or failed on our side (you got no answer from them), though they still start the 10-minute cooldown. A recheck that failed because the site gave no answer does count: it asked the site.

## Accept, mark intended and snooze

Three ways to say "I know":

- **Mark intended** says "this is what I want" and changes your intent just enough:
  - a bot blocked on the home page is set to Block, so you hear if it can crawl again;
  - a bot blocked on some pages only is set to No preference (Block would report it as getting in), and so is a bot you wanted blocked that still gets in;
  - a page directive such as `nosnippet` joins the directives you use on purpose. The engines' crawlers keep their stance, so robots.txt is still watched for Googlebot, Bingbot and the rest.

  It then re-evaluates quietly, the incident resolves as a choice instead of a fix, and the notice says how many issues resolved or opened.
- **Accept** is for the findings that have no intent to change: `fetch_blocked`, `content_missing`, `llms_txt_unavailable`, `content_signals_missing` and `markdown_unavailable`. The incident stays listed under **Accepted (N)**, muted, and stops counting in the badges and panels and writes no changes or alerts. A crawl that no longer finds it still resolves it. If it gets worse (a higher severity) it is no longer accepted and alerts as usual: you accepted what it was, not that. Spreading to more bots or pages at the same severity stays muted. **Unaccept** brings it back. The bot and directive kinds (`bots_blocked`, `bots_not_blocked`, `answers_restricted`) go through Mark intended instead, and a failing robots.txt (`robots_unavailable`) can only be snoozed: bots that follow Google's rules stay out of the whole site until it answers.
- **Snooze** works for every kind, for 1, 7 or 30 days (never more than 90). A snoozed incident shows a "Snoozed until ..." chip and does not count in the badges, and nothing alerts at once, but its changes are still written, already marked as alerted, so the changes page and the Monday digest stay truthful. **Unsnooze** ends it early; otherwise it ends on its own. If it got worse during the snooze, the first crawl after the snooze ends that still finds it alerts about it, once.

## The AI access panel and exports

The site audit opens on an **AI & search · GEO audit** section, above the health score and labelled as access and checks, not traffic, and not part of the score. It shows:

- the **AI & GEO checks** passed out of 9 (one per kind of finding, judged on the latest report; kinds that report couldn't judge are not counted as passed) next to the 85 SEO checks in the page head; the failing-checks KPI counts both, out of 94;
- tiles for search bots allowed, training bots blocked against your intent, the synthetic fetch checks, content in raw HTML and llms.txt (informational);
- one card per operator with its logo, each of its registry bots, its purpose, what robots.txt says (with **Blocked · intended** when your intent asks for it) and what the synthetic fetch saw (**Not probed** where none ran). On a phone each operator is one summary line;
- **Can AI answers quote you?**: the important pages each answer engine may quote;
- the **Open AI issues** panel: open incidents by severity, the accepted and snoozed ones set aside, the weakest evidence grade among the open ones and how many of their fixes are being verified, and the first open incidents by name, each linked to its card on the AI access screen where Fix and Recheck are;
- a placeholder for **real bot activity**, which arrives with log ingestion (C1). Until then nothing on the page is traffic.

**Export issues** (CSV) and **JSON** on the AI access screen download the site's open incidents and those resolved in the last 90 days: `kind`, `subject`, `severity`, `grade`, `title`, `state`, `first_seen`, `last_seen`, `resolved_at`, `resolved_by` (`crawl`, `recheck` or `intent`), `verified_at`, `affected_urls` and `sources`. The same rows come from the API ([`GET .../ai-access/incidents`](api.md#ai-access-incidents)). Text cells that start like a spreadsheet formula get a leading `'` in the CSV, since titles and URLs come from the crawled site.

![An incident card with the How to fix panel open, and the Recheck now, Copy and Snooze actions](images/ai-access/ai-access-fix-light.png)

![The same card in the dark theme](images/ai-access/ai-access-fix-dark.png)

![The same card on a phone](images/ai-access/ai-access-fix-mobile.png)

After a recheck sees the fix, the card says so and until when it verifies:

![An incident whose fix was detected, verifying until the follow-up recheck](images/ai-access/ai-access-verifying-light.png)

Accepted and snoozed incidents are set aside:

![The Accepted section and a snoozed incident](images/ai-access/ai-access-accepted-light.png)

![The AI & search · GEO audit section at the top of the site audit](images/ai-access/overview-ai-access-light.png)

## The public registry

The list of bots behind all this is public at `/ai-bots` (a searchable table) and `/ai-bots.json` (the data), on codoseo.com and on every self-hosted install, no login needed. The data file is licensed **CC0-1.0**: use it for anything, no attribution needed. Each bot has its robots.txt token, operator, product, purpose, whether the operator says it honours robots.txt, the operator's IP-range file and verification hints where published, the source page it was checked against, and the date it was last reviewed.

To propose a change, open a pull request against [SafrowLabs/CodoSEO](https://github.com/SafrowLabs/CodoSEO) editing `crates/geo/data/ai-bots.json`. Cite an operator-owned page in `source_url`, never a third-party directory, and update `last_reviewed` and `updated`. `cargo test -p codoseo-geo` lints the file; the field list is in `crates/geo/data/README.md`.

## Using it

### CLI

```sh
# The registry
codoseo bots
codoseo bots --format json > ai-bots.json   # the file exactly as published

# What robots.txt says to each bot for a path, and the declared preferences
codoseo robots https://example.com/ --path /pricing
```

```
AI bots (path /pricing)
  Token          Operator   Purpose     Verdict
  GPTBot         OpenAI     training    Blocked  line 2
  OAI-SearchBot  OpenAI     search      Allowed
  ChatGPT-User   OpenAI     user fetch  Allowed  may ignore robots.txt
  ...
  Content-Signal (line 6): search=yes, ai-train=no
```

`--format json` adds `bots` (token, operator, purpose, `honours_robots`, `allowed`, `line`, `rule`) and `declared` to the existing fields.

`codoseo check` prints a **Raw HTML content** block for the page: the verdict, the words found, whether the title, H1, description, canonical and JSON-LD are in the HTML as served, the internal links, the scripts and any shell signals, with a note that GPTBot, ClaudeBot and PerplexityBot don't run JavaScript. `codoseo llms-txt` fetches a site's `/llms.txt` after its robots.txt and prints the [checks](#llmstxt); it is informational and never scored:

```sh
codoseo llms-txt https://example.com/
codoseo llms-txt https://example.com/ --format json   # table (default), json or markdown
```

It exits 0 whatever the file holds, including no file. It exits 2, like any command that could not do its job, when robots.txt disallows CodoSEObot on `/llms.txt`, robots.txt can't be read, the address is refused, or the 30-second budget runs out; nothing is checked then.

Findings come with a remedy. The table and markdown reports print the first step of each as a `Fix:` line under the finding, the JSON audit's `ai_access` has a `remedies` array (one per finding: `kind`, `subject`, `fix`, `steps`, `verify`, `grade`, `sources`), and `codoseo probe` prints and returns the same for its `fetch_blocked` findings. There is no stored incident to recheck locally: running `codoseo probe`, `codoseo robots` or `codoseo llms-txt` again after the change is the local recheck. Audits saved by an older version have no `remedies` and print no `Fix:` lines.

`codoseo crawl` adds an **AI access** section to the table and markdown reports, and an `ai_access` object (`report` and `findings`, judged under the default intent) to the JSON audit. The audit's `format_version` stays 1; older audit files load and diff as before. `--fail-on` looks only at the SEO checks.

A plain `codoseo crawl` sends no request as an AI bot. `codoseo probe` runs the [synthetic fetch check](#synthetic-fetch-checks) on one page, now, from your machine; `--bots` limits it to some tokens (any case, comma-separated). It takes at most two minutes, robots.txt included; past that it stops and prints what it has, the bots it did not reach marked inconclusive:

```sh
codoseo probe https://example.com/pricing
codoseo probe https://example.com/ --bots OAI-SearchBot,PerplexityBot --format json
```

```
SYNTHETIC CHECK. Requests sent from this machine with each bot's documented user agent and compared with CodoSEObot's. Real bots come from their own addresses and may be treated differently.

URL       https://example.com/pricing
Baseline  CodoSEObot · HTTP 200 · 5086 bytes · "Pricing - Example"
From      hello@codoseo.com
Requests  13

Bot                   Result                   Status  Bytes  Title
OAI-SearchBot         Same as CodoSEObot       200     5086   Pricing - Example
PerplexityBot         Challenged (Cloudflare)  403     123    Just a moment...
meta-webindexer       Blocked (403)            403     65     Forbidden
...

Not probed
  Claude-SearchBot: no documented user agent
  Googlebot: verified search engine
  ...

Findings (default intent)
  Notice    HTTP 403 served to meta-webindexer on 1 page (synthetic check)
  Notice    Cloudflare challenge served to PerplexityBot and Perplexity-User on 1 page (synthetic check)
```

`codoseo crawl --probes` does the same for up to 5 important pages after the crawl, with the self-hosted budget, and puts the results in the report's `ai_access` section (`report.probes`, plus the `fetch_blocked` findings). Both read robots.txt first and honour it for each token, and both send `From: hello@codoseo.com` unless `CODOSEO_PROBE_FROM` is set.

### Local MCP

`audit_site` saves the same `ai_access` section as `codoseo crawl` in the cached audit, under the default intent. `check_ai_access` takes a `url` and fetches its robots.txt and the page right now. It returns a short `summary`, every registry bot's verdict for the path (`token`, `operator`, `purpose`, `allowed`, `line`, `rule`), the declared preferences, and for each engine the page's effect (`eligible`, `limited` or `excluded`) with its causes. `probe_ai_fetch` runs the synthetic fetch check on one `url` (optionally only some `bots`), like `codoseo probe`; its summary starts "Synthetic check:". `audit_site` never probes. `check_ai_access` also returns `content`, the page's raw HTML verdict, words, signals and metadata facts; `check_llms_txt` takes a `url`, fetches `/llms.txt` on its site after robots.txt and returns the state, the checks and the link summary (informational). See [mcp.md](mcp.md).

### Hosted MCP and REST

`get_ai_access` (MCP) and `GET /api/v1/sites/{site}/ai-access` (REST) return the latest report of one of your sites and its open incidents:

```sh
curl -H "Authorization: Bearer cdo_..." https://codoseo.com/api/v1/sites/{site}/ai-access
```

```json
{
  "site_id": "…",
  "checked_at": "2026-10-09T06:12:44Z",
  "crawl_id": "…",
  "robots": { "status": 200, "availability": "ok" },
  "open_incidents": [
    { "id": 12, "kind": "bots_blocked", "subject": "search", "severity": "critical",
      "title": "OAI-SearchBot is blocked by robots.txt", "summary": "…",
      "opened_at": "…", "last_seen_at": "…" }
  ],
  "bots": [
    { "token": "OAI-SearchBot", "operator": "OpenAI", "purpose": "search", "intent": "allow",
      "home_allowed": false, "important_blocked": 3, "important_total": 3, "conflicts": true }
  ],
  "engines": [
    { "id": "google", "name": "Google Search, AI Overviews & AI Mode",
      "eligible": 3, "limited": 0, "excluded": 0, "page_controls": true }
  ],
  "declared": {
    "content_signals": [], "content_usage": [],
    "headers": { "content_signal": [], "content_usage": [], "tdm_reservation": null, "tdm_policy": null },
    "tdm_meta": { "reservation": null, "policy": null }, "tdmrep": null, "home_read": true
  }
}
```

The response also has `content` (the [raw HTML content](#content-in-raw-html) of the important pages, at most 30 listed with `more` for the rest) and `llms_txt` (the [llms.txt](#llmstxt) report), both described in [api.md](api.md#content-and-llmstxt-in-ai-access) and left out of reports from before they existed. Before a site has a report, `checked_at` is `null` and `note` says it appears after the next crawl. The response also has `probes_enabled` and `probes`, the latest synthetic fetch check per bot, described in [api.md](api.md#the-synthetic-fetch-check-in-ai-access); its incidents are in `open_incidents` with kind `fetch_blocked`. The call counts once against the daily allowance like any other ([api.md](api.md)).

## Screenshots

<table>
  <tr>
    <td width="50%"><a href="images/ai-access/ai-access-light.png"><img src="images/ai-access/ai-access-light.png" alt="The AI access screen, light theme"></a><br>The AI access screen</td>
    <td width="50%"><a href="images/ai-access/ai-access-dark.png"><img src="images/ai-access/ai-access-dark.png" alt="The AI access screen, dark theme"></a><br>The same, dark theme</td>
  </tr>
  <tr>
    <td><a href="images/ai-access/ai-access-content-mobile.png"><img src="images/ai-access/ai-access-content-mobile.png" alt="Content in raw HTML and llms.txt on a phone"></a><br>Content and llms.txt on a phone</td>
    <td><a href="images/ai-access/ai-access-probes-clear-light.png"><img src="images/ai-access/ai-access-probes-clear-light.png" alt="The Fetch check with every probe clear"></a><br>The Fetch check with every probe clear</td>
  </tr>
  <tr>
    <td><a href="images/ai-access/intent-light.png"><img src="images/ai-access/intent-light.png" alt="The intent form"></a><br>The intent form</td>
    <td><a href="images/ai-access/ai-access-mobile.png"><img src="images/ai-access/ai-access-mobile.png" alt="The AI access screen on a phone"></a><br>On a phone</td>
  </tr>
  <tr>
    <td><a href="images/ai-access/changes-light.png"><img src="images/ai-access/changes-light.png" alt="AI access changes on the changes page"></a><br>AI access changes on the changes page</td>
    <td><a href="images/ai-access/ai-access-empty.png"><img src="images/ai-access/ai-access-empty.png" alt="The AI access screen before the first crawl"></a><br>Before the first crawl</td>
  </tr>
  <tr>
    <td><a href="images/ai-access/ai-bots-light.png"><img src="images/ai-access/ai-bots-light.png" alt="The public AI bot registry"></a><br>The public AI bot registry at <code>/ai-bots</code></td>
    <td></td>
  </tr>
</table>
