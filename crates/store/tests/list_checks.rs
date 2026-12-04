//! List checks in storage: a start saves the URLs in order and refuses a second one while the
//! first is queued, past the account's caps or the plan's allowance (which it shares with manual
//! crawls); another account can't start one on, or read one of, a site it doesn't own; a claim
//! hands the URLs over in order and never while a crawl of the domain runs (nor a crawl while a
//! list check runs); finish stores the results; each site keeps only its last few; a dead
//! worker's check is queued once more, then failed.

mod support;

use codoseo_core::list_check::{ListResult, Verdict};
use codoseo_store::crawl_queue::{CrawlQueue, CrawlTrigger};
use codoseo_store::crawls::{self, ManualOutcome, ManualWindow};
use codoseo_store::list_checks::{
    self, CapWindow, KEEP_PER_SITE, ListStatus, StartCaps, StartOutcome,
};
use support::TestDb;
use uuid::Uuid;

async fn account(db: &TestDb, email: &str) -> Uuid {
    sqlx::query_scalar("INSERT INTO accounts (email) VALUES ($1) RETURNING id")
        .bind(email)
        .fetch_one(&db.pool)
        .await
        .expect("insert account")
}

async fn site(db: &TestDb, account: Uuid, domain: &str) -> Uuid {
    sqlx::query_scalar(
        "INSERT INTO sites (account_id, domain, start_url) VALUES ($1, $2, $3) RETURNING id",
    )
    .bind(account)
    .bind(domain)
    .bind(format!("https://{domain}/"))
    .fetch_one(&db.pool)
    .await
    .expect("insert site")
}

fn urls(n: usize) -> Vec<String> {
    (1..=n).map(|i| format!("https://e.com/{i}")).collect()
}

async fn start(db: &TestDb, acct: Uuid, s: Uuid, urls: &[String]) -> StartOutcome {
    list_checks::start(&db.pool, acct, s, urls, StartCaps::NONE, None)
        .await
        .expect("start")
}

fn queued(o: StartOutcome) -> Uuid {
    match o {
        StartOutcome::Queued(id) => id,
        other => panic!("expected Queued, got {other:?}"),
    }
}

/// Claims, finishes with one OK result per URL, as the worker would.
async fn run(db: &TestDb, id: Uuid) {
    let claimed = list_checks::claim(&db.pool, "w")
        .await
        .unwrap()
        .expect("claimed");
    assert_eq!(claimed.id, id);
    let results: Vec<ListResult> = claimed
        .urls
        .iter()
        .map(|u| ListResult {
            url: u.clone(),
            verdict: Verdict::Ok,
            hops: Vec::new(),
            final_url: Some(u.clone()),
            final_status: Some(200),
            indexability: None,
            issues: None,
            note: None,
        })
        .collect();
    assert!(
        list_checks::finish(&db.pool, id, "w", &results, false)
            .await
            .unwrap()
    );
}

#[tokio::test]
async fn a_start_saves_the_urls_in_order_and_finish_stores_the_results() {
    let db = TestDb::new().await;
    let ana = account(&db, "ana@example.com").await;
    let s = site(&db, ana, "e.com").await;
    let id = queued(start(&db, ana, s, &urls(3)).await);

    let check = list_checks::get(&db.pool, s, id).await.unwrap().unwrap();
    assert_eq!(check.status, ListStatus::Queued);
    assert_eq!(check.url_count, 3);
    let rows = list_checks::rows(&db.pool, id, None).await.unwrap();
    assert_eq!(
        rows.iter().map(|r| r.url.as_str()).collect::<Vec<_>>(),
        ["https://e.com/1", "https://e.com/2", "https://e.com/3"]
    );
    assert!(rows.iter().all(|r| r.result.is_none()));

    // One at a time per site.
    assert_eq!(start(&db, ana, s, &urls(1)).await, StartOutcome::Busy);

    let claimed = list_checks::claim(&db.pool, "w").await.unwrap().unwrap();
    assert_eq!(claimed.urls, urls(3));
    assert_eq!(claimed.start_url, "https://e.com/");
    assert_eq!(
        list_checks::heartbeat(
            &db.pool,
            id,
            "w",
            Some(list_checks::ListProgress { done: 1, total: 3 })
        )
        .await
        .unwrap(),
        list_checks::Beat::Running
    );
    // Another worker's heartbeat or finish does nothing.
    assert_eq!(
        list_checks::heartbeat(&db.pool, id, "x", None)
            .await
            .unwrap(),
        list_checks::Beat::Gone
    );
    let mut results: Vec<ListResult> = Vec::new();
    for (i, u) in claimed.urls.iter().enumerate() {
        results.push(ListResult {
            url: u.clone(),
            verdict: if i == 1 { Verdict::Broken } else { Verdict::Ok },
            hops: Vec::new(),
            final_url: Some(u.clone()),
            final_status: Some(if i == 1 { 404 } else { 200 }),
            indexability: None,
            issues: None,
            note: None,
        });
    }
    assert!(
        !list_checks::finish(&db.pool, id, "x", &results, false)
            .await
            .unwrap()
    );
    assert!(
        list_checks::finish(&db.pool, id, "w", &results, false)
            .await
            .unwrap()
    );

    let check = list_checks::get(&db.pool, s, id).await.unwrap().unwrap();
    assert_eq!(check.status, ListStatus::Done);
    let summary = check.summary.unwrap();
    assert_eq!(summary.total, 3);
    assert_eq!(summary.count(Verdict::Broken), 1);
    let broken = list_checks::rows(&db.pool, id, Some(Verdict::Broken))
        .await
        .unwrap();
    assert_eq!(broken.len(), 1);
    assert_eq!(broken[0].n, 2);
    assert_eq!(broken[0].result.as_ref().unwrap().final_status, Some(404));
}

#[tokio::test]
async fn another_account_can_neither_start_nor_read_one() {
    let db = TestDb::new().await;
    let ana = account(&db, "ana@example.com").await;
    let bob = account(&db, "bob@example.com").await;
    let s = site(&db, ana, "e.com").await;
    let bobs = site(&db, bob, "b.com").await;
    assert_eq!(start(&db, bob, s, &urls(1)).await, StartOutcome::NotFound);
    let id = queued(start(&db, ana, s, &urls(1)).await);
    // Reads go through the site, which the web side has checked belongs to the user.
    assert!(
        list_checks::get(&db.pool, bobs, id)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        list_checks::history(&db.pool, bobs, 10)
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn the_account_caps_count_every_site_and_survive_pruning() {
    let db = TestDb::new().await;
    let ana = account(&db, "ana@example.com").await;
    let a = site(&db, ana, "a.com").await;
    let b = site(&db, ana, "b.com").await;
    let caps = StartCaps {
        per_hour: Some(3),
        per_day: Some(5),
    };
    for s in [a, b, a] {
        let id = queued(
            list_checks::start(&db.pool, ana, s, &urls(1), caps, None)
                .await
                .unwrap(),
        );
        run(&db, id).await;
    }
    match list_checks::start(&db.pool, ana, b, &urls(1), caps, None)
        .await
        .unwrap()
    {
        StartOutcome::AccountCap { window, frees_at } => {
            assert_eq!(window, CapWindow::Hour);
            assert!(frees_at > time::OffsetDateTime::now_utc());
        }
        other => panic!("expected the hourly cap, got {other:?}"),
    }
    // Deleting every list check does not reset the count.
    sqlx::query("DELETE FROM list_checks")
        .execute(&db.pool)
        .await
        .unwrap();
    assert!(matches!(
        list_checks::start(&db.pool, ana, b, &urls(1), caps, None)
            .await
            .unwrap(),
        StartOutcome::AccountCap { .. }
    ));
    // Older starts drop out of the hour but stay in the day.
    sqlx::query("UPDATE list_check_starts SET at = now() - interval '2 hours'")
        .execute(&db.pool)
        .await
        .unwrap();
    let id = queued(
        list_checks::start(&db.pool, ana, b, &urls(1), caps, None)
            .await
            .unwrap(),
    );
    run(&db, id).await;
    let id = queued(
        list_checks::start(&db.pool, ana, a, &urls(1), caps, None)
            .await
            .unwrap(),
    );
    run(&db, id).await;
    assert!(matches!(
        list_checks::start(&db.pool, ana, a, &urls(1), caps, None)
            .await
            .unwrap(),
        StartOutcome::AccountCap {
            window: CapWindow::Day,
            ..
        }
    ));
}

#[tokio::test]
async fn a_list_check_and_a_manual_crawl_share_the_plans_allowance() {
    let db = TestDb::new().await;
    let ana = account(&db, "ana@example.com").await;
    let s = site(&db, ana, "e.com").await;
    let week = Some(ManualWindow {
        max: 1,
        window: time::Duration::weeks(1),
    });
    let id = queued(
        list_checks::start(&db.pool, ana, s, &urls(1), StartCaps::NONE, week)
            .await
            .unwrap(),
    );
    run(&db, id).await;
    // The week's one manual start is used: no manual crawl...
    assert!(matches!(
        crawls::enqueue_manual_checked(&db.pool, s, "e.com", 4, week)
            .await
            .unwrap(),
        ManualOutcome::LimitReached { .. }
    ));
    assert_eq!(
        crawls::manual_count_since(
            &db.pool,
            s,
            time::OffsetDateTime::now_utc() - time::Duration::days(7)
        )
        .await
        .unwrap(),
        1
    );
    // ...and no second list check.
    assert!(matches!(
        list_checks::start(&db.pool, ana, s, &urls(1), StartCaps::NONE, week)
            .await
            .unwrap(),
        StartOutcome::LimitReached { .. }
    ));

    // The other way round on a fresh site: a manual crawl uses it up for list checks.
    let t = site(&db, ana, "t.com").await;
    assert!(matches!(
        crawls::enqueue_manual_checked(&db.pool, t, "t.com", 4, week)
            .await
            .unwrap(),
        ManualOutcome::Queued { .. }
    ));
    assert!(matches!(
        list_checks::start(&db.pool, ana, t, &urls(1), StartCaps::NONE, week)
            .await
            .unwrap(),
        StartOutcome::LimitReached { .. }
    ));
    // Unlimited plans aren't counted.
    assert!(matches!(
        list_checks::start(&db.pool, ana, t, &urls(1), StartCaps::NONE, None)
            .await
            .unwrap(),
        StartOutcome::Queued(_)
    ));
}

#[tokio::test]
async fn each_site_keeps_its_last_few_list_checks() {
    let db = TestDb::new().await;
    let ana = account(&db, "ana@example.com").await;
    let s = site(&db, ana, "e.com").await;
    let mut ids = Vec::new();
    for _ in 0..KEEP_PER_SITE + 2 {
        let id = queued(start(&db, ana, s, &urls(2)).await);
        run(&db, id).await;
        ids.push(id);
        // Distinct creation times, oldest first.
        sqlx::query("UPDATE list_checks SET created_at = created_at - interval '1 minute'")
            .execute(&db.pool)
            .await
            .unwrap();
    }
    let kept = list_checks::history(&db.pool, s, 100).await.unwrap();
    assert_eq!(kept.len() as i64, KEEP_PER_SITE);
    assert!(
        kept.iter().all(|c| c.id != ids[0] && c.id != ids[1]),
        "the oldest two are gone"
    );
    assert_eq!(kept[0].id, *ids.last().unwrap(), "newest first");
    // The URLs of a pruned check went with it.
    let orphans: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM list_check_urls u \
         WHERE NOT EXISTS (SELECT 1 FROM list_checks c WHERE c.id = u.check_id)",
    )
    .fetch_one(&db.pool)
    .await
    .unwrap();
    assert_eq!(orphans, 0);
    let stored: i64 = sqlx::query_scalar("SELECT count(*) FROM list_check_urls")
        .fetch_one(&db.pool)
        .await
        .unwrap();
    assert_eq!(stored, kept.len() as i64 * 2);
}

#[tokio::test]
async fn a_crawl_and_a_list_check_of_one_domain_never_run_together() {
    let db = TestDb::new().await;
    let ana = account(&db, "ana@example.com").await;
    let s = site(&db, ana, "e.com").await;
    let queue = CrawlQueue::new(db.pool.clone());
    queue
        .enqueue(s, "e.com", CrawlTrigger::Manual, 2, None, None)
        .await
        .unwrap();
    let crawl = queue.claim("w1").await.unwrap().expect("the crawl runs");
    let id = queued(start(&db, ana, s, &urls(1)).await);
    assert!(
        list_checks::claim(&db.pool, "w2").await.unwrap().is_none(),
        "waits for the crawl"
    );
    queue
        .finish_failed(crawl.id, "test over", "w1")
        .await
        .unwrap();
    sqlx::query("UPDATE crawls SET status = 'failed'")
        .execute(&db.pool)
        .await
        .unwrap();
    let claimed = list_checks::claim(&db.pool, "w2").await.unwrap().unwrap();
    assert_eq!(claimed.id, id);

    // Now a crawl waits for the list check.
    queue
        .enqueue(s, "e.com", CrawlTrigger::Schedule, 5, None, None)
        .await
        .unwrap();
    assert!(queue.claim("w1").await.unwrap().is_none());
    list_checks::fail(&db.pool, id, "w2", "test over")
        .await
        .unwrap();
    assert!(queue.claim("w1").await.unwrap().is_some());
}

#[tokio::test]
async fn a_dead_workers_list_check_is_queued_once_more_then_failed() {
    let db = TestDb::new().await;
    let ana = account(&db, "ana@example.com").await;
    let s = site(&db, ana, "e.com").await;
    let id = queued(start(&db, ana, s, &urls(1)).await);
    let stale = |db: &TestDb| {
        let pool = db.pool.clone();
        async move {
            sqlx::query("UPDATE list_checks SET heartbeat_at = now() - interval '10 minutes'")
                .execute(&pool)
                .await
                .unwrap();
            list_checks::requeue_stale(&pool, std::time::Duration::from_secs(45))
                .await
                .unwrap()
        }
    };
    list_checks::claim(&db.pool, "w").await.unwrap().unwrap();
    assert_eq!(stale(&db).await, 1);
    let check = list_checks::get(&db.pool, s, id).await.unwrap().unwrap();
    assert_eq!(check.status, ListStatus::Queued);
    list_checks::claim(&db.pool, "w").await.unwrap().unwrap();
    assert_eq!(stale(&db).await, 1);
    let check = list_checks::get(&db.pool, s, id).await.unwrap().unwrap();
    assert_eq!(check.status, ListStatus::Failed);
    assert_eq!(
        check.failure_reason.as_deref(),
        Some(list_checks::STALE_REASON)
    );
}

fn weekly() -> Option<ManualWindow> {
    Some(ManualWindow {
        max: 1,
        window: time::Duration::weeks(1),
    })
}

#[tokio::test]
async fn cancelling_a_waiting_check_gives_its_allowance_back() {
    let db = TestDb::new().await;
    let ana = account(&db, "ana@example.com").await;
    let s = site(&db, ana, "e.com").await;
    let id = queued(
        list_checks::start(&db.pool, ana, s, &urls(2), StartCaps::NONE, weekly())
            .await
            .unwrap(),
    );
    // Another site's id, or another site, can't cancel it.
    let other = site(&db, ana, "o.com").await;
    assert_eq!(
        list_checks::cancel(&db.pool, other, id).await.unwrap(),
        list_checks::CancelOutcome::NotFound
    );
    assert_eq!(
        list_checks::cancel(&db.pool, s, id).await.unwrap(),
        list_checks::CancelOutcome::Cancelled
    );
    let check = list_checks::get(&db.pool, s, id).await.unwrap().unwrap();
    assert_eq!(check.status, ListStatus::Cancelled);
    assert_eq!(
        check.failure_reason.as_deref(),
        Some(list_checks::CANCELLED_REASON)
    );
    // It never ran: the week's one manual start is free again.
    assert!(matches!(
        list_checks::start(&db.pool, ana, s, &urls(1), StartCaps::NONE, weekly())
            .await
            .unwrap(),
        StartOutcome::Queued(_)
    ));
    assert_eq!(
        list_checks::cancel(&db.pool, s, id).await.unwrap(),
        list_checks::CancelOutcome::NotActive
    );
}

#[tokio::test]
async fn a_running_check_stops_on_its_next_heartbeat_and_keeps_its_results() {
    let db = TestDb::new().await;
    let ana = account(&db, "ana@example.com").await;
    let s = site(&db, ana, "e.com").await;
    let id = queued(
        list_checks::start(&db.pool, ana, s, &urls(2), StartCaps::NONE, weekly())
            .await
            .unwrap(),
    );
    list_checks::claim(&db.pool, "w").await.unwrap().unwrap();
    assert_eq!(
        list_checks::cancel(&db.pool, s, id).await.unwrap(),
        list_checks::CancelOutcome::Stopping
    );
    assert!(
        list_checks::get(&db.pool, s, id)
            .await
            .unwrap()
            .unwrap()
            .cancel_requested
    );
    assert_eq!(
        list_checks::heartbeat(&db.pool, id, "w", None)
            .await
            .unwrap(),
        list_checks::Beat::CancelRequested
    );
    let results = vec![
        ListResult {
            url: "https://e.com/1".to_owned(),
            verdict: Verdict::Ok,
            hops: Vec::new(),
            final_url: Some("https://e.com/1".to_owned()),
            final_status: Some(200),
            indexability: None,
            issues: None,
            note: None,
        },
        ListResult::not_checked(
            "https://e.com/2",
            "The check was cancelled before this address",
        ),
    ];
    assert!(
        list_checks::finish(&db.pool, id, "w", &results, true)
            .await
            .unwrap()
    );
    let check = list_checks::get(&db.pool, s, id).await.unwrap().unwrap();
    assert_eq!(check.status, ListStatus::Cancelled);
    assert_eq!(check.summary.unwrap().count(Verdict::NotChecked), 1);
    // It ran: the allowance stays used.
    assert!(matches!(
        list_checks::start(&db.pool, ana, s, &urls(1), StartCaps::NONE, weekly())
            .await
            .unwrap(),
        StartOutcome::LimitReached { .. }
    ));
}

#[tokio::test]
async fn a_check_waiting_too_long_is_given_up_and_its_allowance_given_back() {
    let db = TestDb::new().await;
    let ana = account(&db, "ana@example.com").await;
    let s = site(&db, ana, "e.com").await;
    let id = queued(
        list_checks::start(&db.pool, ana, s, &urls(1), StartCaps::NONE, weekly())
            .await
            .unwrap(),
    );
    assert_eq!(list_checks::expire_queued(&db.pool).await.unwrap(), 0);
    sqlx::query("UPDATE list_checks SET created_at = now() - interval '7 hours'")
        .execute(&db.pool)
        .await
        .unwrap();
    assert_eq!(list_checks::expire_queued(&db.pool).await.unwrap(), 1);
    let check = list_checks::get(&db.pool, s, id).await.unwrap().unwrap();
    assert_eq!(check.status, ListStatus::Failed);
    assert_eq!(
        check.failure_reason.as_deref(),
        Some(list_checks::EXPIRED_REASON)
    );
    assert!(matches!(
        list_checks::start(&db.pool, ana, s, &urls(1), StartCaps::NONE, weekly())
            .await
            .unwrap(),
        StartOutcome::Queued(_)
    ));
    // One that ran once (queued again after a dead worker) is given up too, and its start stays
    // used.
    let id2 = list_checks::history(&db.pool, s, 1).await.unwrap()[0].id;
    list_checks::claim(&db.pool, "w").await.unwrap().unwrap();
    sqlx::query(
        "UPDATE list_checks SET status = 'queued', attempt = 1, \
           created_at = now() - interval '7 hours' WHERE id = $1",
    )
    .bind(id2)
    .execute(&db.pool)
    .await
    .unwrap();
    assert_eq!(list_checks::expire_queued(&db.pool).await.unwrap(), 1);
    let check = list_checks::get(&db.pool, s, id2).await.unwrap().unwrap();
    assert_eq!(check.status, ListStatus::Failed);
    assert_eq!(
        check.failure_reason.as_deref(),
        Some(list_checks::EXPIRED_STARTED_REASON)
    );
    assert!(matches!(
        list_checks::start(&db.pool, ana, s, &urls(1), StartCaps::NONE, weekly())
            .await
            .unwrap(),
        StartOutcome::LimitReached { .. }
    ));
}

#[tokio::test]
async fn results_are_written_in_batches_whatever_the_list_size() {
    let db = TestDb::new().await;
    let ana = account(&db, "ana@example.com").await;
    let s = site(&db, ana, "e.com").await;
    let id = queued(start(&db, ana, s, &urls(600)).await);
    run(&db, id).await;
    let rows = list_checks::rows(&db.pool, id, None).await.unwrap();
    assert_eq!(rows.len(), 600);
    assert!(
        rows.iter()
            .all(|r| r.result.as_ref().is_some_and(|x| x.url == r.url))
    );
    assert_eq!(rows[599].n, 600);
}

#[tokio::test]
async fn a_refunded_start_frees_the_allowance_but_still_counts_toward_the_caps() {
    let db = TestDb::new().await;
    let ana = account(&db, "ana@example.com").await;
    let s = site(&db, ana, "e.com").await;
    let caps = StartCaps {
        per_hour: Some(2),
        per_day: Some(20),
    };
    for _ in 0..2 {
        let id = queued(
            list_checks::start(&db.pool, ana, s, &urls(1), caps, weekly())
                .await
                .unwrap(),
        );
        assert_eq!(
            list_checks::cancel(&db.pool, s, id).await.unwrap(),
            list_checks::CancelOutcome::Cancelled
        );
        // The week's manual crawl is free again...
        assert_eq!(
            crawls::manual_count_since(
                &db.pool,
                s,
                time::OffsetDateTime::now_utc() - time::Duration::days(7)
            )
            .await
            .unwrap(),
            0
        );
    }
    // ...but a start and cancel loop still meets the hourly cap.
    assert!(matches!(
        list_checks::start(&db.pool, ana, s, &urls(1), caps, weekly())
            .await
            .unwrap(),
        StartOutcome::AccountCap {
            window: CapWindow::Hour,
            ..
        }
    ));
    let refunded: i64 =
        sqlx::query_scalar("SELECT count(*) FROM list_check_starts WHERE refunded_at IS NOT NULL")
            .fetch_one(&db.pool)
            .await
            .unwrap();
    assert_eq!(refunded, 2);
    // The refund and the pruning find a start by its check through an index.
    let indexed: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM pg_indexes WHERE tablename = 'list_check_starts' \
           AND indexdef LIKE '%(check_id)%')",
    )
    .fetch_one(&db.pool)
    .await
    .unwrap();
    assert!(indexed);
}

#[tokio::test]
async fn a_dead_workers_check_its_owner_cancelled_ends_cancelled() {
    let db = TestDb::new().await;
    let ana = account(&db, "ana@example.com").await;
    let s = site(&db, ana, "e.com").await;
    let id = queued(start(&db, ana, s, &urls(1)).await);
    list_checks::claim(&db.pool, "w").await.unwrap().unwrap();
    list_checks::cancel(&db.pool, s, id).await.unwrap();
    sqlx::query("UPDATE list_checks SET heartbeat_at = now() - interval '10 minutes'")
        .execute(&db.pool)
        .await
        .unwrap();
    assert_eq!(
        list_checks::requeue_stale(&db.pool, std::time::Duration::from_secs(45))
            .await
            .unwrap(),
        1
    );
    let check = list_checks::get(&db.pool, s, id).await.unwrap().unwrap();
    assert_eq!(check.status, ListStatus::Cancelled, "not queued again");
    assert_eq!(
        check.failure_reason.as_deref(),
        Some(list_checks::STALE_CANCELLED_REASON)
    );
    // The site's slot is free.
    assert!(matches!(
        start(&db, ana, s, &urls(1)).await,
        StartOutcome::Queued(_)
    ));
}

#[tokio::test]
async fn precheck_answers_like_start_and_writes_nothing() {
    let db = TestDb::new().await;
    let ana = account(&db, "ana@example.com").await;
    let bob = account(&db, "bob@example.com").await;
    let s = site(&db, ana, "e.com").await;
    let check = |who: Uuid| {
        let pool = db.pool.clone();
        async move {
            list_checks::precheck(&pool, who, s, StartCaps::NONE, weekly())
                .await
                .unwrap()
        }
    };
    assert_eq!(check(ana).await, None);
    assert_eq!(check(bob).await, Some(StartOutcome::NotFound));
    let id = queued(
        list_checks::start(&db.pool, ana, s, &urls(1), StartCaps::NONE, weekly())
            .await
            .unwrap(),
    );
    assert_eq!(check(ana).await, Some(StartOutcome::Busy));
    run(&db, id).await;
    assert!(matches!(
        check(ana).await,
        Some(StartOutcome::LimitReached { .. })
    ));
    let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM list_checks")
        .fetch_one(&db.pool)
        .await
        .unwrap();
    assert_eq!(rows, 1);
}

#[tokio::test]
async fn a_list_check_handed_back_on_shutdown_keeps_its_attempt() {
    let db = TestDb::new().await;
    let ana = account(&db, "ana@example.com").await;
    let s = site(&db, ana, "e.com").await;
    let id = queued(start(&db, ana, s, &urls(1)).await);
    let attempt = |pool: sqlx::PgPool| async move {
        sqlx::query_scalar::<_, i16>("SELECT attempt FROM list_checks WHERE id = $1")
            .bind(id)
            .fetch_one(&pool)
            .await
            .unwrap()
    };
    // Five deploys in a row: queued again each time, never counted.
    for i in 0..5 {
        let worker = format!("w{i}");
        list_checks::claim(&db.pool, &worker)
            .await
            .unwrap()
            .unwrap();
        assert!(
            !list_checks::release(&db.pool, id, "someone-else")
                .await
                .unwrap()
        );
        assert!(list_checks::release(&db.pool, id, &worker).await.unwrap());
        assert!(!list_checks::release(&db.pool, id, &worker).await.unwrap());
        let check = list_checks::get(&db.pool, s, id).await.unwrap().unwrap();
        assert_eq!(check.status, ListStatus::Queued);
        assert_eq!(attempt(db.pool.clone()).await, 0);
    }
    // One its owner asked to cancel ends cancelled, as the stale sweep would end it.
    list_checks::claim(&db.pool, "w").await.unwrap().unwrap();
    list_checks::cancel(&db.pool, s, id).await.unwrap();
    assert!(list_checks::release(&db.pool, id, "w").await.unwrap());
    let check = list_checks::get(&db.pool, s, id).await.unwrap().unwrap();
    assert_eq!(check.status, ListStatus::Cancelled);
    assert_eq!(
        check.failure_reason.as_deref(),
        Some(list_checks::STALE_CANCELLED_REASON)
    );
}
