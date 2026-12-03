-- What stays of a no-signup audit after the daily cleanup deletes it (7 days, unclaimed): the
-- website and the headline numbers of its last crawl. The report itself, its pages and the
-- visitor's address hash all go with the site; this row has nothing about who asked.
CREATE TABLE audit_records (
  -- The deleted site's id, so one audit is only ever recorded once.
  site_id UUID PRIMARY KEY,
  domain TEXT NOT NULL,
  start_url TEXT NOT NULL,
  -- 'web' | 'agent', as on the quick crawl.
  source TEXT,
  -- The last crawl's status; NULL when the site never had a crawl.
  status TEXT,
  health_score SMALLINT,
  checks_passed SMALLINT,
  checks_total SMALLINT,
  pages BIGINT,
  audited_at TIMESTAMPTZ NOT NULL,
  recorded_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX audit_records_domain_idx ON audit_records (domain);
CREATE INDEX audit_records_audited_at_idx ON audit_records (audited_at DESC);
