-- The accessibility score of a crawl (`codoseo_checks::accessibility`), kept beside the SEO and
-- GEO scores so the score trend and the sites list can show it over time. Written by `finalize`
-- from the crawl's counts, and again when a policy change judges the newest crawl again.
--
-- NULL for every crawl finished before this column existed: nothing is backfilled, and those
-- crawls show no point for it. A nullable column with no default makes adding it a catalog-only
-- change: the table is not rewritten and the lock is held only for the catalog update.
ALTER TABLE crawls ADD COLUMN a11y_score SMALLINT;
