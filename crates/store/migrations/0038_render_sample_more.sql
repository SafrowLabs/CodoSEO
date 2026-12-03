-- The rendered sample (0036), three small additions. All are catalog changes on tables that are
-- empty until the feature is switched on: nothing is rewritten (a constant default is catalog only).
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

-- Times the renderer became unavailable while rendering the page (the browser could not set the
-- render up, or its proxy failed), counted on the page so every worker, and a restarted one,
-- counts the same; at 3 the page fails. A browser that doesn't answer before a render starts is
-- not counted against any page.
ALTER TABLE render_pages ADD COLUMN unavailable smallint NOT NULL DEFAULT 0;
