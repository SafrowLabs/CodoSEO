//! Interest in what CodoSEO doesn't do yet (`crawl_interest`): crawls bigger than the Pro
//! plan's page cap, and pages that need JavaScript to render. One row per address, keyed by its
//! canonical form; asking again updates the row. A signed-out visitor's request is capped per
//! client address, like the other public forms; a signed-in one isn't.

use codoseo_core::plan::Plan;
use sqlx::{FromRow, PgPool};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::accounts::parse_plan;
use crate::dbenum::enum_slug;
use crate::quick::Requester;

/// Roughly how many pages a site has, when the person said.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SizeBucket {
    To50k,
    To250k,
    Over250k,
}

impl SizeBucket {
    pub const ALL: [SizeBucket; 3] = [SizeBucket::To50k, SizeBucket::To250k, SizeBucket::Over250k];

    pub fn as_str(self) -> &'static str {
        match self {
            SizeBucket::To50k => "10k_50k",
            SizeBucket::To250k => "50k_250k",
            SizeBucket::Over250k => "250k_plus",
        }
    }

    pub fn parse(slug: &str) -> Option<SizeBucket> {
        SizeBucket::ALL.into_iter().find(|b| b.as_str() == slug)
    }
}

/// One request, as the form gave it.
#[derive(Debug, Clone)]
pub struct NewInterest<'a> {
    /// The signed-in account; `None` for a visitor.
    pub account_id: Option<Uuid>,
    pub email: &'a str,
    /// The deduplication key (see the web crate's `auth::email::canonical`).
    pub canonical: &'a str,
    pub wants_bigger: bool,
    pub wants_js: bool,
    pub size: Option<SizeBucket>,
    pub note: Option<&'a str>,
    pub source: &'a str,
    /// The account's plan; `None` for a visitor.
    pub plan: Option<Plan>,
}

/// Requests from one client address an hour, signed out. Asking again from the same address
/// updates its row and counts once.
pub const PER_IP_HOUR: i64 = 5;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Recorded {
    /// Stored (a new row, or the address's row updated).
    Saved,
    /// The address already has a row from a signed-in account, which a signed-out request
    /// doesn't overwrite. Nothing changed; the visitor is thanked all the same.
    Kept,
    /// The client has made its share of requests this hour (nothing stored).
    IpCapReached,
}

/// Stores the request, or updates the address's existing row. With a `requester` (a signed-out
/// visitor) the client cap applies, counted under an advisory lock so concurrent requests can't
/// all pass the count before any of them writes.
pub async fn record(
    pool: &PgPool,
    new: &NewInterest<'_>,
    requester: Option<Requester<'_>>,
    per_ip_hour: i64,
) -> Result<Recorded, sqlx::Error> {
    let mut tx = pool.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtext('codoseo.interest.address:' || $1))")
        .bind(new.canonical)
        .execute(&mut *tx)
        .await?;
    if let Some(r) = requester {
        sqlx::query(
            "SELECT pg_advisory_xact_lock(hashtext('codoseo.interest.ip:' || encode($1, 'hex')))",
        )
        .bind(r.ip_hash)
        .execute(&mut *tx)
        .await?;
        let hashes: Vec<Vec<u8>> = std::iter::once(r.ip_hash)
            .chain(r.previous_ip_hash)
            .map(<[u8]>::to_vec)
            .collect();
        // Rows this client wrote in the last hour, not counting the one it would update.
        let recent: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM crawl_interest \
             WHERE requester_ip_hash = ANY($1) AND updated_at > now() - interval '1 hour' \
               AND email_canonical <> $2",
        )
        .bind(&hashes)
        .bind(new.canonical)
        .fetch_one(&mut *tx)
        .await?;
        if recent >= per_ip_hour {
            return Ok(Recorded::IpCapReached);
        }
    }
    let written = sqlx::query(
        "INSERT INTO crawl_interest (account_id, email, email_canonical, wants_bigger, wants_js, \
                                     size_bucket, note, source, plan, requester_ip_hash) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9::plan, $10) \
         ON CONFLICT (email_canonical) DO UPDATE SET \
           account_id = COALESCE(EXCLUDED.account_id, crawl_interest.account_id), \
           email = EXCLUDED.email, wants_bigger = EXCLUDED.wants_bigger, \
           wants_js = EXCLUDED.wants_js, size_bucket = EXCLUDED.size_bucket, \
           note = EXCLUDED.note, source = EXCLUDED.source, plan = EXCLUDED.plan, \
           requester_ip_hash = EXCLUDED.requester_ip_hash, updated_at = now() \
         WHERE crawl_interest.account_id IS NULL OR EXCLUDED.account_id IS NOT NULL",
    )
    .bind(new.account_id)
    .bind(new.email)
    .bind(new.canonical)
    .bind(new.wants_bigger)
    .bind(new.wants_js)
    .bind(new.size.map(SizeBucket::as_str))
    .bind(new.note)
    .bind(new.source)
    .bind(new.plan.as_ref().map(enum_slug))
    .bind(requester.map(|r| r.ip_hash))
    .execute(&mut *tx)
    .await?
    .rows_affected();
    tx.commit().await?;
    Ok(if written == 0 {
        Recorded::Kept
    } else {
        Recorded::Saved
    })
}

/// The counts the admin page shows.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Totals {
    pub people: i64,
    pub bigger: i64,
    pub js: i64,
    pub both: i64,
    pub signed_in: i64,
    /// Per size bucket, in [`SizeBucket::ALL`] order, then those who didn't say.
    pub by_size: Vec<(Option<SizeBucket>, i64)>,
    /// Per plan at the time of asking, signed-in requests only, by count.
    pub by_plan: Vec<(Plan, i64)>,
}

pub async fn totals(pool: &PgPool) -> Result<Totals, sqlx::Error> {
    let (people, bigger, js, both, signed_in): (i64, i64, i64, i64, i64) = sqlx::query_as(
        "SELECT count(*), count(*) FILTER (WHERE wants_bigger), count(*) FILTER (WHERE wants_js), \
                count(*) FILTER (WHERE wants_bigger AND wants_js), \
                count(*) FILTER (WHERE account_id IS NOT NULL) \
         FROM crawl_interest",
    )
    .fetch_one(pool)
    .await?;
    let sizes: Vec<(Option<String>, i64)> =
        sqlx::query_as("SELECT size_bucket, count(*) FROM crawl_interest GROUP BY size_bucket")
            .fetch_all(pool)
            .await?;
    let count_for = |slug: Option<&str>| {
        sizes
            .iter()
            .find(|(s, _)| s.as_deref() == slug)
            .map_or(0, |(_, n)| *n)
    };
    let mut by_size: Vec<(Option<SizeBucket>, i64)> = SizeBucket::ALL
        .into_iter()
        .map(|b| (Some(b), count_for(Some(b.as_str()))))
        .collect();
    by_size.push((None, count_for(None)));
    let plans: Vec<(String, i64)> = sqlx::query_as(
        "SELECT plan::text, count(*) FROM crawl_interest WHERE plan IS NOT NULL \
         GROUP BY plan ORDER BY count(*) DESC, plan",
    )
    .fetch_all(pool)
    .await?;
    Ok(Totals {
        people,
        bigger,
        js,
        both,
        signed_in,
        by_size,
        by_plan: plans
            .into_iter()
            .map(|(p, n)| (parse_plan(&p), n))
            .collect(),
    })
}

/// One stored request, for the admin list.
#[derive(Debug, Clone)]
pub struct Interest {
    pub email: String,
    pub signed_in: bool,
    pub wants_bigger: bool,
    pub wants_js: bool,
    pub size: Option<SizeBucket>,
    pub note: Option<String>,
    pub source: String,
    pub plan: Option<Plan>,
    pub created_at: OffsetDateTime,
    pub updated_at: OffsetDateTime,
}

#[derive(FromRow)]
struct Row {
    email: String,
    signed_in: bool,
    wants_bigger: bool,
    wants_js: bool,
    size_bucket: Option<String>,
    note: Option<String>,
    source: String,
    plan: Option<String>,
    created_at: OffsetDateTime,
    updated_at: OffsetDateTime,
}

/// The `limit` most recently updated requests, newest first.
pub async fn newest(pool: &PgPool, limit: i64) -> Result<Vec<Interest>, sqlx::Error> {
    let rows: Vec<Row> = sqlx::query_as(
        "SELECT email, account_id IS NOT NULL AS signed_in, wants_bigger, wants_js, size_bucket, \
                note, source, plan::text AS plan, created_at, updated_at \
         FROM crawl_interest ORDER BY updated_at DESC, id LIMIT $1",
    )
    .bind(limit)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|r| Interest {
            email: r.email,
            signed_in: r.signed_in,
            wants_bigger: r.wants_bigger,
            wants_js: r.wants_js,
            size: r.size_bucket.as_deref().and_then(SizeBucket::parse),
            note: r.note,
            source: r.source,
            plan: r.plan.as_deref().map(parse_plan),
            created_at: r.created_at,
            updated_at: r.updated_at,
        })
        .collect())
}
