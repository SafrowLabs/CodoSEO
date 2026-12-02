-- Room for more page checks. A page's failing checks are one bit per check ID
-- (`codoseo_core::check::IssueBits`), stored as 64-bit words: `issues` keeps bits 0 to 63 as
-- before, and these hold bits 64 to 127, 128 to 191 and 192 to 255, so check IDs can go up to
-- 255. Each column is named after its first bit.
--
-- Existing rows keep `issues` exactly as written and read the new words as 0, which is what they
-- are: no check had an ID above 63. A constant default makes adding the columns a catalog-only
-- change (Postgres 11 and later): the table is not rewritten and the lock is held only for the
-- catalog update.
ALTER TABLE pages
  ADD COLUMN issues_64 BIGINT NOT NULL DEFAULT 0,
  ADD COLUMN issues_128 BIGINT NOT NULL DEFAULT 0,
  ADD COLUMN issues_192 BIGINT NOT NULL DEFAULT 0;
