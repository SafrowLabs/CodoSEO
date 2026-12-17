//! T4.3: one-transaction finalize (pages/inlinks via `COPY`, site_files, changes, the crawl's
//! own done/summary update, queuing the 2-crawl retention cleanup, default-rule alert jobs), backed by
//! real Postgres.

mod support;

use codoseo_core::change::{Change, ChangeKind};
use codoseo_core::check::{CheckId, IssueBits, Severity};
use codoseo_core::crawl::SitemapSummary;
use codoseo_core::output::{CrawlOutput, Edge, LinkGraph, SiteSignals, StopReason};
use codoseo_core::page::{
    AiMeta, Indexability, JsonLdStatus, OgTags, PageFields, PageFlags, PageRecord,
};
use codoseo_core::report::{CrawlReport, CrawlSummary};
use codoseo_core::sitemap::{LastmodStats, SitemapFile, SitemapKind};
use codoseo_core::url::url_hash;
use sqlx::Row;
use support::TestDb;
use url::Url;
use uuid::Uuid;

use codoseo_store::crawl_queue::CrawlQueue;
use codoseo_store::finalize::finalize;
use codoseo_store::graph;
use codoseo_store::sitemaps::load_tree;

async fn make_site(pool: &sqlx::PgPool, domain: &str) -> Uuid {
    sqlx::query("INSERT INTO sites (domain, start_url) VALUES ($1, $2) RETURNING id")
        .bind(domain)
        .bind(format!("https://{domain}/"))
        .fetch_one(pool)
        .await
        .expect("insert site")
        .get(0)
}

/// The `worker_id` every test's `finalize()` call uses, matching the row `make_crawl` sets up
/// as the current owner — `finalize`'s ownership guard needs the two to agree.
const WORKER_ID: &str = "test-worker";

async fn make_crawl(pool: &sqlx::PgPool, site_id: Uuid, domain: &str) -> Uuid {
    sqlx::query(
        "INSERT INTO crawls (site_id, domain, trigger, priority, status, worker_id) \
         VALUES ($1, $2, 'manual', 2, 'running', $3) RETURNING id",
    )
    .bind(site_id)
    .bind(domain)
    .bind(WORKER_ID)
    .fetch_one(pool)
    .await
    .expect("insert crawl")
    .get(0)
}

fn sample_page(idx: u64) -> PageRecord {
    PageRecord {
        url: Url::parse(&format!("https://example.com/page{idx}")).unwrap(),
        url_hash: idx,
        status: 200,
        redirect_chain: Vec::new(),
        response_ms: 10,
        size_bytes: 100,
        content_type: Some("text/html".to_string()),
        depth: Some(0),
        in_sitemap: true,
        indexability: Indexability::Indexable,
        fields: PageFields {
            title: Some(format!("Page {idx}")),
            title_count: 1,
            meta_description: Some("desc".to_string()),
            meta_robots: None,
            x_robots_tag: None,
            canonical: None,
            hreflang: Vec::new(),
            h1: vec!["Heading".to_string()],
            h2: Vec::new(),
            word_count: 42,
            content_hash: idx + 1_000_000,
            content_simhash: None,
            images_missing_alt: 0,
            og: OgTags::default(),
            jsonld: JsonLdStatus::default(),
            mixed_content: 0,
            ai: AiMeta::default(),
            raw: Default::default(),
            flags: PageFlags::EMPTY,
            structured: Default::default(),
            pagination: None,
            a11y: Default::default(),
        },
        inlinks: 0,
        outlinks_internal: 0,
        outlinks_external: 0,
        issues: IssueBits::default(),
        key_hash: idx + 2_000_000,
        redirect_target: None,
        outlinks_nofollow: 0,
        error: None,
    }
}

fn empty_output(pages: Vec<PageRecord>, stop: StopReason) -> CrawlOutput {
    CrawlOutput {
        outbound: Default::default(),
        origin: Url::parse("https://example.com/").unwrap(),
        pages,
        links: LinkGraph::default(),
        robots: None,
        sitemap: SitemapSummary::default(),
        sitemap_files: Vec::new(),
        stop,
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

fn empty_report() -> CrawlReport {
    CrawlReport {
        health_score: 95,
        checks_passed: 40,
        checks_total: 42,
        counts: Vec::new(),
        inlink_samples: Vec::new(),
        summary: CrawlSummary::default(),
        excluded: Default::default(),
    }
}

#[tokio::test]
async fn finalize_writes_pages_and_marks_the_crawl_done() {
    let db = TestDb::new().await;
    let site_id = make_site(&db.pool, "happy.example").await;
    let crawl_id = make_crawl(&db.pool, site_id, "happy.example").await;

    let out = empty_output(vec![sample_page(1), sample_page(2)], StopReason::Completed);
    let report = empty_report();
    let changes = vec![Change {
        kind: ChangeKind::ErrorSpike,
        severity: Severity::Critical,
        url: Some(Url::parse("https://example.com/page1").unwrap()),
        before: "0 errors".to_string(),
        after: "5 errors".to_string(),
    }];

    finalize(
        &db.pool, crawl_id, site_id, WORKER_ID, &out, &report, &changes, None,
    )
    .await
    .expect("finalize");

    let (status, health_score): (String, Option<i16>) =
        sqlx::query("SELECT status::text, health_score FROM crawls WHERE id = $1")
            .bind(crawl_id)
            .fetch_one(&db.pool)
            .await
            .map(|row| (row.get(0), row.get(1)))
            .expect("fetch crawl");
    assert_eq!(status, "done");
    assert_eq!(health_score, Some(95));

    let page_count: i64 = sqlx::query_scalar("SELECT count(*) FROM pages WHERE crawl_id = $1")
        .bind(crawl_id)
        .fetch_one(&db.pool)
        .await
        .expect("count pages");
    assert_eq!(page_count, 2);

    let change_count: i64 = sqlx::query_scalar("SELECT count(*) FROM changes WHERE crawl_id = $1")
        .bind(crawl_id)
        .fetch_one(&db.pool)
        .await
        .expect("count changes");
    assert_eq!(change_count, 1);

    // One planning job is queued for the crawl, since it recorded a change.
    let job_count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM jobs WHERE kind = 'send_alert' AND payload->>'crawl_id' = $1",
    )
    .bind(crawl_id.to_string())
    .fetch_one(&db.pool)
    .await
    .expect("count jobs");
    assert_eq!(job_count, 1);
}

#[tokio::test]
async fn finalize_round_trips_the_stop_reason_for_previous_snapshot() {
    let db = TestDb::new().await;
    let site_id = make_site(&db.pool, "stopreason.example").await;
    let crawl_id = make_crawl(&db.pool, site_id, "stopreason.example").await;

    let out = empty_output(
        vec![sample_page(1)],
        StopReason::Blocked("site blocked our crawler".to_string()),
    );
    finalize(
        &db.pool,
        crawl_id,
        site_id,
        WORKER_ID,
        &out,
        &empty_report(),
        &[],
        None,
    )
    .await
    .expect("finalize");

    let queue = CrawlQueue::new(db.pool.clone());
    let snapshot = queue
        .previous_snapshot(site_id)
        .await
        .expect("query")
        .expect("a done crawl exists");
    assert_eq!(
        snapshot.stop,
        StopReason::Blocked("site blocked our crawler".to_string())
    );
}

#[tokio::test]
async fn finalize_writes_the_sitemap_tree_and_load_tree_reads_it() {
    let db = TestDb::new().await;
    let site_id = make_site(&db.pool, "sitemaps.example").await;
    let crawl_id = make_crawl(&db.pool, site_id, "sitemaps.example").await;

    // page1 is linked, page2 only in the sitemap, page3 a 404.
    let mut pages = vec![sample_page(1), sample_page(2), sample_page(3)];
    pages[1].depth = None;
    pages[2].status = 404;
    pages[2].indexability = Indexability::ClientError;
    for p in &mut pages {
        p.url_hash = url_hash(&p.url);
    }
    let sitemap_file =
        |path: &str, kind: SitemapKind, parent: Option<u32>, urls: &[&str]| SitemapFile {
            url: Url::parse(&format!("https://example.com{path}")).unwrap(),
            kind: Some(kind),
            parent,
            failed: false,
            listed: urls.len() as u32,
            lastmod: LastmodStats {
                with: 1,
                distinct: 1,
                min: Some("2026-01-02".to_owned()),
                max: Some("2026-01-02".to_owned()),
                future: 0,
            },
            urls: urls
                .iter()
                .map(|p| format!("https://example.com{p}"))
                .collect(),
        };
    let mut out = empty_output(pages, StopReason::Completed);
    out.sitemap_files = vec![
        sitemap_file("/sitemap.xml", SitemapKind::Index, None, &[]),
        sitemap_file(
            "/pages.xml",
            SitemapKind::UrlSet,
            Some(0),
            &["/page1", "/page2", "/page3", "/page4"],
        ),
    ];
    finalize(
        &db.pool,
        crawl_id,
        site_id,
        WORKER_ID,
        &out,
        &empty_report(),
        &[],
        None,
    )
    .await
    .expect("finalize");

    let tree = load_tree(&db.pool, crawl_id)
        .await
        .expect("query")
        .expect("a tree");
    assert_eq!(tree.files.len(), 2);
    let pages = &tree.files[1];
    assert_eq!(pages.url, "https://example.com/pages.xml");
    assert_eq!(
        (pages.kind, pages.parent),
        (Some(SitemapKind::UrlSet), Some(0))
    );
    assert_eq!(pages.listed, 4);
    assert_eq!(pages.lastmod.min.as_deref(), Some("2026-01-02"));
    let b = &pages.buckets;
    assert_eq!(
        (b.ok, b.orphan, b.broken, b.not_crawled),
        (1, 1, 1, 1),
        "{b:?}"
    );
    assert_eq!(pages.samples.orphan, ["https://example.com/page2"]);
    assert_eq!(pages.samples.not_crawled, ["https://example.com/page4"]);
    assert_eq!(tree.files[0].buckets, pages.buckets);

    // The stored JSON has the documented shape.
    let raw: serde_json::Value =
        sqlx::query_scalar("SELECT sitemap_tree FROM site_files WHERE crawl_id = $1")
            .bind(crawl_id)
            .fetch_one(&db.pool)
            .await
            .expect("raw tree");
    assert_eq!(raw["files"][0]["kind"], "index");
    assert_eq!(raw["files"][1]["buckets"]["broken"], 1);
    assert_eq!(raw["files"][1]["lastmod"]["with"], 1);

    // No row, or a row from before the tree was kept: no tree.
    assert_eq!(
        load_tree(&db.pool, Uuid::new_v4()).await.expect("query"),
        None
    );
    sqlx::query("UPDATE site_files SET sitemap_tree = NULL WHERE crawl_id = $1")
        .bind(crawl_id)
        .execute(&db.pool)
        .await
        .expect("clear tree");
    assert_eq!(load_tree(&db.pool, crawl_id).await.expect("query"), None);
}

#[tokio::test]
async fn finalize_round_trips_ai_meta_and_stores_null_when_empty() {
    let db = TestDb::new().await;
    let site_id = make_site(&db.pool, "aimeta.example").await;
    let crawl_id = make_crawl(&db.pool, site_id, "aimeta.example").await;

    let plain = sample_page(1);
    let mut marked = sample_page(2);
    marked.fields.ai = AiMeta {
        bot_meta: vec![(
            "bingbot".into(),
            "noarchive, \"tab\\\there\"\nline\r\n".into(),
        )],
        nosnippet_words: 17,
        tdm_reservation: Some("1".into()),
        tdm_policy: Some("https://example.com/tdm.json".into()),
    };
    let out = empty_output(vec![plain, marked.clone()], StopReason::Completed);
    finalize(
        &db.pool,
        crawl_id,
        site_id,
        WORKER_ID,
        &out,
        &empty_report(),
        &[],
        None,
    )
    .await
    .expect("finalize");

    let nulls: i64 =
        sqlx::query_scalar("SELECT count(*) FROM pages WHERE crawl_id = $1 AND ai_meta IS NULL")
            .bind(crawl_id)
            .fetch_one(&db.pool)
            .await
            .unwrap();
    assert_eq!(nulls, 1, "only the page without AI markup is NULL");

    let snapshot = CrawlQueue::new(db.pool.clone())
        .previous_snapshot(site_id)
        .await
        .unwrap()
        .expect("a done crawl exists");
    let read = |hash: u64| {
        snapshot
            .pages
            .iter()
            .find(|p| p.url_hash == hash)
            .expect("page")
            .fields
            .ai
            .clone()
    };
    assert!(read(1).is_empty());
    assert_eq!(read(2), marked.fields.ai);
}

#[tokio::test]
async fn nul_in_a_bot_meta_does_not_fail_the_jsonb_copy() {
    let db = TestDb::new().await;
    let site_id = make_site(&db.pool, "nul.example").await;
    let crawl_id = make_crawl(&db.pool, site_id, "nul.example").await;
    let mut page = sample_page(1);
    page.fields.ai.bot_meta = vec![("bingbot".into(), "no\u{0}archive".into())];
    let out = empty_output(vec![page], StopReason::Completed);
    finalize(
        &db.pool,
        crawl_id,
        site_id,
        WORKER_ID,
        &out,
        &empty_report(),
        &[],
        None,
    )
    .await
    .expect("finalize");
    let snapshot = CrawlQueue::new(db.pool.clone())
        .previous_snapshot(site_id)
        .await
        .unwrap()
        .expect("a done crawl exists");
    assert_eq!(snapshot.pages[0].fields.ai.bot_meta[0].1, "noarchive");
}

#[tokio::test]
async fn finalize_is_atomic_when_a_change_fails_to_insert() {
    let db = TestDb::new().await;
    let site_id = make_site(&db.pool, "atomic.example").await;
    let crawl_id = make_crawl(&db.pool, site_id, "atomic.example").await;

    let out = empty_output(vec![sample_page(1), sample_page(2)], StopReason::Completed);
    // Postgres TEXT columns reject an embedded NUL byte outright, so this change insert fails
    // partway through the transaction, after pages/inlinks/site_files have already been copied.
    let changes = vec![Change {
        kind: ChangeKind::ErrorSpike,
        severity: Severity::Critical,
        url: None,
        before: "bad\u{0}value".to_string(),
        after: "after".to_string(),
    }];

    let result = finalize(
        &db.pool,
        crawl_id,
        site_id,
        WORKER_ID,
        &out,
        &empty_report(),
        &changes,
        None,
    )
    .await;
    assert!(result.is_err(), "the NUL byte must make finalize fail");

    for (table, query) in [
        ("pages", "SELECT count(*) FROM pages WHERE crawl_id = $1"),
        (
            "inlinks",
            "SELECT count(*) FROM inlinks WHERE crawl_id = $1",
        ),
        (
            "site_files",
            "SELECT count(*) FROM site_files WHERE crawl_id = $1",
        ),
        (
            "changes",
            "SELECT count(*) FROM changes WHERE crawl_id = $1",
        ),
    ] {
        let count: i64 = sqlx::query_scalar(query)
            .bind(crawl_id)
            .fetch_one(&db.pool)
            .await
            .unwrap_or_else(|e| panic!("count {table}: {e}"));
        assert_eq!(
            count, 0,
            "{table} must be empty after a rolled-back finalize"
        );
    }

    let job_count: i64 =
        sqlx::query_scalar("SELECT count(*) FROM jobs WHERE payload->>'crawl_id' = $1")
            .bind(crawl_id.to_string())
            .fetch_one(&db.pool)
            .await
            .expect("count jobs");
    assert_eq!(job_count, 0);

    let status: String = sqlx::query_scalar("SELECT status::text FROM crawls WHERE id = $1")
        .bind(crawl_id)
        .fetch_one(&db.pool)
        .await
        .expect("fetch crawl status");
    assert_eq!(status, "running", "the crawl row itself must be untouched");
}

#[tokio::test]
async fn finalize_keeps_only_the_latest_two_done_crawls_pages() {
    let db = TestDb::new().await;
    let site_id = make_site(&db.pool, "retention.example").await;

    // Seed 3 prior `done` crawls, each with one page, oldest first.
    let mut old_crawl_ids = Vec::new();
    for i in 0..3 {
        let crawl_id: Uuid = sqlx::query(
            "INSERT INTO crawls (site_id, domain, trigger, priority, status, finished_at) \
             VALUES ($1, $2, 'manual', 2, 'done', now() - ($3 || ' hours')::interval) \
             RETURNING id",
        )
        .bind(site_id)
        .bind("retention.example")
        .bind((10 - i).to_string())
        .fetch_one(&db.pool)
        .await
        .expect("insert seeded crawl")
        .get(0);
        sqlx::query(
            "INSERT INTO pages (crawl_id, site_id, url, url_hash, status, indexability) \
             VALUES ($1, $2, 'https://retention.example/', 1, 200, 'indexable')",
        )
        .bind(crawl_id)
        .bind(site_id)
        .execute(&db.pool)
        .await
        .expect("insert seeded page");
        sqlx::query(
            "INSERT INTO crawl_graphs (crawl_id, pages, edges, body) VALUES ($1, 0, 0, '')",
        )
        .bind(crawl_id)
        .execute(&db.pool)
        .await
        .expect("insert seeded graph");
        old_crawl_ids.push(crawl_id);
    }

    let current_crawl_id = make_crawl(&db.pool, site_id, "retention.example").await;
    let out = empty_output(vec![sample_page(99)], StopReason::Completed);
    finalize(
        &db.pool,
        current_crawl_id,
        site_id,
        WORKER_ID,
        &out,
        &empty_report(),
        &[],
        None,
    )
    .await
    .expect("finalize");

    // Finalize only queues the older crawls; their rows go after the commit, in batches.
    let mut queued: Vec<Uuid> = sqlx::query_scalar("SELECT crawl_id FROM crawl_detail_prunes")
        .fetch_all(&db.pool)
        .await
        .unwrap();
    queued.sort();
    let mut oldest = vec![old_crawl_ids[0], old_crawl_ids[1]];
    oldest.sort();
    assert_eq!(queued, oldest);
    codoseo_store::prune::prune_all(&db.pool, codoseo_store::prune::BATCH)
        .await
        .expect("prune");

    // Oldest 2 of the 4 total `done` crawls (seeded crawl 0 and 1) must have lost their pages;
    // the newest seeded one (crawl 2) and the one just finalized must keep theirs.
    let remaining: Vec<Uuid> = sqlx::query_scalar("SELECT DISTINCT crawl_id FROM pages")
        .fetch_all(&db.pool)
        .await
        .expect("remaining pages");
    assert!(!remaining.contains(&old_crawl_ids[0]));
    assert!(!remaining.contains(&old_crawl_ids[1]));
    assert!(remaining.contains(&old_crawl_ids[2]));
    assert!(remaining.contains(&current_crawl_id));
    assert_eq!(remaining.len(), 2);

    // Their graphs go with them.
    let mut graphs: Vec<Uuid> = sqlx::query_scalar("SELECT crawl_id FROM crawl_graphs")
        .fetch_all(&db.pool)
        .await
        .expect("remaining graphs");
    graphs.sort();
    let mut kept = vec![old_crawl_ids[2], current_crawl_id];
    kept.sort();
    assert_eq!(graphs, kept);
}

#[tokio::test]
async fn finalize_keeps_the_whole_link_graph() {
    let db = TestDb::new().await;
    let site_id = make_site(&db.pool, "graph.example").await;
    let crawl_id = make_crawl(&db.pool, site_id, "graph.example").await;

    let mut pages: Vec<PageRecord> = (0..4).map(sample_page).collect();
    pages[1].depth = Some(1);
    pages[2].depth = Some(1);
    pages[3].depth = Some(2);
    let mut out = empty_output(pages, StopReason::Completed);
    let edge = |from, to, anchor, nofollow| Edge {
        from,
        to,
        anchor,
        nofollow,
    };
    out.links = LinkGraph {
        edges: vec![
            edge(0, 1, 0, false),
            edge(0, 2, 1, false),
            edge(2, 3, 2, true),
            edge(1, 3, 2, false),
            edge(0, 1, 1, false),
        ],
        anchors: vec!["Shop".to_owned(), "Blog".to_owned(), "Post".to_owned()],
    };
    finalize(
        &db.pool,
        crawl_id,
        site_id,
        WORKER_ID,
        &out,
        &empty_report(),
        &[],
        None,
    )
    .await
    .expect("finalize");

    let (pages, edges): (i32, i32) =
        sqlx::query_as("SELECT pages, edges FROM crawl_graphs WHERE crawl_id = $1")
            .bind(crawl_id)
            .fetch_one(&db.pool)
            .await
            .expect("graph row");
    assert_eq!((pages, edges), (4, 4));

    let g = graph::load(&db.pool, crawl_id)
        .await
        .expect("load")
        .expect("a graph");
    assert_eq!(
        g.pages.iter().map(|p| p.url_hash).collect::<Vec<_>>(),
        vec![0, 1, 2, 3]
    );
    // Page 3 was first linked from page 2 (nofollow or not, it was found there).
    assert_eq!(
        g.pages.iter().map(|p| p.parent).collect::<Vec<_>>(),
        vec![None, Some(0), Some(0), Some(2)]
    );
    assert!(g.pages.iter().all(|p| (1..=100).contains(&p.link_score)));
    let links: Vec<_> = g
        .edges
        .iter()
        .map(|e| (e.from, e.to, g.anchor(e), e.nofollow))
        .collect();
    assert_eq!(
        links,
        vec![
            (0, 1, "Shop", false),
            (0, 2, "Blog", false),
            (2, 3, "Post", true),
            (1, 3, "Post", false),
        ]
    );
    assert_eq!(g.inlinks(3).map(|e| e.from).collect::<Vec<_>>(), vec![2, 1]);
    assert_eq!(g.index_of(2), Some(2));

    // A crawl without a row reads as none.
    assert!(
        graph::load(&db.pool, Uuid::new_v4())
            .await
            .expect("load")
            .is_none()
    );
}

#[tokio::test]
async fn finalize_handles_a_synthetic_fifty_thousand_page_crawl() {
    let db = TestDb::new().await;
    let site_id = make_site(&db.pool, "big.example").await;
    let crawl_id = make_crawl(&db.pool, site_id, "big.example").await;

    let pages: Vec<PageRecord> = (0..50_000u64).map(sample_page).collect();
    let out = empty_output(pages, StopReason::PageLimit);
    finalize(
        &db.pool,
        crawl_id,
        site_id,
        WORKER_ID,
        &out,
        &empty_report(),
        &[],
        None,
    )
    .await
    .expect("finalize 50k pages");

    let page_count: i64 = sqlx::query_scalar("SELECT count(*) FROM pages WHERE crawl_id = $1")
        .bind(crawl_id)
        .fetch_one(&db.pool)
        .await
        .expect("count pages");
    assert_eq!(page_count, 50_000);
}

#[tokio::test]
async fn finalize_by_a_stale_worker_rolls_back_and_does_not_touch_the_new_owners_row() {
    let db = TestDb::new().await;
    let site_id = make_site(&db.pool, "stale-finalize.example").await;
    let crawl_id = make_crawl(&db.pool, site_id, "stale-finalize.example").await;

    // Simulate requeue_stale + a reclaim by another worker: the row is now owned by
    // "worker-b", not the `WORKER_ID` ("test-worker") that originally claimed it and is
    // about to (stale-ly) call finalize.
    sqlx::query("UPDATE crawls SET worker_id = 'worker-b' WHERE id = $1")
        .bind(crawl_id)
        .execute(&db.pool)
        .await
        .expect("simulate a reclaim by worker-b");

    let out = empty_output(vec![sample_page(1)], StopReason::Completed);
    let result = finalize(
        &db.pool,
        crawl_id,
        site_id,
        WORKER_ID,
        &out,
        &empty_report(),
        &[],
        None,
    )
    .await;
    assert!(
        result.is_err(),
        "finalize must refuse to commit for a worker_id that no longer owns the row"
    );

    let (status, worker_id): (String, Option<String>) =
        sqlx::query("SELECT status::text, worker_id FROM crawls WHERE id = $1")
            .bind(crawl_id)
            .fetch_one(&db.pool)
            .await
            .map(|row| (row.get(0), row.get(1)))
            .expect("fetch crawl");
    assert_eq!(status, "running", "worker-b's row must still be running");
    assert_eq!(worker_id, Some("worker-b".to_string()));

    let page_count: i64 = sqlx::query_scalar("SELECT count(*) FROM pages WHERE crawl_id = $1")
        .bind(crawl_id)
        .fetch_one(&db.pool)
        .await
        .expect("count pages");
    assert_eq!(
        page_count, 0,
        "the rolled-back transaction must not leave pages behind"
    );
}

async fn make_crawl_with_trigger(
    pool: &sqlx::PgPool,
    site_id: Uuid,
    domain: &str,
    trigger: &str,
) -> Uuid {
    // First crawls in these tests come from an unlocked audit, like the ones the funnel counts.
    let source = (trigger == "first").then_some("audit");
    sqlx::query(
        "INSERT INTO crawls (site_id, domain, trigger, priority, status, worker_id, source) \
         VALUES ($1, $2, $3::crawl_trigger, 1, 'running', $4, $5) RETURNING id",
    )
    .bind(site_id)
    .bind(domain)
    .bind(trigger)
    .bind(WORKER_ID)
    .bind(source)
    .fetch_one(pool)
    .await
    .expect("insert crawl")
    .get(0)
}

#[tokio::test]
async fn finalize_records_the_funnel_events_for_quick_and_first_crawls_only() {
    let db = TestDb::new().await;
    for (trigger, expected) in [
        ("quick", Some("audit_finished")),
        ("first", Some("first_full_crawl")),
        ("manual", None),
        ("schedule", None),
    ] {
        let domain = format!("{trigger}.example");
        let site_id = make_site(&db.pool, &domain).await;
        let crawl_id = make_crawl_with_trigger(&db.pool, site_id, &domain, trigger).await;
        let out = empty_output(vec![sample_page(1)], StopReason::Completed);
        finalize(
            &db.pool,
            crawl_id,
            site_id,
            WORKER_ID,
            &out,
            &empty_report(),
            &[],
            None,
        )
        .await
        .expect("finalize");

        let events: Vec<(String, Option<Uuid>, serde_json::Value)> = sqlx::query_as(
            "SELECT kind, site_id, payload FROM events WHERE site_id = $1 ORDER BY id",
        )
        .bind(site_id)
        .fetch_all(&db.pool)
        .await
        .expect("events");
        match expected {
            Some(kind) => {
                assert_eq!(events.len(), 1, "{trigger}: {events:?}");
                assert_eq!(events[0].0, kind);
                assert_eq!(events[0].2["crawl_id"], crawl_id.to_string());
                assert_eq!(events[0].2["score"], 95);
            }
            None => assert!(events.is_empty(), "{trigger}: {events:?}"),
        }
    }
}

#[tokio::test]
async fn every_finished_crawl_adds_to_the_crawl_totals() {
    let db = TestDb::new().await;
    let totals = || codoseo_store::stats::totals(&db.pool);
    assert_eq!(totals().await.unwrap(), Default::default());

    // A no-signup audit, a monitored crawl of the same domain, then another site.
    for (domain, trigger, pages) in [
        ("shop.example", "quick", 37),
        ("shop.example", "manual", 120),
        ("blog.example", "schedule", 8),
    ] {
        let site_id = make_site(&db.pool, domain).await;
        let crawl_id = make_crawl_with_trigger(&db.pool, site_id, domain, trigger).await;
        let out = empty_output(vec![sample_page(1)], StopReason::Completed);
        let mut report = empty_report();
        report.summary.pages = pages;
        finalize(
            &db.pool,
            crawl_id,
            site_id,
            WORKER_ID,
            &out,
            &report,
            &[],
            None,
        )
        .await
        .expect("finalize");
    }
    let t = totals().await.unwrap();
    assert_eq!((t.pages_crawled, t.crawls, t.websites), (165, 3, 2));

    // A finalize that rolls back counts for nothing.
    let site_id = make_site(&db.pool, "late.example").await;
    let crawl_id = make_crawl_with_trigger(&db.pool, site_id, "late.example", "quick").await;
    let mut report = empty_report();
    report.summary.pages = 50;
    let out = empty_output(vec![sample_page(1)], StopReason::Completed);
    assert!(
        finalize(
            &db.pool,
            crawl_id,
            site_id,
            "someone-else",
            &out,
            &report,
            &[],
            None
        )
        .await
        .is_err()
    );
    assert_eq!(totals().await.unwrap(), t);
}

#[tokio::test]
async fn a_failed_finalize_leaves_no_funnel_event() {
    let db = TestDb::new().await;
    let site_id = make_site(&db.pool, "stolen.example").await;
    let crawl_id = make_crawl_with_trigger(&db.pool, site_id, "stolen.example", "quick").await;
    let out = empty_output(vec![sample_page(1)], StopReason::Completed);
    // Another worker owns the crawl, so finalize rolls back.
    let result = finalize(
        &db.pool,
        crawl_id,
        site_id,
        "someone-else",
        &out,
        &empty_report(),
        &[],
        None,
    )
    .await;
    assert!(result.is_err());
    let events: i64 = sqlx::query_scalar("SELECT count(*) FROM events")
        .fetch_one(&db.pool)
        .await
        .unwrap();
    assert_eq!(events, 0);
}

#[tokio::test]
async fn a_first_crawl_added_directly_is_not_a_funnel_step() {
    let db = TestDb::new().await;
    let site_id = make_site(&db.pool, "direct.example").await;
    // `source` is NULL for a site added through the add-site form.
    let crawl_id: Uuid = sqlx::query(
        "INSERT INTO crawls (site_id, domain, trigger, priority, status, worker_id) \
         VALUES ($1, 'direct.example', 'first', 1, 'running', $2) RETURNING id",
    )
    .bind(site_id)
    .bind(WORKER_ID)
    .fetch_one(&db.pool)
    .await
    .unwrap()
    .get(0);
    finalize(
        &db.pool,
        crawl_id,
        site_id,
        WORKER_ID,
        &empty_output(vec![sample_page(1)], StopReason::Completed),
        &empty_report(),
        &[],
        None,
    )
    .await
    .expect("finalize");
    let events: i64 = sqlx::query_scalar("SELECT count(*) FROM events")
        .fetch_one(&db.pool)
        .await
        .unwrap();
    assert_eq!(events, 0);
}

#[tokio::test]
async fn the_diff_baseline_skips_quick_audits() {
    let db = TestDb::new().await;
    let queue = CrawlQueue::new(db.pool.clone());
    let site_id = make_site(&db.pool, "baseline.example").await;

    // A finished 100-page quick audit is not what the 500-page first crawl is compared with.
    let quick = make_crawl_with_trigger(&db.pool, site_id, "baseline.example", "quick").await;
    finalize(
        &db.pool,
        quick,
        site_id,
        WORKER_ID,
        &empty_output(vec![sample_page(1)], StopReason::PageLimit),
        &empty_report(),
        &[],
        None,
    )
    .await
    .expect("finalize quick");
    assert!(queue.previous_snapshot(site_id).await.unwrap().is_none());

    // The first full crawl is.
    let first = make_crawl_with_trigger(&db.pool, site_id, "baseline.example", "first").await;
    finalize(
        &db.pool,
        first,
        site_id,
        WORKER_ID,
        &empty_output(vec![sample_page(1), sample_page(2)], StopReason::Completed),
        &empty_report(),
        &[],
        None,
    )
    .await
    .expect("finalize first");
    let snapshot = queue
        .previous_snapshot(site_id)
        .await
        .unwrap()
        .expect("a baseline");
    assert_eq!(snapshot.pages.len(), 2);
}

fn change(kind: ChangeKind, path: &str) -> Change {
    Change {
        kind,
        severity: Severity::Warning,
        url: Some(Url::parse(&format!("https://example.com/{path}")).unwrap()),
        before: "before".to_string(),
        after: "after".to_string(),
    }
}

async fn alert_jobs(pool: &sqlx::PgPool) -> Vec<serde_json::Value> {
    sqlx::query_scalar("SELECT payload FROM jobs WHERE kind = 'send_alert' ORDER BY created_at")
        .fetch_all(pool)
        .await
        .expect("read jobs")
}

#[tokio::test]
async fn four_hundred_changes_queue_one_planning_job() {
    let db = TestDb::new().await;
    let site_id = make_site(&db.pool, "storm.example").await;
    let crawl_id = make_crawl(&db.pool, site_id, "storm.example").await;
    let changes: Vec<Change> = (0..400)
        .map(|i| change(ChangeKind::NewUrl, &format!("p{i}")))
        .collect();

    finalize(
        &db.pool,
        crawl_id,
        site_id,
        WORKER_ID,
        &empty_output(vec![sample_page(1)], StopReason::Completed),
        &empty_report(),
        &changes,
        None,
    )
    .await
    .expect("finalize");

    // One job for the crawl, whatever the kinds: the planner decides what is instant.
    assert_eq!(
        alert_jobs(&db.pool).await,
        vec![serde_json::json!({ "crawl_id": crawl_id })]
    );
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM changes WHERE alerted_at IS NULL")
        .fetch_one(&db.pool)
        .await
        .unwrap();
    assert_eq!(
        n, 400,
        "nothing is marked alerted until the planner routes it"
    );
}

#[tokio::test]
async fn a_crawl_without_changes_queues_nothing() {
    let db = TestDb::new().await;
    let site_id = make_site(&db.pool, "calm.example").await;
    let crawl_id = make_crawl(&db.pool, site_id, "calm.example").await;
    finalize(
        &db.pool,
        crawl_id,
        site_id,
        WORKER_ID,
        &empty_output(vec![sample_page(1)], StopReason::Completed),
        &empty_report(),
        &[],
        None,
    )
    .await
    .expect("finalize");
    assert!(alert_jobs(&db.pool).await.is_empty());
}

#[tokio::test]
async fn a_quick_crawl_never_alerts() {
    let db = TestDb::new().await;
    let site_id = make_site(&db.pool, "quick.example").await;
    let crawl_id: Uuid = sqlx::query_scalar(
        "INSERT INTO crawls (site_id, domain, trigger, priority, status, worker_id) \
         VALUES ($1, 'quick.example', 'quick', 0, 'running', $2) RETURNING id",
    )
    .bind(site_id)
    .bind(WORKER_ID)
    .fetch_one(&db.pool)
    .await
    .unwrap();
    finalize(
        &db.pool,
        crawl_id,
        site_id,
        WORKER_ID,
        &empty_output(vec![sample_page(1)], StopReason::Completed),
        &empty_report(),
        &[change(ChangeKind::ErrorSpike, "x")],
        None,
    )
    .await
    .expect("finalize");
    assert!(alert_jobs(&db.pool).await.is_empty());
}

#[tokio::test]
async fn finalize_stores_the_dead_outbound_targets_per_page() {
    use codoseo_core::output::{BrokenTarget, OutboundKind, OutboundReport};

    let db = TestDb::new().await;
    let site_id = make_site(&db.pool, "outbound.example").await;
    let crawl_id = make_crawl(&db.pool, site_id, "outbound.example").await;
    let mut out = empty_output(vec![sample_page(1), sample_page(2)], StopReason::Completed);
    out.outbound = OutboundReport {
        checked: 3,
        unchecked: 0,
        broken: vec![
            BrokenTarget {
                url: Url::parse("https://other.org/dead").unwrap(),
                kind: OutboundKind::Link,
                status: 404,
                from: vec![0, 1],
            },
            BrokenTarget {
                url: Url::parse("https://nowhere.invalid/x.png").unwrap(),
                kind: OutboundKind::Image,
                status: 0,
                // A page index the crawl does not have is skipped, not an error.
                from: vec![1, 7],
            },
        ],
    };
    finalize(
        &db.pool,
        crawl_id,
        site_id,
        WORKER_ID,
        &out,
        &empty_report(),
        &[],
        None,
    )
    .await
    .expect("finalize");

    let on = |i: usize| {
        let hash = out.pages[i].url_hash;
        let pool = db.pool.clone();
        async move {
            codoseo_store::explorer::broken_targets(&pool, crawl_id, hash, 50)
                .await
                .unwrap()
                .into_iter()
                .map(|t| (t.kind, t.status, t.target_url))
                .collect::<Vec<_>>()
        }
    };
    assert_eq!(
        on(0).await,
        vec![("link".to_owned(), 404, "https://other.org/dead".to_owned())]
    );
    assert_eq!(
        on(1).await,
        vec![
            (
                "image".to_owned(),
                0,
                "https://nowhere.invalid/x.png".to_owned()
            ),
            ("link".to_owned(), 404, "https://other.org/dead".to_owned()),
        ]
    );
}

#[tokio::test]
async fn finalize_round_trips_page_flags_and_issue_bits_above_63() {
    let db = TestDb::new().await;
    let site_id = make_site(&db.pool, "flags.example").await;
    let crawl_id = make_crawl(&db.pool, site_id, "flags.example").await;

    let mut flagged = sample_page(1);
    flagged.fields.flags = PageFlags::NO_HSTS
        .union(PageFlags::HEADINGS_OUT_OF_ORDER)
        .union(PageFlags::INSECURE_FORM);
    // A fingerprint with the top bit set: stored as a negative BIGINT, read back the same.
    flagged.fields.content_simhash = Some(u64::MAX - 5);
    // Accessibility counts with an example, and a bit in the third word.
    flagged.fields.a11y.lang_missing = true;
    flagged.fields.a11y.unnamed_links = 3;
    flagged
        .fields
        .a11y
        .examples
        .push(codoseo_core::page::A11yExample {
            check: "a11y_link_unnamed".into(),
            html: "<a href=\"/cart\" class=\"it's \\ \t\">".into(),
        });
    flagged.issues = IssueBits::from_checks(&[
        CheckId::TitleTooLong,
        CheckId::UrlInternalSearch,
        CheckId::HeadingsOutOfOrder,
        CheckId::A11yLinkUnnamed,
    ]);
    let out = empty_output(vec![flagged.clone(), sample_page(2)], StopReason::Completed);
    finalize(
        &db.pool,
        crawl_id,
        site_id,
        WORKER_ID,
        &out,
        &empty_report(),
        &[],
        None,
    )
    .await
    .expect("finalize");

    let (stored_flags, issues, issues_64): (i32, i64, i64) = sqlx::query_as(
        "SELECT page_flags, issues, issues_64 FROM pages WHERE crawl_id = $1 AND url = $2",
    )
    .bind(crawl_id)
    .bind(flagged.url.as_str())
    .fetch_one(&db.pool)
    .await
    .unwrap();
    assert_eq!(stored_flags as u32, flagged.fields.flags.bits());
    assert_eq!(issues as u64, 1 << CheckId::TitleTooLong.bit());
    assert_eq!(
        issues_64 as u64,
        (1 << (CheckId::UrlInternalSearch.bit() - 64))
            | (1 << (CheckId::HeadingsOutOfOrder.bit() - 64))
    );

    // The crawl records the highest check it ran.
    let through: Option<i64> =
        sqlx::query_scalar("SELECT (summary->>'checks_through')::bigint FROM crawls WHERE id = $1")
            .bind(crawl_id)
            .fetch_one(&db.pool)
            .await
            .unwrap();
    assert_eq!(through, Some(i64::from(CheckId::LAST.bit())));

    let snapshot = CrawlQueue::new(db.pool.clone())
        .previous_snapshot(site_id)
        .await
        .unwrap()
        .unwrap();
    let back = snapshot
        .pages
        .iter()
        .find(|p| p.url == flagged.url)
        .unwrap();
    assert_eq!(back.fields.flags, flagged.fields.flags);
    assert_eq!(back.fields.content_simhash, Some(u64::MAX - 5));
    assert_eq!(back.fields.a11y, flagged.fields.a11y);
    assert_eq!(back.issues, flagged.issues);
    let other = snapshot
        .pages
        .iter()
        .find(|p| p.url != flagged.url)
        .unwrap();
    assert!(other.fields.flags.is_empty());
    assert_eq!(other.fields.content_simhash, None);
    assert!(other.fields.a11y.is_empty());
    let nulls: i64 =
        sqlx::query_scalar("SELECT count(*) FROM pages WHERE crawl_id = $1 AND a11y IS NULL")
            .bind(crawl_id)
            .fetch_one(&db.pool)
            .await
            .unwrap();
    assert_eq!(nulls, 1, "a page with nothing found stores NULL");
    // The audit's accessibility section reads the examples back by check.
    let ex = codoseo_store::explorer::a11y_examples(&db.pool, crawl_id, 3)
        .await
        .unwrap();
    assert_eq!(ex.len(), 1);
    let (url, html) = &ex[&CheckId::A11yLinkUnnamed][0];
    assert_eq!(url, flagged.url.as_str());
    assert_eq!(html, &vec![flagged.fields.a11y.examples[0].html.clone()]);
}

#[tokio::test]
async fn a_page_stored_before_page_flags_reads_as_nothing_found() {
    let db = TestDb::new().await;
    let site_id = make_site(&db.pool, "old.example").await;
    let crawl_id = make_crawl(&db.pool, site_id, "old.example").await;
    finalize(
        &db.pool,
        crawl_id,
        site_id,
        WORKER_ID,
        &empty_output(vec![sample_page(1)], StopReason::Completed),
        &empty_report(),
        &[],
        None,
    )
    .await
    .expect("finalize");
    // A row as an older version wrote it: the column takes its default.
    sqlx::query(
        "INSERT INTO pages (crawl_id, site_id, url, url_hash, status, indexability) \
         VALUES ($1, $2, 'https://example.com/old', 99, 200, 'indexable')",
    )
    .bind(crawl_id)
    .bind(site_id)
    .execute(&db.pool)
    .await
    .unwrap();
    let flags: i32 = sqlx::query_scalar("SELECT page_flags FROM pages WHERE url_hash = 99")
        .fetch_one(&db.pool)
        .await
        .unwrap();
    assert_eq!(flags, 0);
    let snapshot = CrawlQueue::new(db.pool.clone())
        .previous_snapshot(site_id)
        .await
        .unwrap()
        .unwrap();
    let old = snapshot
        .pages
        .iter()
        .find(|p| p.url.as_str() == "https://example.com/old")
        .unwrap();
    assert!(old.fields.flags.is_empty());
    assert_eq!(
        old.fields.content_simhash, None,
        "no fingerprint, so never a near duplicate"
    );
    assert!(old.fields.a11y.is_empty());
    // Its stored issues are what it shows, and none of the checks that read the flags would
    // fire on it even if it were judged again.
    assert!(old.issues.is_empty());
    let again = codoseo_checks::page_issues(old);
    for id in [
        CheckId::HstsMissing,
        CheckId::CspMissing,
        CheckId::ContentTypeOptionsMissing,
        CheckId::FrameOptionsMissing,
        CheckId::ReferrerPolicyMissing,
        CheckId::InsecureForm,
        CheckId::UnsafeCrossOriginLinks,
        CheckId::ProtocolRelativeUrls,
        CheckId::DescriptionMultiple,
        CheckId::TitleOutsideHead,
        CheckId::DescriptionOutsideHead,
        CheckId::HeadingsOutOfOrder,
        CheckId::A11yLangMissing,
        CheckId::A11yLinkUnnamed,
    ] {
        assert!(!again.contains(id), "{id:?}");
    }
}

fn structured_item(
    types: &str,
    problems: Vec<codoseo_core::structured::Problem>,
) -> codoseo_core::structured::ItemReport {
    use codoseo_core::structured::{Feature, Format, ItemReport};
    ItemReport {
        format: Format::JsonLd,
        types: types.to_owned(),
        features: Feature::ProductSnippet.mask(),
        eligible: 0,
        problems,
        more: 2,
    }
}

#[tokio::test]
async fn finalize_writes_the_structured_data_items_and_summary() {
    use codoseo_core::structured::{
        Feature, Problem, ProblemKind, StructuredFlags, StructuredSummary,
    };
    let db = TestDb::new().await;
    let site_id = make_site(&db.pool, "schema.example").await;
    let crawl_id = make_crawl(&db.pool, site_id, "schema.example").await;

    let mut with_data = sample_page(1);
    let mut flags = StructuredFlags::EMPTY;
    flags.insert(StructuredFlags::JSON_LD);
    flags.insert(StructuredFlags::REQUIRED_MISSING);
    with_data.fields.structured = StructuredSummary {
        flags,
        items: 2,
        features: Feature::ProductSnippet.mask() | Feature::Breadcrumb.mask(),
        eligible: Feature::Breadcrumb.mask(),
    };
    let problem = Problem {
        kind: ProblemKind::RequiredMissing,
        feature: Some(Feature::ProductSnippet),
        subject: "offers|review|aggregateRating".into(),
        extra: None,
        // A tab, a backslash and a quote must survive the COPY.
        on: Some("Pro\tduct \\ \"x\"".into()),
    };
    let mut out = empty_output(
        vec![sample_page(2), with_data.clone()],
        StopReason::Completed,
    );
    out.structured.add(
        1,
        vec![
            structured_item("Product", vec![problem.clone()]),
            structured_item("BreadcrumbList", Vec::new()),
        ],
    );
    finalize(
        &db.pool,
        crawl_id,
        site_id,
        WORKER_ID,
        &out,
        &empty_report(),
        &[],
        None,
    )
    .await
    .expect("finalize");

    let items = codoseo_store::explorer::structured_items(&db.pool, crawl_id, 1, 20)
        .await
        .unwrap();
    assert_eq!(items.len(), 2);
    assert_eq!(items[0].types, "Product");
    assert_eq!(items[0].problems, vec![problem]);
    assert_eq!(items[0].more, 2);
    assert_eq!(items[1].types, "BreadcrumbList");
    assert!(items[1].problems.is_empty());
    assert!(
        codoseo_store::explorer::structured_items(&db.pool, crawl_id, 2, 20)
            .await
            .unwrap()
            .is_empty()
    );

    // The page summary round-trips through the columns, for the next crawl's checks and the
    // page detail; the page without structured data reads empty.
    let snapshot = CrawlQueue::new(db.pool.clone())
        .previous_snapshot(site_id)
        .await
        .unwrap()
        .expect("a done crawl exists");
    let by_hash = |h: u64| snapshot.pages.iter().find(|p| p.url_hash == h).unwrap();
    assert_eq!(by_hash(1).fields.structured, with_data.fields.structured);
    assert!(by_hash(2).fields.structured.is_empty());
    let detail = codoseo_store::explorer::page(&db.pool, site_id, crawl_id, 1)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(detail.structured, with_data.fields.structured);

    // The rich result filter finds the page.
    use codoseo_store::explorer::PageFilter;
    let n: i64 = sqlx::query_scalar(&format!(
        "SELECT count(*) FROM pages p WHERE p.crawl_id = $1 AND {}",
        PageFilter::Rich(Feature::ProductSnippet).predicate()
    ))
    .bind(crawl_id)
    .fetch_one(&db.pool)
    .await
    .unwrap();
    assert_eq!(n, 1);
}

#[tokio::test]
async fn structured_items_go_with_the_crawls_retention_drops() {
    let db = TestDb::new().await;
    let site_id = make_site(&db.pool, "keep.example").await;
    let mut crawls = Vec::new();
    for _ in 0..3 {
        let crawl_id = make_crawl(&db.pool, site_id, "keep.example").await;
        let mut out = empty_output(vec![sample_page(1)], StopReason::Completed);
        out.structured
            .add(0, vec![structured_item("Product", Vec::new())]);
        finalize(
            &db.pool,
            crawl_id,
            site_id,
            WORKER_ID,
            &out,
            &empty_report(),
            &[],
            None,
        )
        .await
        .expect("finalize");
        crawls.push(crawl_id);
    }
    codoseo_store::prune::prune_all(&db.pool, codoseo_store::prune::BATCH)
        .await
        .expect("prune");
    let kept: Vec<Uuid> =
        sqlx::query_scalar("SELECT DISTINCT crawl_id FROM structured_items ORDER BY crawl_id")
            .fetch_all(&db.pool)
            .await
            .unwrap();
    assert_eq!(kept.len(), 2);
    assert!(
        !kept.contains(&crawls[0]),
        "the oldest crawl's items are gone"
    );
}

// ── The batched prune of older crawls' rows (`codoseo_store::prune`) ────────────────────────

use codoseo_store::prune::{self, Pruned};

/// The per-page tables the prune empties, in its order.
const PRUNED_TABLES: [&str; 7] = [
    "pages",
    "inlinks",
    "broken_targets",
    "structured_items",
    "site_files",
    "crawl_graphs",
    "render_pages",
];

/// A site with an owner (the rendered sample needs one).
async fn owned_site(pool: &sqlx::PgPool, domain: &str) -> Uuid {
    let account: Uuid = sqlx::query_scalar("INSERT INTO accounts (email) VALUES ($1) RETURNING id")
        .bind(format!("owner@{domain}"))
        .fetch_one(pool)
        .await
        .unwrap();
    sqlx::query_scalar(
        "INSERT INTO sites (account_id, domain, start_url) VALUES ($1, $2, $3) RETURNING id",
    )
    .bind(account)
    .bind(domain)
    .bind(format!("https://{domain}/"))
    .fetch_one(pool)
    .await
    .unwrap()
}

/// A `done` crawl finished `hours_ago` with `pages` pages, twice as many inlinks, a few broken
/// targets and structured items, its site files, its graph and a rendered sample of 3 pages.
async fn done_crawl_with_rows(
    pool: &sqlx::PgPool,
    site_id: Uuid,
    domain: &str,
    hours_ago: i32,
    pages: i32,
) -> Uuid {
    let crawl_id: Uuid = sqlx::query_scalar(
        "INSERT INTO crawls (site_id, domain, trigger, priority, status, finished_at) \
         VALUES ($1, $2, 'manual', 2, 'done', now() - make_interval(hours => $3)) RETURNING id",
    )
    .bind(site_id)
    .bind(domain)
    .bind(hours_ago)
    .fetch_one(pool)
    .await
    .unwrap();
    for sql in [
        "INSERT INTO pages (crawl_id, site_id, url, url_hash, status, indexability) \
         SELECT $1, $2, 'https://x.example/p' || g, g, 200, 'indexable' FROM generate_series(1, $3) g",
        "INSERT INTO inlinks (crawl_id, target_url_hash, from_url) \
         SELECT $1, g % 5, 'https://x.example/p' || g FROM generate_series(1, $3 * 2) g WHERE $2 IS NOT NULL",
        "INSERT INTO broken_targets (crawl_id, from_url_hash, kind, status, target_url) \
         SELECT $1, g, 'link', 404, 'https://gone.example/' || g FROM generate_series(1, 7) g \
         WHERE $2 IS NOT NULL AND $3 > 0",
        "INSERT INTO structured_items (crawl_id, from_url_hash, position, format, types, features, \
           eligible, problems) \
         SELECT $1, g, 0, 'json_ld', 'Product', 0, 0, '[]' FROM generate_series(1, 6) g \
         WHERE $2 IS NOT NULL AND $3 > 0",
        "INSERT INTO site_files (crawl_id, site_id, robots_status) SELECT $1, $2, 200 WHERE $3 > 0",
        "INSERT INTO crawl_graphs (crawl_id, pages, edges, body) \
         SELECT $1, 0, 0, '' WHERE $2 IS NOT NULL AND $3 > 0",
    ] {
        sqlx::query(sql)
            .bind(crawl_id)
            .bind(site_id)
            .bind(pages)
            .execute(pool)
            .await
            .unwrap();
    }
    let urls: Vec<Url> = (1..=3)
        .map(|i| Url::parse(&format!("https://{domain}/r{i}")).unwrap())
        .collect();
    codoseo_store::render::enqueue(pool, crawl_id, codoseo_store::render::Tier::Standard, &urls)
        .await
        .unwrap()
        .expect("a sample");
    crawl_id
}

/// The crawl's rows in each of [`PRUNED_TABLES`].
async fn rows_of(pool: &sqlx::PgPool, crawl_id: Uuid) -> Vec<i64> {
    let mut counts = Vec::new();
    for table in PRUNED_TABLES {
        let sql = if table == "render_pages" {
            "SELECT count(*) FROM render_pages p JOIN render_samples r ON r.id = p.sample_id \
             WHERE r.crawl_id = $1"
                .to_owned()
        } else {
            format!("SELECT count(*) FROM {table} WHERE crawl_id = $1")
        };
        counts.push(
            sqlx::query_scalar(&sql)
                .bind(crawl_id)
                .fetch_one(pool)
                .await
                .unwrap(),
        );
    }
    counts
}

/// Finalizes a new crawl of the site with one page.
async fn finalize_new(pool: &sqlx::PgPool, site_id: Uuid, domain: &str) -> Uuid {
    let crawl_id = make_crawl(pool, site_id, domain).await;
    let out = empty_output(vec![sample_page(1)], StopReason::Completed);
    finalize(
        pool,
        crawl_id,
        site_id,
        WORKER_ID,
        &out,
        &empty_report(),
        &[],
        None,
    )
    .await
    .expect("finalize");
    crawl_id
}

async fn queued_for_pruning(pool: &sqlx::PgPool) -> Vec<Uuid> {
    let mut ids: Vec<Uuid> = sqlx::query_scalar("SELECT crawl_id FROM crawl_detail_prunes")
        .fetch_all(pool)
        .await
        .unwrap();
    ids.sort();
    ids
}

#[tokio::test]
async fn older_crawls_rows_go_after_finalize_in_batches_and_only_theirs() {
    let db = TestDb::new().await;
    let pool = &db.pool;
    let site_id = owned_site(pool, "prune.example").await;
    let old: Vec<Uuid> = [
        done_crawl_with_rows(pool, site_id, "prune.example", 30, 12).await,
        done_crawl_with_rows(pool, site_id, "prune.example", 20, 3).await,
        done_crawl_with_rows(pool, site_id, "prune.example", 10, 4).await,
    ]
    .to_vec();
    let full_old0 = rows_of(pool, old[0]).await;
    assert_eq!(full_old0, vec![12, 24, 7, 6, 1, 1, 3]);
    let kept_before = rows_of(pool, old[2]).await;

    let current = finalize_new(pool, site_id, "prune.example").await;
    let current_rows = rows_of(pool, current).await;
    // Finalize deletes nothing itself any more: it queues the crawls past the latest two.
    assert_eq!(rows_of(pool, old[0]).await, full_old0);
    let mut expected = vec![old[0], old[1]];
    expected.sort();
    assert_eq!(queued_for_pruning(pool).await, expected);

    // Batches of at most 5 rows, one table of one crawl at a time.
    let steps = prune::prune_all(pool, 5).await.unwrap();
    let mut pages_batches = Vec::new();
    for step in &steps {
        match step {
            Pruned::Batch {
                crawl_id,
                table,
                rows,
            } => {
                assert!(*rows <= 5, "{step:?}");
                assert!(old[..2].contains(crawl_id), "{step:?}");
                if *crawl_id == old[0] && *table == "pages" {
                    pages_batches.push(*rows);
                }
            }
            Pruned::Finished { crawl_id } => assert!(old[..2].contains(crawl_id)),
            other => panic!("unexpected step {other:?}"),
        }
    }
    assert_eq!(pages_batches, vec![5, 5, 2]);
    assert_eq!(
        steps
            .iter()
            .filter(|s| matches!(s, Pruned::Finished { .. }))
            .count(),
        2
    );
    for id in &old[..2] {
        assert_eq!(rows_of(pool, *id).await, vec![0; 7], "crawl {id}");
    }
    // The latest two crawls are untouched, and the older crawls keep their row and sample.
    assert_eq!(rows_of(pool, old[2]).await, kept_before);
    assert_eq!(rows_of(pool, current).await, current_rows);
    let crawls: i64 = sqlx::query_scalar("SELECT count(*) FROM crawls WHERE site_id = $1")
        .bind(site_id)
        .fetch_one(pool)
        .await
        .unwrap();
    assert_eq!(crawls, 4);
    let samples: i64 = sqlx::query_scalar("SELECT count(*) FROM render_samples")
        .fetch_one(pool)
        .await
        .unwrap();
    assert_eq!(samples, 3);

    // Done: running it again finds nothing and changes nothing.
    assert!(queued_for_pruning(pool).await.is_empty());
    assert_eq!(prune::prune_once(pool, 5).await.unwrap(), Pruned::Idle);
    assert_eq!(rows_of(pool, old[2]).await, kept_before);
}

#[tokio::test]
async fn the_prune_never_touches_the_latest_two_or_an_unfinished_crawl() {
    let db = TestDb::new().await;
    let pool = &db.pool;
    let site_id = owned_site(pool, "guard.example").await;
    let older = done_crawl_with_rows(pool, site_id, "guard.example", 20, 4).await;
    let newer = done_crawl_with_rows(pool, site_id, "guard.example", 10, 4).await;
    // A crawl still running (as during its finalize) with rows of its own.
    let running = make_crawl(pool, site_id, "guard.example").await;
    sqlx::query(
        "INSERT INTO pages (crawl_id, site_id, url, url_hash, status, indexability) \
         VALUES ($1, $2, 'https://guard.example/', 1, 200, 'indexable')",
    )
    .bind(running)
    .bind(site_id)
    .execute(pool)
    .await
    .unwrap();
    // Queued by mistake, whatever put them there.
    for id in [older, newer, running] {
        sqlx::query("INSERT INTO crawl_detail_prunes (crawl_id, site_id) VALUES ($1, $2)")
            .bind(id)
            .bind(site_id)
            .execute(pool)
            .await
            .unwrap();
    }
    let steps = prune::prune_all(pool, 5).await.unwrap();
    assert_eq!(steps.len(), 3);
    assert!(steps.iter().all(|s| matches!(s, Pruned::Skipped { .. })));
    assert_eq!(rows_of(pool, older).await, vec![4, 8, 7, 6, 1, 1, 3]);
    assert_eq!(rows_of(pool, newer).await, vec![4, 8, 7, 6, 1, 1, 3]);
    assert_eq!(rows_of(pool, running).await[0], 1);
    assert!(queued_for_pruning(pool).await.is_empty());
}

#[tokio::test]
async fn a_prune_cut_off_partway_carries_on_and_a_crawl_is_queued_once() {
    let db = TestDb::new().await;
    let pool = &db.pool;
    let site_id = owned_site(pool, "resume.example").await;
    let oldest = done_crawl_with_rows(pool, site_id, "resume.example", 30, 12).await;
    done_crawl_with_rows(pool, site_id, "resume.example", 20, 2).await;
    finalize_new(pool, site_id, "resume.example").await;
    assert_eq!(queued_for_pruning(pool).await, vec![oldest]);

    // Two batches, then the worker stops (a deploy).
    for _ in 0..2 {
        assert!(matches!(
            prune::prune_once(pool, 5).await.unwrap(),
            Pruned::Batch {
                table: "pages",
                rows: 5,
                ..
            }
        ));
    }
    assert_eq!(rows_of(pool, oldest).await[0], 2);

    // Another crawl finishes meanwhile: the half-pruned crawl stays queued once, and the one
    // that just dropped out of the latest two joins it.
    let second_oldest: Uuid = sqlx::query_scalar(
        "SELECT id FROM crawls WHERE site_id = $1 AND status = 'done' \
         ORDER BY finished_at DESC, id DESC OFFSET 1 LIMIT 1",
    )
    .bind(site_id)
    .fetch_one(pool)
    .await
    .unwrap();
    let latest = finalize_new(pool, site_id, "resume.example").await;
    let mut expected = vec![oldest, second_oldest];
    expected.sort();
    assert_eq!(queued_for_pruning(pool).await, expected);

    // A new worker carries on where the old one stopped.
    prune::prune_all(pool, 5).await.unwrap();
    assert_eq!(rows_of(pool, oldest).await, vec![0; 7]);
    assert_eq!(rows_of(pool, second_oldest).await, vec![0; 7]);
    assert_eq!(rows_of(pool, latest).await[0], 1);
    let with_pages: i64 =
        sqlx::query_scalar("SELECT count(DISTINCT crawl_id) FROM pages WHERE site_id = $1")
            .bind(site_id)
            .fetch_one(pool)
            .await
            .unwrap();
    assert_eq!(with_pages, 2);
}

#[tokio::test]
async fn pages_of_a_crawl_queued_for_pruning_are_not_read_as_kept() {
    let db = TestDb::new().await;
    let pool = &db.pool;
    let site_id = owned_site(pool, "gone.example").await;
    // Page hash 12 is only in the oldest crawl; hash 1 is in every crawl.
    done_crawl_with_rows(pool, site_id, "gone.example", 30, 12).await;
    done_crawl_with_rows(pool, site_id, "gone.example", 20, 2).await;
    sqlx::query("UPDATE sites SET key_pages = ARRAY[1, 12]::bigint[] WHERE id = $1")
        .bind(site_id)
        .execute(pool)
        .await
        .unwrap();
    assert!(
        codoseo_store::explorer::page_exists(pool, site_id, 12)
            .await
            .unwrap()
    );
    assert_eq!(
        codoseo_store::sites::starred_urls(pool, site_id)
            .await
            .unwrap()
            .len(),
        2
    );

    finalize_new(pool, site_id, "gone.example").await;
    // Its rows are still there, waiting for the prune, but no longer read as the site's.
    assert!(
        !codoseo_store::explorer::page_exists(pool, site_id, 12)
            .await
            .unwrap()
    );
    assert!(
        codoseo_store::explorer::page_exists(pool, site_id, 1)
            .await
            .unwrap()
    );
    let starred = codoseo_store::sites::starred_urls(pool, site_id)
        .await
        .unwrap();
    assert_eq!(starred.len(), 1);
    // The same once they are gone.
    prune::prune_all(pool, prune::BATCH).await.unwrap();
    assert!(
        !codoseo_store::explorer::page_exists(pool, site_id, 12)
            .await
            .unwrap()
    );
    assert_eq!(
        codoseo_store::sites::starred_urls(pool, site_id)
            .await
            .unwrap()
            .len(),
        1
    );
}

#[tokio::test]
async fn a_crawl_whose_prune_keeps_failing_goes_to_the_back_and_the_others_still_go() {
    let db = TestDb::new().await;
    let pool = &db.pool;
    let a = owned_site(pool, "stuck.example").await;
    let b = owned_site(pool, "fine.example").await;
    let stuck = done_crawl_with_rows(pool, a, "stuck.example", 30, 3).await;
    done_crawl_with_rows(pool, a, "stuck.example", 20, 3).await;
    finalize_new(pool, a, "stuck.example").await;
    let fine = done_crawl_with_rows(pool, b, "fine.example", 30, 3).await;
    done_crawl_with_rows(pool, b, "fine.example", 20, 3).await;
    finalize_new(pool, b, "fine.example").await;
    // The stuck crawl is first in line, and deleting its pages fails.
    sqlx::query("UPDATE crawl_detail_prunes SET queued_at = queued_at - interval '1 hour' WHERE crawl_id = $1")
        .bind(stuck)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query(&format!(
        "CREATE FUNCTION refuse() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN \
           IF OLD.crawl_id = '{stuck}' THEN RAISE EXCEPTION 'refused'; END IF; RETURN OLD; END $$"
    ))
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "CREATE TRIGGER refuse BEFORE DELETE ON pages FOR EACH ROW EXECUTE FUNCTION refuse()",
    )
    .execute(pool)
    .await
    .unwrap();

    assert!(prune::prune_once(pool, 5).await.is_err());
    assert_eq!(prune::defer_head(pool).await.unwrap(), Some(stuck));
    // The other site's crawl goes now.
    prune::prune_all(pool, 5).await.unwrap_err();
    assert_eq!(rows_of(pool, fine).await, vec![0; 7]);
    assert_eq!(rows_of(pool, stuck).await[0], 3);
    assert_eq!(queued_for_pruning(pool).await, vec![stuck]);
}

#[tokio::test]
async fn a_crawl_queued_for_pruning_reads_as_no_longer_stored() {
    let db = TestDb::new().await;
    let pool = &db.pool;
    let site_id = owned_site(pool, "stored.example").await;
    let oldest = done_crawl_with_rows(pool, site_id, "stored.example", 30, 12).await;
    done_crawl_with_rows(pool, site_id, "stored.example", 20, 2).await;
    let graph_body = |pool: &sqlx::PgPool, id: Uuid| {
        let pool = pool.clone();
        async move {
            // A real (empty) graph body, so `load` can decode it.
            let out = empty_output(Vec::new(), StopReason::Completed);
            let mut tx = pool.begin().await.unwrap();
            sqlx::query("DELETE FROM crawl_graphs WHERE crawl_id = $1")
                .bind(id)
                .execute(&mut *tx)
                .await
                .unwrap();
            graph::write(&mut tx, id, &out).await.unwrap();
            tx.commit().await.unwrap();
        }
    };
    graph_body(pool, oldest).await;
    assert_eq!(
        codoseo_store::site_graph::page_count(pool, oldest)
            .await
            .unwrap(),
        12
    );
    assert!(graph::load(pool, oldest).await.unwrap().is_some());

    finalize_new(pool, site_id, "stored.example").await;
    // Its rows are still there, but it reads as gone, as it will once they are.
    assert_eq!(rows_of(pool, oldest).await[0], 12);
    assert_eq!(
        codoseo_store::site_graph::page_count(pool, oldest)
            .await
            .unwrap(),
        0
    );
    assert!(graph::load(pool, oldest).await.unwrap().is_none());
}

#[tokio::test]
async fn finalize_keeps_the_accessibility_score_and_a_first_one_raises_no_alert() {
    let db = TestDb::new().await;
    let pool = &db.pool;
    let site_id = make_site(pool, "a11y-score.example").await;
    let score_of = |id: Uuid| async move {
        sqlx::query_scalar::<_, Option<i16>>("SELECT a11y_score FROM crawls WHERE id = $1")
            .bind(id)
            .fetch_one(pool)
            .await
            .unwrap()
    };

    // A crawl from before the score was kept: finalized, then its score cleared, as the
    // migration leaves every older crawl.
    let old = make_crawl(pool, site_id, "a11y-score.example").await;
    let pages = vec![sample_page(1), sample_page(2)];
    finalize(
        pool,
        old,
        site_id,
        WORKER_ID,
        &empty_output(pages.clone(), StopReason::Completed),
        &empty_report(),
        &[],
        None,
    )
    .await
    .expect("finalize old");
    assert_eq!(score_of(old).await, Some(100), "nothing failing scores 100");
    sqlx::query("UPDATE crawls SET a11y_score = NULL WHERE id = $1")
        .bind(old)
        .execute(pool)
        .await
        .unwrap();

    // The next crawl fails two accessibility checks on every page: a low first score.
    let new = make_crawl(pool, site_id, "a11y-score.example").await;
    let mut report = empty_report();
    report.summary.pages = 2;
    report.counts = vec![
        (CheckId::A11yLangMissing, 2),
        (CheckId::ImagesMissingAlt, 2),
    ];
    finalize(
        pool,
        new,
        site_id,
        WORKER_ID,
        &empty_output(pages, StopReason::Completed),
        &report,
        &[],
        None,
    )
    .await
    .expect("finalize new");
    // 100 - 10 - 10, as the audit's card works it out from the same counts.
    assert_eq!(score_of(new).await, Some(80));
    assert_eq!(score_of(old).await, None, "older crawls are not backfilled");

    // A score is not a change: going from no score to a low one records none and queues no
    // alert, so no "score dropped" message can follow.
    let changes: i64 = sqlx::query_scalar("SELECT count(*) FROM changes WHERE site_id = $1")
        .bind(site_id)
        .fetch_one(pool)
        .await
        .unwrap();
    assert_eq!(changes, 0);
    assert!(alert_jobs(pool).await.is_empty());
}
