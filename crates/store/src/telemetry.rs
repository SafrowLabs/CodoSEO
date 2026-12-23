//! Anonymous usage data from self-hosted installs (docs/telemetry.md), both ends of it: the
//! install builds a [`Ping`] once a day, and the hosted service keeps the newest one per install.
//!
//! [`Ping`] is everything that can be sent. It holds no domain, URL, email or address, and its
//! counts are ranges. The receiver refuses any field that isn't in it.

use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use time::{Date, Duration, OffsetDateTime};
use uuid::Uuid;

/// The current shape of [`Ping`].
pub const SCHEMA: u8 = 1;

/// New installs recorded in one day, at most. Anyone can post a made-up ID, so this bounds what
/// that can add; installs already known are always updated.
pub const NEW_INSTALLS_A_DAY: i64 = 500;

/// Days an install that went quiet is remembered.
pub const FORGET_AFTER_DAYS: i32 = 365;

/// The `instance_settings` row with the install's random ID as its value. `updated_at` is when
/// the ID was made or last used for a ping, so one row also says when the next is due.
const INSTALL_KEY: &str = "telemetry_install_id";
const ENABLED_KEY: &str = "telemetry_enabled";

/// A count as a range, so the number itself is never sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Range {
    #[serde(rename = "0")]
    None,
    #[serde(rename = "1")]
    One,
    #[serde(rename = "2-5")]
    To5,
    #[serde(rename = "6-20")]
    To20,
    #[serde(rename = "21-100")]
    To100,
    #[serde(rename = "101-1000")]
    To1000,
    #[serde(rename = "1001+")]
    Over1000,
}

impl Range {
    pub fn of(n: i64) -> Range {
        match n {
            ..=0 => Range::None,
            1 => Range::One,
            2..=5 => Range::To5,
            6..=20 => Range::To20,
            21..=100 => Range::To100,
            101..=1000 => Range::To1000,
            _ => Range::Over1000,
        }
    }

    /// As sent and stored.
    pub fn as_str(self) -> &'static str {
        match self {
            Range::None => "0",
            Range::One => "1",
            Range::To5 => "2-5",
            Range::To20 => "6-20",
            Range::To100 => "21-100",
            Range::To1000 => "101-1000",
            Range::Over1000 => "1001+",
        }
    }
}

/// What an install sends once a day, all of it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Ping {
    pub schema: u8,
    /// Random, made by the install. It says two pings came from the same install, nothing more.
    pub install_id: Uuid,
    pub version: String,
    pub os: String,
    pub arch: String,
    pub sites: Range,
    pub users: Range,
    /// Finished crawls in the last 30 days.
    pub crawls_30d: Range,
}

impl Ping {
    /// Why a received ping can't be used, if it can't. The text fields are free-form on the
    /// wire, so they are held to the short plain names a real build sends.
    pub fn problem(&self) -> Option<&'static str> {
        let plain = |s: &str, max: usize, extra: &str| {
            !s.is_empty()
                && s.len() <= max
                && s.chars()
                    .all(|c| c.is_ascii_alphanumeric() || extra.contains(c))
        };
        if self.schema != SCHEMA {
            Some("unknown schema")
        } else if self.install_id.get_version_num() != 4 {
            Some("install_id is not a random UUID")
        } else if !plain(&self.version, 32, ".-+") {
            Some("version is not a version")
        } else if !plain(&self.os, 16, "_") || !plain(&self.arch, 16, "_") {
            Some("os or arch is not a platform name")
        } else {
            None
        }
    }
}

// ---- the install's side ---------------------------------------------------------------------

/// Whether the owner left usage data on (on until they turn it off under Account).
pub async fn enabled(pool: &PgPool) -> Result<bool, sqlx::Error> {
    let v: Option<serde_json::Value> =
        sqlx::query_scalar("SELECT value FROM instance_settings WHERE key = $1")
            .bind(ENABLED_KEY)
            .fetch_optional(pool)
            .await?;
    Ok(v.and_then(|v| v.as_bool()).unwrap_or(true))
}

pub async fn set_enabled(pool: &PgPool, on: bool) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO instance_settings (key, value) VALUES ($1, $2) \
         ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value, updated_at = now()",
    )
    .bind(ENABLED_KEY)
    .bind(serde_json::Value::Bool(on))
    .execute(pool)
    .await?;
    Ok(())
}

/// The ping to send at `now`, if one is due: at most one a day, and the first a day after the
/// install first ran this, so the owner has a day to turn it off and a trial that is thrown away
/// is never counted. Taking it uses up the day, whether or not it then arrives, and with several
/// schedulers only one of them gets it.
pub async fn take_due(pool: &PgPool, now: OffsetDateTime) -> Result<Option<Ping>, sqlx::Error> {
    if !enabled(pool).await? {
        return Ok(None);
    }
    let due: Option<serde_json::Value> = sqlx::query_scalar(
        "UPDATE instance_settings SET updated_at = $2 \
         WHERE key = $1 AND updated_at <= $2 - interval '1 day' RETURNING value",
    )
    .bind(INSTALL_KEY)
    .bind(now)
    .fetch_optional(pool)
    .await?;
    let Some(id) = due.and_then(parse_id) else {
        sqlx::query(
            "INSERT INTO instance_settings (key, value, updated_at) VALUES ($1, $2, $3) \
             ON CONFLICT (key) DO NOTHING",
        )
        .bind(INSTALL_KEY)
        .bind(serde_json::Value::String(Uuid::new_v4().to_string()))
        .bind(now)
        .execute(pool)
        .await?;
        return Ok(None);
    };
    build(pool, id, now).await.map(Some)
}

/// What a ping sent at `now` would say, for the Account page. The ID is nil until the scheduler
/// has made one.
pub async fn preview(pool: &PgPool, now: OffsetDateTime) -> Result<Ping, sqlx::Error> {
    let id: Option<serde_json::Value> =
        sqlx::query_scalar("SELECT value FROM instance_settings WHERE key = $1")
            .bind(INSTALL_KEY)
            .fetch_optional(pool)
            .await?;
    build(pool, id.and_then(parse_id).unwrap_or_default(), now).await
}

fn parse_id(value: serde_json::Value) -> Option<Uuid> {
    value.as_str().and_then(|s| s.parse().ok())
}

async fn build(pool: &PgPool, install_id: Uuid, now: OffsetDateTime) -> Result<Ping, sqlx::Error> {
    let (sites, users, crawls): (i64, i64, i64) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM sites WHERE account_id IS NOT NULL), \
                (SELECT count(*) FROM accounts), \
                (SELECT count(*) FROM crawls \
                  WHERE status = 'done' AND finished_at > $1 - interval '30 days')",
    )
    .bind(now)
    .fetch_one(pool)
    .await?;
    Ok(Ping {
        schema: SCHEMA,
        install_id,
        version: env!("CARGO_PKG_VERSION").to_owned(),
        os: std::env::consts::OS.to_owned(),
        arch: std::env::consts::ARCH.to_owned(),
        sites: Range::of(sites),
        users: Range::of(users),
        crawls_30d: Range::of(crawls),
    })
}

// ---- the hosted service's side --------------------------------------------------------------

/// Keeps `ping` as what its install last said. A second one on the same day changes nothing, and
/// a new install past [`NEW_INSTALLS_A_DAY`] is dropped. Returns whether a row was written.
pub async fn record(pool: &PgPool, ping: &Ping, today: Date) -> Result<bool, sqlx::Error> {
    let done = sqlx::query(
        "INSERT INTO telemetry_installs AS t \
           (install_id, first_seen, last_seen, version, os, arch, sites, users, crawls_30d) \
         SELECT $1, $2, $2, $3, $4, $5, $6, $7, $8 \
         WHERE EXISTS (SELECT 1 FROM telemetry_installs WHERE install_id = $1) \
            OR (SELECT count(*) FROM telemetry_installs WHERE first_seen = $2) < $9 \
         ON CONFLICT (install_id) DO UPDATE SET last_seen = EXCLUDED.last_seen, \
           version = EXCLUDED.version, os = EXCLUDED.os, arch = EXCLUDED.arch, \
           sites = EXCLUDED.sites, users = EXCLUDED.users, crawls_30d = EXCLUDED.crawls_30d \
         WHERE t.last_seen < EXCLUDED.last_seen",
    )
    .bind(ping.install_id)
    .bind(today)
    .bind(&ping.version)
    .bind(&ping.os)
    .bind(&ping.arch)
    .bind(ping.sites.as_str())
    .bind(ping.users.as_str())
    .bind(ping.crawls_30d.as_str())
    .bind(NEW_INSTALLS_A_DAY)
    .execute(pool)
    .await?;
    Ok(done.rows_affected() == 1)
}

/// Forgets installs not heard from for [`FORGET_AFTER_DAYS`].
pub(crate) async fn forget_quiet(pool: &PgPool) -> Result<u64, sqlx::Error> {
    let done = sqlx::query("DELETE FROM telemetry_installs WHERE last_seen < current_date - $1")
        .bind(FORGET_AFTER_DAYS)
        .execute(pool)
        .await?;
    Ok(done.rows_affected())
}

/// The installs heard from lately, for the admin page.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InstallStats {
    pub active_7d: i64,
    pub active_30d: i64,
    /// First heard from in the last 30 days.
    pub new_30d: i64,
    /// The installs active in the last 30 days by version, platform and number of sites: the ten
    /// most common of each, most common first.
    pub versions: Vec<(String, i64)>,
    pub platforms: Vec<(String, i64)>,
    pub sites: Vec<(String, i64)>,
}

pub async fn install_stats(pool: &PgPool, today: Date) -> Result<InstallStats, sqlx::Error> {
    let week = today - Duration::days(7);
    let month = today - Duration::days(30);
    let (active_7d, active_30d, new_30d): (i64, i64, i64) = sqlx::query_as(
        "SELECT count(*) FILTER (WHERE last_seen > $1), count(*), \
                count(*) FILTER (WHERE first_seen > $2) \
         FROM telemetry_installs WHERE last_seen > $2",
    )
    .bind(week)
    .bind(month)
    .fetch_one(pool)
    .await?;
    Ok(InstallStats {
        active_7d,
        active_30d,
        new_30d,
        versions: common(pool, "version", month).await?,
        platforms: common(pool, "os || ' ' || arch", month).await?,
        sites: common(pool, "sites", month).await?,
    })
}

/// The ten most common values of `expr`, which is always one of the literals above.
async fn common(
    pool: &PgPool,
    expr: &'static str,
    since: Date,
) -> Result<Vec<(String, i64)>, sqlx::Error> {
    let sql = format!(
        "SELECT {expr}, count(*) FROM telemetry_installs WHERE last_seen > $1 \
         GROUP BY 1 ORDER BY 2 DESC, 1 LIMIT 10"
    );
    sqlx::query_as(&sql).bind(since).fetch_all(pool).await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ping() -> Ping {
        Ping {
            schema: SCHEMA,
            install_id: Uuid::new_v4(),
            version: "0.1.0-rc.1".into(),
            os: "linux".into(),
            arch: "x86_64".into(),
            sites: Range::To5,
            users: Range::One,
            crawls_30d: Range::To100,
        }
    }

    #[test]
    fn counts_are_sent_as_ranges() {
        for (n, range) in [
            (0, "0"),
            (1, "1"),
            (2, "2-5"),
            (5, "2-5"),
            (6, "6-20"),
            (20, "6-20"),
            (21, "21-100"),
            (100, "21-100"),
            (101, "101-1000"),
            (1000, "101-1000"),
            (1001, "1001+"),
        ] {
            assert_eq!(Range::of(n).as_str(), range, "{n}");
            // The stored text and the wire format are the same.
            assert_eq!(serde_json::to_value(Range::of(n)).unwrap(), range, "{n}");
        }
    }

    #[test]
    fn a_ping_with_anything_else_in_it_is_refused() {
        let mut v = serde_json::to_value(ping()).unwrap();
        assert!(serde_json::from_value::<Ping>(v.clone()).is_ok());
        v["host"] = "seo.example.com".into();
        assert!(serde_json::from_value::<Ping>(v).is_err());

        let mut exact = serde_json::to_value(ping()).unwrap();
        exact["sites"] = 37.into();
        assert!(serde_json::from_value::<Ping>(exact).is_err());
    }

    #[test]
    fn only_plausible_values_are_accepted() {
        assert_eq!(ping().problem(), None);
        let long = "1".repeat(33);
        for bad in [
            Ping {
                schema: 2,
                ..ping()
            },
            Ping {
                install_id: Uuid::nil(),
                ..ping()
            },
            Ping {
                version: "<b>1</b>".into(),
                ..ping()
            },
            Ping {
                version: long,
                ..ping()
            },
            Ping {
                os: String::new(),
                ..ping()
            },
            Ping {
                arch: "me@example.com".into(),
                ..ping()
            },
        ] {
            assert!(bad.problem().is_some(), "{bad:?}");
        }
    }
}
