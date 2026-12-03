-- The rendered sample (0036), two small additions. Both are catalog changes on a table that is
-- empty until the feature is switched on: nothing is rewritten.
--
-- A crawl with no page the sample may take (none is an indexable HTML page robots.txt allows)
-- now gets a settled sample with 0 pages and a reason, so the audit can say so instead of
-- promising one forever. Re-adding the check scans render_samples, which is empty or tiny.
ALTER TABLE render_samples DROP CONSTRAINT render_samples_pages_total_check;
ALTER TABLE render_samples ADD CONSTRAINT render_samples_pages_total_check
    CHECK (pages_total BETWEEN 0 AND 50);

-- Pages of the sample that timed out or crashed the renderer, for the worker's circuit breaker,
-- kept with the sample so every worker (and a restarted one) counts the same.
ALTER TABLE render_samples ADD COLUMN lockups smallint NOT NULL DEFAULT 0;
