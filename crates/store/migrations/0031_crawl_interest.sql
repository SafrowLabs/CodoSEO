-- Who asked for crawls bigger than the Pro plan's page cap, or for pages that need JavaScript
-- to render. Neither exists yet: these rows measure demand before either is built. One row per
-- address (its canonical form); asking again updates the row. The address was given
-- voluntarily, so a signed-in person's row goes with their account.
CREATE TABLE crawl_interest (
  id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
  account_id UUID REFERENCES accounts(id) ON DELETE CASCADE,
  -- As typed (or the account's), for replying.
  email TEXT NOT NULL,
  -- The deduplication key, the same canonical form accounts are found by.
  email_canonical TEXT NOT NULL UNIQUE,
  wants_bigger BOOLEAN NOT NULL,
  wants_js BOOLEAN NOT NULL,
  -- Roughly how many pages, when they said.
  size_bucket TEXT CHECK (size_bucket IN ('10k_50k', '50k_250k', '250k_plus')),
  note TEXT CHECK (char_length(note) <= 500),
  -- Where the form was opened from: `pricing`, `billing`, `account`, `audit` or `direct`.
  source TEXT NOT NULL,
  -- The account's plan when it asked; NULL for a visitor who wasn't signed in.
  plan plan,
  -- A signed-out visitor's daily-salted address hash (as on crawls), for the per-client cap.
  requester_ip_hash BYTEA,
  created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  CHECK (wants_bigger OR wants_js)
);

CREATE INDEX crawl_interest_account_idx ON crawl_interest (account_id);
CREATE INDEX crawl_interest_ip_idx ON crawl_interest (requester_ip_hash, updated_at)
  WHERE requester_ip_hash IS NOT NULL;
