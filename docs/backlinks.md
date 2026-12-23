# Backlink monitor

List the pages on other sites that link to yours, and CodoSEO opens each one on a schedule to see whether the link is still there and still dofollow. When a link goes away or gets weaker, your alert channels hear about it.

It checks the pages you list. It does not search the web for links you don't know about. A good list to start from is Google Search Console's: open **Links**, then **Export external links**, **Latest links**, and upload the `.csv` file as it is.

Open **Backlinks** in a site's sidebar (<kbd>G</kbd> <kbd>B</kbd>).

## What is checked

| Plan | Pages per site | How often |
|---|---|---|
| Free | None | |
| Lite | 100 | Every day |
| Pro | 500 | Every day |
| Self-hosted | 2,000 | Every day |

**Check now** opens every page not checked in the last hour. After a downgrade the pages past the new limit stay on the list and are not opened.

Each listed page is opened once, redirects followed, and its HTML read for a link to your site's host, with or without `www.`, or any subdomain of it. Links on the page are not followed. When it has several links to you, the best one is reported: a dofollow link before any other.

| Result | What it means |
|---|---|
| **Dofollow** | The link is there, without `nofollow`, `sponsored` or `ugc`, on a page whose robots tag doesn't say `nofollow` |
| **Nofollow**, **Sponsored**, **UGC** | The link is there with that `rel` value, or the page's robots meta tag or `X-Robots-Tag` header makes all its links nofollow |
| **Noindex page** | Shown next to the link: the page asks search engines not to index it |
| **Lost** | The page answers, and the link that was on it is gone |
| **No link found** | The page answers, and never had a link to you since you listed it |
| **Page gone** | 404, 410, or no server answers at the address |
| **Couldn't check** | Nothing can be said about the link, with the reason: the site refused the checker (401, 403, a bot challenge), robots.txt keeps it out, the page timed out or answered with another error, it is a file, or it builds its content with JavaScript |

The **Missing** filter shows every page without a link: lost, never found and gone.

## When a link counts as lost

After two checks in a row without it. The first miss is shown on the list and the page is opened again about 6 hours later. A check that couldn't read the page counts as neither a miss nor a find, so a site that blocks the checker never makes your links look lost.

## Alerts

Three kinds of change, in the alert settings of each site next to the others. They appear on the Changes screen under the site's latest finished crawl, so a site needs one finished crawl before they are recorded.

- `backlink_lost` (**Backlink lost**, instant by default): a link that was live is gone.
- `backlink_weakened` (**Backlink weakened**, instant by default): a dofollow link turned nofollow, sponsored or UGC, or its page is now noindex.
- `backlink_found` (**Backlink found**, weekly digest by default): a listed page that had no link to you has one.

One message covers everything a round of checks found.

## How other sites are treated

Every listed page is on someone else's site. The checker reads that site's robots.txt first and keeps to it, `Crawl-delay` included, on every hop of a redirect. It opens one page at a time on each host, at most 2 a second, and a 401, a 403 or a bot challenge ends the checks of that host for the round. In the cloud its requests are signed as [CodoSEObot](web-bot-auth.md) and private addresses are refused.

## The public checker

The cloud also has a free page, `/dofollow-link-checker`, that runs the same check once for up to 20 pages without an account. Results are kept for 7 days.
