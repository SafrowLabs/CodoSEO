-- List checks ("list mode"): the owner lists URLs (usually a site's old addresses after a
-- migration) and the worker fetches exactly those, following each one's redirects.
--
-- A list check is not a crawl, so it lives in its own tables: nothing that reads `crawls`,
-- `pages` or `changes` (the latest crawl, change detection, scores and trends, alerts, digests,
-- exports, the API) can pick one up. Three new, empty tables and their indexes: a catalog change
-- on live data, nothing is rewritten.

CREATE TABLE list_checks (
  id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
  site_id UUID NOT NULL REFERENCES sites(id) ON DELETE CASCADE,
  -- Copied from sites.domain, so a list check and a crawl of the same domain never run at once
  -- (the worker's claim checks both tables).
  domain TEXT NOT NULL,
  -- 'cancelled': the owner stopped it; a running one keeps the results it had.
  status TEXT NOT NULL DEFAULT 'queued'
    CHECK (status IN ('queued', 'running', 'done', 'failed', 'cancelled')),
  -- 1 once a check left behind by a dead worker was queued again.
  attempt SMALLINT NOT NULL DEFAULT 0,
  url_count INT NOT NULL,
  created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  started_at TIMESTAMPTZ,
  finished_at TIMESTAMPTZ,
  heartbeat_at TIMESTAMPTZ,
  worker_id TEXT,
  -- Set when the owner cancels a running check: its worker stops at the next URL.
  cancel_requested_at TIMESTAMPTZ,
  -- {"done": N, "total": M} while it runs.
  progress JSONB,
  -- The counts behind the summary line (codoseo_core::list_check::ListSummary) once done.
  summary JSONB,
  failure_reason TEXT
);
-- One list check queued or running per site.
CREATE UNIQUE INDEX list_checks_one_active_idx ON list_checks (site_id)
  WHERE status IN ('queued', 'running');
-- One running per domain, as for crawls.
CREATE UNIQUE INDEX list_checks_running_domain_idx ON list_checks (domain)
  WHERE status = 'running';
CREATE INDEX list_checks_site_idx ON list_checks (site_id, created_at DESC);
CREATE INDEX list_checks_queued_idx ON list_checks (created_at) WHERE status = 'queued';

-- The listed URLs in the order given (n from 1), normalised, and what the check found for each
-- (codoseo_core::list_check::ListResult) once it ran. The uploaded file itself is never kept.
CREATE TABLE list_check_urls (
  check_id UUID NOT NULL REFERENCES list_checks(id) ON DELETE CASCADE,
  n INT NOT NULL,
  url TEXT NOT NULL,
  -- A codoseo_core::list_check::Verdict slug, for the filter.
  verdict TEXT,
  result JSONB,
  PRIMARY KEY (check_id, n)
);

-- Every list check an account starts, for the per-account hourly and daily caps and, by site,
-- the plan's manual allowance (a list check counts as a manual crawl; a refunded one does not).
-- Kept apart from list_checks, which only keeps the last few per site, so pruning never resets
-- a count. Rows older than 8 days (past the longest window) are dropped as new ones are
-- written. Deleting a site keeps its rows for the account's caps (site_id goes NULL), as site_verify_checks does.
CREATE TABLE list_check_starts (
  account_id UUID NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
  site_id UUID REFERENCES sites(id) ON DELETE SET NULL,
  -- The check it started.
  check_id UUID REFERENCES list_checks(id) ON DELETE SET NULL,
  at TIMESTAMPTZ NOT NULL DEFAULT now(),
  -- Set when the check was cancelled or given up before it ever ran: the start then no longer
  -- counts against the plan's manual allowance, but still counts toward the account's caps.
  refunded_at TIMESTAMPTZ
);
CREATE INDEX list_check_starts_account_idx ON list_check_starts (account_id, at);
CREATE INDEX list_check_starts_site_idx ON list_check_starts (site_id, at);
-- For the refund, and for ON DELETE SET NULL when checks are pruned or a site is deleted.
CREATE INDEX list_check_starts_check_idx ON list_check_starts (check_id);
