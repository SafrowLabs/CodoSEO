-- Problems found in a page's response headers and raw HTML that the newer checks read
-- (`codoseo_core::page::PageFlags`): missing security headers, an insecure form, unsafe or
-- protocol-relative links, a second meta description, a title or description outside the head,
-- headings out of order. One bit per problem, set only when the page has it.
--
-- Existing rows read 0, "no problem found", so a crawl stored before this never shows these
-- issues; its issue bits (`issues`, `issues_64`) already say which checks it failed. A constant
-- default makes adding the column a catalog-only change (Postgres 11 and later): the table is
-- not rewritten and the lock is held only for the catalog update.
ALTER TABLE pages ADD COLUMN page_flags INTEGER NOT NULL DEFAULT 0;
