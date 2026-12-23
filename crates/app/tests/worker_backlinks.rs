//! Backlinks end to end in the worker, against real local servers: a watched link that is removed
//! is lost on the second look and its owner gets one email that says so; a page that refuses us
//! never alerts; a shutdown hands links back; a public lookup is read, stored and ended.

#[allow(dead_code)]
mod support;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use codoseo::jobs::{JobContext, run_job};
use codoseo::worker::backlinks::{lookup_once, watch_once};
use codoseo_core::Url;
use codoseo_core::backlink::{LinkState, Reading};
use codoseo_core::crawl::{AddressPolicy, Politeness};
use codoseo_crawler::backlinks::BacklinkConfig;
use codoseo_notify::{ChannelKey, Email, GuardedHttp, Mailer};
use codoseo_store::backlink_lookups::{self as lookups, LookupStatus, Started};
use codoseo_store::backlinks::{self, Backlink, Show};
use codoseo_store::jobs::JobQueue;
use codoseo_testkit::{Page, SiteBuilder};
use support::TestDb;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

const LINKED: &str = r#"<p>Try <a href="https://www.example.com/pricing">Example</a>.</p>"#;
const UNLINKED: &str = "<p>Rewritten.</p>";

fn cfg() -> BacklinkConfig {
    BacklinkConfig {
        politeness: Politeness {
            requests_per_sec: 1000.0,
            ..Politeness::unproven()
        },
        ..BacklinkConfig::new(AddressPolicy::AllowPrivate, Duration::from_secs(20))
    }
}

struct World {
    db: TestDb,
    ctx: JobContext,
    mail: Arc<Mutex<Vec<Email>>>,
    site: Uuid,
}

impl World {
    async fn new() -> World {
        let db = TestDb::new().await;
        let (mailer, mail) = Mailer::capture();
        let ctx = JobContext {
            pool: db.pool.clone(),
            mailer,
            channel_key: ChannelKey::derive("test secret"),
            base_url: Url::parse("https://codoseo.test").unwrap(),
            http: GuardedHttp::new(AddressPolicy::AllowPrivate).unwrap(),
            rankorg_url: None,
            recheck: codoseo::recheck::RecheckSettings::new(AddressPolicy::AllowPrivate),
            unsubscribe: codoseo_web::unsubscribe::Signer::derive("test secret"),
        };
        let account: Uuid = sqlx::query_scalar(
            "INSERT INTO accounts (email, email_canonical, plan) \
             VALUES ('owner@example.com', 'owner@example.com', 'lite') RETURNING id",
        )
        .fetch_one(&db.pool)
        .await
        .unwrap();
        let site: Uuid = sqlx::query_scalar(
            "INSERT INTO sites (account_id, domain, start_url) \
             VALUES ($1, 'example.com', 'https://example.com/') RETURNING id",
        )
        .bind(account)
        .fetch_one(&db.pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO crawls (site_id, domain, trigger, status, priority, finished_at) \
             VALUES ($1, 'example.com', 'schedule', 'done', 3, now())",
        )
        .bind(site)
        .execute(&db.pool)
        .await
        .unwrap();
        World {
            db,
            ctx,
            mail,
            site,
        }
    }

    async fn watch(&self, pages: &[Url]) {
        backlinks::add(&self.db.pool, self.site, pages, 100)
            .await
            .unwrap();
    }

    /// Makes every link due and checks until nothing is, as the worker's loop would.
    async fn round(&self) {
        sqlx::query("UPDATE backlinks SET next_check_at = now() - interval '1 second'")
            .execute(&self.db.pool)
            .await
            .unwrap();
        let on = CancellationToken::new();
        while watch_once(&self.db.pool, "w", &cfg(), &on).await.unwrap() {}
    }

    /// Runs the queued jobs until none is left.
    async fn run_jobs(&self) {
        let queue = JobQueue::new(self.db.pool.clone());
        tokio::time::sleep(Duration::from_millis(50)).await;
        while let Some(job) = queue.claim("w").await.unwrap() {
            let id = job.id;
            run_job(&self.ctx, job).await.unwrap();
            queue.complete(id, "w").await.unwrap();
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    async fn links(&self) -> Vec<Backlink> {
        backlinks::list(&self.db.pool, self.site, Show::All, 100, 0)
            .await
            .unwrap()
    }
}

#[tokio::test]
async fn a_removed_link_is_lost_on_the_second_look_and_emailed_once() {
    let w = World::new().await;
    let blog = SiteBuilder::new()
        .page(
            "/post",
            Page::sequence(vec![
                Page::html(LINKED),
                Page::html(UNLINKED),
                Page::html(UNLINKED),
                Page::html(UNLINKED),
            ]),
        )
        .page("/kept", Page::html(LINKED))
        .start()
        .await;
    w.watch(&[blog.url("/post"), blog.url("/kept")]).await;

    w.round().await;
    let links = w.links().await;
    assert!(links.iter().all(|l| l.state == Some(LinkState::Dofollow)));
    let l = links[0].link.as_ref().unwrap();
    assert_eq!(
        (l.anchor.as_str(), l.target.as_str()),
        ("Example", "https://www.example.com/pricing")
    );

    w.round().await;
    w.run_jobs().await;
    assert!(w.mail.lock().unwrap().is_empty(), "one miss says nothing");

    w.round().await;
    w.round().await;
    w.run_jobs().await;
    let mail = w.mail.lock().unwrap().clone();
    assert_eq!(mail.len(), 1, "{mail:?}");
    let m = &mail[0];
    assert_eq!(m.subject, "CodoSEO: 1 backlink change on example.com");
    for needle in [
        "Backlink lost",
        blog.url("/post").as_str(),
        "Link removed from the page",
        &format!("https://codoseo.test/s/{}/backlinks", w.site),
    ] {
        assert!(m.text.contains(needle), "missing {needle}: {}", m.text);
    }
    assert!(!m.text.contains(blog.url("/kept").as_str()));
    assert!(!m.text.contains("latest crawl"), "it was no crawl");
}

#[tokio::test]
async fn a_site_that_refuses_us_never_alerts() {
    let w = World::new().await;
    let blog = SiteBuilder::new()
        .page(
            "/post",
            Page::sequence(vec![Page::html(LINKED), Page::status(403, "no bots")]),
        )
        .start()
        .await;
    w.watch(&[blog.url("/post")]).await;
    for _ in 0..4 {
        w.round().await;
    }
    w.run_jobs().await;
    let l = w.links().await.remove(0);
    assert_eq!(l.state, Some(LinkState::Dofollow));
    assert!(l.note.unwrap().contains("refused our checker (HTTP 403)"));
    assert!(w.mail.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_shutdown_hands_the_links_back() {
    let w = World::new().await;
    let blog = SiteBuilder::new()
        .page("/post", Page::slow(Duration::from_secs(30)))
        .start()
        .await;
    w.watch(&[blog.url("/post")]).await;
    let stop = CancellationToken::new();
    tokio::spawn({
        let stop = stop.clone();
        async move {
            tokio::time::sleep(Duration::from_millis(300)).await;
            stop.cancel();
        }
    });
    sqlx::query("UPDATE backlinks SET next_check_at = now() - interval '1 second'")
        .execute(&w.db.pool)
        .await
        .unwrap();
    assert!(watch_once(&w.db.pool, "w", &cfg(), &stop).await.unwrap());
    let c = backlinks::counts(&w.db.pool, w.site, 100).await.unwrap();
    let held: i64 =
        sqlx::query_scalar("SELECT count(*) FROM backlinks WHERE claimed_at IS NOT NULL")
            .fetch_one(&w.db.pool)
            .await
            .unwrap();
    assert_eq!((c.total, held), (1, 0));
    assert_eq!(w.links().await[0].checked_at, None);
}

#[tokio::test]
async fn a_public_lookup_is_read_stored_and_ended() {
    let db = TestDb::new().await;
    let blog = SiteBuilder::new()
        .page("/post", Page::html(LINKED))
        .page("/none", Page::html(UNLINKED))
        .start()
        .await;
    let pages = [
        blog.url("/none").to_string(),
        "not an address".to_owned(),
        blog.url("/post").to_string(),
    ];
    let Started::Queued(id) = lookups::start(&db.pool, "https://example.com/", &pages, &[])
        .await
        .unwrap()
    else {
        panic!("queued");
    };
    let on = CancellationToken::new();
    assert!(lookup_once(&db.pool, "w", &cfg(), &on).await.unwrap());
    assert!(!lookup_once(&db.pool, "w", &cfg(), &on).await.unwrap());
    let l = lookups::get(&db.pool, id).await.unwrap().unwrap();
    assert_eq!(l.status, LookupStatus::Done);
    let reading = |i: usize| l.pages[i].1.as_ref().map(|c| c.reading.clone());
    assert_eq!(reading(0), Some(Reading::Missing));
    assert_eq!(reading(1), None, "nothing was opened for it");
    assert!(matches!(reading(2), Some(Reading::Found { link }) if link.is_dofollow()));
}
