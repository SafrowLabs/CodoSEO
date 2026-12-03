-- The rendered JavaScript sample (codoseo_render): after a monitored crawl, a few key pages are
-- rendered in headless Chrome and compared with their HTML as served. A sample is not a crawl and
-- its findings never count: nothing that reads `pages`, `changes` or a crawl's scores reads these
-- tables.
--
-- Three new, empty tables and their indexes, nothing else. Creating a table with a foreign key
-- takes a SHARE ROW EXCLUSIVE lock on the table it references (crawls, sites, accounts) for the
-- moment the catalog is updated; nothing is scanned or validated, since the new tables are empty.

-- One sample per crawl, queued when the crawl is done.
CREATE TABLE render_samples (
    id             uuid        PRIMARY KEY DEFAULT gen_random_uuid(),
    crawl_id       uuid        NOT NULL UNIQUE REFERENCES crawls (id) ON DELETE CASCADE,
    site_id        uuid        NOT NULL REFERENCES sites (id) ON DELETE CASCADE,
    -- Whose turn it is: the queue serves accounts in turn, one page at a time.
    account_id     uuid        NOT NULL REFERENCES accounts (id) ON DELETE CASCADE,
    -- Copied from crawls.domain.
    domain         text        NOT NULL,
    -- 0 for Pro and self-hosted, 1 for Lite (which counts as 0 once it has waited 10 minutes).
    tier           smallint    NOT NULL CHECK (tier IN (0, 1)),
    -- 'superseded': a newer crawl of the site queued its own sample. 'expired': not finished
    -- within 6 hours of being queued. Either way, pages already rendered are kept.
    status         text        NOT NULL DEFAULT 'queued'
        CHECK (status IN ('queued', 'running', 'done', 'failed', 'superseded', 'expired')),
    pages_total    smallint    NOT NULL CHECK (pages_total BETWEEN 1 AND 50),
    -- Pages rendered or failed so far.
    pages_done     smallint    NOT NULL DEFAULT 0,
    created_at     timestamptz NOT NULL DEFAULT now(),
    started_at     timestamptz,
    finished_at    timestamptz,
    -- Once settled: {"done": N, "failed": M, "findings": [8 counts, in CheckId::RENDER order]}.
    summary        jsonb,
    failure_reason text
);
CREATE INDEX render_samples_site_idx ON render_samples (site_id, created_at DESC);
-- For ON DELETE CASCADE from accounts.
CREATE INDEX render_samples_account_idx ON render_samples (account_id);
CREATE INDEX render_samples_active_idx ON render_samples (created_at)
    WHERE status IN ('queued', 'running');

-- The sampled pages in the order chosen (n from 1), and what rendering each one found
-- (codoseo_render::RenderResult, kept under 16 KB by the code; the check below is a backstop
-- with room for the spaces jsonb's text form adds). Kept for the latest two crawls of a site,
-- like the other per-page tables.
CREATE TABLE render_pages (
    sample_id    uuid        NOT NULL REFERENCES render_samples (id) ON DELETE CASCADE,
    n            smallint    NOT NULL CHECK (n >= 1),
    url          text        NOT NULL CHECK (octet_length(url) <= 2048),
    url_hash     bigint      NOT NULL,
    -- Copied from the sample, so one page per domain renders at a time without a join.
    domain       text        NOT NULL,
    status       text        NOT NULL DEFAULT 'queued'
        CHECK (status IN ('queued', 'running', 'done', 'failed', 'skipped')),
    -- 1 once a page left behind by a dead worker was queued again.
    attempt      smallint    NOT NULL DEFAULT 0,
    worker_id    text,
    started_at   timestamptz,
    heartbeat_at timestamptz,
    finished_at  timestamptz,
    -- One bit per render check, bit 0 for CheckId::RENDER's first (render_title_changed).
    findings     integer     NOT NULL DEFAULT 0,
    result       jsonb       CHECK (result IS NULL OR octet_length(result::text) <= 32768),
    error        text        CHECK (error IS NULL OR char_length(error) <= 200),
    PRIMARY KEY (sample_id, n)
);
-- One page per domain renders at a time.
CREATE UNIQUE INDEX render_pages_running_domain_idx ON render_pages (domain)
    WHERE status = 'running';
CREATE INDEX render_pages_queued_idx ON render_pages (sample_id, n) WHERE status = 'queued';
CREATE INDEX render_pages_running_idx ON render_pages (heartbeat_at) WHERE status = 'running';

-- When each account last had a page claimed, for taking turns.
CREATE TABLE render_accounts (
    account_id     uuid        PRIMARY KEY REFERENCES accounts (id) ON DELETE CASCADE,
    last_served_at timestamptz NOT NULL
);
