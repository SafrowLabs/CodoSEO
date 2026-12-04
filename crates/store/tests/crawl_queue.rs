//! T4.2: enqueue/claim/heartbeat/requeue_stale/previous_snapshot/finish_failed, backed by
//! real Postgres so `SKIP LOCKED` races are tested for real, not simulated.

mod support;

use std::collections::HashSet;
use std::time::Duration as StdDuration;

use codoseo_core::check::IssueBits;
use codoseo_core::output::{LiveRow, Progress};
use codoseo_core::page::Indexability;
use sqlx::Row;
use support::TestDb;
use time::OffsetDateTime;
use uuid::Uuid;

use codoseo_store::crawl_queue::{CrawlQueue, CrawlTrigger};
use codoseo_store::crawls;

async fn make_site(pool: &sqlx::PgPool, domain: &str) -> Uuid {
    sqlx::query("INSERT INTO sites (domain, start_url) VALUES ($1, $2) RETURNING id")
        .bind(domain)
        .bind(format!("https://{domain}/"))
        .fetch_one(pool)
        .await
        .expect("insert site")
        .get(0)
}

#[tokio::test]
async fn claims_each_of_many_rows_exactly_once_under_concurrency() {
    let db = TestDb::new().await;
    let queue = CrawlQueue::new(db.pool.clone());

    let mut expected_ids = HashSet::new();
    for i in 0..10 {
        let domain = format!("site{i}.example");
        let site_id = make_site(&db.pool, &domain).await;
        let id = queue
            .enqueue(site_id, &domain, CrawlTrigger::Manual, 2, None, None)
            .await
            .expect("enqueue");
        expected_ids.insert(id);
    }

    // 20 concurrent claimers against 10 queued rows: each row must be claimed exactly once,
    // and the other 10 claimers must cleanly see `None`.
    let mut handles = Vec::new();
    for i in 0..20 {
        let queue = CrawlQueue::new(db.pool.clone());
        handles.push(tokio::spawn(async move {
            queue.claim(&format!("worker-{i}")).await.expect("claim")
        }));
    }
    let mut claimed_ids = HashSet::new();
    for h in handles {
        if let Some(claimed) = h.await.expect("task join") {
            assert!(
                claimed_ids.insert(claimed.id),
                "row {} was claimed more than once",
                claimed.id
            );
        }
    }
    assert_eq!(
        claimed_ids, expected_ids,
        "every queued row claimed exactly once"
    );
}

#[tokio::test]
async fn second_claim_on_same_domain_waits_for_the_first_to_finish() {
    let db = TestDb::new().await;
    let queue = CrawlQueue::new(db.pool.clone());
    let site_id = make_site(&db.pool, "same-domain.example").await;

    queue
        .enqueue(
            site_id,
            "same-domain.example",
            CrawlTrigger::Manual,
            2,
            None,
            None,
        )
        .await
        .expect("enqueue first");
    queue
        .enqueue(
            site_id,
            "same-domain.example",
            CrawlTrigger::Manual,
            2,
            None,
            None,
        )
        .await
        .expect("enqueue second");

    let first = queue.claim("worker-a").await.expect("claim first");
    assert!(first.is_some(), "first crawl on the domain is claimable");

    let second = queue.claim("worker-b").await.expect("claim second");
    assert!(
        second.is_none(),
        "a second crawl on the same domain must not be claimable while one is running"
    );
}

#[tokio::test]
async fn aging_lets_an_older_lower_priority_crawl_overtake_a_newer_higher_one() {
    let db = TestDb::new().await;
    let queue = CrawlQueue::new(db.pool.clone());

    let old_low_priority_site = make_site(&db.pool, "old-low.example").await;
    let fresh_high_priority_site = make_site(&db.pool, "fresh-high.example").await;
    let other_site = make_site(&db.pool, "other.example").await;

    // priority 5 (lowest lane) queued 4 hours ago: effective priority ages to roughly 1.
    let old_low = queue
        .enqueue(
            old_low_priority_site,
            "old-low.example",
            CrawlTrigger::Manual,
            5,
            None,
            None,
        )
        .await
        .expect("enqueue old low-priority");
    sqlx::query("UPDATE crawls SET queued_at = now() - interval '4 hours' WHERE id = $1")
        .bind(old_low)
        .execute(&db.pool)
        .await
        .expect("backdate old crawl");

    // priority 2, queued just now: effective priority stays 2, which is still worse (higher
    // number = lower urgency) than the aged ~1 of the older low-priority crawl above.
    let fresh_high = queue
        .enqueue(
            fresh_high_priority_site,
            "fresh-high.example",
            CrawlTrigger::Manual,
            2,
            None,
            None,
        )
        .await
        .expect("enqueue fresh high-priority");

    // A third, unrelated row on its own domain so the claim always has something to pick.
    let _ = queue
        .enqueue(
            other_site,
            "other.example",
            CrawlTrigger::Manual,
            5,
            None,
            None,
        )
        .await
        .expect("enqueue other");
    sqlx::query("UPDATE crawls SET queued_at = now() - interval '1 minute' WHERE id = $1")
        .bind(fresh_high)
        .execute(&db.pool)
        .await
        .expect("set fresh crawl queued_at just now");

    let claimed = queue
        .claim("worker-a")
        .await
        .expect("claim")
        .expect("a row is claimable");
    assert_eq!(
        claimed.id, old_low,
        "the aged older low-priority crawl must be claimed before the fresher higher-priority one"
    );
}

#[tokio::test]
async fn requeue_stale_moves_only_crawls_with_an_old_heartbeat() {
    let db = TestDb::new().await;
    let queue = CrawlQueue::new(db.pool.clone());
    let site_id = make_site(&db.pool, "stale.example").await;

    let stale = queue
        .enqueue(
            site_id,
            "stale.example",
            CrawlTrigger::Manual,
            2,
            None,
            None,
        )
        .await
        .expect("enqueue stale");
    sqlx::query(
        "UPDATE crawls SET status = 'running', heartbeat_at = now() - interval '2 minutes', worker_id = 'dead-worker' WHERE id = $1",
    )
    .bind(stale)
    .execute(&db.pool)
    .await
    .expect("mark stale running");

    let fresh_site = make_site(&db.pool, "fresh.example").await;
    let fresh = queue
        .enqueue(
            fresh_site,
            "fresh.example",
            CrawlTrigger::Manual,
            2,
            None,
            None,
        )
        .await
        .expect("enqueue fresh");
    sqlx::query(
        "UPDATE crawls SET status = 'running', heartbeat_at = now(), worker_id = 'alive-worker' WHERE id = $1",
    )
    .bind(fresh)
    .execute(&db.pool)
    .await
    .expect("mark fresh running");

    let moved = queue
        .requeue_stale(StdDuration::from_secs(60))
        .await
        .expect("requeue_stale");
    assert_eq!(moved, 1);

    let stale_status: String = sqlx::query("SELECT status::text FROM crawls WHERE id = $1")
        .bind(stale)
        .fetch_one(&db.pool)
        .await
        .expect("fetch stale status")
        .get(0);
    assert_eq!(stale_status, "queued");

    let fresh_status: String = sqlx::query("SELECT status::text FROM crawls WHERE id = $1")
        .bind(fresh)
        .fetch_one(&db.pool)
        .await
        .expect("fetch fresh status")
        .get(0);
    assert_eq!(fresh_status, "running");
}

#[tokio::test]
async fn finish_failed_retries_once_then_fails_for_good() {
    let db = TestDb::new().await;
    let queue = CrawlQueue::new(db.pool.clone());
    let site_id = make_site(&db.pool, "flaky.example").await;

    let id = queue
        .enqueue(
            site_id,
            "flaky.example",
            CrawlTrigger::Manual,
            2,
            None,
            None,
        )
        .await
        .expect("enqueue");
    queue
        .claim("worker-a")
        .await
        .expect("claim")
        .expect("claimed");

    queue
        .finish_failed(id, "site unreachable", "worker-a")
        .await
        .expect("first failure");

    let (status, attempt): (String, i16) =
        sqlx::query("SELECT status::text, attempt FROM crawls WHERE id = $1")
            .bind(id)
            .fetch_one(&db.pool)
            .await
            .map(|row| (row.get(0), row.get(1)))
            .expect("fetch after first failure");
    assert_eq!(status, "queued");
    assert_eq!(attempt, 1);

    // The 15-minute retry gate must be honored: immediately after the first failure, the row
    // is not claimable yet.
    assert!(
        queue
            .claim("worker-b")
            .await
            .expect("claim after first failure")
            .is_none(),
        "retry gate must block an immediate re-claim"
    );

    // Pull the gate back so we can observe the row land in `queued` with attempt = 1 before
    // simulating the second failure (claim would otherwise require waiting 15 real minutes).
    sqlx::query("UPDATE crawls SET queued_at = now() - interval '1 minute' WHERE id = $1")
        .bind(id)
        .execute(&db.pool)
        .await
        .expect("open the retry gate for the test");
    let reclaimed = queue
        .claim("worker-b")
        .await
        .expect("claim")
        .expect("claimable again");
    assert_eq!(reclaimed.id, id);

    queue
        .finish_failed(id, "site unreachable again", "worker-b")
        .await
        .expect("second failure");
    let (status, reason): (String, Option<String>) =
        sqlx::query("SELECT status::text, failure_reason FROM crawls WHERE id = $1")
            .bind(id)
            .fetch_one(&db.pool)
            .await
            .map(|row| (row.get(0), row.get(1)))
            .expect("fetch after second failure");
    assert_eq!(status, "failed");
    assert_eq!(reason, Some("site unreachable again".to_string()));
}

#[tokio::test]
async fn previous_snapshot_is_none_without_a_done_crawl() {
    let db = TestDb::new().await;
    let queue = CrawlQueue::new(db.pool.clone());
    let site_id = make_site(&db.pool, "no-history.example").await;

    assert!(
        queue
            .previous_snapshot(site_id)
            .await
            .expect("query")
            .is_none()
    );
}

#[tokio::test]
async fn previous_snapshot_rebuilds_pages_from_the_latest_done_crawl() {
    let db = TestDb::new().await;
    let queue = CrawlQueue::new(db.pool.clone());
    let site_id = make_site(&db.pool, "history.example").await;

    let crawl_id: Uuid = sqlx::query(
        "INSERT INTO crawls (site_id, domain, trigger, priority, status, finished_at, summary) \
         VALUES ($1, $2, 'manual', 2, 'done', now(), $3) RETURNING id",
    )
    .bind(site_id)
    .bind("history.example")
    .bind(serde_json::json!({ "stop_reason": { "kind": "completed" } }))
    .fetch_one(&db.pool)
    .await
    .expect("insert done crawl")
    .get(0);

    sqlx::query(
        "INSERT INTO pages (crawl_id, site_id, url, url_hash, status, indexability, title, key_hash, issues) \
         VALUES ($1, $2, 'https://history.example/', $3, 200, 'indexable', 'Home', $4, $5)",
    )
    .bind(crawl_id)
    .bind(site_id)
    .bind(codoseo_store::hash::to_db(42))
    .bind(codoseo_store::hash::to_db(1234))
    .bind(codoseo_store::hash::to_db(0))
    .execute(&db.pool)
    .await
    .expect("insert page");

    let snapshot = queue
        .previous_snapshot(site_id)
        .await
        .expect("query")
        .expect("a done crawl exists");
    assert_eq!(snapshot.pages.len(), 1);
    assert_eq!(snapshot.pages[0].url.as_str(), "https://history.example/");
    assert_eq!(snapshot.pages[0].url_hash, 42);
    assert_eq!(snapshot.pages[0].fields.title.as_deref(), Some("Home"));
    assert!(snapshot.stop.is_complete());
}

#[tokio::test]
async fn heartbeat_updates_progress_on_a_running_crawl() {
    let db = TestDb::new().await;
    let queue = CrawlQueue::new(db.pool.clone());
    let site_id = make_site(&db.pool, "progress.example").await;
    let id = queue
        .enqueue(
            site_id,
            "progress.example",
            CrawlTrigger::Manual,
            2,
            None,
            None,
        )
        .await
        .expect("enqueue");
    queue
        .claim("worker-a")
        .await
        .expect("claim")
        .expect("claimed");

    let progress = Progress {
        pages_done: 7,
        queued: 3,
        failures: 0,
        depth: 2,
        elapsed_ms: 1500,
    };
    queue
        .heartbeat(id, "worker-a", &progress)
        .await
        .expect("heartbeat");

    let (heartbeat_at, stored): (OffsetDateTime, serde_json::Value) =
        sqlx::query("SELECT heartbeat_at, progress FROM crawls WHERE id = $1")
            .bind(id)
            .fetch_one(&db.pool)
            .await
            .map(|row| (row.get(0), row.get(1)))
            .expect("fetch after heartbeat");
    assert!(heartbeat_at <= OffsetDateTime::now_utc());
    assert_eq!(stored["pages_done"], 7);
}

#[tokio::test]
async fn finish_failed_by_a_stale_worker_does_not_clobber_the_new_owner() {
    let db = TestDb::new().await;
    let queue = CrawlQueue::new(db.pool.clone());
    let site_id = make_site(&db.pool, "race.example").await;
    let id = queue
        .enqueue(site_id, "race.example", CrawlTrigger::Manual, 2, None, None)
        .await
        .expect("enqueue");

    // worker-a claims it, then its heartbeat goes stale and requeue_stale puts it back.
    queue
        .claim("worker-a")
        .await
        .expect("claim")
        .expect("claimed by worker-a");
    sqlx::query("UPDATE crawls SET heartbeat_at = now() - interval '1 hour' WHERE id = $1")
        .bind(id)
        .execute(&db.pool)
        .await
        .expect("age the heartbeat");
    let requeued = queue
        .requeue_stale(StdDuration::from_secs(60))
        .await
        .expect("requeue_stale");
    assert_eq!(requeued, 1);

    // worker-b claims the now-queued row and is actively running it.
    let reclaimed = queue
        .claim("worker-b")
        .await
        .expect("claim")
        .expect("claimed by worker-b");
    assert_eq!(reclaimed.id, id);

    // worker-a, unaware it lost the row, finally reports its (stale) failure.
    queue
        .finish_failed(id, "worker-a's stale failure", "worker-a")
        .await
        .expect("finish_failed is a no-op, not an error, for a stale worker");

    let (status, worker_id, failure_reason): (String, Option<String>, Option<String>) =
        sqlx::query("SELECT status::text, worker_id, failure_reason FROM crawls WHERE id = $1")
            .bind(id)
            .fetch_one(&db.pool)
            .await
            .map(|row| (row.get(0), row.get(1), row.get(2)))
            .expect("fetch after the stale finish_failed");
    assert_eq!(status, "running", "worker-b's row must still be running");
    assert_eq!(worker_id, Some("worker-b".to_string()));
    assert_eq!(
        failure_reason, None,
        "worker-a's failure reason must not have landed on worker-b's row"
    );
}

async fn alert_jobs(pool: &sqlx::PgPool) -> Vec<serde_json::Value> {
    sqlx::query_scalar("SELECT payload FROM jobs WHERE kind = 'send_alert' ORDER BY created_at")
        .fetch_all(pool)
        .await
        .expect("read jobs")
}

/// Claims `id` and fails it with `reason`.
async fn claim_and_fail(queue: &CrawlQueue, id: Uuid, reason: &str) {
    queue.claim("w").await.unwrap().expect("claimable");
    queue.finish_failed(id, reason, "w").await.unwrap();
}

#[tokio::test]
async fn the_second_failure_queues_an_unreachable_alert_and_the_first_does_not() {
    let db = TestDb::new().await;
    let queue = CrawlQueue::new(db.pool.clone());
    let site_id = make_site(&db.pool, "down.example").await;
    let id = queue
        .enqueue(
            site_id,
            "down.example",
            CrawlTrigger::Schedule,
            5,
            None,
            None,
        )
        .await
        .unwrap();

    claim_and_fail(&queue, id, "site unreachable: dns").await;
    assert!(
        alert_jobs(&db.pool).await.is_empty(),
        "the retry is still to come"
    );

    sqlx::query("UPDATE crawls SET queued_at = now() - interval '1 minute' WHERE id = $1")
        .bind(id)
        .execute(&db.pool)
        .await
        .unwrap();
    claim_and_fail(&queue, id, "site unreachable: dns").await;
    assert_eq!(
        alert_jobs(&db.pool).await,
        vec![serde_json::json!({ "crawl_id": id, "unreachable": true })]
    );

    // A stale worker repeating the failure changes nothing and queues nothing.
    queue.finish_failed(id, "again", "w").await.unwrap();
    assert_eq!(alert_jobs(&db.pool).await.len(), 1);
}

/// Two scheduled failures with `reason`; the alert jobs queued by then.
async fn alerts_after_two_failures(reason: &str) -> Vec<serde_json::Value> {
    alerts_after_two_failures_with(reason, None).await
}

/// Like [`alerts_after_two_failures`], on a site with an open `robots_unavailable` incident
/// (`Some(quiet)`) or none.
async fn alerts_after_two_failures_with(
    reason: &str,
    robots_incident: Option<bool>,
) -> Vec<serde_json::Value> {
    let db = TestDb::new().await;
    let queue = CrawlQueue::new(db.pool.clone());
    let site_id = make_site(&db.pool, "reasons.example").await;
    if let Some(quiet) = robots_incident {
        sqlx::query(
            "INSERT INTO ai_incidents (site_id, kind, subject, severity, title, summary, evidence, quiet) \
             VALUES ($1, 'robots_unavailable', '', 'critical', 't', 's', '{}'::jsonb, $2)",
        )
        .bind(site_id)
        .bind(quiet)
        .execute(&db.pool)
        .await
        .unwrap();
    }
    let id = queue
        .enqueue(
            site_id,
            "reasons.example",
            CrawlTrigger::Schedule,
            5,
            None,
            None,
        )
        .await
        .unwrap();
    for _ in 0..2 {
        sqlx::query("UPDATE crawls SET queued_at = now() - interval '1 minute' WHERE id = $1")
            .bind(id)
            .execute(&db.pool)
            .await
            .unwrap();
        claim_and_fail(&queue, id, reason).await;
    }
    alert_jobs(&db.pool).await
}

#[tokio::test]
async fn internal_failures_never_queue_an_unreachable_alert() {
    for reason in [
        "finalize failed: pool timed out",
        "internal error",
        "could not load starred pages: boom",
        "exceeds worker memory budget",
    ] {
        assert!(
            alerts_after_two_failures(reason).await.is_empty(),
            "{reason} is our problem, not the site's"
        );
    }
}

#[tokio::test]
async fn blocked_and_unreachable_sites_queue_the_alert() {
    for reason in [
        "site blocked our crawler: 403 on every page",
        "site unreachable: dns error",
    ] {
        assert_eq!(alerts_after_two_failures(reason).await.len(), 1, "{reason}");
    }
}

#[tokio::test]
async fn a_failing_robots_txt_the_owner_was_told_about_queues_no_unreachable_alert() {
    let robots_503 = "site unreachable: robots.txt returned HTTP 503";
    let robots_429 = "site blocked our crawler: robots.txt returned HTTP 429";
    for reason in [robots_503, robots_429] {
        assert!(
            alerts_after_two_failures_with(reason, Some(false))
                .await
                .is_empty(),
            "{reason}: the AI access alert said it"
        );
        // Never announced (the site's baseline) or not recorded: the generic alert goes.
        assert_eq!(
            alerts_after_two_failures_with(reason, Some(true))
                .await
                .len(),
            1
        );
        assert_eq!(alerts_after_two_failures_with(reason, None).await.len(), 1);
    }
    // Any other failure alerts as ever.
    assert_eq!(
        alerts_after_two_failures_with("site unreachable: dns error", Some(false))
            .await
            .len(),
        1
    );
}

#[tokio::test]
async fn a_failed_quick_audit_never_alerts() {
    let db = TestDb::new().await;
    let queue = CrawlQueue::new(db.pool.clone());
    let site_id = make_site(&db.pool, "quick-down.example").await;
    let id = queue
        .enqueue(
            site_id,
            "quick-down.example",
            CrawlTrigger::Quick,
            0,
            None,
            None,
        )
        .await
        .unwrap();
    claim_and_fail(&queue, id, "site unreachable: dns").await;
    let status: String = sqlx::query_scalar("SELECT status::text FROM crawls WHERE id = $1")
        .bind(id)
        .fetch_one(&db.pool)
        .await
        .unwrap();
    assert_eq!(status, "failed");
    assert!(alert_jobs(&db.pool).await.is_empty());
}

fn live_row(n: u32) -> LiveRow {
    LiveRow {
        n,
        url: format!("https://live.example/p/{n}"),
        status: 200,
        error: None,
        response_ms: 40,
        indexability: Indexability::Indexable,
        issues: IssueBits::default(),
        ai_blocked: 0b10,
        ai_of: 10,
        probes: Vec::new(),
    }
}

#[tokio::test]
async fn live_rows_are_added_once_read_in_crawl_order_and_reset_for_a_retry() {
    let db = TestDb::new().await;
    let queue = CrawlQueue::new(db.pool.clone());
    let site_id = make_site(&db.pool, "live.example").await;
    let id = queue
        .enqueue(site_id, "live.example", CrawlTrigger::Manual, 2, None, None)
        .await
        .expect("enqueue");

    // Not running yet: nothing is kept.
    queue
        .add_live_rows(id, "worker-a", &[live_row(1)])
        .await
        .expect("add");
    assert!(
        crawls::live_rows(&db.pool, id, 0, 10)
            .await
            .unwrap()
            .is_empty()
    );

    queue
        .claim("worker-a")
        .await
        .expect("claim")
        .expect("a crawl");
    queue
        .add_live_rows(id, "worker-a", &[live_row(2), live_row(1)])
        .await
        .expect("add");
    // A late write overlapping a newer one keeps the row already there.
    let mut late = live_row(2);
    late.status = 500;
    queue
        .add_live_rows(id, "worker-a", &[late, live_row(3)])
        .await
        .expect("add");

    let rows = crawls::live_rows(&db.pool, id, 0, 10).await.unwrap();
    assert_eq!(rows.iter().map(|r| r.n).collect::<Vec<_>>(), [1, 2, 3]);
    assert_eq!(rows[1], live_row(2));
    let after = crawls::live_rows(&db.pool, id, 1, 1).await.unwrap();
    assert_eq!(after.iter().map(|r| r.n).collect::<Vec<_>>(), [2]);

    queue.clear_live_rows(id).await.expect("clear");
    assert!(
        crawls::live_rows(&db.pool, id, 0, 10)
            .await
            .unwrap()
            .is_empty()
    );
}

/// Claims `id` as `worker`, then lets its heartbeat go stale and runs the sweep, as after a
/// worker killed hard.
async fn claim_and_lose_worker(queue: &CrawlQueue, pool: &sqlx::PgPool, id: Uuid, worker: &str) {
    let claimed = queue.claim(worker).await.unwrap().expect("claimable");
    assert_eq!(claimed.id, id);
    sqlx::query("UPDATE crawls SET heartbeat_at = now() - interval '5 minutes' WHERE id = $1")
        .bind(id)
        .execute(pool)
        .await
        .unwrap();
    assert_eq!(
        queue
            .requeue_stale(StdDuration::from_secs(60))
            .await
            .unwrap(),
        1
    );
}

async fn requeue_state(pool: &sqlx::PgPool, id: Uuid) -> (String, i16, Option<String>) {
    sqlx::query_as("SELECT status::text, stale_requeues, failure_reason FROM crawls WHERE id = $1")
        .bind(id)
        .fetch_one(pool)
        .await
        .unwrap()
}

#[tokio::test]
async fn a_crawl_whose_worker_keeps_dying_fails_the_third_time_instead_of_looping() {
    use codoseo_store::crawl_queue::{MAX_STALE_STALLS, STALE_REASON};
    let db = TestDb::new().await;
    let queue = CrawlQueue::new(db.pool.clone());
    let site_id = make_site(&db.pool, "oom.example").await;
    let id = queue
        .enqueue(site_id, "oom.example", CrawlTrigger::Manual, 2, None, None)
        .await
        .unwrap();
    assert_eq!(MAX_STALE_STALLS, 3);
    // Every user-facing reason reads plainly; never an em dash.
    assert!(!STALE_REASON.contains('\u{2014}'));

    claim_and_lose_worker(&queue, &db.pool, id, "w1").await;
    assert_eq!(
        requeue_state(&db.pool, id).await,
        ("queued".into(), 1, None)
    );
    claim_and_lose_worker(&queue, &db.pool, id, "w2").await;
    assert_eq!(
        requeue_state(&db.pool, id).await,
        ("queued".into(), 2, None)
    );
    claim_and_lose_worker(&queue, &db.pool, id, "w3").await;
    assert_eq!(
        requeue_state(&db.pool, id).await,
        ("failed".into(), 3, Some(STALE_REASON.to_owned()))
    );

    // Failed for good: nothing left to claim, and the sweep leaves it alone.
    assert!(queue.claim("w4").await.unwrap().is_none());
    assert_eq!(
        queue
            .requeue_stale(StdDuration::from_secs(60))
            .await
            .unwrap(),
        0
    );
    let finished: Option<OffsetDateTime> =
        sqlx::query_scalar("SELECT finished_at FROM crawls WHERE id = $1")
            .bind(id)
            .fetch_one(&db.pool)
            .await
            .unwrap();
    assert!(finished.is_some());
    // An internal failure, like the memory budget: no "couldn't reach your site" alert.
    assert!(alert_jobs(&db.pool).await.is_empty());
    let shown = crawls::get(&db.pool, site_id, id).await.unwrap().unwrap();
    assert_eq!(shown.failure_reason.as_deref(), Some(STALE_REASON));
}

#[tokio::test]
async fn a_clean_shutdown_hands_the_crawl_back_without_counting_it() {
    let db = TestDb::new().await;
    let queue = CrawlQueue::new(db.pool.clone());
    let site_id = make_site(&db.pool, "deploys.example").await;
    let id = queue
        .enqueue(
            site_id,
            "deploys.example",
            CrawlTrigger::Schedule,
            5,
            None,
            None,
        )
        .await
        .unwrap();
    let queued_at: OffsetDateTime =
        sqlx::query_scalar("SELECT queued_at FROM crawls WHERE id = $1")
            .bind(id)
            .fetch_one(&db.pool)
            .await
            .unwrap();

    // A busy deploy day: ten deploys in a row cut the crawl off, and it is never failed for it.
    for i in 0..10 {
        let worker = format!("w{i}");
        queue.claim(&worker).await.unwrap().expect("claimable");
        // Another worker can't hand it back.
        assert!(!queue.release(id, "someone-else").await.unwrap());
        assert!(queue.release(id, &worker).await.unwrap());
        let (status, worker_id, heartbeat, requeues, kept_queued_at): (
            String,
            Option<String>,
            Option<OffsetDateTime>,
            i16,
            OffsetDateTime,
        ) = sqlx::query_as(
            "SELECT status::text, worker_id, heartbeat_at, stale_requeues, queued_at \
             FROM crawls WHERE id = $1",
        )
        .bind(id)
        .fetch_one(&db.pool)
        .await
        .unwrap();
        assert_eq!(
            (status.as_str(), worker_id, heartbeat, requeues),
            ("queued", None, None, 0)
        );
        // It keeps its place in the queue.
        assert_eq!(kept_queued_at, queued_at);
        // Handing back twice is harmless.
        assert!(!queue.release(id, &worker).await.unwrap());
    }

    // One hard kill in between still counts once.
    claim_and_lose_worker(&queue, &db.pool, id, "killed").await;
    assert_eq!(
        requeue_state(&db.pool, id).await,
        ("queued".into(), 1, None)
    );

    // A finished crawl is never handed back.
    queue.claim("last").await.unwrap().expect("claimable");
    sqlx::query("UPDATE crawls SET status = 'done', finished_at = now() WHERE id = $1")
        .bind(id)
        .execute(&db.pool)
        .await
        .unwrap();
    assert!(!queue.release(id, "last").await.unwrap());
    assert_eq!(requeue_state(&db.pool, id).await.0, "done");
}

#[tokio::test]
async fn a_quick_audit_is_not_handed_back_and_the_sweep_fails_it_as_before() {
    let db = TestDb::new().await;
    let queue = CrawlQueue::new(db.pool.clone());
    let site_id = make_site(&db.pool, "quick.example").await;
    let id = queue
        .enqueue(
            site_id,
            "quick.example",
            CrawlTrigger::Quick,
            0,
            Some("web"),
            None,
        )
        .await
        .unwrap();
    queue.claim("w").await.unwrap().expect("claimable");
    assert!(!queue.release(id, "w").await.unwrap());
    assert_eq!(requeue_state(&db.pool, id).await.0, "running");
    sqlx::query("UPDATE crawls SET heartbeat_at = now() - interval '5 minutes' WHERE id = $1")
        .bind(id)
        .execute(&db.pool)
        .await
        .unwrap();
    queue
        .requeue_stale(StdDuration::from_secs(60))
        .await
        .unwrap();
    assert_eq!(
        requeue_state(&db.pool, id).await,
        (
            "failed".into(),
            0,
            Some("the crawler stopped before the audit finished".into())
        )
    );
}

/// Claims `id` as `worker`, reports `pages` on a heartbeat, then loses the worker (no clean
/// hand-back: as when a deploy kills it before it can) and runs the sweep.
async fn run_and_lose_worker_at(
    queue: &CrawlQueue,
    pool: &sqlx::PgPool,
    id: Uuid,
    worker: &str,
    pages: u32,
) {
    queue.claim(worker).await.unwrap().expect("claimable");
    let progress = Progress {
        pages_done: pages,
        queued: 10,
        failures: 0,
        depth: 1,
        elapsed_ms: 1000,
    };
    assert!(queue.heartbeat(id, worker, &progress).await.unwrap());
    sqlx::query("UPDATE crawls SET heartbeat_at = now() - interval '5 minutes' WHERE id = $1")
        .bind(id)
        .execute(pool)
        .await
        .unwrap();
    assert_eq!(
        queue
            .requeue_stale(StdDuration::from_secs(60))
            .await
            .unwrap(),
        1
    );
}

async fn stall_state(pool: &sqlx::PgPool, id: Uuid) -> (String, i16, i16, i32) {
    sqlx::query_as(
        "SELECT status::text, stale_requeues, stale_stalls, stale_last_pages FROM crawls \
         WHERE id = $1",
    )
    .bind(id)
    .fetch_one(pool)
    .await
    .unwrap()
}

#[tokio::test]
async fn a_crawl_killed_while_it_advances_is_never_failed_for_it() {
    let db = TestDb::new().await;
    let queue = CrawlQueue::new(db.pool.clone());
    let site_id = make_site(&db.pool, "advancing.example").await;
    let id = queue
        .enqueue(
            site_id,
            "advancing.example",
            CrawlTrigger::Schedule,
            5,
            None,
            None,
        )
        .await
        .unwrap();
    // Five deploys that kill the worker outright, each run getting further than the last.
    for (i, pages) in [120, 450, 900, 1_300, 2_000].into_iter().enumerate() {
        run_and_lose_worker_at(&queue, &db.pool, id, &format!("w{i}"), pages).await;
        assert_eq!(
            stall_state(&db.pool, id).await,
            ("queued".into(), i as i16 + 1, 0, pages as i32)
        );
        // The next run starts with no progress of its own.
        let progress: Option<serde_json::Value> =
            sqlx::query_scalar("SELECT progress FROM crawls WHERE id = $1")
                .bind(id)
                .fetch_one(&db.pool)
                .await
                .unwrap();
        assert_eq!(progress, None);
    }
}

/// A crawl lost its worker at each of `pages` in turn; its state after each.
async fn kills(pages: &[u32]) -> Vec<(String, i16, i16, i32)> {
    let db = TestDb::new().await;
    let queue = CrawlQueue::new(db.pool.clone());
    let site_id = make_site(&db.pool, "kills.example").await;
    let id = queue
        .enqueue(
            site_id,
            "kills.example",
            CrawlTrigger::Manual,
            2,
            None,
            None,
        )
        .await
        .unwrap();
    let mut states = Vec::new();
    for (i, n) in pages.iter().enumerate() {
        run_and_lose_worker_at(&queue, &db.pool, id, &format!("w{i}"), *n).await;
        states.push(stall_state(&db.pool, id).await);
    }
    states
}

fn queued(total: i16, stalls: i16, last: i32) -> (String, i16, i16, i32) {
    ("queued".into(), total, stalls, last)
}

#[tokio::test]
async fn kills_at_different_points_are_not_stalls() {
    // Each run cut off somewhere else (a host restart, a deploy that could not hand back).
    assert_eq!(
        kills(&[8_000, 3_000, 2_000, 5_000]).await,
        vec![
            queued(1, 0, 8_000),
            queued(2, 0, 3_000),
            queued(3, 0, 2_000),
            queued(4, 0, 5_000),
        ]
    );
}

#[tokio::test]
async fn three_kills_at_the_point_of_the_kill_before_fail_the_crawl() {
    // The first kill sets the point (nothing before it to compare with); the next three land
    // within a tenth of the run before (here 300 pages), and the third of those fails it.
    let states = kills(&[3_000, 3_050, 2_990, 3_010]).await;
    assert_eq!(
        states[..3],
        [
            queued(1, 0, 3_000),
            queued(2, 1, 3_050),
            queued(3, 2, 2_990)
        ]
    );
    assert_eq!(states[3], ("failed".into(), 4, 3, 3_010));
}

#[tokio::test]
async fn three_kills_at_the_start_fail_the_crawl() {
    // At most 20 pages is the start, whatever came before.
    assert_eq!(
        kills(&[0, 15, 20]).await,
        vec![
            queued(1, 1, 0),
            queued(2, 2, 15),
            ("failed".into(), 3, 3, 20)
        ]
    );
}

#[tokio::test]
async fn a_kill_elsewhere_between_stalls_starts_the_count_over() {
    assert_eq!(
        kills(&[3_000, 3_010, 3_020, 6_000, 6_050, 6_100]).await,
        vec![
            queued(1, 0, 3_000),
            queued(2, 1, 3_010),
            queued(3, 2, 3_020),
            queued(4, 0, 6_000),
            queued(5, 1, 6_050),
            queued(6, 2, 6_100),
        ]
    );
}

#[tokio::test]
async fn a_failed_crawl_keeps_its_reason_and_pages_and_alerts_nobody() {
    use codoseo_store::crawl_queue::STALE_REASON;
    let db = TestDb::new().await;
    let queue = CrawlQueue::new(db.pool.clone());
    let site_id = make_site(&db.pool, "oom2.example").await;
    let id = queue
        .enqueue(site_id, "oom2.example", CrawlTrigger::Manual, 2, None, None)
        .await
        .unwrap();
    for (i, n) in [3_000, 3_000, 3_000, 3_100].into_iter().enumerate() {
        run_and_lose_worker_at(&queue, &db.pool, id, &format!("w{i}"), n).await;
    }
    assert_eq!(
        requeue_state(&db.pool, id).await,
        ("failed".into(), 4, Some(STALE_REASON.to_owned()))
    );
    let pages: Option<i64> =
        sqlx::query_scalar("SELECT (progress->>'pages_done')::bigint FROM crawls WHERE id = $1")
            .bind(id)
            .fetch_one(&db.pool)
            .await
            .unwrap();
    assert_eq!(pages, Some(3_100));
    assert!(queue.claim("w9").await.unwrap().is_none());
    assert!(alert_jobs(&db.pool).await.is_empty());
}

#[tokio::test]
async fn ten_lost_workers_fail_a_crawl_even_while_it_advances() {
    use codoseo_store::crawl_queue::{MAX_STALE_RUNS, STALE_RUNS_REASON};
    let db = TestDb::new().await;
    let queue = CrawlQueue::new(db.pool.clone());
    let site_id = make_site(&db.pool, "creep.example").await;
    let id = queue
        .enqueue(
            site_id,
            "creep.example",
            CrawlTrigger::Manual,
            2,
            None,
            None,
        )
        .await
        .unwrap();
    assert!(!STALE_RUNS_REASON.contains('\u{2014}'));
    for i in 0..MAX_STALE_RUNS {
        // Each run cut off at a different point: never a stall.
        let pages = if i % 2 == 0 { 1_000 } else { 5_000 };
        run_and_lose_worker_at(&queue, &db.pool, id, &format!("w{i}"), pages).await;
        if i + 1 < MAX_STALE_RUNS {
            assert_eq!(requeue_state(&db.pool, id).await.0, "queued");
        }
    }
    assert_eq!(
        requeue_state(&db.pool, id).await,
        ("failed".into(), 10, Some(STALE_RUNS_REASON.to_owned()))
    );
}

#[tokio::test]
async fn a_retry_after_a_failure_starts_the_stale_counts_over() {
    let db = TestDb::new().await;
    let queue = CrawlQueue::new(db.pool.clone());
    let site_id = make_site(&db.pool, "retry.example").await;
    let id = queue
        .enqueue(
            site_id,
            "retry.example",
            CrawlTrigger::Manual,
            2,
            None,
            None,
        )
        .await
        .unwrap();
    run_and_lose_worker_at(&queue, &db.pool, id, "w1", 0).await;
    run_and_lose_worker_at(&queue, &db.pool, id, "w2", 0).await;
    assert_eq!(stall_state(&db.pool, id).await, ("queued".into(), 2, 2, 0));
    run_and_lose_worker_at(&queue, &db.pool, id, "w3", 500).await;
    queue.claim("w4").await.unwrap().expect("claimable");
    queue
        .finish_failed(id, "internal error", "w4")
        .await
        .unwrap();
    assert_eq!(stall_state(&db.pool, id).await, ("queued".into(), 0, 0, 0));
}

#[tokio::test]
async fn a_worker_that_lost_its_crawl_can_no_longer_write_to_it() {
    let db = TestDb::new().await;
    let queue = CrawlQueue::new(db.pool.clone());
    let site_id = make_site(&db.pool, "handoff.example").await;
    let id = queue
        .enqueue(
            site_id,
            "handoff.example",
            CrawlTrigger::Manual,
            2,
            None,
            None,
        )
        .await
        .unwrap();
    queue.claim("old").await.unwrap().expect("claimable");
    assert!(queue.release(id, "old").await.unwrap());
    queue.claim("new").await.unwrap().expect("claimable");
    let progress = Progress {
        pages_done: 99,
        queued: 0,
        failures: 0,
        depth: 1,
        elapsed_ms: 1,
    };
    // The old worker's leftover writes are all refused.
    assert!(!queue.heartbeat(id, "old", &progress).await.unwrap());
    assert!(!queue.touch(id, "old").await.unwrap());
    queue
        .add_live_rows(id, "old", &[live_row(1)])
        .await
        .unwrap();
    assert!(
        crawls::live_rows(&db.pool, id, 0, 10)
            .await
            .unwrap()
            .is_empty()
    );
    // The new owner's go through.
    queue
        .add_live_rows(id, "new", &[live_row(1)])
        .await
        .unwrap();
    let probe = codoseo_core::output::LiveProbe {
        token: "GPTBot".to_owned(),
        outcome: "same".to_owned(),
        status: Some(200),
    };
    queue
        .set_live_probes(id, "old", &live_row(1).url, std::slice::from_ref(&probe))
        .await
        .unwrap();
    assert!(queue.touch(id, "new").await.unwrap());
    let rows = crawls::live_rows(&db.pool, id, 0, 10).await.unwrap();
    assert_eq!(rows.len(), 1);
    assert!(
        rows[0].probes.is_empty(),
        "the old worker's probes never landed"
    );
    queue
        .set_live_probes(id, "new", &live_row(1).url, &[probe])
        .await
        .unwrap();
    assert_eq!(
        crawls::live_rows(&db.pool, id, 0, 10).await.unwrap()[0]
            .probes
            .len(),
        1
    );
    let stored: Option<serde_json::Value> =
        sqlx::query_scalar("SELECT progress FROM crawls WHERE id = $1")
            .bind(id)
            .fetch_one(&db.pool)
            .await
            .unwrap();
    assert_eq!(stored, None, "the old worker's progress never landed");
}
