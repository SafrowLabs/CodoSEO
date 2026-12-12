-- What the accessibility checks found in each page's raw HTML (`codoseo_core::page::A11yCounts`):
-- counts per problem and a few example elements, as JSON. The a11y_* checks' issue bits are
-- stored with the others; this keeps the detail behind them.
--
-- NULL for a page with none of these problems, for non-HTML pages, and for every page stored
-- before this column existed. A nullable column with no default makes adding it a catalog-only
-- change: the table is not rewritten and the lock is held only for the catalog update.
ALTER TABLE pages ADD COLUMN a11y JSONB;
