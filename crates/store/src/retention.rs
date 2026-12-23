//! Daily cleanup: trims old crawl history (and site policy history) past each plan's retention
//! window, deletes unclaimed no-signup audits after 7 days (leaving an `audit_records` row: the
//! website and its headline numbers), and clears out expired
//! tokens/sessions and old failed (30 days) and finished (14 days) jobs, API usage counters past
//! 35 days and API keys
//! revoked over 90 days ago, public backlink lookups past 7 days, and prunes each AI access incident's finished rechecks to the newest
//! 20. Each step is its own statement — these are independent cleanup passes, not one atomic
//! unit (unlike `finalize`, which must be all-or-nothing).

use codoseo_core::plan::{Plan, PlanLimits};
use sqlx::PgPool;
use uuid::Uuid;

use crate::dbenum::enum_slug;

/// Finished rechecks kept per incident ([`run`]).
const KEEP_RECHECKS: i64 = 20;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct RetentionReport {
    pub crawls_trimmed: u64,
    pub ai_incidents_trimmed: u64,
    pub policy_history_trimmed: u64,
    pub ai_rechecks_pruned: u64,
    pub unclaimed_sites_deleted: u64,
    pub tokens_deleted: u64,
    pub sessions_deleted: u64,
    pub failed_jobs_deleted: u64,
    pub done_jobs_deleted: u64,
    pub api_usage_deleted: u64,
    pub revoked_keys_deleted: u64,
    pub backlink_lookups_deleted: u64,
    pub quiet_installs_forgotten: u64,
}

/// Runs every cleanup pass once. `self_hosted_history_days` overrides the self-hosted
/// plan's default of 365 days (spec: "1 year (configurable)"); cloud plans always use
/// `PlanLimits::for_plan`'s fixed `history_days`.
pub async fn run(
    pool: &PgPool,
    self_hosted_history_days: Option<u32>,
) -> Result<RetentionReport, sqlx::Error> {
    let mut crawls_trimmed = 0;
    let mut ai_incidents_trimmed = 0;
    let mut policy_history_trimmed = 0;
    for plan in [Plan::Free, Plan::Lite, Plan::Pro, Plan::SelfHosted] {
        let days = match plan {
            Plan::SelfHosted => self_hosted_history_days.unwrap_or_else(|| {
                PlanLimits::for_plan(Plan::SelfHosted)
                    .history_days
                    .expect("self-hosted always has a history_days default")
            }),
            _ => PlanLimits::for_plan(plan)
                .history_days
                .expect("cloud plans always have a history_days limit"),
        };
        crawls_trimmed += trim_plan_history(pool, &enum_slug(&plan), i64::from(days)).await?;
        ai_incidents_trimmed += trim_ai_incidents(pool, &enum_slug(&plan), i64::from(days)).await?;
        policy_history_trimmed +=
            trim_policy_history(pool, &enum_slug(&plan), i64::from(days)).await?;
    }

    // An open incident can be rechecked for months: keep each incident's newest
    // KEEP_RECHECKS finished rechecks (the screen shows the newest, a follow-up chain counts
    // since the last manual one), every queued or running one, and every one the daily
    // allowance still counts (the trailing window).
    let ai_rechecks_pruned = sqlx::query(
        "DELETE FROM ai_rechecks r USING ( \
           SELECT id, row_number() OVER (PARTITION BY incident_id ORDER BY id DESC) AS rn \
           FROM ai_rechecks WHERE status NOT IN ('queued', 'running')) old \
         WHERE r.id = old.id AND old.rn > $1 \
           AND r.created_at < now() - make_interval(hours => $2)",
    )
    .bind(KEEP_RECHECKS)
    .bind(crate::geo::RECHECK_WINDOW_HOURS)
    .execute(pool)
    .await?
    .rows_affected();

    // One statement, so a site is never deleted without its record or recorded without being
    // deleted (a sign-in can claim the site at any moment). The join reads the crawls as they
    // were before the delete cascades to them.
    let unclaimed_sites_deleted = sqlx::query(
        "WITH gone AS ( \
           DELETE FROM sites \
           WHERE account_id IS NULL AND created_at < now() - interval '7 days' \
           RETURNING id, domain, start_url, created_at) \
         INSERT INTO audit_records (site_id, crawl_id, domain, start_url, source, status, \
                                    health_score, checks_passed, checks_total, pages, audited_at) \
         SELECT g.id, c.id, g.domain, g.start_url, c.source, c.status::text, c.health_score, \
                c.checks_passed, c.checks_total, \
                (c.summary -> 'report_summary' ->> 'pages')::bigint, g.created_at \
         FROM gone g \
         LEFT JOIN LATERAL ( \
           SELECT id, source, status, health_score, checks_passed, checks_total, summary \
           FROM crawls WHERE site_id = g.id ORDER BY created_at DESC, id DESC LIMIT 1) c ON TRUE \
         ON CONFLICT DO NOTHING",
    )
    .execute(pool)
    .await?
    .rows_affected();

    let tokens_deleted = sqlx::query("DELETE FROM login_tokens WHERE expires_at < now()")
        .execute(pool)
        .await?
        .rows_affected();

    let sessions_deleted = sqlx::query("DELETE FROM sessions WHERE expires_at < now()")
        .execute(pool)
        .await?
        .rows_affected();

    let failed_jobs_deleted = sqlx::query(
        "DELETE FROM jobs WHERE status = 'failed' \
           AND COALESCE(completed_at, claimed_at, created_at) < now() - interval '30 days'",
    )
    .execute(pool)
    .await?
    .rows_affected();

    // Finished jobs only matter for a few days (a retry, the admin page), except the "Keep
    // monitoring?" warning job the pause rule reads: it is created when the warning goes out,
    // the pause comes 7 days later, and a scheduler that was down for another week must still
    // find it. So a warning job of a Free account that is warned and not yet paused stays.
    let done_jobs_deleted = sqlx::query(
        "DELETE FROM jobs j WHERE j.status = 'done' \
           AND COALESCE(j.completed_at, j.claimed_at, j.created_at) < now() - interval '14 days' \
           AND NOT (j.kind = 'send_email' \
                    AND j.payload->>'keep_monitoring_for' IS NOT NULL \
                    AND EXISTS (SELECT 1 FROM accounts a \
                                WHERE a.id::text = j.payload->>'keep_monitoring_for' \
                                  AND a.plan = 'free' AND NOT a.paused \
                                  AND a.keep_monitoring_sent_at IS NOT NULL))",
    )
    .execute(pool)
    .await?
    .rows_affected();

    let api_usage_deleted = crate::api_keys::delete_old_usage(pool).await?;
    let revoked_keys_deleted = crate::api_keys::delete_old_revoked(pool).await?;
    let backlink_lookups_deleted = crate::backlink_lookups::delete_old(pool).await?;
    let quiet_installs_forgotten = crate::telemetry::forget_quiet(pool).await?;

    Ok(RetentionReport {
        crawls_trimmed,
        ai_incidents_trimmed,
        policy_history_trimmed,
        ai_rechecks_pruned,
        unclaimed_sites_deleted,
        tokens_deleted,
        sessions_deleted,
        failed_jobs_deleted,
        done_jobs_deleted,
        api_usage_deleted,
        revoked_keys_deleted,
        backlink_lookups_deleted,
        quiet_installs_forgotten,
    })
}

/// Drops `changes` and nulls `summary` for `done` crawls of accounts on `plan_value` whose
/// `finished_at` is at least `days` old, and drops the `changes` of `failed` crawls that old (a
/// failed crawl can record an AI access change). A failed crawl has no `finished_at`; its last
/// heartbeat, else its start, dates it. A crawl already cleaned by an earlier run (`summary`
/// `NULL`, or a failed crawl with no changes left) is left out of the count. Two statements
/// against the same id list rather than one combined query, since Postgres has no
/// single-statement "delete from one table, update another" form.
async fn trim_plan_history(pool: &PgPool, plan_value: &str, days: i64) -> Result<u64, sqlx::Error> {
    let ids: Vec<Uuid> = sqlx::query_scalar(
        "SELECT c.id FROM crawls c \
           JOIN sites s ON s.id = c.site_id \
           JOIN accounts a ON a.id = s.account_id \
         WHERE a.plan = $1::plan AND ( \
             (c.status = 'done' \
              AND c.finished_at <= now() - ($2 || ' days')::interval \
              AND c.summary IS NOT NULL) \
          OR (c.status = 'failed' \
              AND COALESCE(c.finished_at, c.heartbeat_at, c.started_at, c.queued_at) \
                  <= now() - ($2 || ' days')::interval \
              AND EXISTS (SELECT 1 FROM changes ch WHERE ch.crawl_id = c.id)))",
    )
    .bind(plan_value)
    .bind(days.to_string())
    .fetch_all(pool)
    .await?;

    if ids.is_empty() {
        return Ok(0);
    }

    sqlx::query("DELETE FROM changes WHERE crawl_id = ANY($1)")
        .bind(&ids)
        .execute(pool)
        .await?;
    sqlx::query("UPDATE crawls SET summary = NULL WHERE id = ANY($1)")
        .bind(&ids)
        .execute(pool)
        .await?;
    Ok(ids.len() as u64)
}

/// Deletes AI access incidents resolved at least `days` ago on sites of accounts on `plan_value`,
/// the same window the plan keeps its `changes` for. Open incidents are never trimmed.
async fn trim_ai_incidents(pool: &PgPool, plan_value: &str, days: i64) -> Result<u64, sqlx::Error> {
    Ok(sqlx::query(
        "DELETE FROM ai_incidents i USING sites s, accounts a \
         WHERE i.site_id = s.id AND a.id = s.account_id AND a.plan = $1::plan \
           AND i.resolved_at IS NOT NULL \
           AND i.resolved_at <= now() - ($2 || ' days')::interval",
    )
    .bind(plan_value)
    .bind(days.to_string())
    .execute(pool)
    .await?
    .rows_affected())
}

/// Deletes policy history rows at least `days` old on sites of accounts on `plan_value`, the
/// window the plan keeps its crawl history for. The policy itself is never trimmed.
async fn trim_policy_history(
    pool: &PgPool,
    plan_value: &str,
    days: i64,
) -> Result<u64, sqlx::Error> {
    Ok(sqlx::query(
        "DELETE FROM policy_history h USING sites s, accounts a \
         WHERE h.site_id = s.id AND a.id = s.account_id AND a.plan = $1::plan \
           AND h.created_at <= now() - ($2 || ' days')::interval",
    )
    .bind(plan_value)
    .bind(days.to_string())
    .execute(pool)
    .await?
    .rows_affected())
}
