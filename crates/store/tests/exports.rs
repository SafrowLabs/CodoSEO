//! The downloads' queries (`codoseo_store::exports`) over a crawl written by the real checks
//! and `finalize`: broken pages, a two-hop redirect, a redirect loop, nofollow links, broken
//! links to other sites, and the pages a sitemap lists or leaves out.

mod support;

use codoseo_core::check::{CheckId, IssueBits};
use codoseo_core::crawl::SitemapSummary;
use codoseo_core::output::{
    BrokenTarget, CrawlOutput, Edge, LinkGraph, OutboundKind, OutboundReport, SiteSignals,
    StopReason,
};
use codoseo_core::page::{FetchFailure, Indexability, PageFields, PageRecord};
use codoseo_core::url::url_hash;
use codoseo_store::explorer::PageFilter;
use codoseo_store::exports::{self, LinkProblem};
use codoseo_store::finalize::finalize;
use sqlx::PgPool;
use support::TestDb;
use url::Url;
use uuid::Uuid;

const WORKER: &str = "test-worker";

fn url(path: &str) -> Url {
    if path.starts_with("https://") {
        Url::parse(path).unwrap()
    } else {
        Url::parse(&format!("https://example.com{path}")).unwrap()
    }
}

fn page(path: &str) -> PageRecord {
    let url = url(path);
    PageRecord {
        url_hash: url_hash(&url),
        url,
        status: 200,
        redirect_chain: Vec::new(),
        response_ms: 10,
        size_bytes: 100,
        content_type: Some("text/html; charset=utf-8".to_owned()),
        depth: Some(1),
        in_sitemap: true,
        indexability: Indexability::Indexable,
        fields: PageFields {
            title: Some(format!("{path} title")),
            ..PageFields::default()
        },
        inlinks: 0,
        outlinks_internal: 0,
        outlinks_external: 0,
        issues: IssueBits::default(),
        key_hash: 0,
        redirect_target: None,
        outlinks_nofollow: 0,
        error: None,
    }
}

/// The crawl's pages, by index:
/// 0 `/`, 1 `/about`, 2 `/gone` (404), 3 `/old` (301 to `/about`), 4 `/hop` (301, 302, then
/// `/about`), 5 `/loop` (a redirect loop), 6 `/hidden` (noindex), 7 `/copy` (canonical to
/// `/about`), 8 `/file.pdf`, 9 `/private` (blocked by robots.txt), 10 a page on
/// `blog.example.com`, 11 `/a?x=1&y=2`.
fn pages() -> Vec<PageRecord> {
    let mut p = vec![page("/"), page("/about")];
    p[0].depth = Some(0);
    p.push(PageRecord {
        status: 404,
        indexability: Indexability::ClientError,
        ..page("/gone")
    });
    p.push(PageRecord {
        status: 301,
        indexability: Indexability::Redirected,
        redirect_chain: vec![(301, url("/old"))],
        redirect_target: Some(url("/about")),
        ..page("/old")
    });
    p.push(PageRecord {
        status: 301,
        indexability: Indexability::Redirected,
        redirect_chain: vec![(301, url("/hop")), (302, url("/mid"))],
        redirect_target: Some(url("/about")),
        ..page("/hop")
    });
    p.push(PageRecord {
        status: 0,
        indexability: Indexability::ServerError,
        redirect_chain: vec![(301, url("/loop")), (301, url("/loop2"))],
        error: Some(FetchFailure::RedirectLoop),
        ..page("/loop")
    });
    let mut hidden = page("/hidden");
    hidden.fields.meta_robots = Some("noindex".to_owned());
    hidden.indexability = Indexability::Noindex;
    p.push(hidden);
    let mut copy = page("/copy");
    copy.fields.canonical = Some(url("/about"));
    copy.indexability = Indexability::Canonicalised;
    p.push(copy);
    p.push(PageRecord {
        content_type: Some("application/pdf".to_owned()),
        ..page("/file.pdf")
    });
    p.push(PageRecord {
        status: 0,
        indexability: Indexability::BlockedByRobots,
        ..page("/private")
    });
    p.push(page("https://blog.example.com/post"));
    p.push(page("/a?x=1&y=2"));
    p
}

/// `(from, to, anchor, nofollow)`
const LINKS: [(u32, u32, &str, bool); 9] = [
    (0, 1, "About us", false),
    (0, 2, "Gone page", false),
    (1, 2, "=HYPERLINK(\"x\")", true),
    (0, 3, "Old", false),
    (1, 4, "Hop", false),
    (0, 5, "Loop", false),
    (6, 2, "", false),
    (0, 11, "Query", false),
    (1, 0, "Home", false),
];

async fn site(pool: &PgPool) -> Uuid {
    sqlx::query_scalar(
        "INSERT INTO sites (domain, start_url) VALUES ('example.com', 'https://example.com/') \
         RETURNING id",
    )
    .fetch_one(pool)
    .await
    .unwrap()
}

/// A finished crawl of [`pages`] and [`LINKS`], checked by the real checks.
async fn crawl(pool: &PgPool, site: Uuid) -> (Uuid, CrawlOutput) {
    let crawl: Uuid = sqlx::query_scalar(
        "INSERT INTO crawls (site_id, domain, trigger, priority, status, worker_id) \
         VALUES ($1, 'example.com', 'manual', 2, 'running', $2) RETURNING id",
    )
    .bind(site)
    .bind(WORKER)
    .fetch_one(pool)
    .await
    .unwrap();
    let mut out = CrawlOutput {
        outbound: OutboundReport {
            checked: 2,
            unchecked: 0,
            broken: vec![
                BrokenTarget {
                    url: Url::parse("https://other.org/dead").unwrap(),
                    kind: OutboundKind::Link,
                    status: 404,
                    from: vec![1, 0],
                },
                BrokenTarget {
                    url: Url::parse("https://cdn.example.net/x.png").unwrap(),
                    kind: OutboundKind::Image,
                    status: 0,
                    from: vec![1],
                },
            ],
        },
        origin: url("/"),
        pages: pages(),
        links: LinkGraph {
            edges: LINKS
                .iter()
                .enumerate()
                .map(|(i, &(from, to, _, nofollow))| Edge {
                    from,
                    to,
                    anchor: i as u32,
                    nofollow,
                })
                .collect(),
            anchors: LINKS.iter().map(|l| l.2.to_owned()).collect(),
        },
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
    };
    let report = codoseo_checks::run_checks(&mut out);
    finalize(pool, crawl, site, WORKER, &out, &report, &[], None)
        .await
        .unwrap();
    (crawl, out)
}

#[tokio::test]
async fn issue_pages_page_through_a_check_with_search() {
    let db = TestDb::new().await;
    let site = site(&db.pool).await;
    let (crawl, _) = crawl(&db.pool, site).await;

    let filter = PageFilter::Check(CheckId::LinksToBroken);
    let all = exports::issue_pages(&db.pool, crawl, filter, None, 0, 100)
        .await
        .unwrap();
    let urls: Vec<&str> = all.iter().map(|p| p.url.as_str()).collect();
    assert_eq!(
        urls,
        [
            "https://example.com/",
            "https://example.com/about",
            "https://example.com/hidden"
        ]
    );
    assert_eq!(
        exports::count_pages(&db.pool, crawl, filter, None)
            .await
            .unwrap(),
        3
    );

    // Keyset paging: one row at a time gives the same rows.
    let mut after = 0;
    let mut paged = Vec::new();
    loop {
        let batch = exports::issue_pages(&db.pool, crawl, filter, None, after, 1)
            .await
            .unwrap();
        let Some(last) = batch.last() else { break };
        after = last.id;
        paged.extend(batch.into_iter().map(|p| p.url));
    }
    assert_eq!(paged, urls);

    // `q` matches the URL or title, case-insensitively, wildcards literal.
    let about = exports::issue_pages(&db.pool, crawl, filter, Some("ABOUT"), 0, 100)
        .await
        .unwrap();
    assert_eq!(about.len(), 1);
    assert_eq!(about[0].title.as_deref(), Some("/about title"));
    assert_eq!(
        exports::count_pages(&db.pool, crawl, filter, Some("%"))
            .await
            .unwrap(),
        0
    );

    // The redirect fields come back as stored.
    let hop = exports::issue_pages(
        &db.pool,
        crawl,
        PageFilter::Check(CheckId::RedirectChain),
        None,
        0,
        10,
    )
    .await
    .unwrap();
    // The two-hop redirect, and the loop that took two hops before it was given up.
    assert_eq!(hop.len(), 2);
    assert_eq!(hop[1].url, "https://example.com/loop");
    assert_eq!(hop[1].redirect_target, None);
    assert_eq!(hop[0].redirect_chain.len(), 2);
    assert_eq!(
        hop[0].redirect_target.as_deref(),
        Some("https://example.com/about")
    );

    let counts = exports::check_counts(&db.pool, crawl, PageFilter::All, None)
        .await
        .unwrap();
    let of = |id| counts.iter().find(|(c, _)| *c == id).map(|(_, n)| *n);
    assert_eq!(of(CheckId::LinksToBroken), Some(3));
    assert_eq!(of(CheckId::LinksToRedirect), Some(2));
    assert_eq!(of(CheckId::Http4xx), Some(1));
    assert_eq!(of(CheckId::TitleMissing), None, "no page fails it");
    let pages = exports::check_pages(&db.pool, crawl, CheckId::Http4xx, 0, 10)
        .await
        .unwrap();
    assert_eq!(
        pages,
        vec![(pages[0].0, "https://example.com/gone".to_owned(), 404)]
    );
}

#[tokio::test]
async fn links_to_broken_and_redirecting_pages_with_first_anchor_and_nofollow() {
    let db = TestDb::new().await;
    let site = site(&db.pool).await;
    let (crawl, _) = crawl(&db.pool, site).await;

    let broken = exports::problem_links(&db.pool, crawl, LinkProblem::Broken, (0, 0), 100)
        .await
        .unwrap();
    let rows: Vec<(&str, u16, &str, Option<&str>, bool)> = broken
        .iter()
        .map(|l| {
            (
                l.target_url.as_str(),
                l.target_status,
                l.from_url.as_str(),
                l.anchor_text.as_deref(),
                l.nofollow,
            )
        })
        .collect();
    assert_eq!(
        rows,
        [
            (
                "https://example.com/gone",
                404,
                "https://example.com/",
                Some("Gone page"),
                false
            ),
            (
                "https://example.com/gone",
                404,
                "https://example.com/about",
                Some("=HYPERLINK(\"x\")"),
                true
            ),
            (
                "https://example.com/gone",
                404,
                "https://example.com/hidden",
                Some(""),
                false
            ),
            // The loop never lands: a broken page too.
            (
                "https://example.com/loop",
                0,
                "https://example.com/",
                Some("Loop"),
                false
            ),
        ]
    );
    assert_eq!(
        exports::count_problem_links(&db.pool, crawl, LinkProblem::Broken)
            .await
            .unwrap(),
        4
    );
    // Paged two at a time, by (target, link).
    let first = exports::problem_links(&db.pool, crawl, LinkProblem::Broken, (0, 0), 2)
        .await
        .unwrap();
    let rest = exports::problem_links(
        &db.pool,
        crawl,
        LinkProblem::Broken,
        (first[1].target_id, first[1].id),
        10,
    )
    .await
    .unwrap();
    assert_eq!(first.len() + rest.len(), 4);
    assert_eq!(rest[0], broken[2]);

    let redirects = exports::problem_links(&db.pool, crawl, LinkProblem::Redirect, (0, 0), 100)
        .await
        .unwrap();
    let rows: Vec<(&str, &str, Option<&str>)> = redirects
        .iter()
        .map(|l| {
            (
                l.target_url.as_str(),
                l.from_url.as_str(),
                l.target_redirect.as_deref(),
            )
        })
        .collect();
    assert_eq!(
        rows,
        [
            (
                "https://example.com/old",
                "https://example.com/",
                Some("https://example.com/about")
            ),
            (
                "https://example.com/hop",
                "https://example.com/about",
                Some("https://example.com/about")
            ),
        ]
    );

    // From the linking pages' side, filtered like the explorer.
    let from = exports::problem_links_from(
        &db.pool,
        crawl,
        LinkProblem::Broken,
        &["https://example.com/".to_owned()],
    )
    .await
    .unwrap();
    let targets: Vec<&str> = from.iter().map(|l| l.target_url.as_str()).collect();
    assert_eq!(
        targets,
        ["https://example.com/gone", "https://example.com/loop"]
    );
    let count = |q: Option<&'static str>| {
        let pool = db.pool.clone();
        async move {
            exports::count_problem_links_from(
                &pool,
                crawl,
                LinkProblem::Broken,
                PageFilter::Check(CheckId::LinksToBroken),
                q,
            )
            .await
            .unwrap()
        }
    };
    assert_eq!(count(None).await, 4);
    assert_eq!(count(Some("about")).await, 1);
}

#[tokio::test]
async fn redirect_chains_with_hops_landing_loops_and_sources() {
    let db = TestDb::new().await;
    let site = site(&db.pool).await;
    let (crawl, _) = crawl(&db.pool, site).await;

    let chains = exports::redirect_chains(&db.pool, crawl, 0, 100)
        .await
        .unwrap();
    assert_eq!(
        exports::count_redirect_chains(&db.pool, crawl)
            .await
            .unwrap(),
        3
    );
    let by_url = |u: &str| chains.iter().find(|c| c.url.ends_with(u)).unwrap();
    let hop = by_url("/hop");
    assert_eq!(
        hop.hops,
        vec![
            (301, "https://example.com/hop".to_owned()),
            (302, "https://example.com/mid".to_owned())
        ]
    );
    assert_eq!(hop.target.as_deref(), Some("https://example.com/about"));
    assert_eq!(hop.target_status, Some(200));
    assert_eq!(hop.linked_from, ["https://example.com/about"]);
    let lp = by_url("/loop");
    assert_eq!(lp.target, None);
    assert_eq!(lp.target_status, None);
    assert_eq!(lp.inlinks, 1);
    assert_eq!(lp.linked_from, ["https://example.com/"]);

    let after = chains[0].id;
    let rest = exports::redirect_chains(&db.pool, crawl, after, 100)
        .await
        .unwrap();
    assert_eq!(rest.len(), 2);
}

#[tokio::test]
async fn broken_addresses_on_other_sites_with_the_pages_using_them() {
    let db = TestDb::new().await;
    let site = site(&db.pool).await;
    let (crawl, out) = crawl(&db.pool, site).await;

    let uses = exports::broken_uses(&db.pool, crawl, None, 100)
        .await
        .unwrap();
    let rows: Vec<(&str, &str, u16, Option<&str>)> = uses
        .iter()
        .map(|u| {
            (
                u.target_url.as_str(),
                u.kind.as_str(),
                u.status,
                u.from_url.as_deref(),
            )
        })
        .collect();
    assert_eq!(rows.len(), 3);
    assert_eq!(
        rows[0],
        (
            "https://cdn.example.net/x.png",
            "image",
            0,
            Some("https://example.com/about")
        )
    );
    assert!(rows[1..].iter().all(|r| r.0 == "https://other.org/dead"));
    assert_eq!(
        exports::count_broken_uses(&db.pool, crawl).await.unwrap(),
        3
    );

    // Keyset paging over (target, kind, page).
    let first = exports::broken_uses(&db.pool, crawl, None, 2)
        .await
        .unwrap();
    let cursor = (
        first[1].target_url.clone(),
        first[1].kind.clone(),
        codoseo_store::hash::to_db(first[1].from_url_hash),
    );
    let rest = exports::broken_uses(&db.pool, crawl, Some(&cursor), 10)
        .await
        .unwrap();
    assert_eq!(rest.len(), 1);
    assert_eq!(rest[0], uses[2]);

    let about = out.pages[1].url_hash;
    let on = exports::broken_uses_on(&db.pool, crawl, &["image"], &[about])
        .await
        .unwrap();
    assert_eq!(on.len(), 1);
    assert_eq!(on[0].target_url, "https://cdn.example.net/x.png");
    assert_eq!(
        exports::count_broken_uses_on(
            &db.pool,
            crawl,
            &["link"],
            PageFilter::Check(CheckId::LinksToBrokenExternal),
            None
        )
        .await
        .unwrap(),
        2
    );
}

#[tokio::test]
async fn the_graph_names_its_pages() {
    let db = TestDb::new().await;
    let site = site(&db.pool).await;
    let (crawl, out) = crawl(&db.pool, site).await;

    assert_eq!(
        exports::graph_edges(&db.pool, crawl).await.unwrap(),
        Some(LINKS.len() as i64)
    );
    let names = exports::page_names(&db.pool, crawl).await.unwrap();
    assert_eq!(names.len(), out.pages.len());
    assert_eq!(
        names[&out.pages[2].url_hash],
        ("https://example.com/gone".to_owned(), 404)
    );
    let graph = codoseo_store::graph::load(&db.pool, crawl)
        .await
        .unwrap()
        .unwrap();
    let gone = graph.index_of(out.pages[2].url_hash).unwrap();
    let into_gone: Vec<(&str, bool)> = graph
        .inlinks(gone)
        .map(|e| (graph.anchor(e), e.nofollow))
        .collect();
    assert_eq!(
        into_gone,
        [
            ("Gone page", false),
            ("=HYPERLINK(\"x\")", true),
            ("", false)
        ]
    );

    // A crawl with no stored graph says so.
    sqlx::query("DELETE FROM crawl_graphs WHERE crawl_id = $1")
        .bind(crawl)
        .execute(&db.pool)
        .await
        .unwrap();
    assert_eq!(exports::graph_edges(&db.pool, crawl).await.unwrap(), None);
}

#[tokio::test]
async fn the_sitemap_lists_indexable_html_200_pages_on_the_start_host() {
    let db = TestDb::new().await;
    let site = site(&db.pool).await;
    let (crawl, _) = crawl(&db.pool, site).await;
    let origin = "https://example.com/";

    let mut listed = Vec::new();
    exports::for_each_sitemap_page(&db.pool, crawl, origin, |id, url| {
        listed.push((id, url.to_owned()))
    })
    .await
    .unwrap();
    let urls: Vec<&str> = listed.iter().map(|(_, u)| u.as_str()).collect();
    assert_eq!(
        urls,
        [
            "https://example.com/",
            "https://example.com/about",
            "https://example.com/a?x=1&y=2"
        ]
    );

    let counts = exports::sitemap_counts(&db.pool, crawl, origin)
        .await
        .unwrap();
    assert_eq!(
        counts,
        exports::SitemapCounts {
            included: 3,
            noindex: 1,
            canonicalised: 1,
            redirects: 2,
            // The 404 and the loop.
            errors: 2,
            blocked: 1,
            not_html: 1,
            other_host: 1,
            other_2xx: 0,
        }
    );

    // A range of them, as one file of a split sitemap reads it.
    let (first, last) = (listed[0].0, listed[1].0);
    let part = exports::sitemap_pages(&db.pool, crawl, origin, first, last, 10)
        .await
        .unwrap();
    assert_eq!(part, vec![listed[1].clone()]);

    // The host the start URL lands on.
    let landing = exports::page_landing(&db.pool, crawl, url_hash(&url("/old")))
        .await
        .unwrap();
    assert_eq!(
        landing,
        Some((
            "https://example.com/old".to_owned(),
            Some("https://example.com/about".to_owned())
        ))
    );

    // A wildcard in the origin matches literally.
    let mut none = 0;
    exports::for_each_sitemap_page(&db.pool, crawl, "https://exampl_.com/", |_, _| none += 1)
        .await
        .unwrap();
    assert_eq!(none, 0);
}

#[tokio::test]
async fn migrations_say_when_they_ran() {
    let db = TestDb::new().await;
    assert!(
        exports::migration_installed_at(&db.pool, 28)
            .await
            .unwrap()
            .is_some()
    );
    assert_eq!(
        exports::migration_installed_at(&db.pool, 9999)
            .await
            .unwrap(),
        None
    );
}
