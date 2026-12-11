-- A fingerprint of each page's main text (`codoseo_core::simhash`), for the near_duplicate check:
-- pages whose fingerprints differ in few bits say nearly the same thing. Stored like
-- content_hash, as the 64 bits in a BIGINT.
--
-- NULL for a page with too little main text to fingerprint, and for every page stored before
-- this column existed. A nullable column with no default makes adding it a catalog-only change:
-- the table is not rewritten and the lock is held only for the catalog update.
ALTER TABLE pages ADD COLUMN content_simhash BIGINT;
