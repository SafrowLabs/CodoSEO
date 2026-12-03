//! The rendered sample's queue: a sample per crawl that supersedes the site's earlier one; claims
//! by tier (Lite counting as Pro after 10 minutes), accounts in turn, a global cap and one page
//! per domain; heartbeats and finishing that only the claiming worker can do; a sample that
//! settles with its summary; a dead worker's page queued once more, then failed; samples that
//! expire after 6 hours; and pages kept for the latest two crawls of a site.

mod support;

use codoseo_core::check::CheckId;
use codoseo_core::plan::Plan;
use codoseo_store::crawl_queue::{CrawlQueue, CrawlTrigger};
use codoseo_store::render::{
    self, ALL_FAILED_REASON, ClaimedPage, PageOutcome, PageStatus, STALE_REASON, SampleStatus,
    SampleSummary, Tier,
};
use support::TestDb;
use url::Url;
use uuid::Uuid;

async fn account(db: &TestDb, email: &str) -> Uuid {
    sqlx::query_scalar("INSERT INTO accounts (email) VALUES ($1) RETURNING id")
        .bind(email)
        .fetch_one(&db.pool)
        .await
        .expect("insert account")
}

async fn site(db: &TestDb, account: Option<Uuid>, domain: &str) -> Uuid {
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

/// A crawl of `site` that is done.
async fn crawl(db: &TestDb, site: Uuid) -> Uuid {
    let domain: String = sqlx::query_scalar("SELECT domain FROM sites WHERE id = $1")
        .bind(site)
        .fetch_one(&db.pool)
        .await
        .unwrap();
    let id = CrawlQueue::new(db.pool.clone())
        .enqueue(site, &domain, CrawlTrigger::Manual, 2, None, None)
        .await
        .unwrap();
    sqlx::query("UPDATE crawls SET status = 'done', finished_at = clock_timestamp() WHERE id = $1")
        .bind(id)
        .execute(&db.pool)
        .await
        .unwrap();
    id
}

fn urls(domain: &str, n: usize) -> Vec<Url> {
    (1..=n)
        .map(|i| Url::parse(&format!("https://{domain}/p{i}")).unwrap())
        .collect()
}

/// A queued sample of `n` pages for a new crawl of `site`.
async fn sample(db: &TestDb, site: Uuid, tier: Tier, n: usize) -> Uuid {
    let domain: String = sqlx::query_scalar("SELECT domain FROM sites WHERE id = $1")
        .bind(site)
        .fetch_one(&db.pool)
        .await
        .unwrap();
    let c = crawl(db, site).await;
    render::enqueue(&db.pool, c, tier, &urls(&domain, n))
        .await
        .unwrap()
        .expect("queued")
}

/// Moves a sample's queue time back by `minutes`.
async fn age(db: &TestDb, sample: Uuid, minutes: i32) {
    sqlx::query(
        "UPDATE render_samples SET created_at = created_at - make_interval(mins => $2) \
         WHERE id = $1",
    )
    .bind(sample)
    .bind(minutes)
    .execute(&db.pool)
    .await
    .unwrap();
}

async fn claim(db: &TestDb, cap: u32) -> Option<ClaimedPage> {
    render::claim(&db.pool, "w", cap).await.unwrap()
}

fn done(findings: Vec<CheckId>) -> PageOutcome {
    PageOutcome::Done {
        findings,
        result: serde_json::json!({"raw": {}, "rendered": {}}),
    }
}

async fn finish(db: &TestDb, p: &ClaimedPage, outcome: PageOutcome) -> bool {
    render::finish(&db.pool, p.sample_id, p.n, "w", &outcome)
        .await
        .unwrap()
}

/// Claims and finishes pages one at a time with a cap of 1, returning (sample, n) in order.
async fn drain(db: &TestDb, max: usize) -> Vec<(Uuid, i16)> {
    let mut order = Vec::new();
    while order.len() < max {
        let Some(p) = claim(db, 1).await else { break };
        order.push((p.sample_id, p.n));
        assert!(finish(db, &p, done(Vec::new())).await);
    }
    order
}

#[test]
fn tiers_follow_the_plans() {
    assert_eq!(Tier::for_plan(Plan::Free), None);
    assert_eq!(Tier::for_plan(Plan::Lite), Some(Tier::Standard));
    assert_eq!(Tier::for_plan(Plan::Pro), Some(Tier::Priority));
    assert_eq!(Tier::for_plan(Plan::SelfHosted), Some(Tier::Priority));
}

#[test]
fn the_mask_matches_the_render_check_order() {
    assert_eq!(render::findings_mask(&CheckId::RENDER), 0xff);
    assert_eq!(
        render::findings_mask(&[CheckId::RenderTitleChanged, CheckId::TitleMissing]),
        1
    );
    assert_eq!(
        render::findings_from_mask(0b1000_0001),
        vec![CheckId::RenderTitleChanged, CheckId::RenderResourcesBlocked]
    );
}

#[tokio::test]
async fn enqueue_keeps_the_pages_in_order_once_per_crawl() {
    let db = TestDb::new().await;
    let a = account(&db, "a@example.com").await;
    let s = site(&db, Some(a), "a.com").await;
    let c = crawl(&db, s).await;
    let id = render::enqueue(&db.pool, c, Tier::Standard, &urls("a.com", 3))
        .await
        .unwrap()
        .expect("queued");
    // The same crawl again: nothing new.
    assert_eq!(
        render::enqueue(&db.pool, c, Tier::Standard, &urls("a.com", 3))
            .await
            .unwrap(),
        None
    );
    let sample = render::for_crawl(&db.pool, c).await.unwrap().unwrap();
    assert_eq!(sample.id, id);
    assert_eq!(sample.status, SampleStatus::Queued);
    assert_eq!(sample.pages_total, 3);
    let pages = render::pages(&db.pool, id).await.unwrap();
    let got: Vec<(i16, &str)> = pages.iter().map(|p| (p.n, p.url.as_str())).collect();
    assert_eq!(
        got,
        vec![
            (1, "https://a.com/p1"),
            (2, "https://a.com/p2"),
            (3, "https://a.com/p3")
        ]
    );
    assert!(pages.iter().all(|p| p.status == PageStatus::Queued));

    // No pages: a settled empty sample, so the audit can say so.
    let c2 = crawl(&db, s).await;
    let empty = render::enqueue(&db.pool, c2, Tier::Standard, &[])
        .await
        .unwrap()
        .unwrap();
    let empty = render::get(&db.pool, empty).await.unwrap().unwrap();
    assert_eq!((empty.status, empty.pages_total), (SampleStatus::Done, 0));
    // A site no account owns (a no-signup audit): nothing to queue.
    let anon = site(&db, None, "anon.com").await;
    let c3 = crawl(&db, anon).await;
    assert_eq!(
        render::enqueue(&db.pool, c3, Tier::Priority, &urls("anon.com", 2))
            .await
            .unwrap(),
        None
    );
    // At most 50 pages.
    let c4 = crawl(&db, s).await;
    let big = render::enqueue(&db.pool, c4, Tier::Priority, &urls("a.com", 70))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(render::pages(&db.pool, big).await.unwrap().len(), 50);
}

#[tokio::test]
async fn a_newer_crawl_supersedes_the_sites_sample_and_keeps_what_rendered() {
    let db = TestDb::new().await;
    let a = account(&db, "a@example.com").await;
    let s = site(&db, Some(a), "a.com").await;
    let old = sample(&db, s, Tier::Priority, 3).await;
    let first = claim(&db, 1).await.unwrap();
    assert!(finish(&db, &first, done(vec![CheckId::RenderEmptyShell])).await);
    let rendering = claim(&db, 1).await.unwrap();
    assert_eq!((rendering.sample_id, rendering.n), (old, 2));

    let new = sample(&db, s, Tier::Priority, 2).await;
    let old_sample = render::get(&db.pool, old).await.unwrap().unwrap();
    assert_eq!(old_sample.status, SampleStatus::Superseded);
    let statuses: Vec<PageStatus> = render::pages(&db.pool, old)
        .await
        .unwrap()
        .iter()
        .map(|p| p.status)
        .collect();
    assert_eq!(
        statuses,
        vec![PageStatus::Done, PageStatus::Running, PageStatus::Skipped]
    );
    // The page rendering now still finishes, and the superseded sample keeps its status.
    assert!(finish(&db, &rendering, done(Vec::new())).await);
    let old_sample = render::get(&db.pool, old).await.unwrap().unwrap();
    assert_eq!(old_sample.status, SampleStatus::Superseded);
    assert_eq!(old_sample.pages_done, 2);
    // Only the new sample's pages are claimed from now on.
    let next = claim(&db, 1).await.unwrap();
    assert_eq!((next.sample_id, next.n), (new, 1));
}

#[tokio::test]
async fn the_global_cap_and_one_page_per_domain_hold() {
    let db = TestDb::new().await;
    let a = account(&db, "a@example.com").await;
    let b = account(&db, "b@example.com").await;
    let sa = site(&db, Some(a), "a.com").await;
    let sb = site(&db, Some(b), "b.com").await;
    let ia = sample(&db, sa, Tier::Priority, 3).await;
    let ib = sample(&db, sb, Tier::Priority, 3).await;

    // Cap 1: one page, then nothing until it ends.
    let p1 = claim(&db, 1).await.unwrap();
    assert!(claim(&db, 1).await.is_none());
    // Cap 3: the other domain's page, then nothing (each domain already renders one).
    let p2 = claim(&db, 3).await.unwrap();
    assert_ne!(p1.domain, p2.domain);
    assert!(claim(&db, 3).await.is_none());
    assert_eq!(
        [p1.sample_id, p2.sample_id]
            .into_iter()
            .collect::<std::collections::HashSet<_>>(),
        [ia, ib].into_iter().collect()
    );
    // Cap 0 never claims.
    assert!(finish(&db, &p1, done(Vec::new())).await);
    assert!(claim(&db, 0).await.is_none());
    let p3 = claim(&db, 3).await.unwrap();
    assert_eq!(p3.domain, p1.domain);
    assert_eq!(p3.n, 2);
}

#[tokio::test]
async fn pro_goes_before_lite_until_lite_has_waited_ten_minutes() {
    let db = TestDb::new().await;
    let a = account(&db, "lite@example.com").await;
    let b = account(&db, "pro@example.com").await;
    let lite = sample(&db, site(&db, Some(a), "lite.com").await, Tier::Standard, 1).await;
    let pro = sample(&db, site(&db, Some(b), "pro.com").await, Tier::Priority, 1).await;
    // Lite was queued first, but Pro goes first.
    age(&db, lite, 5).await;
    assert_eq!(drain(&db, 2).await, vec![(pro, 1), (lite, 1)]);

    // A Lite sample that has waited past 10 minutes is served like Pro, by when it was queued.
    let c = account(&db, "lite2@example.com").await;
    let d = account(&db, "pro2@example.com").await;
    let lite = sample(
        &db,
        site(&db, Some(c), "lite2.com").await,
        Tier::Standard,
        1,
    )
    .await;
    let pro = sample(&db, site(&db, Some(d), "pro2.com").await, Tier::Priority, 1).await;
    age(&db, lite, 11).await;
    assert_eq!(drain(&db, 2).await, vec![(lite, 1), (pro, 1)]);
}

#[tokio::test]
async fn accounts_take_turns_page_by_page() {
    let db = TestDb::new().await;
    let busy = account(&db, "busy@example.com").await;
    let other = account(&db, "other@example.com").await;
    // The busy account queued two sites' samples first.
    let b1 = sample(
        &db,
        site(&db, Some(busy), "b1.com").await,
        Tier::Priority,
        2,
    )
    .await;
    let b2 = sample(
        &db,
        site(&db, Some(busy), "b2.com").await,
        Tier::Priority,
        2,
    )
    .await;
    let o = sample(
        &db,
        site(&db, Some(other), "o.com").await,
        Tier::Priority,
        2,
    )
    .await;
    age(&db, b1, 3).await;
    age(&db, b2, 2).await;
    let order = drain(&db, 10).await;
    assert_eq!(
        order,
        vec![(b1, 1), (o, 1), (b1, 2), (o, 2), (b2, 1), (b2, 2)]
    );
}

#[tokio::test]
async fn only_the_claiming_worker_beats_and_finishes() {
    let db = TestDb::new().await;
    let a = account(&db, "a@example.com").await;
    let s = site(&db, Some(a), "a.com").await;
    let id = sample(&db, s, Tier::Priority, 1).await;
    let p = claim(&db, 1).await.unwrap();
    assert_eq!(p.sample_id, id);
    assert!(
        render::heartbeat(&db.pool, p.sample_id, p.n, "w")
            .await
            .unwrap()
    );
    assert!(
        !render::heartbeat(&db.pool, p.sample_id, p.n, "other")
            .await
            .unwrap()
    );
    assert!(
        !render::finish(&db.pool, p.sample_id, p.n, "other", &done(Vec::new()))
            .await
            .unwrap()
    );
    assert!(finish(&db, &p, done(Vec::new())).await);
    // Finished: no more beats, and a second finish writes nothing.
    assert!(
        !render::heartbeat(&db.pool, p.sample_id, p.n, "w")
            .await
            .unwrap()
    );
    assert!(!finish(&db, &p, done(Vec::new())).await);
}

#[tokio::test]
async fn a_sample_settles_with_its_summary() {
    let db = TestDb::new().await;
    let a = account(&db, "a@example.com").await;
    let s = site(&db, Some(a), "a.com").await;
    let id = sample(&db, s, Tier::Priority, 3).await;

    let p = claim(&db, 1).await.unwrap();
    let running = render::get(&db.pool, id).await.unwrap().unwrap();
    assert_eq!(running.status, SampleStatus::Running);
    assert!(
        finish(
            &db,
            &p,
            done(vec![CheckId::RenderEmptyShell, CheckId::RenderTitleChanged])
        )
        .await
    );
    let p = claim(&db, 1).await.unwrap();
    assert!(finish(&db, &p, done(vec![CheckId::RenderTitleChanged])).await);
    let mid = render::get(&db.pool, id).await.unwrap().unwrap();
    assert_eq!((mid.status, mid.pages_done), (SampleStatus::Running, 2));
    assert!(mid.summary.is_none());
    let p = claim(&db, 1).await.unwrap();
    let long = "x".repeat(500);
    assert!(finish(&db, &p, PageOutcome::Failed { error: long }).await);

    let settled = render::get(&db.pool, id).await.unwrap().unwrap();
    assert_eq!(settled.status, SampleStatus::Done);
    assert_eq!(settled.pages_done, 3);
    assert!(settled.finished_at.is_some());
    let summary = settled.summary.unwrap();
    assert_eq!((summary.done, summary.failed), (2, 1));
    assert_eq!(
        summary.counts(),
        vec![
            (CheckId::RenderTitleChanged, 2),
            (CheckId::RenderEmptyShell, 1)
        ]
    );
    let pages = render::pages(&db.pool, id).await.unwrap();
    assert_eq!(
        pages[0].findings,
        vec![CheckId::RenderTitleChanged, CheckId::RenderEmptyShell]
    );
    assert!(pages[0].result.is_some());
    assert_eq!(pages[2].status, PageStatus::Failed);
    assert_eq!(pages[2].error.as_ref().unwrap().chars().count(), 200);
}

#[tokio::test]
async fn a_sample_where_nothing_rendered_fails() {
    let db = TestDb::new().await;
    let a = account(&db, "a@example.com").await;
    let id = sample(&db, site(&db, Some(a), "a.com").await, Tier::Priority, 1).await;
    let p = claim(&db, 1).await.unwrap();
    let failed = PageOutcome::Failed {
        error: "timed out".to_owned(),
    };
    assert!(finish(&db, &p, failed).await);
    let s = render::get(&db.pool, id).await.unwrap().unwrap();
    assert_eq!(s.status, SampleStatus::Failed);
    assert_eq!(s.failure_reason.as_deref(), Some(ALL_FAILED_REASON));
    assert_eq!(
        s.summary,
        Some(SampleSummary {
            done: 0,
            failed: 1,
            findings: vec![0; 8]
        })
    );
}

#[tokio::test]
async fn an_oversized_result_is_refused_by_the_database() {
    let db = TestDb::new().await;
    let a = account(&db, "a@example.com").await;
    sample(&db, site(&db, Some(a), "a.com").await, Tier::Priority, 1).await;
    let p = claim(&db, 1).await.unwrap();
    let huge = PageOutcome::Done {
        findings: Vec::new(),
        result: serde_json::json!({ "x": "y".repeat(40_000) }),
    };
    assert!(
        render::finish(&db.pool, p.sample_id, p.n, "w", &huge)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn a_dead_workers_page_is_queued_once_more_then_failed() {
    let db = TestDb::new().await;
    let a = account(&db, "a@example.com").await;
    let id = sample(&db, site(&db, Some(a), "a.com").await, Tier::Priority, 1).await;
    let stale = || async {
        sqlx::query(
            "UPDATE render_pages SET heartbeat_at = now() - interval '10 minutes' \
             WHERE status = 'running'",
        )
        .execute(&db.pool)
        .await
        .unwrap();
        render::requeue_stale(&db.pool, std::time::Duration::from_secs(60))
            .await
            .unwrap()
    };
    let p = claim(&db, 1).await.unwrap();
    // A fresh heartbeat is left alone.
    assert_eq!(
        render::requeue_stale(&db.pool, std::time::Duration::from_secs(60))
            .await
            .unwrap(),
        0
    );
    assert_eq!(stale().await, 1);
    let pages = render::pages(&db.pool, id).await.unwrap();
    assert_eq!((pages[0].status, pages[0].attempt), (PageStatus::Queued, 1));
    // The old worker's late finish writes nothing.
    assert!(!finish(&db, &p, done(Vec::new())).await);

    let again = claim(&db, 1).await.unwrap();
    assert_eq!(again.attempt, 1);
    assert_eq!(stale().await, 1);
    let pages = render::pages(&db.pool, id).await.unwrap();
    assert_eq!(pages[0].status, PageStatus::Failed);
    assert_eq!(pages[0].error.as_deref(), Some(STALE_REASON));
    let s = render::get(&db.pool, id).await.unwrap().unwrap();
    assert_eq!(s.status, SampleStatus::Failed);
    assert!(claim(&db, 1).await.is_none());
}

#[tokio::test]
async fn a_sample_not_finished_in_six_hours_expires() {
    let db = TestDb::new().await;
    let a = account(&db, "a@example.com").await;
    let old = sample(&db, site(&db, Some(a), "a.com").await, Tier::Standard, 2).await;
    let fresh = sample(&db, site(&db, Some(a), "b.com").await, Tier::Standard, 1).await;
    age(&db, old, 6 * 60 - 1).await;
    assert_eq!(render::expire_queued(&db.pool).await.unwrap(), 0);
    age(&db, old, 2).await;
    assert_eq!(render::expire_queued(&db.pool).await.unwrap(), 1);
    let s = render::get(&db.pool, old).await.unwrap().unwrap();
    assert_eq!(s.status, SampleStatus::Expired);
    assert!(
        render::pages(&db.pool, old)
            .await
            .unwrap()
            .iter()
            .all(|p| p.status == PageStatus::Skipped)
    );
    // Only the fresh sample is left to claim.
    assert_eq!(drain(&db, 5).await, vec![(fresh, 1)]);
}

#[tokio::test]
async fn pages_are_kept_for_the_latest_two_crawls() {
    let db = TestDb::new().await;
    let a = account(&db, "a@example.com").await;
    let s = site(&db, Some(a), "a.com").await;
    let mut samples = Vec::new();
    for _ in 0..3 {
        let id = sample(&db, s, Tier::Priority, 1).await;
        let p = claim(&db, 1).await.unwrap();
        assert!(finish(&db, &p, done(Vec::new())).await);
        samples.push(id);
    }
    render::prune(&db.pool, s).await.unwrap();
    let kept: Vec<usize> = {
        let mut v = Vec::new();
        for id in &samples {
            v.push(render::pages(&db.pool, *id).await.unwrap().len());
        }
        v
    };
    assert_eq!(kept, vec![0, 1, 1]);
    // The oldest sample itself stays, with its summary.
    let oldest = render::get(&db.pool, samples[0]).await.unwrap().unwrap();
    assert_eq!(oldest.summary.unwrap().done, 1);
}

#[tokio::test]
async fn deleting_a_site_takes_its_samples() {
    let db = TestDb::new().await;
    let a = account(&db, "a@example.com").await;
    let s = site(&db, Some(a), "a.com").await;
    let id = sample(&db, s, Tier::Priority, 2).await;
    claim(&db, 1).await.unwrap();
    sqlx::query("DELETE FROM sites WHERE id = $1")
        .bind(s)
        .execute(&db.pool)
        .await
        .unwrap();
    assert!(render::get(&db.pool, id).await.unwrap().is_none());
    assert!(claim(&db, 1).await.is_none());
}

#[tokio::test]
async fn racing_workers_never_pass_the_cap() {
    let db = TestDb::new().await;
    for i in 0..4 {
        let a = account(&db, &format!("{i}@example.com")).await;
        sample(
            &db,
            site(&db, Some(a), &format!("s{i}.com")).await,
            Tier::Priority,
            2,
        )
        .await;
    }
    let claims = futures_util::future::join_all((0..6).map(|i| {
        let pool = db.pool.clone();
        async move { render::claim(&pool, &format!("w{i}"), 2).await.unwrap() }
    }))
    .await;
    assert_eq!(claims.iter().flatten().count(), 2);
    let running: i64 =
        sqlx::query_scalar("SELECT count(*) FROM render_pages WHERE status = 'running'")
            .fetch_one(&db.pool)
            .await
            .unwrap();
    assert_eq!(running, 2);
}

#[tokio::test]
async fn a_crawl_with_no_page_to_sample_gets_a_settled_empty_sample() {
    let db = TestDb::new().await;
    let a = account(&db, "a@example.com").await;
    let s = site(&db, Some(a), "a.com").await;
    let older = sample(&db, s, Tier::Priority, 2).await;
    let c = crawl(&db, s).await;
    let id = render::enqueue_empty(&db.pool, c, Tier::Priority, render::NO_PAGES_REASON)
        .await
        .unwrap()
        .unwrap();
    let empty = render::get(&db.pool, id).await.unwrap().unwrap();
    assert_eq!(empty.status, SampleStatus::Done);
    assert_eq!(empty.pages_total, 0);
    assert_eq!(
        empty.failure_reason.as_deref(),
        Some(render::NO_PAGES_REASON)
    );
    assert_eq!(empty.summary.unwrap().done, 0);
    // It supersedes the site's earlier sample, as any new sample does.
    let old = render::get(&db.pool, older).await.unwrap().unwrap();
    assert_eq!(old.status, SampleStatus::Superseded);
    assert!(claim(&db, 1).await.is_none());
}

#[tokio::test]
async fn lockups_are_counted_with_the_sample_and_a_stop_keeps_its_reason() {
    let db = TestDb::new().await;
    let a = account(&db, "a@example.com").await;
    let id = sample(&db, site(&db, Some(a), "a.com").await, Tier::Priority, 3).await;
    assert_eq!(render::add_lockup(&db.pool, id).await.unwrap(), 1);
    assert_eq!(render::add_lockup(&db.pool, id).await.unwrap(), 2);
    render::stop(&db.pool, id, render::STOPPED_REASON)
        .await
        .unwrap();
    let s = render::get(&db.pool, id).await.unwrap().unwrap();
    // Nothing rendered, so it failed, with the stop's reason kept.
    assert_eq!(s.status, SampleStatus::Failed);
    assert_eq!(s.failure_reason.as_deref(), Some(render::STOPPED_REASON));
}

#[tokio::test]
async fn a_crawls_robots_txt_is_read_by_site_and_crawl() {
    let db = TestDb::new().await;
    let a = account(&db, "a@example.com").await;
    let s = site(&db, Some(a), "a.com").await;
    let c = crawl(&db, s).await;
    assert_eq!(
        render::crawl_robots(&db.pool, s, c).await.unwrap(),
        render::CrawlRobots::None
    );
    sqlx::query(
        "INSERT INTO site_files (crawl_id, site_id, robots_status, robots_body) \
         VALUES ($1, $2, 200, 'User-agent: *')",
    )
    .bind(c)
    .bind(s)
    .execute(&db.pool)
    .await
    .unwrap();
    assert_eq!(
        render::crawl_robots(&db.pool, s, c).await.unwrap(),
        render::CrawlRobots::Read(200, "User-agent: *".into())
    );
    // Another site's id finds nothing.
    let other = site(&db, Some(a), "b.com").await;
    assert_eq!(
        render::crawl_robots(&db.pool, other, c).await.unwrap(),
        render::CrawlRobots::None
    );
}

#[tokio::test]
async fn a_crawl_whose_every_page_is_too_long_still_gets_an_empty_sample() {
    let db = TestDb::new().await;
    let a = account(&db, "a@example.com").await;
    let s = site(&db, Some(a), "a.com").await;
    let c = crawl(&db, s).await;
    let long = url::Url::parse(&format!(
        "https://a.com/{}",
        "x".repeat(codoseo_core::url::MAX_URL_LEN)
    ))
    .unwrap();
    let id = render::enqueue(&db.pool, c, Tier::Priority, &[long])
        .await
        .unwrap()
        .expect("an empty sample");
    let empty = render::get(&db.pool, id).await.unwrap().unwrap();
    assert_eq!(empty.pages_total, 0);
    assert_eq!(
        empty.failure_reason.as_deref(),
        Some(render::NO_PAGES_REASON)
    );
    let summary = empty.summary.unwrap();
    assert_eq!(summary.findings.len(), CheckId::RENDER.len());
}

#[tokio::test]
async fn a_page_given_back_is_counted_on_the_page_then_failed() {
    let db = TestDb::new().await;
    let a = account(&db, "a@example.com").await;
    let id = sample(&db, site(&db, Some(a), "a.com").await, Tier::Priority, 2).await;
    for _ in 1..render::MAX_UNAVAILABLE {
        let p = claim(&db, 1).await.unwrap();
        assert_eq!(p.n, 1);
        // Another worker's give-back is refused.
        assert_eq!(
            render::give_back(&db.pool, id, p.n, "other").await.unwrap(),
            render::GiveBack::Gone
        );
        assert_eq!(
            render::give_back(&db.pool, id, p.n, "w").await.unwrap(),
            render::GiveBack::Queued
        );
    }
    // Given back unrendered, the account was not marked served.
    let served: i64 = sqlx::query_scalar("SELECT count(*) FROM render_accounts")
        .fetch_one(&db.pool)
        .await
        .unwrap();
    assert_eq!(served, 0);
    let p = claim(&db, 1).await.unwrap();
    assert_eq!(
        render::give_back(&db.pool, id, p.n, "w").await.unwrap(),
        render::GiveBack::Failed
    );
    let pages = render::pages(&db.pool, id).await.unwrap();
    assert_eq!(pages[0].status, PageStatus::Failed);
    assert_eq!(pages[0].error.as_deref(), Some(render::UNAVAILABLE_REASON));
    assert_eq!(pages[0].attempt, 0);
    assert_eq!(claim(&db, 1).await.unwrap().n, 2);
}

#[tokio::test]
async fn a_stop_at_a_claimed_page_skips_it_with_the_rest() {
    let db = TestDb::new().await;
    let a = account(&db, "a@example.com").await;
    let id = sample(&db, site(&db, Some(a), "a.com").await, Tier::Priority, 3).await;
    let p = claim(&db, 1).await.unwrap();
    render::stop_at(&db.pool, id, p.n, "w", render::PLAN_REASON)
        .await
        .unwrap();
    let pages = render::pages(&db.pool, id).await.unwrap();
    assert!(
        pages.iter().all(|p| p.status == PageStatus::Skipped),
        "{pages:?}"
    );
    let s = render::get(&db.pool, id).await.unwrap().unwrap();
    assert_eq!(s.status, SampleStatus::Failed);
    assert_eq!(s.failure_reason.as_deref(), Some(render::PLAN_REASON));
    assert!(claim(&db, 1).await.is_none());
}

/// Accounts are marked served when a page ends, not when it is claimed (a page given back
/// unrendered must not push its account back). So with more than one page rendering at once,
/// an account with a page running is passed over: otherwise its next page would be claimed
/// ahead of an account that has waited longer.
#[tokio::test]
async fn an_account_renders_one_page_at_a_time() {
    let db = TestDb::new().await;
    let busy = account(&db, "busy@example.com").await;
    let other = account(&db, "other@example.com").await;
    let b1 = sample(
        &db,
        site(&db, Some(busy), "b1.com").await,
        Tier::Priority,
        2,
    )
    .await;
    let b2 = sample(
        &db,
        site(&db, Some(busy), "b2.com").await,
        Tier::Priority,
        2,
    )
    .await;
    let o = sample(
        &db,
        site(&db, Some(other), "o.com").await,
        Tier::Priority,
        2,
    )
    .await;
    age(&db, b1, 3).await;
    age(&db, b2, 2).await;
    let first = claim(&db, 3).await.unwrap();
    assert_eq!(first.sample_id, b1);
    // Not b2 (another of the busy account's sites), though it is older than o.
    let second = claim(&db, 3).await.unwrap();
    assert_eq!(second.sample_id, o);
    assert!(claim(&db, 3).await.is_none());
    assert!(finish(&db, &first, done(Vec::new())).await);
    assert_eq!(claim(&db, 3).await.unwrap().account_id, busy);
}
