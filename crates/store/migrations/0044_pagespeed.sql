-- Page speed (codoseo_core::pagespeed): after a monitored crawl, its main pages are tested with
-- Google PageSpeed Insights, which runs Lighthouse on Google's side and adds the Chrome UX
-- Report's field data. Only on an install with a PageSpeed Insights key (CODOSEO_PSI_KEY); the
-- tables stay empty otherwise. The speed score never counts toward the SEO health score.
--
-- Three new, empty tables, a nullable column and two change kinds. Creating a table with a
-- foreign key takes a SHARE ROW EXCLUSIVE lock on the table it references (crawls, sites,
-- accounts) for the moment the catalog is updated; nothing is scanned, the new tables are empty.
-- A nullable column with no default is a catalog-only change.

-- One run per crawl, queued when the crawl is done.
CREATE TABLE psi_runs (
    id          uuid        PRIMARY KEY DEFAULT gen_random_uuid(),
    crawl_id    uuid        NOT NULL UNIQUE REFERENCES crawls (id) ON DELETE CASCADE,
    site_id     uuid        NOT NULL REFERENCES sites (id) ON DELETE CASCADE,
    account_id  uuid        NOT NULL REFERENCES accounts (id) ON DELETE CASCADE,
    -- 'superseded': a newer crawl of the site queued its own run before this one finished.
    status      text        NOT NULL DEFAULT 'queued'
        CHECK (status IN ('queued', 'done', 'superseded')),
    created_at  timestamptz NOT NULL DEFAULT now(),
    finished_at timestamptz,
    -- The mean mobile Performance score of the run's tests (codoseo_core::pagespeed::summary_score).
    score       smallint    CHECK (score IS NULL OR score BETWEEN 0 AND 100)
);
CREATE INDEX psi_runs_site_idx ON psi_runs (site_id, created_at DESC);
-- For ON DELETE CASCADE from accounts.
CREATE INDEX psi_runs_account_idx ON psi_runs (account_id);

-- One test of one URL on one device. The scores are 0 to 100; the lab values are what
-- Lighthouse measured (milliseconds, CLS unitless); `field` is the Chrome UX Report's data for
-- the URL and for its origin ({"url": FieldData?, "origin": FieldData?}); `opportunities` the
-- top suggestions with their estimated savings.
CREATE TABLE psi_results (
    run_id         uuid        NOT NULL REFERENCES psi_runs (id) ON DELETE CASCADE,
    -- The page's place in the run, home page first (1).
    n              smallint    NOT NULL CHECK (n >= 1),
    strategy       text        NOT NULL CHECK (strategy IN ('mobile', 'desktop')),
    url            text        NOT NULL CHECK (octet_length(url) <= 2048),
    url_hash       bigint      NOT NULL,
    status         text        NOT NULL DEFAULT 'queued'
        CHECK (status IN ('queued', 'running', 'done', 'failed')),
    attempt        smallint    NOT NULL DEFAULT 0,
    worker_id      text,
    started_at     timestamptz,
    -- When Google ran the test. A result reused from a test under 24 hours old keeps that
    -- test's time, and `reused` says so.
    fetched_at     timestamptz,
    reused         boolean     NOT NULL DEFAULT false,
    performance    smallint,
    accessibility  smallint,
    best_practices smallint,
    seo            smallint,
    lcp_ms         integer,
    cls            real,
    tbt_ms         integer,
    fcp_ms         integer,
    si_ms          integer,
    field          jsonb       CHECK (field IS NULL OR octet_length(field::text) <= 4096),
    opportunities  jsonb       CHECK (opportunities IS NULL OR octet_length(opportunities::text) <= 8192),
    error          text        CHECK (error IS NULL OR char_length(error) <= 300),
    PRIMARY KEY (run_id, n, strategy)
);
CREATE INDEX psi_results_queued_idx ON psi_results (run_id, n) WHERE status = 'queued';
CREATE INDEX psi_results_running_idx ON psi_results (started_at) WHERE status = 'running';
-- The 24-hour reuse: the newest test of a URL on a device.
CREATE INDEX psi_results_reuse_idx ON psi_results (url_hash, strategy, fetched_at DESC)
    WHERE status = 'done';

-- Calls to the API per UTC day and account, for the install's daily budget and each account's
-- share of it. Rows older than a week are deleted.
CREATE TABLE psi_usage (
    day        date    NOT NULL,
    account_id uuid    NOT NULL,
    calls      integer NOT NULL DEFAULT 0,
    PRIMARY KEY (day, account_id)
);

-- The crawl's speed score, for the score trend (the run's `score`, copied when it settles).
ALTER TABLE crawls ADD COLUMN speed_score SMALLINT;

ALTER TYPE change_kind ADD VALUE 'speed_vital_failed';
ALTER TYPE change_kind ADD VALUE 'speed_performance_dropped';
