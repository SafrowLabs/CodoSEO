-- Backlinks (codoseo_core::backlink): pages on other sites that an owner says link to their site,
-- opened on a schedule to see whether the link is still there and still dofollow. And the public
-- checker's lookups: the same check, once, for a visitor without an account.
--
-- Two new, empty tables and three change kinds. Creating a table with a foreign key takes a SHARE
-- ROW EXCLUSIVE lock on the table it references (sites) for the moment the catalog is updated;
-- nothing is scanned, the new tables are empty.

CREATE TABLE backlinks (
    -- Ascending as listed: a plan's limit covers a site's first ones.
    id            bigint      GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    site_id       uuid        NOT NULL REFERENCES sites (id) ON DELETE CASCADE,
    -- The page on the other site.
    url           text        NOT NULL CHECK (octet_length(url) <= 2048),
    url_hash      bigint      NOT NULL,
    created_at    timestamptz NOT NULL DEFAULT now(),
    -- The last thing a check could tell; NULL until one could.
    state         text        CHECK (state IN ('dofollow', 'nofollow', 'missing', 'page_gone')),
    state_since   timestamptz,
    -- The link as last found (codoseo_core::backlink::FoundLink).
    link          jsonb       CHECK (link IS NULL OR octet_length(link::text) <= 16384),
    last_found_at timestamptz,
    -- Checks in a row that did not find it. A live link is lost at the second.
    misses        smallint    NOT NULL DEFAULT 0,
    -- Why the last check could not read the page; NULL when it could.
    note          text        CHECK (note IS NULL OR char_length(note) <= 300),
    -- Where the page redirected to on the last check, if it did.
    final_url     text        CHECK (final_url IS NULL OR octet_length(final_url) <= 2048),
    checked_at    timestamptz,
    next_check_at timestamptz NOT NULL DEFAULT now(),
    -- Set while a worker checks it.
    worker_id     text,
    claimed_at    timestamptz,
    UNIQUE (site_id, url_hash)
);
CREATE INDEX backlinks_due_idx ON backlinks (next_check_at) WHERE claimed_at IS NULL;
CREATE INDEX backlinks_claimed_idx ON backlinks (claimed_at) WHERE claimed_at IS NOT NULL;

-- One run of the public checker. Deleted after 7 days.
CREATE TABLE backlink_lookups (
    id                uuid        PRIMARY KEY DEFAULT gen_random_uuid(),
    created_at        timestamptz NOT NULL DEFAULT now(),
    -- The site's address, and the pages to read, in the order listed.
    site              text        NOT NULL CHECK (octet_length(site) <= 2048),
    pages             text[]      NOT NULL,
    -- {"0": BacklinkCheck, "1": ...} by the page's place in `pages`, filled in as they settle.
    results           jsonb       NOT NULL DEFAULT '{}',
    status            text        NOT NULL DEFAULT 'queued'
        CHECK (status IN ('queued', 'running', 'done', 'failed')),
    attempt           smallint    NOT NULL DEFAULT 0,
    started_at        timestamptz,
    finished_at       timestamptz,
    worker_id         text,
    -- The visitor's address, hashed with a salt that changes daily, for the limits.
    requester_ip_hash bytea
);
CREATE INDEX backlink_lookups_open_idx ON backlink_lookups (created_at)
    WHERE status IN ('queued', 'running');
CREATE INDEX backlink_lookups_ip_idx ON backlink_lookups (requester_ip_hash, created_at);

ALTER TYPE change_kind ADD VALUE 'backlink_lost';
ALTER TYPE change_kind ADD VALUE 'backlink_weakened';
ALTER TYPE change_kind ADD VALUE 'backlink_found';
