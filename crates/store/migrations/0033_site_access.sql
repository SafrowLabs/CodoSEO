-- Getting into a site that isn't open to everyone yet (a staging address behind a password, a
-- preview behind a bypass header, a robots.txt that blocks every robot), and proof that the
-- account controls the site before the hosted crawler behaves differently toward it.
--
-- Verification lives on the site: a token the owner publishes on the site's own host (a file at
-- /.well-known/codoseo-verify.txt or a <meta name="codoseo-verify"> tag). Every column is new
-- and NULL to start, so this is a catalog change on live data.
ALTER TABLE sites
  ADD COLUMN verify_token TEXT,
  -- When the site first proved it; NULL while unverified (and again once the proof is gone).
  ADD COLUMN verified_at TIMESTAMPTZ,
  -- How: 'file' or 'meta'.
  ADD COLUMN verify_method TEXT,
  -- The last time the proof was seen (each crawl with access settings checks again).
  ADD COLUMN verify_seen_at TIMESTAMPTZ,
  -- The last check, whatever it found, and what went wrong with it.
  ADD COLUMN verify_checked_at TIMESTAMPTZ,
  ADD COLUMN verify_error TEXT;

-- The access settings (codoseo_core::access). The basic auth username and password and the
-- custom headers are one AES-256-GCM sealed JSON value (key derived from SECRET_KEY, bound to the
-- site ID), never stored in the clear and never shown back.
CREATE TABLE site_access (
  site_id UUID PRIMARY KEY REFERENCES sites(id) ON DELETE CASCADE,
  ignore_robots BOOLEAN NOT NULL DEFAULT false,
  -- A codoseo_core::access::UserAgentChoice slug.
  user_agent TEXT NOT NULL DEFAULT 'codoseobot',
  credentials_sealed BYTEA,
  updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

-- Every "Check now" an account starts, for the hourly cap across its sites. Rows older than a
-- day are dropped as new ones are written. The cap counts by account: deleting a site keeps its
-- rows (site_id goes NULL), so deleting and adding a site again doesn't reset it.
CREATE TABLE site_verify_checks (
  account_id UUID NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
  site_id UUID REFERENCES sites(id) ON DELETE SET NULL,
  at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX site_verify_checks_account_idx ON site_verify_checks (account_id, at);
