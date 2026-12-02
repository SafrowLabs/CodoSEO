Structured data task (branch feat/structured-data), progress note (not committed).
Done: core/structured (vocab 30.1 from schema.org, 2026-09-16; rich rules from Google docs read 2026-12-02),
crawler extraction (JSON-LD/Microdata/RDFa Lite), checks 85-89 (Notice), migration 0035, finalize COPY,
explorer Structured data tab + rich: filters, audit Rich results card, exports columns, docs/structured-data.md,
counts updated (90 SEO = 85+5, 99 total), merged origin/main (#87 #88), clippy clean, fmt done.
Measurements: rankorg SEO 89->88, GEO 97->97; budgetbytes SEO 89->89, GEO 75->75.
Bench (release, ms/page main->branch): budgetbytes 1.91->2.19, allbirds 2.61->2.77, eventbrite 0.81->0.89,
wendys microdata 0.83->1.26, synthetic 418KB listing 8.38->9.77. RESERVATION_PER_PAGE 1536->1792.
Screenshots: /data/workspace/codoseo-schema-shots/.
In flight: per-crate test runs. Remaining: web tests, app tests, PR via gh pr create.
PR opened: https://github.com/SafrowLabs/CodoSEO/pull/90. All per-crate tests passed; web suite passed.
Follow-up 1 done (commit "Structured data fixtures: synthetic..."): 7 synthetic fixtures replace the real pages; same findings; pushed.
Follow-up 2 waiting: PR #89 (crawl byte budget) not on main yet as of this check. When merged: merge origin/main, count
structured fields in PageRecord::retained_bytes + crawl-wide distinct item table, reconcile RESERVATION_PER_PAGE (mine 1792 vs #89 1536),
run crates/crawler/tests/crawl_budget.rs incl. ignored Pro-cap test, extend hostile-site test.
