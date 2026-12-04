-- Two small additions, both catalog changes: nothing is scanned or rewritten.
--
-- Give up quickly rather than queue behind a long transaction (a finalize can hold its crawl row
-- for a while): every query on `crawls` would wait behind this migration's lock in the meantime.
-- On a timeout the migration fails whole, nothing is applied, and the deploy can simply be run
-- again.
SET LOCAL lock_timeout = '5s';

-- Times the stale sweep found the crawl's worker gone (killed hard: out of memory, a host
-- restart) and queued the crawl again. A worker that shuts down cleanly hands its crawl back
-- itself and is not counted. At 3 the crawl fails instead of looping (`crawl_queue`).
-- A constant default, so adding the column is catalog only (ACCESS EXCLUSIVE on `crawls`, held
-- for the length of this short transaction).
ALTER TABLE crawls ADD COLUMN stale_requeues smallint NOT NULL DEFAULT 0;

-- Finished crawls past a site's latest two whose per-page rows (pages, inlinks, broken targets,
-- structured items, site files, the link graph, the rendered sample's pages) are still to be
-- deleted. `finalize` adds them; a background task in the worker deletes the rows in small
-- batches and then the marker (`codoseo_store::prune`). The new, empty table's foreign key takes
-- a brief SHARE ROW EXCLUSIVE lock on `crawls` and validates nothing.
CREATE TABLE crawl_detail_prunes (
  crawl_id UUID PRIMARY KEY REFERENCES crawls(id) ON DELETE CASCADE,
  site_id UUID NOT NULL,
  queued_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
