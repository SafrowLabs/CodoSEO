//! A page's issue set across the SQL boundary (`codoseo_store::issues`): bits past the first
//! 64 (no check has one yet, so tests set them by number) are written, read back by every reader
//! and tested in SQL from the right column, and rows written before migration 0029 read the same.

mod support;

use std::borrow::Cow;

use codoseo_core::check::{CheckId, IssueBits};
use codoseo_core::crawl::SitemapSummary;
use codoseo_core::output::{CrawlOutput, LinkGraph, LiveRow, SiteSignals, StopReason};
use codoseo_core::page::{Indexability, PageFields, PageRecord};
use codoseo_core::report::{CrawlReport, CrawlSummary};
use codoseo_store::crawl_queue::{CrawlQueue, CrawlTrigger};
use codoseo_store::crawls::{self, LiveFilter};
use codoseo_store::explorer::{self, PageFilter};
use codoseo_store::{export, finalize::finalize, hash, issues};
use sqlx::migrate::Migrator;
use sqlx::postgres::PgPoolOptions;
use sqlx::{Connection, Executor, PgConnection, PgPool};
use support::TestDb;
use url::Url;
use uuid::Uuid;

const WORKER_ID: &str = "test-worker";

async fn make_site(pool: &PgPool, domain: &str) -> Uuid {
    sqlx::query_scalar("INSERT INTO sites (domain, start_url) VALUES ($1, $2) RETURNING id")
        .bind(domain)
        .bind(format!("https://{domain}/"))
        .fetch_one(pool)
        .await
        .expect("insert site")
}

async fn make_crawl(pool: &PgPool, site_id: Uuid, domain: &str) -> Uuid {
    sqlx::query_scalar(
        "INSERT INTO crawls (site_id, domain, trigger, priority, status, worker_id) \
         VALUES ($1, $2, 'manual', 2, 'running', $3) RETURNING id",
    )
    .bind(site_id)
    .bind(domain)
    .bind(WORKER_ID)
    .fetch_one(pool)
    .await
    .expect("insert crawl")
}

fn page(idx: u64, bits: &[u8]) -> PageRecord {
    let mut issues = IssueBits::EMPTY;
    for bit in bits {
        issues.insert_bit(*bit);
    }
    PageRecord {
        url: Url::parse(&format!("https://wide.example/p{idx}")).unwrap(),
        url_hash: idx,
        status: 200,
        redirect_chain: Vec::new(),
        response_ms: 10,
        size_bytes: 100,
        content_type: Some("text/html".to_owned()),
        depth: Some(1),
        in_sitemap: true,
        indexability: Indexability::Indexable,
        fields: PageFields {
            title: Some(format!("Page {idx}")),
            ..PageFields::default()
        },
        inlinks: 0,
        outlinks_internal: 0,
        outlinks_external: 0,
        issues,
        key_hash: idx,
        redirect_target: None,
        outlinks_nofollow: 0,
        error: None,
    }
}

fn output(pages: Vec<PageRecord>) -> CrawlOutput {
    CrawlOutput {
        outbound: Default::default(),
        origin: Url::parse("https://wide.example/").unwrap(),
        pages,
        links: LinkGraph::default(),
        robots: None,
        sitemap: SitemapSummary::default(),
        sitemap_files: Vec::new(),
        stop: StopReason::Completed,
        duration_ms: 500,
        signals: SiteSignals::default(),
        skipped_by_settings: 0,
        urls_too_long: 0,
        past_cap: Default::default(),
        dropped: Default::default(),
        retained_bytes: 0,
        robots_ignored: None,
        structured: Default::default(),
    }
}

fn report() -> CrawlReport {
    CrawlReport {
        health_score: 90,
        checks_passed: 40,
        checks_total: 42,
        counts: Vec::new(),
        inlink_samples: Vec::new(),
        summary: CrawlSummary::default(),
        excluded: Default::default(),
    }
}

/// The URLs of the crawl's pages that match `predicate`, in id order.
async fn matching(pool: &PgPool, crawl_id: Uuid, predicate: &str) -> Vec<String> {
    sqlx::query_scalar(&format!(
        "SELECT url FROM pages WHERE crawl_id = $1 AND {predicate} ORDER BY id"
    ))
    .bind(crawl_id)
    .fetch_all(pool)
    .await
    .unwrap()
}

#[tokio::test]
async fn bits_in_every_word_are_stored_read_and_filtered() {
    let db = TestDb::new().await;
    let pool = &db.pool;
    let site_id = make_site(pool, "wide.example").await;
    let crawl_id = make_crawl(pool, site_id, "wide.example").await;
    let title_missing = CheckId::TitleMissing.bit();
    let pages = vec![
        page(1, &[]),
        page(2, &[title_missing, 63]),
        page(3, &[64, 200]),
        page(4, &[title_missing, 127, 128, 255]),
    ];
    let out = output(pages.clone());
    finalize(
        pool,
        crawl_id,
        site_id,
        WORKER_ID,
        &out,
        &report(),
        &[],
        None,
    )
    .await
    .expect("finalize");

    // Each word lands in its own column, bit for bit.
    let stored: Vec<(i64, i64, i64, i64)> = sqlx::query_as(&format!(
        "SELECT {} FROM pages WHERE crawl_id = $1 ORDER BY id",
        issues::columns("")
    ))
    .bind(crawl_id)
    .fetch_all(pool)
    .await
    .unwrap();
    let stored: Vec<IssueBits> = stored
        .into_iter()
        .map(|(a, b, c, d)| issues::from_db([a, b, c, d]))
        .collect();
    assert_eq!(stored, pages.iter().map(|p| p.issues).collect::<Vec<_>>());
    assert_eq!(
        stored[3].words(),
        [1 << title_missing, 1 << 63, 1, 1 << 63],
        "bit 127 is the top of word 1, 255 the top of word 3"
    );

    // Every reader of `pages` gets the whole set back.
    for p in &pages {
        let detail = explorer::page(pool, site_id, crawl_id, p.url_hash)
            .await
            .unwrap()
            .expect("the page");
        assert_eq!(detail.issues, p.issues, "{}", p.url);
    }
    let exported = export::batch(pool, crawl_id, PageFilter::All, None, 0, 100)
        .await
        .unwrap();
    assert_eq!(
        exported.iter().map(|r| r.issues).collect::<Vec<_>>(),
        stored
    );
    let snapshot = CrawlQueue::new(pool.clone())
        .previous_snapshot(site_id)
        .await
        .unwrap()
        .expect("the finished crawl");
    let mut read: Vec<_> = snapshot
        .pages
        .iter()
        .map(|p| (p.url_hash, p.issues))
        .collect();
    read.sort_by_key(|(h, _)| *h);
    assert_eq!(read.into_iter().map(|(_, b)| b).collect::<Vec<_>>(), stored);

    // A bit test reads the column of the bit's word.
    let url = |i: usize| pages[i].url.to_string();
    for (bit, expected) in [
        (title_missing, vec![url(1), url(3)]),
        (63, vec![url(1)]),
        (64, vec![url(2)]),
        (127, vec![url(3)]),
        (128, vec![url(3)]),
        (200, vec![url(2)]),
        (255, vec![url(3)]),
        (65, vec![]),
        (192, vec![]),
    ] {
        assert_eq!(
            matching(pool, crawl_id, &issues::has_bit("", bit)).await,
            expected,
            "bit {bit}"
        );
    }
    assert_eq!(
        matching(pool, crawl_id, &issues::any("")).await,
        vec![url(1), url(2), url(3)]
    );
    // The same with the bit chosen in the query, as `example_urls` does.
    let pairs: Vec<(i32, String)> = sqlx::query_as(&format!(
        "SELECT b.bit, p.url FROM unnest($2::int[]) AS b(bit) \
         JOIN pages p ON p.crawl_id = $1 AND {} ORDER BY b.bit, p.id",
        issues::has_bit_sql("p.", "b.bit")
    ))
    .bind(crawl_id)
    .bind(vec![63, 64, 200, 255, 254])
    .fetch_all(pool)
    .await
    .unwrap();
    assert_eq!(
        pairs,
        vec![(63, url(1)), (64, url(2)), (200, url(2)), (255, url(3))]
    );

    // The explorer's check filter and example URLs, over a real check.
    let filter = PageFilter::Check(CheckId::TitleMissing);
    assert_eq!(
        explorer::match_count(pool, crawl_id, filter, "")
            .await
            .unwrap(),
        (2, 4)
    );
    let examples = explorer::example_urls(pool, crawl_id, &[CheckId::TitleMissing], 5)
        .await
        .unwrap();
    assert_eq!(examples[&CheckId::TitleMissing], vec![url(1), url(3)]);
}

#[tokio::test]
async fn live_rows_with_high_bits_count_as_having_issues() {
    let db = TestDb::new().await;
    let queue = CrawlQueue::new(db.pool.clone());
    let site_id = make_site(&db.pool, "live-wide.example").await;
    let id = queue
        .enqueue(
            site_id,
            "live-wide.example",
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
        .expect("a crawl");
    let row = |n: u32, bits: &[u8]| {
        let mut issues = IssueBits::EMPTY;
        for bit in bits {
            issues.insert_bit(*bit);
        }
        LiveRow {
            n,
            url: format!("https://live-wide.example/{n}"),
            status: 200,
            error: None,
            response_ms: 10,
            indexability: Indexability::Indexable,
            issues,
            ai_blocked: 0,
            ai_of: 0,
            probes: Vec::new(),
        }
    };
    let rows = [
        row(1, &[]),
        row(2, &[12]),
        row(3, &[200]),
        row(4, &[63, 64]),
    ];
    queue
        .add_live_rows(id, "worker-a", &rows)
        .await
        .expect("add");
    // Written as before while it fits in a number; as words once a higher bit is set.
    let stored: Vec<serde_json::Value> = sqlx::query_scalar(
        "SELECT row->'issues' FROM crawl_live_rows WHERE crawl_id = $1 ORDER BY n",
    )
    .bind(id)
    .fetch_all(&db.pool)
    .await
    .unwrap();
    assert_eq!(
        stored,
        vec![
            serde_json::json!(0),
            serde_json::json!(4096),
            serde_json::json!([0, 0, 0, 256]),
            serde_json::json!([1u64 << 63, 1]),
        ]
    );
    // A row an older worker wrote, its issues one plain number.
    sqlx::query(
        "INSERT INTO crawl_live_rows (crawl_id, n, row) VALUES ($1, 5, \
         jsonb_set($2::jsonb, '{issues}', '9223372036854775808'))",
    )
    .bind(id)
    .bind(serde_json::to_value(row(5, &[])).unwrap())
    .execute(&db.pool)
    .await
    .unwrap();

    let read = crawls::live_rows(&db.pool, id, 0, 10).await.unwrap();
    assert_eq!(&read[..4], &rows);
    assert_eq!(read[4].issues.bits().collect::<Vec<_>>(), vec![63]);
    let flagged = crawls::newest_live_rows(&db.pool, id, LiveFilter::Issues, 10)
        .await
        .unwrap();
    assert_eq!(
        flagged.iter().map(|r| r.n).collect::<Vec<_>>(),
        vec![5, 4, 3, 2]
    );
}

fn admin_url() -> String {
    std::env::var("TEST_DATABASE_URL")
        .unwrap_or_else(|_| "postgres://127.0.0.1/postgres".to_string())
}

#[tokio::test]
async fn migration_0029_keeps_stored_bits_without_rewriting_pages() {
    let name = format!("codoseo_test_{}", Uuid::new_v4().simple());
    let mut admin = PgConnection::connect(&admin_url()).await.unwrap();
    admin
        .execute(format!(r#"CREATE DATABASE "{name}""#).as_str())
        .await
        .unwrap();
    let mut url = Url::parse(&admin_url()).unwrap();
    url.set_path(&format!("/{name}"));
    let pool = PgPoolOptions::new()
        .max_connections(2)
        .connect(url.as_str())
        .await
        .unwrap();

    // Everything up to 0028, then pages as the single-word version wrote them.
    let all: Migrator = sqlx::migrate!();
    let before = Migrator {
        migrations: Cow::Owned(
            all.migrations
                .iter()
                .filter(|m| m.version < 29)
                .cloned()
                .collect(),
        ),
        ..sqlx::migrate!()
    };
    before.run(&pool).await.unwrap();
    let site_id = make_site(&pool, "old.example").await;
    let crawl_id = make_crawl(&pool, site_id, "old.example").await;
    let old: [u64; 3] = [0, 1 << CheckId::TitleMissing.bit(), (1 << 63) | 1];
    for (i, bits) in old.iter().enumerate() {
        sqlx::query(
            "INSERT INTO pages (crawl_id, site_id, url, url_hash, status, indexability, issues) \
             VALUES ($1, $2, $3, $4, 200, 'indexable', $5)",
        )
        .bind(crawl_id)
        .bind(site_id)
        .bind(format!("https://old.example/{i}"))
        .bind(i as i64)
        .bind(hash::to_db(*bits))
        .execute(&pool)
        .await
        .unwrap();
    }
    let file_before: i64 = sqlx::query_scalar("SELECT pg_relation_filenode('pages')::bigint")
        .fetch_one(&pool)
        .await
        .unwrap();

    all.run(&pool)
        .await
        .expect("0029 applies over existing pages");

    let file_after: i64 = sqlx::query_scalar("SELECT pg_relation_filenode('pages')::bigint")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(file_before, file_after, "the table was not rewritten");
    let columns: Vec<(String, String, Option<String>)> = sqlx::query_as(
        "SELECT column_name::text, is_nullable::text, column_default::text \
         FROM information_schema.columns \
         WHERE table_name = 'pages' AND column_name LIKE 'issues%' ORDER BY ordinal_position",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(
        columns,
        issues::COLUMNS
            .iter()
            .map(|c| ((*c).to_owned(), "NO".to_owned(), Some("0".to_owned())))
            .collect::<Vec<_>>()
    );
    for (i, bits) in old.iter().enumerate() {
        let detail = explorer::page(&pool, site_id, crawl_id, i as u64)
            .await
            .unwrap()
            .expect("the page");
        assert_eq!(detail.issues, IssueBits::from_words([*bits, 0, 0, 0]));
    }

    pool.close().await;
    admin
        .execute(format!(r#"DROP DATABASE "{name}" WITH (FORCE)"#).as_str())
        .await
        .unwrap();
}

#[tokio::test]
async fn migration_0032_adds_page_flags_without_rewriting_pages() {
    let name = format!("codoseo_test_{}", Uuid::new_v4().simple());
    let mut admin = PgConnection::connect(&admin_url()).await.unwrap();
    admin
        .execute(format!(r#"CREATE DATABASE "{name}""#).as_str())
        .await
        .unwrap();
    let mut url = Url::parse(&admin_url()).unwrap();
    url.set_path(&format!("/{name}"));
    let pool = PgPoolOptions::new()
        .max_connections(2)
        .connect(url.as_str())
        .await
        .unwrap();

    // Everything before 0032, then a page as the version before it wrote one.
    let all: Migrator = sqlx::migrate!();
    let before = Migrator {
        migrations: Cow::Owned(
            all.migrations
                .iter()
                .filter(|m| m.version < 32)
                .cloned()
                .collect(),
        ),
        ..sqlx::migrate!()
    };
    before.run(&pool).await.unwrap();
    let site_id = make_site(&pool, "old.example").await;
    let crawl_id = make_crawl(&pool, site_id, "old.example").await;
    sqlx::query(
        "INSERT INTO pages (crawl_id, site_id, url, url_hash, status, indexability, issues) \
         VALUES ($1, $2, 'https://old.example/', 1, 200, 'indexable', $3)",
    )
    .bind(crawl_id)
    .bind(site_id)
    .bind(hash::to_db(1 << CheckId::TitleMissing.bit()))
    .execute(&pool)
    .await
    .unwrap();
    let file_before: i64 = sqlx::query_scalar("SELECT pg_relation_filenode('pages')::bigint")
        .fetch_one(&pool)
        .await
        .unwrap();

    all.run(&pool)
        .await
        .expect("0032 applies over existing pages");

    let file_after: i64 = sqlx::query_scalar("SELECT pg_relation_filenode('pages')::bigint")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(file_before, file_after, "the table was not rewritten");
    let column: (String, Option<String>) = sqlx::query_as(
        "SELECT is_nullable::text, column_default::text FROM information_schema.columns \
         WHERE table_name = 'pages' AND column_name = 'page_flags'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(column, ("NO".to_owned(), Some("0".to_owned())));
    let flags: i32 = sqlx::query_scalar("SELECT page_flags FROM pages")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(flags, 0, "an old page reads as nothing found");
    let detail = explorer::page(&pool, site_id, crawl_id, 1)
        .await
        .unwrap()
        .expect("the page");
    assert_eq!(
        detail.issues,
        IssueBits::from_checks(&[CheckId::TitleMissing])
    );

    pool.close().await;
    admin
        .execute(format!(r#"DROP DATABASE "{name}" WITH (FORCE)"#).as_str())
        .await
        .unwrap();
}
