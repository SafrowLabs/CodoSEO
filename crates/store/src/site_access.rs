//! A site's access settings (basic auth, custom headers, robots.txt ignored for crawling, a user
//! agent preset) and the proof that its account controls it.
//!
//! The credentials (username, password, header names and values) are one sealed value
//! ([`AccessKey`], bound to the site ID) in `site_access.credentials_sealed`. They are opened only
//! to send them (the worker, a verification check) and to list what is saved (the username and the
//! header names) on the settings screen; nothing here returns them in a form meant for display.
//!
//! Every function the web side calls takes the account ID, so one account can never read or
//! change another's: a miss is `None` or `false`, which the web side turns into a 404.

use codoseo_core::access::{Credentials, UserAgentChoice};
use codoseo_notify::AccessKey;
use sqlx::PgPool;
use time::OffsetDateTime;
use uuid::Uuid;

/// Whether a site is verified, and how its last check went.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Verification {
    /// The code to publish; `None` until the settings screen first asks for one.
    pub token: Option<String>,
    /// When the site first proved it; `None` while unverified.
    pub verified_at: Option<OffsetDateTime>,
    /// `file` or `meta`.
    pub method: Option<String>,
    /// The last time the proof was seen.
    pub seen_at: Option<OffsetDateTime>,
    /// The last check, whatever it found.
    pub checked_at: Option<OffsetDateTime>,
    /// What the last check found wrong, in the owner's words.
    pub error: Option<String>,
}

impl Verification {
    pub fn is_verified(&self) -> bool {
        self.verified_at.is_some()
    }
}

/// The credentials as stored.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum SavedCredentials {
    #[default]
    None,
    Readable(Credentials),
    /// Sealed with another `SECRET_KEY`, or damaged: they can't be used and must be entered again.
    Unreadable,
}

impl SavedCredentials {
    /// The usable credentials; empty when none are saved or they can't be read.
    pub fn usable(&self) -> Credentials {
        match self {
            SavedCredentials::Readable(c) => c.clone(),
            _ => Credentials::default(),
        }
    }

    pub fn is_none(&self) -> bool {
        matches!(self, SavedCredentials::None)
    }
}

/// A site's access settings and verification.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SiteAccess {
    pub ignore_robots: bool,
    pub user_agent: UserAgentChoice,
    pub credentials: SavedCredentials,
    pub verification: Verification,
}

impl SiteAccess {
    /// Nothing that would change a crawl is saved.
    pub fn is_empty(&self) -> bool {
        !self.ignore_robots
            && self.user_agent == UserAgentChoice::Codoseobot
            && match &self.credentials {
                SavedCredentials::None => true,
                SavedCredentials::Readable(c) => c.is_empty(),
                SavedCredentials::Unreadable => false,
            }
    }
}

#[derive(sqlx::FromRow)]
struct Row {
    verify_token: Option<String>,
    verified_at: Option<OffsetDateTime>,
    verify_method: Option<String>,
    verify_seen_at: Option<OffsetDateTime>,
    verify_checked_at: Option<OffsetDateTime>,
    verify_error: Option<String>,
    ignore_robots: Option<bool>,
    user_agent: Option<String>,
    credentials_sealed: Option<Vec<u8>>,
}

const SELECT: &str = "SELECT s.verify_token, s.verified_at, s.verify_method, s.verify_seen_at, \
            s.verify_checked_at, s.verify_error, a.ignore_robots, a.user_agent, \
            a.credentials_sealed \
     FROM sites s LEFT JOIN site_access a ON a.site_id = s.id";

fn from_row(key: &AccessKey, site_id: Uuid, r: Row) -> SiteAccess {
    let credentials = match r.credentials_sealed {
        None => SavedCredentials::None,
        Some(bytes) => key
            .open(&bytes, site_id.as_bytes())
            .ok()
            .and_then(|plain| Credentials::from_sealed_json(&plain))
            .map_or(SavedCredentials::Unreadable, SavedCredentials::Readable),
    };
    SiteAccess {
        ignore_robots: r.ignore_robots.unwrap_or(false),
        user_agent: r
            .user_agent
            .as_deref()
            .and_then(UserAgentChoice::from_slug)
            .unwrap_or_default(),
        credentials,
        verification: Verification {
            token: r.verify_token,
            verified_at: r.verified_at,
            method: r.verify_method,
            seen_at: r.verify_seen_at,
            checked_at: r.verify_checked_at,
            error: r.verify_error,
        },
    }
}

/// One of the account's sites' access settings. `None` when the site doesn't exist or belongs to
/// someone else.
pub async fn get(
    pool: &PgPool,
    key: &AccessKey,
    account_id: Uuid,
    site_id: Uuid,
) -> Result<Option<SiteAccess>, sqlx::Error> {
    let row: Option<Row> =
        sqlx::query_as(&format!("{SELECT} WHERE s.id = $1 AND s.account_id = $2"))
            .bind(site_id)
            .bind(account_id)
            .fetch_optional(pool)
            .await?;
    Ok(row.map(|r| from_row(key, site_id, r)))
}

/// A site's access settings, for the worker about to crawl it (owned sites only: a no-signup
/// audit's site has no account and gets the defaults).
pub async fn for_crawl(
    pool: &PgPool,
    key: &AccessKey,
    site_id: Uuid,
) -> Result<SiteAccess, sqlx::Error> {
    let row: Option<Row> = sqlx::query_as(&format!(
        "{SELECT} WHERE s.id = $1 AND s.account_id IS NOT NULL"
    ))
    .bind(site_id)
    .fetch_optional(pool)
    .await?;
    Ok(row.map(|r| from_row(key, site_id, r)).unwrap_or_default())
}

/// Whether `site_id` is verified, as last recorded (no check is made).
pub async fn is_verified(pool: &PgPool, site_id: Uuid) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar("SELECT verified_at IS NOT NULL FROM sites WHERE id = $1")
        .bind(site_id)
        .fetch_optional(pool)
        .await
        .map(|v| v.unwrap_or(false))
}

/// Saves one of the account's sites' access settings, sealing `credentials` to the site. The
/// caller validates first. False when the site doesn't exist or belongs to someone else.
pub async fn save(
    pool: &PgPool,
    key: &AccessKey,
    account_id: Uuid,
    site_id: Uuid,
    ignore_robots: bool,
    user_agent: UserAgentChoice,
    credentials: &Credentials,
) -> Result<bool, sqlx::Error> {
    let sealed = (!credentials.is_empty())
        .then(|| key.seal(&credentials.to_sealed_json(), site_id.as_bytes()));
    let done = sqlx::query(
        "INSERT INTO site_access (site_id, ignore_robots, user_agent, credentials_sealed) \
         SELECT id, $3, $4, $5 FROM sites WHERE id = $1 AND account_id = $2 \
         ON CONFLICT (site_id) DO UPDATE SET ignore_robots = EXCLUDED.ignore_robots, \
           user_agent = EXCLUDED.user_agent, credentials_sealed = EXCLUDED.credentials_sealed, \
           updated_at = now()",
    )
    .bind(site_id)
    .bind(account_id)
    .bind(ignore_robots)
    .bind(user_agent.slug())
    .bind(sealed)
    .execute(pool)
    .await?;
    Ok(done.rows_affected() == 1)
}

/// The site's verification code, `fresh` stored first when it has none. `None` when the site
/// doesn't exist or belongs to someone else.
pub async fn ensure_token(
    pool: &PgPool,
    account_id: Uuid,
    site_id: Uuid,
    fresh: &str,
) -> Result<Option<String>, sqlx::Error> {
    sqlx::query_scalar(
        "UPDATE sites SET verify_token = COALESCE(verify_token, $3) \
         WHERE id = $1 AND account_id = $2 RETURNING verify_token",
    )
    .bind(site_id)
    .bind(account_id)
    .bind(fresh)
    .fetch_optional(pool)
    .await
    .map(Option::flatten)
}

/// What a verification check found, to record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CheckResult {
    /// The proof is there (`file` or `meta`).
    Proved(&'static str),
    /// The site answered and the proof is gone, or was never there: the site is (again)
    /// unverified.
    Missing(String),
    /// Nothing could be judged (the site didn't answer): verification stays as it was.
    Inconclusive(String),
}

/// Records a check of `site_id` (any site: the worker's checks have no account to hand; the web
/// side looks the site up by account first).
pub async fn record_check(
    pool: &PgPool,
    site_id: Uuid,
    result: &CheckResult,
) -> Result<(), sqlx::Error> {
    let q = match result {
        CheckResult::Proved(method) => sqlx::query(
            "UPDATE sites SET verified_at = COALESCE(verified_at, now()), verify_method = $2, \
               verify_seen_at = now(), verify_checked_at = now(), verify_error = NULL \
             WHERE id = $1",
        )
        .bind(site_id)
        .bind(*method),
        CheckResult::Missing(why) => sqlx::query(
            "UPDATE sites SET verified_at = NULL, verify_method = NULL, \
               verify_checked_at = now(), verify_error = $2 WHERE id = $1",
        )
        .bind(site_id)
        .bind(why),
        CheckResult::Inconclusive(why) => sqlx::query(
            "UPDATE sites SET verify_checked_at = now(), verify_error = $2 WHERE id = $1",
        )
        .bind(site_id)
        .bind(why),
    };
    q.execute(pool).await?;
    Ok(())
}

/// The shortest time between two checks the owner starts on one site.
pub const CHECK_GAP_SECS: i64 = 10;
/// Most checks an account may start in an hour, over all its sites.
pub const MAX_CHECKS_PER_HOUR: i64 = 20;

/// Whether the owner may run a verification check now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckClaim {
    /// The slot is taken: run the check.
    Claimed,
    /// This site was checked less than [`CHECK_GAP_SECS`] ago.
    TooSoon,
    /// The account started [`MAX_CHECKS_PER_HOUR`] checks in the last hour.
    AccountCap,
    /// No such site for this account.
    NotFound,
}

/// Claims a check of one of the account's sites before anything is fetched, atomically: the
/// account row is locked while the hourly count is read and the site's slot is taken, so two
/// requests at once can't both pass.
pub async fn claim_check(
    pool: &PgPool,
    account_id: Uuid,
    site_id: Uuid,
) -> Result<CheckClaim, sqlx::Error> {
    let mut tx = pool.begin().await?;
    let account: Option<Uuid> =
        sqlx::query_scalar("SELECT id FROM accounts WHERE id = $1 FOR UPDATE")
            .bind(account_id)
            .fetch_optional(&mut *tx)
            .await?;
    if account.is_none() {
        return Ok(CheckClaim::NotFound);
    }
    let recent: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM site_verify_checks \
         WHERE account_id = $1 AND at > now() - interval '1 hour'",
    )
    .bind(account_id)
    .fetch_one(&mut *tx)
    .await?;
    if recent >= MAX_CHECKS_PER_HOUR {
        return Ok(CheckClaim::AccountCap);
    }
    let claimed: Option<Uuid> = sqlx::query_scalar(
        "UPDATE sites SET verify_checked_at = now() \
         WHERE id = $1 AND account_id = $2 \
           AND (verify_checked_at IS NULL \
                OR verify_checked_at < now() - make_interval(secs => $3)) \
         RETURNING id",
    )
    .bind(site_id)
    .bind(account_id)
    .bind(CHECK_GAP_SECS as f64)
    .fetch_optional(&mut *tx)
    .await?;
    if claimed.is_none() {
        let exists: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM sites WHERE id = $1 AND account_id = $2)",
        )
        .bind(site_id)
        .bind(account_id)
        .fetch_one(&mut *tx)
        .await?;
        return Ok(if exists {
            CheckClaim::TooSoon
        } else {
            CheckClaim::NotFound
        });
    }
    sqlx::query("INSERT INTO site_verify_checks (account_id, site_id) VALUES ($1, $2)")
        .bind(account_id)
        .bind(site_id)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "DELETE FROM site_verify_checks WHERE account_id = $1 AND at < now() - interval '1 day'",
    )
    .bind(account_id)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(CheckClaim::Claimed)
}
