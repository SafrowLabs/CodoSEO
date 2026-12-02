//! `codoseo check-list`: the real binary against a generated site. It checks exactly the listed
//! addresses (paths against `--base`), reports lines it can't take on stderr, prints the verdicts
//! as a table, JSON or CSV, and obeys robots.txt unless `--ignore-robots`.

use std::sync::mpsc;

use assert_cmd::cargo::cargo_bin_cmd;
use codoseo_testkit::{Page, SeenRequest, SiteBuilder};
use url::Url;

/// Starts `site` and returns its home page and a way to read the requests it got so far.
fn serve(site: SiteBuilder) -> (Url, impl Fn() -> Vec<SeenRequest>) {
    let (tx, rx) = mpsc::channel();
    let (ask_tx, ask_rx) = mpsc::channel::<mpsc::Sender<Vec<SeenRequest>>>();
    std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("a runtime");
        let started = rt.block_on(site.start());
        tx.send(started.url("/")).expect("the test is waiting");
        while let Ok(reply) = ask_rx.recv() {
            let _ = reply.send(started.requests());
        }
        loop {
            std::thread::park();
        }
    });
    let url = rx.recv().expect("the site started");
    let requests = move || {
        let (reply_tx, reply_rx) = mpsc::channel();
        ask_tx.send(reply_tx).expect("the site is running");
        reply_rx.recv().expect("an answer")
    };
    (url, requests)
}

fn site() -> SiteBuilder {
    SiteBuilder::new()
        .robots(200, "User-agent: *\nDisallow: /private\n")
        .html("/", "Home", &["/linked"])
        .html("/new", "New", &["/linked"])
        .html("/private/x", "Private", &[])
        .page("/old", Page::redirect(301, "/new"))
        .page("/hop1", Page::redirect(301, "/hop2"))
        .page("/hop2", Page::redirect(302, "/new"))
}

fn list_file(dir: &tempfile::TempDir, name: &str, body: &str) -> std::path::PathBuf {
    let path = dir.path().join(name);
    std::fs::write(&path, body).unwrap();
    path
}

#[test]
fn the_table_says_where_each_listed_address_ends_up() {
    let (url, requests) = serve(site());
    let dir = tempfile::tempdir().unwrap();
    let file = list_file(
        &dir,
        "old.txt",
        "/old\n/hop1\n/gone\nnot a url\n/old\n/private/x\n",
    );
    let out = cargo_bin_cmd!("codoseo")
        .args(["check-list", file.to_str().unwrap(), "--base", url.as_str()])
        .output()
        .unwrap();
    assert!(out.status.success());
    let stdout = String::from_utf8(out.stdout).unwrap();
    let stderr = String::from_utf8(out.stderr).unwrap();
    assert!(
        stderr.contains("line 4: not (Not a web address)"),
        "{stderr}"
    );
    assert!(stderr.contains("line 5: /old (Duplicate)"), "{stderr}");
    for part in [
        "Redirects to a live page",
        "Redirect chain of 2 hops",
        "Broken",
        "Blocked by robots.txt",
        "301 ",
        "302 ",
        "2 of 4 addresses land on a live page; 1 is broken; 1 redirects more than once; \
         1 is blocked by robots.txt",
    ] {
        assert!(stdout.contains(part), "missing {part:?} in\n{stdout}");
    }
    // Only the list and its redirect targets: no link followed, nothing robots.txt disallows.
    let mut paths: Vec<String> = requests().into_iter().map(|r| r.path).collect();
    paths.sort();
    assert_eq!(
        paths,
        [
            "/gone",
            "/hop1",
            "/hop2",
            "/new",
            "/new",
            "/old",
            "/robots.txt"
        ]
    );
}

#[test]
fn json_and_csv_carry_the_same_results() {
    let (url, _) = serve(site());
    let dir = tempfile::tempdir().unwrap();
    let file = list_file(
        &dir,
        "old.csv",
        "\u{feff}Address,Code\r\n/old,301\r\n\"/hop1\",301\r\n",
    );
    let out = cargo_bin_cmd!("codoseo")
        .args([
            "check-list",
            file.to_str().unwrap(),
            "--base",
            url.as_str(),
            "--format",
            "json",
        ])
        .output()
        .unwrap();
    assert!(out.status.success());
    let json: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(json["results"].as_array().unwrap().len(), 2);
    assert_eq!(json["results"][0]["verdict"], "redirects_to_live");
    assert_eq!(json["results"][1]["verdict"], "redirect_chain");
    assert_eq!(json["results"][1]["hops"].as_array().unwrap().len(), 2);
    assert_eq!(json["rejected"][0]["text"], "Address");
    assert_eq!(json["summary"]["total"], 2);

    let out = cargo_bin_cmd!("codoseo")
        .args([
            "check-list",
            file.to_str().unwrap(),
            "--base",
            url.as_str(),
            "--format",
            "csv",
        ])
        .output()
        .unwrap();
    let csv = String::from_utf8(out.stdout).unwrap();
    let mut lines = csv.lines();
    assert!(
        lines
            .next()
            .unwrap()
            .starts_with("Listed address,Verdict,Final status")
    );
    assert!(csv.contains("Redirect chain of 2 hops"), "{csv}");
    assert_eq!(csv.lines().count(), 3);
}

#[test]
fn ignore_robots_fetches_what_robots_txt_disallows() {
    let (url, _) = serve(site());
    let dir = tempfile::tempdir().unwrap();
    let file = list_file(
        &dir,
        "p.txt",
        &format!("{}\n", url.join("/private/x").unwrap()),
    );
    let out = cargo_bin_cmd!("codoseo")
        .args([
            "check-list",
            file.to_str().unwrap(),
            "--ignore-robots",
            "--format",
            "json",
        ])
        .output()
        .unwrap();
    let json: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(json["results"][0]["verdict"], "ok");
}

#[test]
fn a_list_with_nothing_to_check_is_an_error() {
    let dir = tempfile::tempdir().unwrap();
    let file = list_file(&dir, "empty.txt", "/needs-a-base\nnot-a-url\n");
    let out = cargo_bin_cmd!("codoseo")
        .args(["check-list", file.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(!out.status.success());
    let stderr = String::from_utf8(out.stderr).unwrap();
    assert!(
        stderr.contains("A path, but no site address to add it to"),
        "{stderr}"
    );
    assert!(stderr.contains("no address to check"), "{stderr}");
}
