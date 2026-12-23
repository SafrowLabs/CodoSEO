//! A site's watched backlinks (`backlinks`; migration 0046): pages on other sites its owner
//! listed, opened on a schedule by the worker's backlink loop.
//!
//! - [`add`], [`remove`], [`list`] and [`counts`] are the owner's side; [`check_now`] makes the
//!   site's links due at once.
//! - [`claim`] hands a worker a batch of one site's due links; [`finish`] stores what it read and
//!   [`release`] hands the batch back on shutdown.
//!
//! What changed about a link ([`codoseo_core::backlink::advance`]) is recorded as a change of the
//! site's latest finished crawl, so it shows on the Changes screen, follows the site's alert rules
//! and lands in the digest like any other. The alert is planned once the site has nothing left
//! to check, so a long list sends one message.
//!
//! A plan's limit ([`PlanLimits::backlinks`]) covers a site's first links: after a downgrade the
//! others stay listed and are not checked.

use codoseo_core::Url;
use codoseo_core::backlink::{BacklinkCheck, FoundLink, Known, LinkState, Reading, advance};
use codoseo_core::change::{Change, ChangeKind};
use codoseo_core::plan::{Plan, PlanLimits, Schedule};
use sqlx::types::Json;
use sqlx::{FromRow, PgPool, Postgres, Transaction};
use time::{Duration, OffsetDateTime};
use uuid::Uuid;

use crate::accounts::parse_plan;
use crate::dbenum::enum_slug;
use crate::hash::to_db;

/// Links a worker takes at once.
pub const BATCH: i64 = 50;
/// When a live link that was not found is looked for again.
pub const SECOND_LOOK: Duration = Duration::hours(6);
/// When a page the check had no time for is tried again.
pub const TRY_AGAIN: Duration = Duration::hours(1);
/// "Check now" skips links checked more recently than this: the pages are other people's.
pub const CHECK_NOW_AFTER: Duration = Duration::hours(1);
/// The longest `backlinks.note` kept, in characters.
const NOTE_MAX: usize = 300;

/// One watched link.
#[derive(Debug, Clone)]
pub struct Backlink {
    pub id: i64,
    /// The page on the other site.
    pub url: String,
    pub created_at: OffsetDateTime,
    /// The last thing a check could tell; `None` until one could.
    pub state: Option<LinkState>,
    pub state_since: Option<OffsetDateTime>,
    pub link: Option<FoundLink>,
    pub last_found_at: Option<OffsetDateTime>,
    pub misses: i16,
    /// Why the last check could not read the page.
    pub note: Option<String>,
    pub final_url: Option<String>,
    pub checked_at: Option<OffsetDateTime>,
}

#[derive(FromRow)]
struct Row {
    id: i64,
    url: String,
    created_at: OffsetDateTime,
    state: Option<String>,
    state_since: Option<OffsetDateTime>,
    link: Option<Json<FoundLink>>,
    last_found_at: Option<OffsetDateTime>,
    misses: i16,
    note: Option<String>,
    final_url: Option<String>,
    checked_at: Option<OffsetDateTime>,
}

impl From<Row> for Backlink {
    fn from(r: Row) -> Backlink {
        Backlink {
            id: r.id,
            url: r.url,
            created_at: r.created_at,
            state: r.state.as_deref().and_then(LinkState::from_slug),
            state_since: r.state_since,
            link: r.link.map(|l| l.0),
            last_found_at: r.last_found_at,
            misses: r.misses,
            note: r.note,
            final_url: r.final_url,
            checked_at: r.checked_at,
        }
    }
}

/// What [`add`] did with a list.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Added {
    pub added: u32,
    /// Already on the site's list.
    pub known: u32,
    /// Left out: the plan's limit is reached.
    pub over: u32,
}

/// Adds `urls` to the site's list, in order, up to `limit` links in all; each is due at once.
pub async fn add(
    pool: &PgPool,
    site_id: Uuid,
    urls: &[Url],
    limit: u32,
) -> Result<Added, sqlx::Error> {
    let mut tx = pool.begin().await?;
    // Two adds at once can't both pass the count.
    sqlx::query("SELECT id FROM sites WHERE id = $1 FOR NO KEY UPDATE")
        .bind(site_id)
        .execute(&mut *tx)
        .await?;
    let hashes: Vec<i64> = urls
        .iter()
        .map(|u| to_db(codoseo_core::url::url_hash(u)))
        .collect();
    let known: Vec<i64> = sqlx::query_scalar(
        "SELECT url_hash FROM backlinks WHERE site_id = $1 AND url_hash = ANY($2)",
    )
    .bind(site_id)
    .bind(&hashes)
    .fetch_all(&mut *tx)
    .await?;
    let have: i64 = sqlx::query_scalar("SELECT count(*) FROM backlinks WHERE site_id = $1")
        .bind(site_id)
        .fetch_one(&mut *tx)
        .await?;
    let room = usize::try_from(i64::from(limit) - have).unwrap_or(0);
    let mut seen: std::collections::HashSet<i64> = known.into_iter().collect();
    let new: Vec<(&str, i64)> = urls
        .iter()
        .zip(&hashes)
        .filter(|(_, h)| seen.insert(**h))
        .map(|(u, h)| (u.as_str(), *h))
        .collect();
    let taken = &new[..new.len().min(room)];
    sqlx::query(
        "INSERT INTO backlinks (site_id, url, url_hash) \
         SELECT $1, t.url, t.hash \
         FROM unnest($2::text[], $3::bigint[]) WITH ORDINALITY AS t(url, hash, n) ORDER BY t.n",
    )
    .bind(site_id)
    .bind(taken.iter().map(|t| t.0).collect::<Vec<_>>())
    .bind(taken.iter().map(|t| t.1).collect::<Vec<_>>())
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    let count = |n: usize| u32::try_from(n).unwrap_or(u32::MAX);
    Ok(Added {
        added: count(taken.len()),
        known: count(urls.len() - new.len()),
        over: count(new.len() - taken.len()),
    })
}

/// Takes one link off the site's list; `false` when it isn't there.
pub async fn remove(pool: &PgPool, site_id: Uuid, id: i64) -> Result<bool, sqlx::Error> {
    let done = sqlx::query("DELETE FROM backlinks WHERE id = $1 AND site_id = $2")
        .bind(id)
        .bind(site_id)
        .execute(pool)
        .await?;
    Ok(done.rows_affected() == 1)
}

/// Every address on the site's list, in the order listed.
pub async fn urls(pool: &PgPool, site_id: Uuid) -> Result<Vec<String>, sqlx::Error> {
    sqlx::query_scalar("SELECT url FROM backlinks WHERE site_id = $1 ORDER BY id")
        .bind(site_id)
        .fetch_all(pool)
        .await
}

/// Which links [`list`] returns.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Show {
    All,
    Dofollow,
    Nofollow,
    /// Missing from their page, or the page is gone.
    Lost,
    /// The last check could not read the page.
    Unread,
}

impl Show {
    fn condition(self) -> &'static str {
        match self {
            Show::All => "true",
            Show::Dofollow => "state = 'dofollow'",
            Show::Nofollow => "state = 'nofollow'",
            Show::Lost => "state IN ('missing', 'page_gone')",
            Show::Unread => "note IS NOT NULL",
        }
    }
}

/// The site's links that `show` names: lost ones first, then in the order listed.
pub async fn list(
    pool: &PgPool,
    site_id: Uuid,
    show: Show,
    limit: i64,
    offset: i64,
) -> Result<Vec<Backlink>, sqlx::Error> {
    let rows: Vec<Row> = sqlx::query_as(&format!(
        "SELECT id, url, created_at, state, state_since, link, last_found_at, misses, note, \
                final_url, checked_at \
         FROM backlinks WHERE site_id = $1 AND {} \
         ORDER BY (state IN ('missing', 'page_gone')) DESC NULLS LAST, id LIMIT $2 OFFSET $3",
        show.condition()
    ))
    .bind(site_id)
    .bind(limit)
    .bind(offset)
    .fetch_all(pool)
    .await?;
    Ok(rows.into_iter().map(Backlink::from).collect())
}

/// How the site's links stand.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, FromRow)]
pub struct Counts {
    pub total: i64,
    pub dofollow: i64,
    pub nofollow: i64,
    pub lost: i64,
    pub unread: i64,
    /// Being checked, or due and in the plan's limit.
    pub checking: i64,
}

/// `limit`: the plan's [`PlanLimits::backlinks`]; links past it are never "checking".
pub async fn counts(pool: &PgPool, site_id: Uuid, limit: u32) -> Result<Counts, sqlx::Error> {
    sqlx::query_as(
        "SELECT count(*) AS total, \
                count(*) FILTER (WHERE state = 'dofollow') AS dofollow, \
                count(*) FILTER (WHERE state = 'nofollow') AS nofollow, \
                count(*) FILTER (WHERE state IN ('missing', 'page_gone')) AS lost, \
                count(*) FILTER (WHERE note IS NOT NULL) AS unread, \
                count(*) FILTER (WHERE n <= $2 AND (claimed_at IS NOT NULL OR next_check_at <= now())) \
                  AS checking \
         FROM (SELECT *, row_number() OVER (ORDER BY id) AS n FROM backlinks WHERE site_id = $1) b",
    )
    .bind(site_id)
    .bind(i64::from(limit))
    .fetch_one(pool)
    .await
}

/// Makes the site's links due now, except those checked in the last [`CHECK_NOW_AFTER`]. Returns
/// how many.
pub async fn check_now(pool: &PgPool, site_id: Uuid) -> Result<u64, sqlx::Error> {
    let done = sqlx::query(
        "UPDATE backlinks SET next_check_at = now() \
         WHERE site_id = $1 AND claimed_at IS NULL AND next_check_at > now() \
           AND (checked_at IS NULL OR checked_at < now() - $2::interval)",
    )
    .bind(site_id)
    .bind(interval(CHECK_NOW_AFTER))
    .execute(pool)
    .await?;
    Ok(done.rows_affected())
}

fn interval(d: Duration) -> String {
    format!("{} seconds", d.whole_seconds())
}

/// A link as a worker claimed it.
#[derive(Debug, Clone)]
pub struct ClaimedLink {
    pub id: i64,
    pub url: String,
    pub known: Option<Known>,
}

/// Due links of one site.
#[derive(Debug, Clone)]
pub struct Batch {
    pub site_id: Uuid,
    /// The site the pages should link to.
    pub start_url: String,
    /// How long until each is due again.
    pub every: Duration,
    /// Empty when the due ones were all past the plan's limit: claim again.
    pub links: Vec<ClaimedLink>,
}

/// How often a plan's links are checked: as often as it crawls.
fn every(plan: Plan) -> Duration {
    match PlanLimits::for_plan(plan).fastest_schedule {
        Some(Schedule::Daily) => Duration::days(1),
        _ => Duration::weeks(1),
    }
}

/// Claims up to [`BATCH`] due links of the site that has waited longest, or `None` when nothing
/// is due. Only monitored sites of accounts whose plan has backlinks, and that aren't paused.
pub async fn claim(pool: &PgPool, worker_id: &str) -> Result<Option<Batch>, sqlx::Error> {
    let plans: Vec<String> = [Plan::Free, Plan::Lite, Plan::Pro, Plan::SelfHosted]
        .into_iter()
        .filter(|p| PlanLimits::for_plan(*p).backlinks > 0)
        .map(|p| enum_slug(&p))
        .collect();
    let mut tx = pool.begin().await?;
    let next: Option<(Uuid, String, String)> = sqlx::query_as(
        "SELECT s.id, s.start_url, a.plan::text \
         FROM backlinks b JOIN sites s ON s.id = b.site_id JOIN accounts a ON a.id = s.account_id \
         WHERE b.claimed_at IS NULL AND b.next_check_at <= now() \
           AND s.monitoring_active AND NOT a.paused AND a.plan::text = ANY($1) \
         ORDER BY b.next_check_at LIMIT 1 \
         FOR UPDATE OF b SKIP LOCKED",
    )
    .bind(&plans)
    .fetch_optional(&mut *tx)
    .await?;
    let Some((site_id, start_url, plan)) = next else {
        return Ok(None);
    };
    let plan = parse_plan(&plan);
    let limit = i64::from(PlanLimits::for_plan(plan).backlinks);
    // Links past the plan's limit wait a day, so they don't stay first in line.
    sqlx::query(
        "UPDATE backlinks SET next_check_at = now() + interval '1 day' \
         WHERE site_id = $1 AND claimed_at IS NULL AND next_check_at <= now() AND id NOT IN \
           (SELECT id FROM backlinks WHERE site_id = $1 ORDER BY id LIMIT $2)",
    )
    .bind(site_id)
    .bind(limit)
    .execute(&mut *tx)
    .await?;
    type Claimed = (i64, String, Option<String>, Option<Json<FoundLink>>, i16);
    let mut rows: Vec<Claimed> = sqlx::query_as(
        "UPDATE backlinks SET claimed_at = now(), worker_id = $2 WHERE id IN ( \
           SELECT id FROM backlinks \
           WHERE site_id = $1 AND claimed_at IS NULL AND next_check_at <= now() \
           ORDER BY next_check_at, id LIMIT $3 FOR UPDATE SKIP LOCKED) \
         RETURNING id, url, state, link, misses",
    )
    .bind(site_id)
    .bind(worker_id)
    .bind(BATCH)
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;
    rows.sort_by_key(|r| r.0);
    Ok(Some(Batch {
        site_id,
        start_url,
        every: every(plan),
        links: rows
            .into_iter()
            .map(|(id, url, state, link, misses)| ClaimedLink {
                id,
                url,
                known: state
                    .as_deref()
                    .and_then(LinkState::from_slug)
                    .map(|state| Known {
                        state,
                        link: link.map(|l| l.0),
                        misses,
                    }),
            })
            .collect(),
    }))
}

/// Stores what the worker read, one check per link of `batch`, and records what changed as changes
/// of the site's latest finished crawl. Links taken off the list meanwhile, or claimed by another
/// worker since, are skipped. Returns how many changes were recorded.
pub async fn finish(
    pool: &PgPool,
    worker_id: &str,
    batch: &Batch,
    checks: &[BacklinkCheck],
) -> Result<usize, sqlx::Error> {
    let mut tx = pool.begin().await?;
    let mut changes: Vec<Change> = Vec::new();
    for (link, check) in batch.links.iter().zip(checks) {
        let (known, change) = advance(link.known.as_ref(), &check.reading);
        let second_look = known
            .as_ref()
            .is_some_and(|k| k.state.is_live() && k.misses > 0);
        let next = match &check.reading {
            _ if check.out_of_time => TRY_AGAIN,
            Reading::Missing | Reading::PageGone { .. } if second_look => SECOND_LOOK,
            _ => batch.every,
        };
        let note = match &check.reading {
            Reading::Unknown { why } => Some(why.chars().take(NOTE_MAX).collect::<String>()),
            _ => None,
        };
        let stored = sqlx::query(
            "UPDATE backlinks SET \
               state_since = CASE WHEN state IS DISTINCT FROM $3 THEN now() ELSE state_since END, \
               state = $3, link = $4, misses = $5, note = $6, final_url = $7, \
               last_found_at = CASE WHEN $8 THEN now() ELSE last_found_at END, \
               checked_at = now(), next_check_at = now() + $9::interval, \
               claimed_at = NULL, worker_id = NULL \
             WHERE id = $1 AND worker_id = $2 AND claimed_at IS NOT NULL",
        )
        .bind(link.id)
        .bind(worker_id)
        .bind(known.as_ref().map(|k| k.state.slug()))
        .bind(known.as_ref().and_then(|k| k.link.as_ref()).map(Json))
        .bind(known.as_ref().map_or(0, |k| k.misses))
        .bind(note)
        .bind(
            check
                .final_url
                .as_deref()
                .filter(|u| u.len() <= codoseo_core::url::MAX_URL_LEN),
        )
        .bind(matches!(check.reading, Reading::Found { .. }))
        .bind(interval(next))
        .execute(&mut *tx)
        .await?;
        if stored.rows_affected() == 1
            && let Some(c) = change
        {
            changes.push(Change {
                kind: c.kind,
                severity: c.severity,
                url: Url::parse(&link.url).ok(),
                before: c.before,
                after: c.after,
            });
        }
    }
    let recorded = record(&mut tx, batch.site_id, &changes).await?;
    plan_alert(&mut tx, batch.site_id).await?;
    tx.commit().await?;
    Ok(recorded)
}

/// Records `changes` on the site's latest finished crawl; a site without one has nowhere to show
/// them (its links' own rows still say what happened).
async fn record(
    tx: &mut Transaction<'_, Postgres>,
    site_id: Uuid,
    changes: &[Change],
) -> Result<usize, sqlx::Error> {
    if changes.is_empty() {
        return Ok(0);
    }
    let crawl_id: Option<Uuid> = sqlx::query_scalar(
        "SELECT id FROM crawls WHERE site_id = $1 AND status = 'done' \
         ORDER BY finished_at DESC, created_at DESC, id DESC LIMIT 1",
    )
    .bind(site_id)
    .fetch_optional(&mut **tx)
    .await?;
    let Some(crawl_id) = crawl_id else {
        return Ok(0);
    };
    crate::finalize::insert_changes(tx, crawl_id, site_id, changes).await?;
    Ok(changes.len())
}

/// Queues the alert for the backlink changes nobody was told about, once none of the site's links
/// is due or being checked.
async fn plan_alert(tx: &mut Transaction<'_, Postgres>, site_id: Uuid) -> Result<(), sqlx::Error> {
    let kinds: Vec<&str> = [
        ChangeKind::BacklinkLost,
        ChangeKind::BacklinkWeakened,
        ChangeKind::BacklinkFound,
    ]
    .map(ChangeKind::slug)
    .to_vec();
    sqlx::query(
        "INSERT INTO jobs (kind, payload) \
         SELECT 'send_alert', jsonb_build_object('crawl_id', c.crawl_id) FROM ( \
           SELECT DISTINCT crawl_id FROM changes \
           WHERE site_id = $1 AND alerted_at IS NULL AND kind::text = ANY($2) \
             AND created_at > now() - interval '1 day') c \
         WHERE NOT EXISTS (SELECT 1 FROM backlinks WHERE site_id = $1 \
                           AND (claimed_at IS NOT NULL OR next_check_at <= now())) \
           AND NOT EXISTS (SELECT 1 FROM jobs j WHERE j.kind = 'send_alert' \
                           AND j.status = 'queued' \
                           AND j.payload = jsonb_build_object('crawl_id', c.crawl_id))",
    )
    .bind(site_id)
    .bind(kinds)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Hands back what `worker_id` holds, unchecked (it is shutting down, or its run failed), due
/// again after `wait`.
pub async fn release(pool: &PgPool, worker_id: &str, wait: Duration) -> Result<u64, sqlx::Error> {
    let done = sqlx::query(
        "UPDATE backlinks SET claimed_at = NULL, worker_id = NULL, \
           next_check_at = now() + $2::interval \
         WHERE worker_id = $1 AND claimed_at IS NOT NULL",
    )
    .bind(worker_id)
    .bind(interval(wait))
    .execute(pool)
    .await?;
    Ok(done.rows_affected())
}

/// Frees links claimed longer than `after` ago: their worker died.
pub async fn free_stale(pool: &PgPool, after: std::time::Duration) -> Result<u64, sqlx::Error> {
    let done = sqlx::query(
        "UPDATE backlinks SET claimed_at = NULL, worker_id = NULL \
         WHERE claimed_at < now() - $1::interval",
    )
    .bind(format!("{} seconds", after.as_secs()))
    .execute(pool)
    .await?;
    Ok(done.rows_affected())
}
