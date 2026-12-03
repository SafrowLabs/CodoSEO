-- Structured data (codoseo_core::structured): what each page marks up with Schema.org and
-- whether Google can use it for rich results.
--
-- On pages, three integers: `structured` packs the problem and format flags (low 16 bits,
-- StructuredFlags) with the number of items found (high 16 bits); `rich_found` and
-- `rich_eligible` have one bit per rich result feature (codoseo_core::structured::Feature) the
-- page has and the ones it has every required property for. Existing rows read 0, nothing
-- flagged; a crawl stored before this did not read structured data at all, which the crawl's
-- recorded checks (summary.checks_through) tell apart from "none found". Constant defaults make
-- adding the columns a catalog-only change (Postgres 11 and later): the table is not rewritten
-- and the lock is held only for the catalog update.
ALTER TABLE pages ADD COLUMN structured INTEGER NOT NULL DEFAULT 0;
ALTER TABLE pages ADD COLUMN rich_found INTEGER NOT NULL DEFAULT 0;
ALTER TABLE pages ADD COLUMN rich_eligible INTEGER NOT NULL DEFAULT 0;

-- Each page's structured data items for the URL explorer's page detail: the format, the types,
-- the rich result features the item is for and is eligible for, and the problems found (a JSON
-- array of codoseo_core::structured::Problem, at most 16, `more_problems` counting the rest).
-- At most 20 items per page and 20,000 per crawl are kept; the page columns above still count
-- every page. Kept for the latest two crawls of a site, like the other per-page tables.
CREATE TABLE structured_items (
    crawl_id      uuid     NOT NULL REFERENCES crawls (id) ON DELETE CASCADE,
    from_url_hash bigint   NOT NULL,
    -- The item's place on the page, from 0.
    position      smallint NOT NULL,
    -- `json_ld`, `microdata` or `rdfa`.
    format        text     NOT NULL,
    -- Its Schema.org types, comma-separated; empty for markup that belongs to no item.
    types         text     NOT NULL,
    features      integer  NOT NULL,
    eligible      integer  NOT NULL,
    problems      jsonb    NOT NULL,
    more_problems smallint NOT NULL DEFAULT 0
);

CREATE INDEX structured_items_page_idx ON structured_items (crawl_id, from_url_hash);
