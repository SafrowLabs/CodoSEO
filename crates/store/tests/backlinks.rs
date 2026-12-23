//! Watched backlinks in storage: adding keeps the order, skips what is listed and stops at the
//! plan's limit; a claim takes one site's due links and leaves alone unpaid, paused and
//! over-the-limit ones; a finished check moves the link's state and records a change only when it
//! should; the alert waits for the site's last link; dead workers' links come free. And the
//! public lookups' limits and life cycle.

mod support;

use codoseo_core::Url;
use codoseo_core::backlink::{BacklinkCheck, FoundLink, LinkState, Reading};
use codoseo_store::backlink_lookups::{self as lookups, LookupStatus, Started};
use codoseo_store::backlinks::{self, Added, BATCH, Batch, Show};
use support::TestDb;
use uuid::Uuid;

async fn site(db: &TestDb, plan: &str) -> Uuid {
    let account: Uuid =
        sqlx::query_scalar("INSERT INTO accounts (email, plan) VALUES ($1, $2::plan) RETURNING id")
            .bind(format!("{}@example.com", Uuid::new_v4().simple()))
            .bind(plan)
            .fetch_one(&db.pool)
            .await
            .unwrap();
    sqlx::query_scalar(
        "INSERT INTO sites (account_id, domain, start_url) \
         VALUES ($1, 'example.com', 'https://example.com/') RETURNING id",
    )
    .bind(account)
    .fetch_one(&db.pool)
    .await
    .unwrap()
}

async fn done_crawl(db: &TestDb, site: Uuid) -> Uuid {
    sqlx::query_scalar(
        "INSERT INTO crawls (site_id, domain, trigger, status, priority, finished_at) \
         VALUES ($1, 'example.com', 'schedule', 'done', 3, now()) RETURNING id",
    )
    .bind(site)
    .fetch_one(&db.pool)
    .await
    .unwrap()
}

fn pages(range: std::ops::Range<usize>) -> Vec<Url> {
    range
        .map(|i| Url::parse(&format!("https://blog.test/{i}")).unwrap())
        .collect()
}

fn found(nofollow: bool) -> BacklinkCheck {
    BacklinkCheck {
        reading: Reading::Found {
            link: FoundLink {
                anchor: "Example".to_owned(),
                target: "https://example.com/".to_owned(),
                nofollow,
                links: 1,
                ..FoundLink::default()
            },
        },
        final_url: None,
        out_of_time: false,
    }
}

fn missing() -> BacklinkCheck {
    BacklinkCheck {
        reading: Reading::Missing,
        final_url: None,
        out_of_time: false,
    }
}

async fn claim(db: &TestDb) -> Option<Batch> {
    backlinks::claim(&db.pool, "w").await.unwrap()
}

/// Makes the site's links due and gives every one the same check. Returns the changes recorded.
async fn round(db: &TestDb, site: Uuid, check: &BacklinkCheck) -> usize {
    due(db, site).await;
    let mut changes = 0;
    while let Some(batch) = claim(db).await {
        let checks = vec![check.clone(); batch.links.len()];
        changes += backlinks::finish(&db.pool, "w", &batch, &checks)
            .await
            .unwrap();
    }
    changes
}

/// Due a second ago, so a clock that steps back between two connections can't hide them.
async fn due(db: &TestDb, site: Uuid) {
    sqlx::query(
        "UPDATE backlinks SET next_check_at = now() - interval '1 second' WHERE site_id = $1",
    )
    .bind(site)
    .execute(&db.pool)
    .await
    .unwrap();
}

async fn hours_until_due(db: &TestDb, site: Uuid) -> i64 {
    sqlx::query_scalar(
        "SELECT round(extract(epoch FROM min(next_check_at) - now()) / 3600)::bigint \
         FROM backlinks WHERE site_id = $1",
    )
    .bind(site)
    .fetch_one(&db.pool)
    .await
    .unwrap()
}

async fn alert_jobs(db: &TestDb) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM jobs WHERE kind = 'send_alert'")
        .fetch_one(&db.pool)
        .await
        .unwrap()
}

#[tokio::test]
async fn adding_keeps_the_order_skips_known_pages_and_stops_at_the_limit() {
    let db = TestDb::new().await;
    let s = site(&db, "lite").await;
    let mut list = pages(0..3);
    list.push(list[0].clone());
    let a = backlinks::add(&db.pool, s, &list, 5).await.unwrap();
    assert_eq!(
        a,
        Added {
            added: 3,
            known: 1,
            over: 0
        }
    );
    let a = backlinks::add(&db.pool, s, &pages(1..8), 5).await.unwrap();
    assert_eq!(
        a,
        Added {
            added: 2,
            known: 2,
            over: 3
        }
    );
    let rows = backlinks::list(&db.pool, s, Show::All, 10, 0)
        .await
        .unwrap();
    let urls: Vec<&str> = rows.iter().map(|r| r.url.as_str()).collect();
    assert_eq!(
        urls,
        pages(0..5).iter().map(Url::as_str).collect::<Vec<_>>()
    );

    // Only this site's link can be taken off its list.
    let other = site(&db, "lite").await;
    assert!(
        !backlinks::remove(&db.pool, other, rows[0].id)
            .await
            .unwrap()
    );
    assert!(backlinks::remove(&db.pool, s, rows[0].id).await.unwrap());
    let c = backlinks::counts(&db.pool, s, 100).await.unwrap();
    assert_eq!((c.total, c.checking), (4, 4));
}

#[tokio::test]
async fn only_paying_monitored_unpaused_sites_are_checked() {
    let db = TestDb::new().await;
    let free = site(&db, "free").await;
    let off = site(&db, "pro").await;
    let paused = site(&db, "pro").await;
    for s in [free, off, paused] {
        backlinks::add(&db.pool, s, &pages(0..1), 10).await.unwrap();
    }
    sqlx::query("UPDATE sites SET monitoring_active = false WHERE id = $1")
        .bind(off)
        .execute(&db.pool)
        .await
        .unwrap();
    sqlx::query(
        "UPDATE accounts SET paused = true WHERE id = (SELECT account_id FROM sites WHERE id = $1)",
    )
    .bind(paused)
    .execute(&db.pool)
    .await
    .unwrap();
    assert!(claim(&db).await.is_none());

    let own = site(&db, "self_hosted").await;
    backlinks::add(&db.pool, own, &pages(0..1), 10)
        .await
        .unwrap();
    due(&db, own).await;
    assert_eq!(claim(&db).await.unwrap().site_id, own);
}

#[tokio::test]
async fn links_past_the_plans_limit_are_left_and_never_block_the_line() {
    let db = TestDb::new().await;
    let s = site(&db, "lite").await;
    // Listed on Pro, then downgraded to Lite's 100.
    backlinks::add(&db.pool, s, &pages(0..130), 500)
        .await
        .unwrap();
    due(&db, s).await;
    let mut checked = 0;
    while let Some(batch) = claim(&db).await {
        assert!(batch.links.len() as i64 <= BATCH);
        checked += batch.links.len();
        let checks = vec![found(false); batch.links.len()];
        backlinks::finish(&db.pool, "w", &batch, &checks)
            .await
            .unwrap();
    }
    assert_eq!(checked, 100);
    let c = backlinks::counts(&db.pool, s, 100).await.unwrap();
    assert_eq!((c.total, c.dofollow, c.checking), (130, 100, 0));
}

#[tokio::test]
async fn a_lost_link_is_one_change_after_two_misses_and_one_alert() {
    let db = TestDb::new().await;
    let s = site(&db, "pro").await;
    let crawl = done_crawl(&db, s).await;
    // Two batches' worth, to see that the alert waits for the last.
    backlinks::add(&db.pool, s, &pages(0..60), 500)
        .await
        .unwrap();
    assert_eq!(round(&db, s, &found(false)).await, 0);
    assert_eq!(hours_until_due(&db, s).await, 24);

    // The first miss: nothing said, a second look in 6 hours, still counted as live.
    assert_eq!(round(&db, s, &missing()).await, 0);
    assert_eq!(hours_until_due(&db, s).await, 6);
    let c = backlinks::counts(&db.pool, s, 500).await.unwrap();
    assert_eq!((c.dofollow, c.lost), (60, 0));
    assert_eq!(alert_jobs(&db).await, 0);

    // The second: lost.
    due(&db, s).await;
    let first = claim(&db).await.unwrap();
    let lost = vec![missing(); first.links.len()];
    assert_eq!(
        backlinks::finish(&db.pool, "w", &first, &lost)
            .await
            .unwrap(),
        50
    );
    assert_eq!(alert_jobs(&db).await, 0, "10 links are still due");
    let rest = claim(&db).await.unwrap();
    let lost = vec![missing(); rest.links.len()];
    assert_eq!(
        backlinks::finish(&db.pool, "w", &rest, &lost)
            .await
            .unwrap(),
        10
    );
    assert_eq!(alert_jobs(&db).await, 1);
    let (n, before, after): (i64, String, String) = sqlx::query_as(
        "SELECT count(*), min(before_value), min(after_value) FROM changes \
         WHERE crawl_id = $1 AND kind = 'backlink_lost' AND severity = 'warning'",
    )
    .bind(crawl)
    .fetch_one(&db.pool)
    .await
    .unwrap();
    assert_eq!(
        (n, before.as_str(), after.as_str()),
        (60, "Dofollow", "Link removed from the page")
    );
    let rows = backlinks::list(&db.pool, s, Show::Lost, 1, 0)
        .await
        .unwrap();
    assert_eq!(rows[0].state, Some(LinkState::Missing));
    assert!(rows[0].last_found_at.is_some(), "it remembers it was there");
    // Missing still: nothing new to say.
    assert_eq!(round(&db, s, &missing()).await, 0);
}

#[tokio::test]
async fn an_unreadable_page_keeps_what_was_known_and_says_why() {
    let db = TestDb::new().await;
    let s = site(&db, "pro").await;
    done_crawl(&db, s).await;
    backlinks::add(&db.pool, s, &pages(0..1), 500)
        .await
        .unwrap();
    round(&db, s, &found(true)).await;
    for _ in 0..3 {
        assert_eq!(
            round(
                &db,
                s,
                &BacklinkCheck::unknown("blog.test refused our checker")
            )
            .await,
            0
        );
    }
    let l = backlinks::list(&db.pool, s, Show::Unread, 1, 0)
        .await
        .unwrap()
        .remove(0);
    assert_eq!(l.state, Some(LinkState::Nofollow));
    assert_eq!(l.note.as_deref(), Some("blog.test refused our checker"));
    assert_eq!(l.misses, 0);

    // A page the run had no time for is tried again within the hour.
    let late = BacklinkCheck {
        out_of_time: true,
        ..BacklinkCheck::unknown("The check ran out of time before this page")
    };
    round(&db, s, &late).await;
    assert_eq!(hours_until_due(&db, s).await, 1);
}

#[tokio::test]
async fn a_site_without_a_crawl_and_a_link_removed_meanwhile_record_nothing() {
    let db = TestDb::new().await;
    let s = site(&db, "pro").await;
    backlinks::add(&db.pool, s, &pages(0..2), 500)
        .await
        .unwrap();
    round(&db, s, &found(false)).await;
    assert_eq!(
        round(&db, s, &found(true)).await,
        0,
        "no crawl to record on"
    );
    done_crawl(&db, s).await;
    round(&db, s, &found(false)).await;

    due(&db, s).await;
    let batch = claim(&db).await.unwrap();
    backlinks::remove(&db.pool, s, batch.links[0].id)
        .await
        .unwrap();
    let n = backlinks::finish(&db.pool, "w", &batch, &[found(true), found(true)])
        .await
        .unwrap();
    assert_eq!(n, 1, "only the link still listed");
}

#[tokio::test]
async fn check_now_skips_links_just_checked_and_dead_workers_links_come_free() {
    let db = TestDb::new().await;
    let s = site(&db, "pro").await;
    backlinks::add(&db.pool, s, &pages(0..2), 500)
        .await
        .unwrap();
    round(&db, s, &found(false)).await;
    assert_eq!(backlinks::check_now(&db.pool, s).await.unwrap(), 0);
    sqlx::query("UPDATE backlinks SET checked_at = now() - interval '61 minutes'")
        .execute(&db.pool)
        .await
        .unwrap();
    assert_eq!(backlinks::check_now(&db.pool, s).await.unwrap(), 2);

    due(&db, s).await;
    let batch = claim(&db).await.unwrap();
    assert!(claim(&db).await.is_none(), "claimed once");
    sqlx::query("UPDATE backlinks SET claimed_at = now() - interval '1 hour'")
        .execute(&db.pool)
        .await
        .unwrap();
    let after = std::time::Duration::from_secs(900);
    assert_eq!(backlinks::free_stale(&db.pool, after).await.unwrap(), 2);
    // The dead worker's late result is dropped.
    backlinks::finish(&db.pool, "w", &batch, &[found(true), found(true)])
        .await
        .unwrap();
    let c = backlinks::counts(&db.pool, s, 500).await.unwrap();
    assert_eq!(c.dofollow, 2);

    due(&db, s).await;
    claim(&db).await.unwrap();
    assert_eq!(
        backlinks::release(&db.pool, "w", time::Duration::ZERO)
            .await
            .unwrap(),
        2
    );
    due(&db, s).await;
    assert!(claim(&db).await.is_some());
}

fn page_list(n: usize) -> Vec<String> {
    pages(0..n).iter().map(Url::to_string).collect()
}

#[tokio::test]
async fn a_visitor_has_hourly_and_daily_lookups_across_midnight() {
    let db = TestDb::new().await;
    let (today, yesterday) = (vec![1u8; 32], vec![2u8; 32]);
    let hashes = [today.clone(), yesterday.clone()];
    let start = |hashes: Vec<Vec<u8>>| {
        let pool = db.pool.clone();
        async move {
            lookups::start(&pool, "https://example.com/", &page_list(1), &hashes)
                .await
                .unwrap()
        }
    };
    for _ in 0..lookups::PER_HOUR {
        assert!(matches!(
            start(vec![yesterday.clone()]).await,
            Started::Queued(_)
        ));
    }
    let Started::Limited { retry_after_secs } = start(hashes.to_vec()).await else {
        panic!("the hour is used up, under yesterday's hash");
    };
    assert!((3000..=3600).contains(&retry_after_secs));
    assert!(matches!(
        start(vec![vec![9u8; 32]]).await,
        Started::Queued(_)
    ));

    sqlx::query("UPDATE backlink_lookups SET created_at = now() - interval '2 hours'")
        .execute(&db.pool)
        .await
        .unwrap();
    for _ in 0..3 {
        for _ in 0..lookups::PER_HOUR {
            assert!(matches!(start(hashes.to_vec()).await, Started::Queued(_)));
        }
        sqlx::query("UPDATE backlink_lookups SET created_at = now() - interval '2 hours'")
            .execute(&db.pool)
            .await
            .unwrap();
    }
    let Started::Limited { retry_after_secs } = start(hashes.to_vec()).await else {
        panic!("the day is used up");
    };
    assert!(retry_after_secs > 20 * 3600);
}

#[tokio::test]
async fn new_lookups_are_turned_away_while_too_many_wait() {
    let db = TestDb::new().await;
    for _ in 0..lookups::MAX_OPEN {
        let s = lookups::start(&db.pool, "https://example.com/", &page_list(1), &[])
            .await
            .unwrap();
        assert!(matches!(s, Started::Queued(_)));
    }
    let s = lookups::start(&db.pool, "https://example.com/", &page_list(1), &[])
        .await
        .unwrap();
    assert_eq!(s, Started::Busy);
}

#[tokio::test]
async fn a_lookup_fills_in_ends_and_is_deleted_after_a_week() {
    let db = TestDb::new().await;
    let Started::Queued(id) = lookups::start(&db.pool, "https://example.com/", &page_list(30), &[])
        .await
        .unwrap()
    else {
        panic!("queued");
    };
    let run = lookups::claim(&db.pool, "w").await.unwrap().unwrap();
    assert_eq!((run.id, run.pages.len()), (id, lookups::MAX_PAGES));
    assert!(lookups::claim(&db.pool, "w2").await.unwrap().is_none());

    lookups::settle(&db.pool, id, "w", 3, &found(false))
        .await
        .unwrap();
    lookups::settle(&db.pool, id, "someone else", 4, &missing())
        .await
        .unwrap();
    let l = lookups::get(&db.pool, id).await.unwrap().unwrap();
    assert_eq!(l.status, LookupStatus::Running);
    assert_eq!(l.pages[3].1, Some(found(false)));
    assert_eq!(l.pages.iter().filter(|p| p.1.is_some()).count(), 1);

    // Its worker dies twice: tried again, then failed.
    let stale = || async {
        sqlx::query("UPDATE backlink_lookups SET started_at = now() - interval '1 hour'")
            .execute(&db.pool)
            .await
            .unwrap();
        let after = std::time::Duration::from_secs(900);
        lookups::requeue_stale(&db.pool, after).await.unwrap()
    };
    assert_eq!(stale().await, 1);
    lookups::claim(&db.pool, "w").await.unwrap().unwrap();
    lookups::release(&db.pool, "w").await.unwrap();
    lookups::claim(&db.pool, "w").await.unwrap().unwrap();
    assert_eq!(stale().await, 1);
    let l = lookups::get(&db.pool, id).await.unwrap().unwrap();
    assert_eq!(l.status, LookupStatus::Failed);

    sqlx::query("UPDATE backlink_lookups SET created_at = now() - interval '8 days'")
        .execute(&db.pool)
        .await
        .unwrap();
    let report = codoseo_store::retention::run(&db.pool, None).await.unwrap();
    assert_eq!(report.backlink_lookups_deleted, 1);
    assert!(lookups::get(&db.pool, id).await.unwrap().is_none());
}
