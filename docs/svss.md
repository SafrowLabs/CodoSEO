# Search Visibility Scoring System (SVSS) 1.0

**Status:** Draft for public comment
**Version:** 1.0 (draft)
**Licence:** This specification is published under
[Creative Commons Attribution 4.0 International (CC BY 4.0)](https://creativecommons.org/licenses/by/4.0/).
Any tool may implement it. Please credit "SVSS 1.0" and link to this document.

The key words MUST, MUST NOT, SHOULD, SHOULD NOT and MAY are used as in
[RFC 2119](https://www.rfc-editor.org/rfc/rfc2119).

## Contents

1. [Introduction](#1-introduction)
2. [Metrics](#2-metrics)
3. [Scoring](#3-scoring)
4. [Vector string](#4-vector-string)
5. [Rating scale](#5-rating-scale)
6. [Extent, effort and fix lists (guidance)](#6-extent-effort-and-fix-lists-guidance)
7. [Versioning and governance](#7-versioning-and-governance)
8. [Appendix A: Scored checks](#appendix-a-scored-checks)
9. [Appendix B: Reference implementation](#appendix-b-reference-implementation)

---

## 1. Introduction

### 1.1 What SVSS is

SVSS is an open way to say how serious a search visibility issue is. It
gives each issue type a score from 0.0 to 10.0 and a rating such as
"High". It covers classic search engine optimisation (SEO) and visibility
in AI search and AI answers (often called GEO).

SVSS works like the Common Vulnerability Scoring System (CVSS) does for
security flaws. An analyst describes the issue with a few metrics. A fixed
formula turns those metrics into a score. The metrics are written down as
a short vector string, so anyone can check how a score was reached.

Audit tools today each use their own labels, such as "error", "warning"
or "notice". The same issue can be an error in one tool and a notice in
another. SVSS gives tools a shared scale so that scores can be compared,
explained and challenged.

### 1.2 What SVSS scores

SVSS scores an **issue type**, such as "Page returns a 5xx error" or
"Title is missing". This is the **base score**.

- The base score is the same on every site.
- It describes the effect on one affected page (or one affected resource,
  such as a robots.txt file), in the typical case.
- It assumes the issue is really present. Detection accuracy is the
  tool's job, not the score's.

### 1.3 What SVSS does not score

The base score does **not** include:

- **Extent:** how many pages are affected, or how important they are.
- **Effort:** how hard the fix is, or who has to do it.
- **Business value:** revenue, traffic or goals of a given site.
- **Site intent:** whether this site meant to do it. SVSS only records how
  often the pattern is deliberate in general (the Intent metric).

A tool SHOULD show extent and effort beside the score as separate data.
It MUST NOT fold them into a number it calls an SVSS score. Section 6 gives
optional guidance on extent and effort.

### 1.4 Terms

| Term | Meaning |
|---|---|
| Issue type | A kind of problem a check detects, such as "Title is missing". |
| Affected page | A URL or resource where the issue is found. |
| Search engine | A web search service that crawls, indexes and ranks pages. |
| AI system | A service that uses web content to answer questions, such as an AI search engine or an AI assistant that cites sources. |
| Searcher | A person using a search engine or AI system. |
| Visitor | A person who opens the page. |

---

## 2. Metrics

SVSS 1.0 has seven metrics in two groups.

- **Impact metrics** say what the issue harms. There are five: IX, AI, RK,
  CR and UX. Each one is optional. An omitted impact metric means None (N).
- **Confidence metrics** scale the impact. There are two: EV and IN. Both
  are required.

Score each impact metric on its own. Ask "what does this issue do to this
part of visibility?" and ignore the other metrics while you answer. The
formula combines them.

When a value is unclear between two levels, pick the lower one and explain
why in the issue's notes. Scores should err on the side of not crying wolf.

### 2.1 IX: Indexing

Does the issue stop or weaken the page's ability to be in a search
engine's index, under the right URL?

| Value | Name | Guidance | Example |
|---|---|---|---|
| B | Blocks | The page cannot be indexed, or will be dropped from the index. | A page returns a 5xx error (`Http5xx`). |
| D | Degrades | The page may be indexed, but under the wrong URL, in the wrong version, late, or with search engines likely to ignore a signal the owner set. | The canonical URL points to a page that does not return 200 (`CanonicalToNon200`). |
| L | Low | The page will most likely be indexed under the right URL, but a missing or weak signal leaves room for search engines to pick another version or to index it later. | The page has no canonical URL, so search engines must guess between duplicate addresses (`CanonicalMissing`). |
| N | None | No effect on indexing. | The title is too long (`TitleTooLong`). |

### 2.2 AI: AI search and answers

Does the issue stop or weaken the page's ability to be read, quoted, cited
or linked by AI systems?

| Value | Name | Guidance | Example |
|---|---|---|---|
| B | Blocks | AI systems cannot fetch or use the page, or are told not to show any of it. | AI search bots the owner wants are blocked in robots.txt (`bots_blocked`). |
| D | Degrades | AI systems can reach the page but are likely to use it less, use the wrong content, or miss a signal meant for them. | The page is blocked by robots.txt, so AI crawlers that obey it skip it (`BlockedByRobots`). |
| L | Low | A small effect on how well AI systems understand or describe the page. | The meta description is missing, so there is no short summary to draw on (`DescriptionMissing`). |
| N | None | No effect on AI systems. | The URL has uppercase letters (`UrlUppercase`). |

### 2.3 RK: Ranking signal

Does the issue weaken a signal search engines use to decide how relevant
or good the page is for a query?

| Value | Name | Guidance | Example |
|---|---|---|---|
| H | High | A main relevance or quality signal is missing, wrong or split between pages. | The title is missing (`TitleMissing`). |
| L | Low | A minor signal is weaker than it could be. | The H1 is missing (`H1Missing`). |
| N | None | No effect on ranking signals. | The page has no Strict-Transport-Security header (`HstsMissing`). |

### 2.4 CR: Crawl and discovery

Does the issue stop crawlers from finding the page, or waste the crawling
a site gets?

| Value | Name | Guidance | Example |
|---|---|---|---|
| H | High | Crawlers cannot reach the page or its links, or the issue can create many useless URLs to crawl. | A URL repeats its own path, which can loop into endless URLs (`UrlRepeatedPath`). |
| L | Low | Crawlers do extra work or find the page later. | A page links to a URL that redirects (`LinksToRedirect`). |
| N | None | No effect on crawling. | The meta description is too short (`DescriptionTooShort`). |

### 2.5 UX: Searcher and visitor experience

Does the issue make the search result, the AI answer, or the page itself
worse for a person?

| Value | Name | Guidance | Example |
|---|---|---|---|
| H | High | The person sees an error, a broken or unsafe page, or a result with no useful text. | An HTTPS page loads HTTP resources, which browsers may block or warn about (`MixedContent`). |
| L | Low | The result or page is a little less clear, complete or safe. | The title is too long and may be cut off in results (`TitleTooLong`). |
| N | None | No effect a person would notice. | The page is missing from the XML sitemap (`NotInSitemap`). |

### 2.6 EV: Evidence

How well supported is the claim that this issue harms visibility?

| Value | Name | Guidance | Example |
|---|---|---|---|
| D | Documented | A search engine or AI vendor documents the behaviour in public. Cite the source in the issue's notes. | A noindex directive removes a page from the index (`Noindex`). |
| O | Observed | Not documented, but widely observed and reproduced by practitioners. | A URL that repeats its own path can trap crawlers in endless URLs (`UrlRepeatedPath`). |
| P | Practice | A common best practice with little direct evidence of a visibility effect. | A title shorter than 30 characters (`TitleTooShort`). |

### 2.7 IN: Intent

How often is this pattern a mistake, rather than a choice the site owner
made on purpose? This is about the pattern in general, not about any one
site.

| Value | Name | Guidance | Example |
|---|---|---|---|
| U | Usually a mistake | Almost no one does this on purpose. | A page returns a 5xx error (`Http5xx`). |
| M | Mixed | Often a mistake, but also a common, valid choice. | A page is blocked by robots.txt (`BlockedByRobots`). |
| D | Often deliberate | Usually a choice. Worth a look, but rarely a fault. | A page points to a different canonical URL (`Canonicalised`). |

A tool MAY let users mark a single finding as intended. That hides or
mutes the finding. It MUST NOT change the issue type's SVSS score.

---

## 3. Scoring

### 3.1 Weights

Each impact metric value has a weight between 0 and 1.

| Metric | B | D | H | L | N |
|---|---|---|---|---|---|
| IX Indexing | 0.80 | 0.35 | | 0.15 | 0 |
| AI AI search and answers | 0.70 | 0.30 | | 0.15 | 0 |
| RK Ranking signal | | | 0.45 | 0.15 | 0 |
| CR Crawl and discovery | | | 0.35 | 0.10 | 0 |
| UX Searcher and visitor experience | | | 0.35 | 0.10 | 0 |

Each confidence metric value is a multiplier.

| Metric | Value | Multiplier |
|---|---|---|
| EV Evidence | D Documented | 1.0 |
| EV Evidence | O Observed | 0.9 |
| EV Evidence | P Practice | 0.7 |
| IN Intent | U Usually a mistake | 1.0 |
| IN Intent | M Mixed | 0.7 |
| IN Intent | D Often deliberate | 0.35 |

### 3.2 Formula

```
Impact = 1 - (1 - w_IX) x (1 - w_AI) x (1 - w_RK) x (1 - w_CR) x (1 - w_UX)

Score  = Roundup( min(10, 10 x Impact x m_EV x m_IN) )
```

`w_X` is the weight of the value given for impact metric X (0 when it is
omitted). `m_EV` and `m_IN` are the multipliers.

Impact treats each metric as an independent chance of harm. Adding a
second harm always raises the score, but the score can never pass 10.
One blocking harm alone gives at most 8.0 (IX:B) or 7.0 (AI:B). A Critical
score needs several harms together. With the SVSS 1.0 weights the highest
possible score is 9.9, so the cap at 10 never applies. It is kept so that
future weights cannot push a score past 10.

A vector with every impact metric at N has Impact 0 and scores 0.0
(None), whatever its EV and IN values.

### 3.3 Rounding

Roundup returns the smallest number, to one decimal place, that is equal
to or higher than its input. For example, Roundup(4.02) is 4.1 and
Roundup(4.00) is 4.0.

Floating point maths can turn 1.5 into 1.5000000000000002. A naive
round-up would then give 1.6. To avoid this, implementations MUST round
as follows (the same method as CVSS 3.1):

```
function Roundup(x):
    i = round_to_nearest_integer(x * 100000)
    if i mod 10000 == 0:
        return i / 100000
    else:
        return (floor(i / 10000) + 1) / 10
```

This gives the same result as `ceil(x * 10 - 1e-9) / 10`, which the
reference implementation uses, for every vector in SVSS 1.0.

### 3.4 Worked example

"Page returns a 5xx error": `SVSS:1.0/IX:B/AI:B/CR:H/UX:H/EV:D/IN:U`

| Step | Value |
|---|---|
| IX:B | w = 0.80, keep 0.20 |
| AI:B | w = 0.70, keep 0.30 |
| RK (omitted, N) | w = 0, keep 1.00 |
| CR:H | w = 0.35, keep 0.65 |
| UX:H | w = 0.35, keep 0.65 |
| Product of keeps | 0.20 x 0.30 x 1.00 x 0.65 x 0.65 = 0.02535 |
| Impact | 1 - 0.02535 = 0.97465 |
| x 10 x EV (1.0) x IN (1.0) | 9.7465 |
| Roundup | **9.8** |
| Rating | **Critical** |

A second example shows the confidence metrics. "Most of the text appears
only after JavaScript runs": `SVSS:1.0/IX:L/AI:D/RK:L/EV:O/IN:U`

- Impact = 1 - (0.85 x 0.70 x 0.85) = 1 - 0.50575 = 0.49425
- 10 x 0.49425 x 0.9 (EV:O) x 1.0 (IN:U) = 4.44825
- Roundup gives **4.5**, rated **Medium**.

### 3.5 Single-metric reference points

These help analysts check their intuition. Each has EV:D and IN:U.

| Vector (impact part) | Score |
|---|---|
| IX:B | 8.0 |
| AI:B | 7.0 |
| RK:H | 4.5 |
| IX:D, CR:H or UX:H | 3.5 |
| AI:D | 3.0 |
| IX:L, AI:L or RK:L | 1.5 |
| CR:L or UX:L | 1.0 |
| None (all N) | 0.0 |
| All five at their highest | 9.9 |

---

## 4. Vector string

### 4.1 Format

A vector string records every metric value used for a score.

```
SVSS:1.0/IX:B/AI:B/CR:H/UX:H/EV:D/IN:U
```

- It starts with the prefix `SVSS:` and the version, such as `1.0`.
- Each metric follows as `/` + abbreviation + `:` + value.
- Abbreviations and values are upper case and case sensitive.

### 4.2 Rules

1. The version prefix is required.
2. EV and IN are required. A vector without either is invalid.
3. Impact metrics (IX, AI, RK, CR, UX) are optional. An omitted impact
   metric means N.
4. Each metric MUST appear at most once.
5. Unknown metrics or values make the vector invalid. Parsers MUST reject
   it rather than guess.
6. Parsers MUST accept metrics in any order and MUST accept an explicit
   `:N`.

### 4.3 Canonical form

Tools that write vectors SHOULD use the canonical form:

- Metrics in this order: **IX, AI, RK, CR, UX, EV, IN**.
- Impact metrics with value N left out.

Example: `SVSS:1.0/RK:N/UX:H/IX:B/EV:D/IN:M/CR:L/AI:B` is valid. Its
canonical form is `SVSS:1.0/IX:B/AI:B/CR:L/UX:H/EV:D/IN:M`.

Two vectors that have the same canonical form are the same vector.

### 4.4 Citing a score

A published score MUST state its version, either through the vector
string or next to the number. Good forms:

- `9.8 Critical (SVSS:1.0/IX:B/AI:B/CR:H/UX:H/EV:D/IN:U)`
- `SVSS 1.0 score 9.8`

---

## 5. Rating scale

| Rating | Score |
|---|---|
| None | 0.0 |
| Low | 0.1 to 3.9 |
| Medium | 4.0 to 6.9 |
| High | 7.0 to 8.9 |
| Critical | 9.0 to 10.0 |

Ratings are labels for the score. They are not a separate judgement. A
tool MAY use its own words for display, but it MUST map them to these
bands when it says it uses SVSS.

A score of 0.0 (None) means the issue has no effect on search visibility.
Some checks are still useful for other reasons, such as missing security
headers. A tool MAY report them, but it SHOULD make clear that they are
outside search visibility and not part of an SVSS severity ranking.

---

## 6. Extent, effort and fix lists (guidance)

This section is **not part of the standard**. It suggests how tools can
show the data that SVSS leaves out. Tools may do this differently and
still conform.

### 6.1 Extent

Extent says how much of a site an issue touches. Useful measures:

- **Share of pages:** affected pages divided by pages crawled, or by
  indexable pages. State which.
- **Count:** the number of affected pages, for small sites where a share
  hides detail.
- **Page importance:** whether affected pages include the home page, pages
  in the main navigation, pages with many internal links in, pages that
  get search traffic, or pages the owner marked as key.
- **Site-wide flag:** some issues, such as a robots.txt that blocks the
  whole site, affect every page by nature.

Show extent next to the score, for example
`9.8 Critical, 12 pages (3%), includes home page`.

### 6.2 Effort

Effort says how hard a fix is. A simple three-level label works well:
small (one setting or template change), medium (several templates or a
content pass), large (a platform or architecture change). Effort depends
on the site, so it is often best left to the user.

### 6.3 Ranking a fix list

A tool can order fixes with a priority such as:

```
priority = SVSS score x extent weight / effort weight
```

Pick weights that suit the tool. For example, an extent weight between 1
and 3 that grows with the share of pages and with page importance, and an
effort weight of 1, 2 or 3.

This is a recommendation for building a to-do list. A priority value is
**not** an SVSS score and MUST NOT be labelled as one.

---

## 7. Versioning and governance

### 7.1 Where changes happen

SVSS is developed in the open on GitHub, in the CodoSEO repository.
Anyone may:

- open an issue to propose a change, challenge a weight, or dispute an
  issue type's vector;
- open a pull request with a proposed change and its reasons.

A proposal to change a vector SHOULD include evidence: a vendor's
documentation for EV:D, or reproducible observations for EV:O.

### 7.2 Version numbers

Versions take the form `MAJOR.MINOR`.

| Change | Version bump | Example |
|---|---|---|
| Add, remove or rename a metric or a metric value; change the formula's structure | Major (2.0) | Adding a "Locality" metric. |
| Change any weight or multiplier; change rounding; change rating band limits | Minor (1.1) | IX:D weight from 0.35 to 0.40. |
| Change the vector assigned to an issue type in the scored checks table; fix wording or examples | No version bump. Record it in the changelog with a date. | `UrlRepeatedPath` from EV:O to EV:D after a vendor documents it. |

Vectors from an older minor version stay valid and can be scored with the
newer weights. Vectors from an older major version may not be convertible.

### 7.3 Scores always cite their version

A score is only meaningful with its version. The same vector can give a
different score under 1.0 and 1.1. Tools MUST store and show the version
with every score (see 4.4).

### 7.4 Changelog

Each release lists its changes, the reasons, and links to the issues and
pull requests that made them.

---

## Appendix A: Scored checks

CodoSEO publishes a vector and a score for each of its 150 checks: 128 SEO
checks, 9 accessibility checks and 13 AI search (GEO) checks.

When a GEO check reports the same issue as an SEO check, it uses that SEO
check's vector. Four GEO checks do this: invalid JSON-LD, missing title,
missing meta description, and the sitemap check. The sitemap check covers
both a missing sitemap (`sitemap_missing`) and sitemap URLs that do not
return 200 (`sitemap_non_200`), so it takes the higher of the two scores.

See the full list in [the scored checks table](svss-scores.md). Each row
gives the check, its score, its rating and its vector.

The hosted app shows the same table at [codoseo.com/svss](https://codoseo.com/svss), with a
calculator, each check's working, and a button to suggest a different
rating as a GitHub issue.

Summary of ratings in SVSS 1.0:

| Rating | Checks |
|---|---|
| Critical | 5 |
| High | 7 |
| Medium | 25 |
| Low | 107 |
| None | 6 |

The six None checks are the security header checks (HSTS,
Content-Security-Policy, X-Content-Type-Options, X-Frame-Options,
Referrer-Policy) and links that open another site without noopener. See
section 5.

The table is data, not part of the standard. Other tools may use it as a
starting point, or score their own checks with the metrics in section 2.

## Appendix B: Reference implementation

The reference implementation is the Rust module
[`codoseo_core::svss`](../crates/core/src/svss.rs): the weights, the
parser and the formula. Each SEO check's vector sits next to the check in
[`crates/checks/src/registry.rs`](../crates/checks/src/registry.rs), and
each GEO check's in [`crates/geo/src/score.rs`](../crates/geo/src/score.rs).
The scored checks table is generated from them, and a test fails when it is
out of date. If this document and the implementation disagree, file an
issue. Until it is resolved, this document is authoritative for the formula
and the implementation is authoritative for the scored checks table.
