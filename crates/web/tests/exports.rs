//! The downloads besides the pages CSV: the Exports page, a check's pages, every issue, the
//! links to broken and redirecting pages, every internal link, the redirect chains, broken
//! addresses on other sites and the sitemap, as CSV and as Excel files, with their access
//! rules, row cap, formula neutralising and the notices for old crawls.

mod support;

use std::collections::HashMap;
use std::io::Read;

use axum::http::StatusCode;
use codoseo_core::output::{BrokenTarget, Edge, LinkGraph, OutboundKind, OutboundReport};
use codoseo_core::page::{FetchFailure, Indexability, PageRecord};
use codoseo_store::sites::Site;
use support::{TestApp, TestResponse, page};
use url::Url;

const WIDE_TITLE: &str =
    "=HYPERLINK(\"https://evil.example\",\"Click\") WWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWW";

fn u(path: &str) -> Url {
    Url::parse(&format!("https://example.com{path}")).unwrap()
}

fn keyed(mut p: PageRecord) -> PageRecord {
    p.key_hash = p.compute_key_hash();
    p
}

/// 0 `/`, 1 `/about`, 2 `/gone` (404), 3 `/old` (301 to `/about`), 4 `/hop` (301, 302, then
/// `/about`), 5 `/loop` (never lands), 6 `/wide` (a title that is a formula and too wide),
/// 7 `/hidden` (noindex), 8 `/a?x=1&y=2`.
fn pages() -> Vec<PageRecord> {
    let mut home = page("example.com", "/");
    home.depth = Some(0);
    let gone = PageRecord {
        status: 404,
        indexability: Indexability::ClientError,
        ..page("example.com", "/gone")
    };
    let old = PageRecord {
        status: 301,
        indexability: Indexability::Redirected,
        redirect_chain: vec![(301, u("/old"))],
        redirect_target: Some(u("/about")),
        ..page("example.com", "/old")
    };
    let hop = PageRecord {
        status: 301,
        indexability: Indexability::Redirected,
        redirect_chain: vec![(301, u("/hop")), (302, u("/mid"))],
        redirect_target: Some(u("/about")),
        ..page("example.com", "/hop")
    };
    let lp = PageRecord {
        status: 0,
        indexability: Indexability::ServerError,
        redirect_chain: vec![(301, u("/loop")), (301, u("/loop2"))],
        error: Some(FetchFailure::RedirectLoop),
        ..page("example.com", "/loop")
    };
    let mut wide = page("example.com", "/wide");
    wide.fields.title = Some(WIDE_TITLE.to_owned());
    let mut hidden = page("example.com", "/hidden");
    hidden.fields.meta_robots = Some("noindex".to_owned());
    hidden.indexability = Indexability::Noindex;
    vec![
        home,
        page("example.com", "/about"),
        gone,
        old,
        hop,
        lp,
        wide,
        hidden,
        page("example.com", "/a?x=1&y=2"),
    ]
    .into_iter()
    .map(keyed)
    .collect()
}

/// `(from, to, anchor, nofollow)`
const LINKS: [(u32, u32, &str, bool); 10] = [
    (0, 1, "About", false),
    (0, 2, "Gone", false),
    (1, 2, "=cmd|' /C calc'!A0", true),
    (0, 3, "Old", false),
    (1, 4, "Hop", false),
    (0, 5, "Loop", false),
    (0, 6, "Wide", false),
    (0, 7, "Hidden", false),
    (0, 8, "Query", false),
    (6, 2, "Also gone", false),
];

fn links() -> LinkGraph {
    LinkGraph {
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
    }
}

fn outbound() -> OutboundReport {
    OutboundReport {
        checked: 2,
        unchecked: 0,
        broken: vec![
            BrokenTarget {
                url: Url::parse("https://other.org/dead").unwrap(),
                kind: OutboundKind::Link,
                status: 404,
                from: vec![1],
            },
            BrokenTarget {
                url: Url::parse("https://cdn.example.net/x.png").unwrap(),
                kind: OutboundKind::Image,
                status: 0,
                from: vec![0],
            },
        ],
    }
}

async fn setup() -> (TestApp, String, Site, uuid::Uuid) {
    let app = TestApp::new().await;
    let (account, cookie) = app.login("a@x.com").await;
    let site = app.site(&account, "example.com").await;
    let crawl = app
        .finished_crawl_with_links(&site, pages(), links(), outbound())
        .await;
    (app, cookie, site, crawl)
}

async fn crawl_day(app: &TestApp, crawl_id: uuid::Uuid) -> String {
    sqlx::query_scalar(
        "SELECT (finished_at AT TIME ZONE 'UTC')::date::text FROM crawls WHERE id = $1",
    )
    .bind(crawl_id)
    .fetch_one(app.pool())
    .await
    .unwrap()
}

/// The header row and each data row keyed by column name.
fn parse_csv(body: &str) -> (Vec<String>, Vec<HashMap<String, String>>) {
    let mut rdr = csv::Reader::from_reader(body.as_bytes());
    let head: Vec<String> = rdr
        .headers()
        .expect("header row")
        .iter()
        .map(str::to_owned)
        .collect();
    let rows = rdr
        .records()
        .map(|r| {
            let r = r.expect("valid CSV record");
            head.iter()
                .cloned()
                .zip(r.iter().map(str::to_owned))
                .collect()
        })
        .collect();
    (head, rows)
}

fn assert_attachment(res: &TestResponse, content_type: &str, file: &str) {
    assert_eq!(res.status, StatusCode::OK, "{}", res.body);
    assert_eq!(res.header("content-type"), Some(content_type));
    assert_eq!(res.header("cache-control"), Some("no-store"));
    assert_eq!(
        res.header("content-disposition"),
        Some(format!("attachment; filename=\"{file}\"").as_str())
    );
}

const XLSX: &str = "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet";

/// Fetches the raw bytes of a download (the harness reads bodies as text).
async fn get_bytes(app: &TestApp, path: &str, cookie: &str) -> (StatusCode, Vec<u8>) {
    use axum::body::{Body, to_bytes};
    use axum::http::{Request, header};
    use tower::ServiceExt;
    let req = Request::get(path)
        .header(header::COOKIE, cookie)
        .body(Body::empty())
        .unwrap();
    let res = app.router.clone().oneshot(req).await.unwrap();
    let status = res.status();
    (
        status,
        to_bytes(res.into_body(), usize::MAX)
            .await
            .unwrap()
            .to_vec(),
    )
}

/// One cell of a worksheet: its type attribute, its text, and whether it holds a formula.
#[derive(Debug, Clone, PartialEq, Eq)]
struct XCell {
    kind: Option<String>,
    text: String,
    formula: bool,
}

/// The first worksheet's cells by row, then column, read from the zip and XML of the file. Also
/// checks the package holds no hyperlinks.
fn xlsx_rows(bytes: &[u8]) -> Vec<Vec<XCell>> {
    let mut zip = zip::ZipArchive::new(std::io::Cursor::new(bytes)).expect("a zip file");
    let names: Vec<String> = (0..zip.len())
        .map(|i| zip.by_index(i).unwrap().name().unwrap().into_owned())
        .collect();
    assert!(
        names.iter().any(|n| n == "[Content_Types].xml"),
        "{names:?}"
    );
    assert!(
        !names.iter().any(|n| n.contains("worksheets/_rels")),
        "no hyperlinks or other sheet relations: {names:?}"
    );
    let mut xml = String::new();
    zip.by_name("xl/worksheets/sheet1.xml")
        .expect("the first sheet")
        .read_to_string(&mut xml)
        .unwrap();
    assert!(!xml.contains("<hyperlink"), "no hyperlinks");

    let unescape = |s: &str| {
        s.replace("&lt;", "<")
            .replace("&gt;", ">")
            .replace("&quot;", "\"")
            .replace("&apos;", "'")
            .replace("&amp;", "&")
    };
    let mut rows = Vec::new();
    for chunk in xml.split("<row ").skip(1) {
        let row = &chunk[..chunk.find("</row>").unwrap_or(chunk.len())];
        let mut cells = Vec::new();
        for c in row.split("<c ").skip(1) {
            let open = c.find('>').unwrap();
            let attrs = &c[..open];
            let kind = attrs
                .split(" t=\"")
                .nth(1)
                .map(|rest| rest[..rest.find('"').unwrap()].to_owned());
            if attrs.ends_with('/') {
                cells.push(XCell {
                    kind,
                    text: String::new(),
                    formula: false,
                });
                continue;
            }
            let body = &c[open + 1..c.find("</c>").unwrap()];
            let inner = |tag: &str| -> Option<String> {
                let at = body.find(&format!("<{tag}"))?;
                let from = at + body[at..].find('>')? + 1;
                let to = from + body[from..].find(&format!("</{tag}>"))?;
                Some(unescape(&body[from..to]))
            };
            cells.push(XCell {
                kind,
                text: inner("t").or_else(|| inner("v")).unwrap_or_default(),
                formula: body.contains("<f>") || body.contains("<f "),
            });
        }
        rows.push(cells);
    }
    rows
}

fn texts(row: &[XCell]) -> Vec<&str> {
    row.iter().map(|c| c.text.as_str()).collect()
}

#[tokio::test]
async fn the_exports_page_lists_every_download_for_the_latest_crawl() {
    let (app, cookie, site, _) = setup().await;
    let res = app
        .get(&format!("/s/{}/exports", site.id), Some(&cookie))
        .await;
    assert_eq!(res.status, StatusCode::OK);
    let b = &res.body;
    let base = format!("/s/{}", site.id);
    for href in [
        format!("{base}/exports/all-issues.csv"),
        format!("{base}/exports/all-issues.xlsx"),
        format!("{base}/exports/issue-http_4xx.csv"),
        format!("{base}/exports/issue-title_too_wide.xlsx"),
        format!("{base}/export.csv"),
        format!("{base}/export.xlsx"),
        format!("{base}/exports/links-to-broken-pages.csv"),
        format!("{base}/exports/links-to-redirects.xlsx"),
        format!("{base}/exports/internal-links.csv"),
        format!("{base}/exports/redirect-chains.csv"),
        format!("{base}/exports/broken-external.csv"),
        format!("{base}/exports/sitemap.xml"),
    ] {
        assert!(b.contains(&format!("href=\"{href}\"")), "{href} missing");
    }
    // The data limits, in plain words.
    assert!(b.contains("first link"), "the first-link note");
    assert!(b.contains("No last-modified dates are written"));
    assert!(b.contains("Pages blocked by robots.txt") || b.contains("Noindex pages"));
    let main = &b[b.find("exp-page").expect("the page")..];
    assert!(!main.contains('\u{2014}'), "no em dash in the page copy");
    // The nav links here.
    assert!(b.contains(&format!("href=\"{base}/exports\"")));

    // Someone else's site is not found; signed out goes to the login.
    let (_, other) = app.login("b@x.com").await;
    let res = app
        .get(&format!("/s/{}/exports", site.id), Some(&other))
        .await;
    assert_eq!(res.status, StatusCode::NOT_FOUND);
    let res = app.get(&format!("/s/{}/exports", site.id), None).await;
    assert_eq!(res.status, StatusCode::SEE_OTHER);
}

#[tokio::test]
async fn before_the_first_crawl_the_page_waits_and_the_files_refuse() {
    let app = TestApp::new().await;
    let (account, cookie) = app.login("a@x.com").await;
    let site = app.site(&account, "example.com").await;
    let res = app
        .get(&format!("/s/{}/exports", site.id), Some(&cookie))
        .await;
    assert_eq!(res.status, StatusCode::OK);
    assert!(res.body.contains("Nothing to export yet"));
    for file in ["all-issues.csv", "sitemap.xml", "internal-links.xlsx"] {
        let res = app
            .get(&format!("/s/{}/exports/{file}", site.id), Some(&cookie))
            .await;
        assert_eq!(res.status, StatusCode::BAD_REQUEST, "{file}");
        assert!(res.body.contains("no finished crawl to export"));
    }
}

#[tokio::test]
async fn every_download_is_the_owners_only() {
    let (app, _, site, _) = setup().await;
    let (_, other) = app.login("b@x.com").await;
    for path in [
        "exports/all-issues.csv",
        "exports/issue-http_4xx.xlsx",
        "exports/links-to-broken-pages.csv",
        "exports/internal-links.xlsx",
        "exports/redirect-chains.csv",
        "exports/broken-external.csv",
        "exports/sitemap.xml",
        "exports/sitemap-1.xml",
        "export.xlsx",
    ] {
        let res = app
            .get(&format!("/s/{}/{path}", site.id), Some(&other))
            .await;
        assert_eq!(res.status, StatusCode::NOT_FOUND, "{path}");
    }
}

#[tokio::test]
async fn unknown_downloads_are_not_found() {
    let (app, cookie, site, _) = setup().await;
    for file in [
        "issue-nope.csv",
        "issue-sitemap_missing.csv",
        "all-issues.pdf",
        "all-issues",
        "pages.csv",
        "sitemap-0.xml",
        "sitemap-2.xml",
        "sitemap-x.xml",
    ] {
        let res = app
            .get(&format!("/s/{}/exports/{file}", site.id), Some(&cookie))
            .await;
        assert_eq!(res.status, StatusCode::NOT_FOUND, "{file}");
    }
}

#[tokio::test]
async fn a_checks_pages_as_csv_with_what_is_at_fault_and_formulas_neutralised() {
    let (app, cookie, site, crawl) = setup().await;
    let day = crawl_day(&app, crawl).await;
    let res = app
        .get(
            &format!("/s/{}/exports/issue-title_too_wide.csv", site.id),
            Some(&cookie),
        )
        .await;
    assert_attachment(
        &res,
        "text/csv; charset=utf-8",
        &format!("example.com-issue-title_too_wide-{day}.csv"),
    );
    let (head, rows) = parse_csv(&res.body);
    assert_eq!(
        head,
        [
            "Address",
            "Status",
            "Title",
            "Title length (characters)",
            "Title width (pixels)",
            "Indexability",
            "Depth (clicks from home)",
            "Inlinks (pages)"
        ]
    );
    assert_eq!(rows.len(), 1);
    let r = &rows[0];
    assert_eq!(r["Address"], "https://example.com/wide");
    assert_eq!(r["Status"], "200");
    // A title a spreadsheet would run as a formula gets a leading apostrophe.
    assert_eq!(r["Title"], format!("'{WIDE_TITLE}"));
    assert_eq!(
        r["Title width (pixels)"],
        codoseo_core::serp::title_px(WIDE_TITLE).to_string()
    );
    assert_eq!(
        r["Title length (characters)"],
        WIDE_TITLE.chars().count().to_string()
    );

    // A check whose rows are its links: one row per failing page and link, first link text,
    // with `q` matching the linking page like the explorer's search.
    let res = app
        .get(
            &format!("/s/{}/exports/issue-links_to_broken.csv", site.id),
            Some(&cookie),
        )
        .await;
    let (head, rows) = parse_csv(&res.body);
    assert_eq!(
        head,
        [
            "Address",
            "Status",
            "Title",
            "Links to",
            "Target status",
            "Link text (first link per page pair)",
            "Nofollow"
        ]
    );
    let pairs: Vec<(&str, &str, &str, &str)> = rows
        .iter()
        .map(|r| {
            (
                r["Address"].as_str(),
                r["Links to"].as_str(),
                r["Link text (first link per page pair)"].as_str(),
                r["Nofollow"].as_str(),
            )
        })
        .collect();
    assert_eq!(
        pairs,
        [
            (
                "https://example.com/",
                "https://example.com/gone",
                "Gone",
                "No"
            ),
            (
                "https://example.com/",
                "https://example.com/loop",
                "Loop",
                "No"
            ),
            (
                "https://example.com/about",
                "https://example.com/gone",
                "'=cmd|' /C calc'!A0",
                "Yes"
            ),
            (
                "https://example.com/wide",
                "https://example.com/gone",
                "Also gone",
                "No"
            ),
        ]
    );
    let res = app
        .get(
            &format!("/s/{}/exports/issue-links_to_broken.csv?q=about", site.id),
            Some(&cookie),
        )
        .await;
    assert_eq!(parse_csv(&res.body).1.len(), 1);

    // Broken addresses on other sites, per page.
    let res = app
        .get(
            &format!("/s/{}/exports/issue-broken_images.csv", site.id),
            Some(&cookie),
        )
        .await;
    let (_, rows) = parse_csv(&res.body);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["Broken address"], "https://cdn.example.net/x.png");
    assert_eq!(rows[0]["Its status"], "no answer");
    assert_eq!(rows[0]["Type"], "Image");
}

#[tokio::test]
async fn a_checks_pages_as_an_excel_file_with_text_cells_never_formulas() {
    let (app, cookie, site, crawl) = setup().await;
    let day = crawl_day(&app, crawl).await;
    let path = format!("/s/{}/exports/issue-title_too_wide.xlsx", site.id);
    let res = app.get(&path, Some(&cookie)).await;
    assert_attachment(
        &res,
        XLSX,
        &format!("example.com-issue-title_too_wide-{day}.xlsx"),
    );
    let (status, bytes) = get_bytes(&app, &path, &cookie).await;
    assert_eq!(status, StatusCode::OK);
    let rows = xlsx_rows(&bytes);
    assert_eq!(rows.len(), 2, "header and one page");
    assert_eq!(texts(&rows[0])[..3], ["Address", "Status", "Title"]);
    let data = &rows[1];
    assert_eq!(data[0].text, "https://example.com/wide");
    assert_eq!(data[0].kind.as_deref(), Some("inlineStr"), "text cell");
    assert_eq!(data[1].text, "200");
    assert_eq!(data[1].kind, None, "a number cell");
    // The formula-looking title is kept as text, exactly, in a string cell.
    assert_eq!(data[2].text, WIDE_TITLE);
    assert_eq!(data[2].kind.as_deref(), Some("inlineStr"));
    assert!(rows.iter().flatten().all(|c| !c.formula), "no formulas");
}

#[tokio::test]
async fn every_issue_in_one_work_list_worst_first() {
    let (app, cookie, site, crawl) = setup().await;
    let day = crawl_day(&app, crawl).await;
    let res = app
        .get(
            &format!("/s/{}/exports/all-issues.csv", site.id),
            Some(&cookie),
        )
        .await;
    assert_attachment(
        &res,
        "text/csv; charset=utf-8",
        &format!("example.com-all-issues-{day}.csv"),
    );
    let (head, rows) = parse_csv(&res.body);
    assert_eq!(
        head,
        [
            "Address",
            "Status",
            "Severity",
            "Issue",
            "Check ID",
            "How to fix"
        ]
    );
    // One row per page per failing check: as many as the pages each check counts.
    let counts = codoseo_store::exports::check_counts(
        app.pool(),
        crawl,
        codoseo_store::explorer::PageFilter::All,
        None,
    )
    .await
    .unwrap();
    let expected: i64 = counts
        .iter()
        .filter(|(id, _)| codoseo_checks::def(*id).scope != codoseo_checks::Scope::SiteWide)
        .map(|(_, n)| n)
        .sum();
    assert_eq!(rows.len() as i64, expected);
    let sev: Vec<&str> = rows.iter().map(|r| r["Severity"].as_str()).collect();
    let rank = |s: &str| {
        ["Critical", "Warning", "Notice"]
            .iter()
            .position(|x| *x == s)
    };
    assert!(sev.windows(2).all(|w| rank(w[0]) <= rank(w[1])), "{sev:?}");
    let gone = rows
        .iter()
        .find(|r| r["Check ID"] == "http_4xx")
        .expect("the 404");
    assert_eq!(gone["Address"], "https://example.com/gone");
    assert_eq!(gone["Issue"], "Page returns a 4xx error");
    assert!(gone["How to fix"].starts_with("Restore each page"));
    assert!(!res.body.contains('\u{2014}'), "no em dash in the file");
}

#[tokio::test]
async fn links_to_broken_pages_and_to_redirects() {
    let (app, cookie, site, crawl) = setup().await;
    let day = crawl_day(&app, crawl).await;
    let res = app
        .get(
            &format!("/s/{}/exports/links-to-broken-pages.csv", site.id),
            Some(&cookie),
        )
        .await;
    assert_attachment(
        &res,
        "text/csv; charset=utf-8",
        &format!("example.com-links-to-broken-pages-{day}.csv"),
    );
    let (head, rows) = parse_csv(&res.body);
    assert_eq!(
        head,
        [
            "Broken page",
            "Status",
            "Linked from",
            "Link text (first link per page pair)",
            "Nofollow"
        ]
    );
    let got: Vec<(&str, &str, &str)> = rows
        .iter()
        .map(|r| {
            (
                r["Broken page"].as_str(),
                r["Status"].as_str(),
                r["Linked from"].as_str(),
            )
        })
        .collect();
    assert_eq!(
        got,
        [
            ("https://example.com/gone", "404", "https://example.com/"),
            (
                "https://example.com/gone",
                "404",
                "https://example.com/about"
            ),
            (
                "https://example.com/gone",
                "404",
                "https://example.com/wide"
            ),
            (
                "https://example.com/loop",
                "no answer",
                "https://example.com/"
            ),
        ]
    );
    assert_eq!(rows[1]["Nofollow"], "Yes");
    assert_eq!(
        rows[1]["Link text (first link per page pair)"],
        "'=cmd|' /C calc'!A0"
    );

    let res = app
        .get(
            &format!("/s/{}/exports/links-to-redirects.csv", site.id),
            Some(&cookie),
        )
        .await;
    let (head, rows) = parse_csv(&res.body);
    assert_eq!(head[..3], ["Redirecting page", "Status", "Redirects to"]);
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["Redirecting page"], "https://example.com/old");
    assert_eq!(rows[0]["Redirects to"], "https://example.com/about");
    assert_eq!(rows[1]["Linked from"], "https://example.com/about");

    // The same as an Excel file.
    let (status, bytes) = get_bytes(
        &app,
        &format!("/s/{}/exports/links-to-redirects.xlsx", site.id),
        &cookie,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let x = xlsx_rows(&bytes);
    assert_eq!(x.len(), 3);
    assert_eq!(x[1][0].text, "https://example.com/old");
    assert_eq!(x[1][1].text, "301");
    assert_eq!(x[1][1].kind, None);
}

#[tokio::test]
async fn every_internal_link_from_the_stored_graph() {
    let (app, cookie, site, crawl) = setup().await;
    let res = app
        .get(
            &format!("/s/{}/exports/internal-links.csv", site.id),
            Some(&cookie),
        )
        .await;
    let day = crawl_day(&app, crawl).await;
    assert_attachment(
        &res,
        "text/csv; charset=utf-8",
        &format!("example.com-internal-links-{day}.csv"),
    );
    let (head, rows) = parse_csv(&res.body);
    assert_eq!(
        head,
        [
            "Source URL",
            "Target URL",
            "Link text (first link per page pair)",
            "Nofollow",
            "Target status"
        ]
    );
    assert_eq!(rows.len(), LINKS.len());
    let into_gone: Vec<(&str, &str)> = rows
        .iter()
        .filter(|r| r["Target URL"] == "https://example.com/gone")
        .map(|r| (r["Source URL"].as_str(), r["Nofollow"].as_str()))
        .collect();
    assert_eq!(
        into_gone,
        [
            ("https://example.com/", "No"),
            ("https://example.com/about", "Yes"),
            ("https://example.com/wide", "No")
        ]
    );
    assert!(
        rows.iter()
            .all(|r| r["Target URL"] != "https://example.com/gone" || r["Target status"] == "404")
    );

    // A crawl stored before the graph was kept says so instead of sending an empty file.
    sqlx::query("DELETE FROM crawl_graphs WHERE crawl_id = $1")
        .bind(crawl)
        .execute(app.pool())
        .await
        .unwrap();
    for ext in ["csv", "xlsx"] {
        let res = app
            .get(
                &format!("/s/{}/exports/internal-links.{ext}", site.id),
                Some(&cookie),
            )
            .await;
        assert_eq!(res.status, StatusCode::OK);
        assert!(res.header("content-type").unwrap().starts_with("text/html"));
        assert!(res.body.contains("stored before CodoSEO kept every link"));
    }
    let res = app
        .get(&format!("/s/{}/exports", site.id), Some(&cookie))
        .await;
    assert!(res.body.contains("stored before CodoSEO kept every link"));
}

#[tokio::test]
async fn redirect_chains_hop_by_hop() {
    let (app, cookie, site, _) = setup().await;
    let res = app
        .get(
            &format!("/s/{}/exports/redirect-chains.csv", site.id),
            Some(&cookie),
        )
        .await;
    let (head, rows) = parse_csv(&res.body);
    assert_eq!(
        head[..4],
        ["Start URL", "Hops", "Hop 1 status", "Hop 1 URL"]
    );
    assert_eq!(rows.len(), 3);
    let by = |u: &str| rows.iter().find(|r| r["Start URL"] == u).unwrap();
    let hop = by("https://example.com/hop");
    assert_eq!(hop["Hops"], "2");
    assert_eq!(hop["Hop 2 status"], "302");
    assert_eq!(hop["Hop 2 URL"], "https://example.com/mid");
    assert_eq!(hop["Final URL"], "https://example.com/about");
    assert_eq!(hop["Final status"], "200");
    assert_eq!(hop["Temporary redirect on the way"], "Yes");
    assert_eq!(hop["Never lands (loop or too many redirects)"], "No");
    assert_eq!(hop["Linked from (first 5)"], "https://example.com/about");
    let lp = by("https://example.com/loop");
    assert_eq!(lp["Final URL"], "");
    assert_eq!(lp["Never lands (loop or too many redirects)"], "Yes");
    assert_eq!(lp["Linked from (pages)"], "1");
}

#[tokio::test]
async fn broken_addresses_on_other_sites_and_old_crawls() {
    let (app, cookie, site, crawl) = setup().await;
    let res = app
        .get(
            &format!("/s/{}/exports/broken-external.csv", site.id),
            Some(&cookie),
        )
        .await;
    let (head, rows) = parse_csv(&res.body);
    assert_eq!(head, ["Broken address", "Type", "Status", "Used on page"]);
    let got: Vec<(&str, &str, &str, &str)> = rows
        .iter()
        .map(|r| {
            (
                r["Broken address"].as_str(),
                r["Type"].as_str(),
                r["Status"].as_str(),
                r["Used on page"].as_str(),
            )
        })
        .collect();
    assert_eq!(
        got,
        [
            (
                "https://cdn.example.net/x.png",
                "Image",
                "no answer",
                "https://example.com/"
            ),
            (
                "https://other.org/dead",
                "Link",
                "404",
                "https://example.com/about"
            ),
        ]
    );

    // A crawl finished before these checks existed has nothing to list, and says so.
    sqlx::query("UPDATE crawls SET finished_at = '2020-01-01' WHERE id = $1")
        .bind(crawl)
        .execute(app.pool())
        .await
        .unwrap();
    let res = app
        .get(
            &format!("/s/{}/exports/broken-external.csv", site.id),
            Some(&cookie),
        )
        .await;
    assert!(res.header("content-type").unwrap().starts_with("text/html"));
    assert!(
        res.body
            .contains("ran before CodoSEO checked links to other sites")
    );
    let res = app
        .get(
            &format!("/s/{}/exports/issue-broken_images.xlsx", site.id),
            Some(&cookie),
        )
        .await;
    assert!(
        res.body
            .contains("ran before CodoSEO checked links to other sites")
    );
}

#[tokio::test]
async fn the_sitemap_lists_indexable_pages_and_round_trips() {
    let (app, cookie, site, _) = setup().await;
    let path = format!("/s/{}/exports/sitemap.xml", site.id);
    let res = app.get(&path, Some(&cookie)).await;
    assert_attachment(&res, "application/xml; charset=utf-8", "sitemap.xml");
    assert!(
        res.body
            .contains("<loc>https://example.com/a?x=1&amp;y=2</loc>")
    );
    assert!(!res.body.contains("<lastmod>"), "no made-up dates");
    let doc = codoseo_crawler::sitemap::parse_sitemap(res.body.as_bytes()).expect("well formed");
    assert_eq!(doc.kind, codoseo_crawler::sitemap::SitemapKind::UrlSet);
    assert_eq!(
        doc.locs,
        [
            "https://example.com/",
            "https://example.com/about",
            "https://example.com/wide",
            "https://example.com/a?x=1&y=2"
        ]
    );
    // One file: there are no parts to ask for.
    let res = app
        .get(
            &format!("/s/{}/exports/sitemap-1.xml", site.id),
            Some(&cookie),
        )
        .await;
    assert_eq!(res.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn the_pages_export_as_an_excel_file_keeps_the_explorer_filter() {
    let (app, cookie, site, crawl) = setup().await;
    let day = crawl_day(&app, crawl).await;
    let path = format!("/s/{}/export.xlsx?filter=s4", site.id);
    let res = app.get(&path, Some(&cookie)).await;
    assert_attachment(&res, XLSX, &format!("example.com-s4-{day}.xlsx"));
    let (_, bytes) = get_bytes(&app, &path, &cookie).await;
    let rows = xlsx_rows(&bytes);
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].len(), 22, "the pages CSV's columns");
    assert_eq!(rows[0][0].text, "Address");
    assert_eq!(rows[1][0].text, "https://example.com/gone");

    // The CSV is unchanged by any of this.
    let res = app
        .get(
            &format!("/s/{}/export.csv?filter=s4", site.id),
            Some(&cookie),
        )
        .await;
    assert_attachment(
        &res,
        "text/csv; charset=utf-8",
        &format!("example.com-s4-{day}.csv"),
    );
}

#[tokio::test]
async fn over_the_row_cap_an_excel_file_offers_csv_instead() {
    let app = TestApp::new().await;
    let (account, cookie) = app.login("a@x.com").await;
    let site = app.site(&account, "big.example").await;
    let rows = codoseo_web::routes::exports::table::XLSX_MAX_ROWS + 1;
    let crawl_id: uuid::Uuid = sqlx::query_scalar(
        "INSERT INTO crawls (site_id, domain, trigger, priority, status, started_at, finished_at) \
         VALUES ($1, $2, 'manual', 2, 'done', now() - interval '5 minutes', now()) RETURNING id",
    )
    .bind(site.id)
    .bind(&site.domain)
    .fetch_one(app.pool())
    .await
    .unwrap();
    // Every page fails `title_missing` (bit 12).
    sqlx::query(
        "INSERT INTO pages (crawl_id, site_id, url, url_hash, status, content_type, depth, \
           in_sitemap, indexability, word_count, inlinks, issues) \
         SELECT $1, $2, 'https://big.example/p/' || g, g, 200, 'text/html', 2, true, \
           'indexable', 480, 3, 4096 \
         FROM generate_series(1, $3) g",
    )
    .bind(crawl_id)
    .bind(site.id)
    .bind(rows)
    .execute(app.pool())
    .await
    .unwrap();

    for (path, csv) in [
        (
            format!("/s/{}/export.xlsx?q=big", site.id),
            format!("/s/{}/export.csv?q=big", site.id),
        ),
        (
            format!("/s/{}/exports/issue-title_missing.xlsx", site.id),
            format!("/s/{}/exports/issue-title_missing.csv", site.id),
        ),
    ] {
        let res = app.get(&path, Some(&cookie)).await;
        assert_eq!(res.status, StatusCode::OK);
        assert!(res.header("content-type").unwrap().starts_with("text/html"));
        assert!(res.header("content-disposition").is_none(), "not a file");
        assert!(res.body.contains("Too big for a spreadsheet file"));
        assert!(res.body.contains("50,001 rows"), "{}", res.body);
        assert!(res.body.contains(&format!("href=\"{csv}\"")), "{csv}");
    }
    // The page says so up front.
    let res = app
        .get(&format!("/s/{}/exports", site.id), Some(&cookie))
        .await;
    assert!(res.body.contains("Too big for Excel, use CSV"));

    // Exactly at the cap is still a file.
    sqlx::query("DELETE FROM pages WHERE crawl_id = $1 AND url_hash = 1")
        .bind(crawl_id)
        .execute(app.pool())
        .await
        .unwrap();
    let (status, bytes) = get_bytes(
        &app,
        &format!("/s/{}/exports/issue-title_missing.xlsx", site.id),
        &cookie,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(&bytes[..2], b"PK");
}

#[tokio::test]
async fn the_audit_and_explorer_link_to_the_downloads() {
    let (app, cookie, site, _) = setup().await;
    let base = format!("/s/{}", site.id);
    let res = app.get(&format!("{base}/audit"), Some(&cookie)).await;
    assert_eq!(res.status, StatusCode::OK);
    // The old control, as it was, and the new place.
    assert!(res.body.contains(&format!(
        "<a class=\"btn\" href=\"{base}/export.csv\" hx-boost=\"false\" download>"
    )));
    assert!(res.body.contains(&format!("href=\"{base}/exports\"")));
    assert!(
        res.body
            .contains(&format!("href=\"{base}/exports/issue-http_4xx.csv\"")),
        "a failing check's download"
    );

    let res = app
        .get(
            &format!("{base}/explorer?filter=check:http_4xx&q=gone"),
            Some(&cookie),
        )
        .await;
    assert!(res.body.contains(&format!(
        "href=\"{base}/exports/issue-http_4xx.csv?q=gone\""
    )));
    let res = app
        .get(&format!("{base}/explorer?filter=s4"), Some(&cookie))
        .await;
    assert!(
        res.body
            .contains(&format!("href=\"{base}/export.xlsx?filter=s4\""))
    );
}

#[tokio::test]
async fn the_demo_offers_no_downloads() {
    let app = TestApp::with_config(support::cloud_config()).await;
    let res = app.get("/demo", None).await;
    assert_eq!(res.status, StatusCode::OK);
    assert!(!res.body.contains("/exports"));
    assert!(!res.body.contains("export.csv"));
}

#[tokio::test]
async fn a_no_signup_audit_has_no_downloads() {
    // A no-signup audit's site belongs to no account until it is claimed.
    let (app, cookie, site, _) = setup().await;
    sqlx::query("UPDATE sites SET account_id = NULL WHERE id = $1")
        .bind(site.id)
        .execute(app.pool())
        .await
        .unwrap();
    for path in [
        "exports",
        "exports/all-issues.csv",
        "exports/sitemap.xml",
        "export.xlsx",
    ] {
        let res = app
            .get(&format!("/s/{}/{path}", site.id), Some(&cookie))
            .await;
        assert_eq!(res.status, StatusCode::NOT_FOUND, "{path}");
    }
}
