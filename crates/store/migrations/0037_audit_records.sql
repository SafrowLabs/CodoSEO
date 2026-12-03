-- What stays of a no-signup audit after the daily cleanup deletes it (7 days, unclaimed): the
-- website and the headline numbers of its last crawl. The report itself, its pages and the
-- visitor's address hash all go with the site; this row has nothing about who asked.
CREATE TABLE audit_records (
  id BIGSERIAL PRIMARY KEY,
  -- The deleted site's id, so one audit is only ever recorded once. NULL on the rows rebuilt
  -- from `events` below, where only the crawl's id was known.
  site_id UUID UNIQUE,
  -- The site's last crawl; NULL when it never had one.
  crawl_id UUID UNIQUE,
  domain TEXT NOT NULL,
  -- NULL on the rebuilt rows: the event kept the domain, not the address that was typed.
  start_url TEXT,
  -- 'web' | 'agent', as on the quick crawl.
  source TEXT,
  -- The last crawl's status; NULL when there was no crawl, or (rebuilt rows) when it is not
  -- known to have finished.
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

-- Audits the cleanup deleted before this table existed. Each one left an `audit_started` event
-- with its crawl id and domain, and an `audit_finished` event with its score if it finished;
-- nothing prunes `events`. An audit whose crawl still exists is either claimed (the account's
-- own history now) or not yet 7 days old (the cleanup records it when it deletes it).
INSERT INTO audit_records (crawl_id, domain, source, status, health_score, audited_at)
SELECT DISTINCT ON (s.payload ->> 'crawl_id')
       (s.payload ->> 'crawl_id')::uuid,
       s.payload ->> 'domain',
       COALESCE(s.payload ->> 'source', 'web'),
       CASE WHEN f.id IS NOT NULL THEN 'done' END,
       CASE WHEN f.payload ->> 'score' ~ '^[0-9]{1,3}$' THEN (f.payload ->> 'score')::smallint END,
       s.created_at
FROM events s
LEFT JOIN events f
  ON f.kind = 'audit_finished' AND f.payload ->> 'crawl_id' = s.payload ->> 'crawl_id'
WHERE s.kind = 'audit_started'
  AND s.payload ->> 'outcome' = 'started'
  AND COALESCE(s.payload ->> 'domain', '') <> ''
  AND s.payload ->> 'crawl_id'
      ~ '^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$'
  AND NOT EXISTS (SELECT 1 FROM crawls c WHERE c.id::text = s.payload ->> 'crawl_id')
ORDER BY s.payload ->> 'crawl_id', s.created_at, f.id;
