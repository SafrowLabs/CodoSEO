# Progress: crawl byte budget (fix/crawl-byte-budget)

Done (pushed, WIP commits):
- StopReason::SizeLimit, plain wording everywhere (crawls, audit, crawl settings, free audit, CLI, diff, SARIF via crawl_ran, MCP/API code size_limit).
- Run counts retained bytes (pages via PageRecord::retained_bytes, frontier pushes, edges, anchors, outbound targets + source pages, sitemap URLs, hash sets); stops at CrawlLimits::byte_allowance (max_bytes or pages x 64 KB, floor 16 MB). Post-crawl checks still run after SizeLimit.
- Worker: max_bytes = budget::crawl_allowance = min(pages x 64 KB, budget/4); memory budget falls back to /proc/meminfo MemTotal. Diff no longer clones pages.
- Caps: edges 1,000 per page of cap (dropped.edges), problem inlinks 200,000 (dropped.inlinks), robots Sitemap: seeds 50 (dropped.sitemap_seeds), hreflang address text 32 KB per page, sitemap discovery bytes <= allowance/4.
- Tests: crawler tests/crawl_budget.rs (hostile stops, ordinary unchanged, seeds cap, edges cap, ignored Pro-cap realistic run passed: 183 MB counted of 625 MB, peak 314 MB), checks site_checks inlink cap, worker size limit test (fixing), web sites_crawls wording test (not yet run).

Measurements (debug build, 8 connections):
- realistic high (300 links, 40 hreflang): 12.0 KB page record, 3.2 KB graph, 18.9 KB counted, 25.2 KB peak heap per page (1.33x counted)
- hostile after caps: 108 KB page record, ~200 KB counted, 1.66x peak/counted
- rankorg: median 14 internal links, p99 41; no hreflang.

Remaining: fix worker test, run web sites_crawls test, budget unit tests (--lib app), rankorg before/after, merge main, fmt, clippy, PR.
