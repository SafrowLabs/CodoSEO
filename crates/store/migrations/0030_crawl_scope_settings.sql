-- Per-site crawl settings: which URLs a crawl of the site fetches (paths to skip, paths to keep
-- to, click depth, query parameters to drop, subdomains) and how fast
-- (`codoseo_core::crawl_settings::CrawlSettings` as JSON). They live in `sites.crawl_settings`,
-- which every crawl of the site already reads; a save merges its keys over the stored object, so
-- keys it doesn't own (`max_pages`) stay. That merge needs an object, so the column must hold one.
UPDATE sites SET crawl_settings = '{}'::jsonb WHERE jsonb_typeof(crawl_settings) <> 'object';

ALTER TABLE sites
  ADD CONSTRAINT sites_crawl_settings_object CHECK (jsonb_typeof(crawl_settings) = 'object');

COMMENT ON COLUMN sites.crawl_settings IS
  'The owner''s crawl settings (codoseo_core::crawl_settings::CrawlSettings); {} crawls with the defaults.';
