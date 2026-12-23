-- Self-hosted installs that send the daily anonymous usage data (codoseo_store::telemetry::Ping,
-- docs/telemetry.md). Only the hosted service fills this; it stays empty everywhere else. One row
-- per install, with what it last said. Days rather than times, ranges rather than counts, and no
-- address of any kind: nothing here says who runs an install.
CREATE TABLE telemetry_installs (
    install_id uuid PRIMARY KEY,
    first_seen date NOT NULL,
    last_seen  date NOT NULL,
    version    text NOT NULL,
    os         text NOT NULL,
    arch       text NOT NULL,
    -- codoseo_store::telemetry::Range values.
    sites      text NOT NULL,
    users      text NOT NULL,
    crawls_30d text NOT NULL
);
-- The installs active lately, and the ones to forget.
CREATE INDEX telemetry_installs_last_seen_idx ON telemetry_installs (last_seen);
-- The cap on new installs in a day.
CREATE INDEX telemetry_installs_first_seen_idx ON telemetry_installs (first_seen);
