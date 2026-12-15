mod common;

use codoseo_core::Url;
use codoseo_core::page::{Indexability, PageRecord};
use codoseo_core::pagespeed::{
    Metric, PERFORMANCE_DROP, Rating, SpeedAlert, Strategy, TestPoint, VitalsSource, main_pages,
    parse, speed_alerts,
};
use codoseo_core::plan::{Plan, PlanLimits};
use codoseo_core::url::url_hash;
use common::sample_record;

const MOBILE: &str = include_str!("../../testkit/fixtures/psi/mobile.json");
const NO_FIELD: &str = include_str!("../../testkit/fixtures/psi/no_field.json");
const RUNTIME_ERROR: &str = include_str!("../../testkit/fixtures/psi/runtime_error.json");

fn json(s: &str) -> serde_json::Value {
    serde_json::from_str(s).unwrap()
}

#[test]
fn plans_test_the_documented_pages_and_devices() {
    let free = PlanLimits::for_plan(Plan::Free);
    assert_eq!((free.psi_pages, free.psi_desktop), (1, false));
    let lite = PlanLimits::for_plan(Plan::Lite);
    assert_eq!((lite.psi_pages, lite.psi_desktop), (5, false));
    let pro = PlanLimits::for_plan(Plan::Pro);
    assert_eq!((pro.psi_pages, pro.psi_desktop), (10, true));
    let own = PlanLimits::for_plan(Plan::SelfHosted);
    assert_eq!((own.psi_pages, own.psi_desktop), (10, true));
    // The no-signup audit never spends the quota.
    let quick = PlanLimits::quick_audit();
    assert_eq!((quick.psi_pages, quick.psi_desktop), (0, false));
}

#[test]
fn a_full_answer_reads_scores_lab_field_and_fixes() {
    let r = parse(&json(MOBILE)).unwrap();
    assert_eq!(r.scores.performance, Some(72));
    assert_eq!(r.scores.accessibility, Some(88));
    assert_eq!(r.scores.best_practices, Some(96));
    assert_eq!(r.scores.seo, Some(92));
    assert_eq!(r.lab.lcp_ms, Some(3412.8));
    assert_eq!(r.lab.tbt_ms, Some(268.5));
    assert_eq!(r.lab.cls, Some(0.0213));
    assert_eq!(r.lab.fcp_ms, Some(1834.2));
    assert_eq!(r.lab.si_ms, Some(4210.4));

    let url = r.field_url.as_ref().unwrap();
    assert_eq!(url.lcp.unwrap().p75, 2100.0);
    assert_eq!(url.lcp.unwrap().rating, Rating::Good);
    assert_eq!(url.inp.unwrap().rating, Rating::NeedsImprovement);
    // CrUX gives CLS times 100.
    assert_eq!(url.cls.unwrap().p75, 0.05);
    assert_eq!(url.overall, Some(Rating::NeedsImprovement));
    assert_eq!(url.assessment(), Some(false));
    let origin = r.field_origin.as_ref().unwrap();
    assert_eq!(origin.lcp.unwrap().rating, Rating::NeedsImprovement);

    // Largest time saving first; passed audits and audits with no saving are left out.
    let ids: Vec<&str> = r.opportunities.iter().map(|o| o.id.as_str()).collect();
    assert_eq!(
        ids,
        [
            "render-blocking-resources",
            "unused-javascript",
            "modern-image-formats",
            "document-write"
        ]
    );
    assert_eq!(r.opportunities[1].savings_bytes, Some(186_221));
    assert_eq!(r.opportunities[3].title, "Avoid document.write()");

    // The URL's field data decides the vitals; lab LCP (3.4 s) would fail.
    let lcp = r.verdict(Metric::Lcp).unwrap();
    assert!(lcp.pass);
    assert_eq!(lcp.source, VitalsSource::Field);
    assert!(!r.verdict(Metric::Inp).unwrap().pass);
}

#[test]
fn no_field_data_judges_on_the_lab_and_has_no_inp() {
    let r = parse(&json(NO_FIELD)).unwrap();
    assert!(r.field_url.is_none());
    assert!(r.field_origin.is_none());
    assert_eq!(r.scores.performance, Some(38));
    let lcp = r.verdict(Metric::Lcp).unwrap();
    assert!(!lcp.pass);
    assert_eq!(lcp.source, VitalsSource::Lab);
    assert!(!r.verdict(Metric::Cls).unwrap().pass);
    assert!(r.verdict(Metric::Inp).is_none());
}

#[test]
fn an_origin_fallback_is_not_the_urls_own_data() {
    let mut v = json(MOBILE);
    v["loadingExperience"]["origin_fallback"] = true.into();
    let r = parse(&v).unwrap();
    assert!(r.field_url.is_none());
    assert!(r.field_origin.is_some());
}

#[test]
fn a_failed_lighthouse_run_is_a_plain_error() {
    let e = parse(&json(RUNTIME_ERROR)).unwrap_err();
    assert!(e.starts_with("Lighthouse could not test the page:"), "{e}");
    assert!(parse(&json("{}")).is_err());
}

fn page(path: &str, inlinks: u32) -> PageRecord {
    let url = Url::parse(&format!("https://e.com{path}")).unwrap();
    PageRecord {
        url_hash: url_hash(&url),
        url,
        inlinks,
        ..sample_record()
    }
}

#[test]
fn main_pages_start_at_home_and_take_turns_between_sections() {
    let origin = Url::parse("https://e.com/").unwrap();
    let mut noindex = page("/blog/hidden", 500);
    noindex.indexability = Indexability::Noindex;
    let mut error = page("/docs/broken", 400);
    error.status = 404;
    let mut pdf = page("/docs/file.pdf", 300);
    pdf.content_type = Some("application/pdf".into());
    let pages = vec![
        page("/blog/a", 90),
        page("/blog/b", 80),
        page("/blog/c", 70),
        page("/docs/x", 60),
        page("/docs/y", 10),
        page("/pricing", 85),
        page("/about", 20),
        page("/", 5),
        noindex,
        error,
        pdf,
        Url::parse("https://other.com/blog/z")
            .map(|url| PageRecord {
                url_hash: url_hash(&url),
                url,
                inlinks: 999,
                ..sample_record()
            })
            .unwrap(),
    ];
    let got = |max| -> Vec<String> {
        main_pages(&pages, &origin, max)
            .into_iter()
            .map(|u| u.path().to_owned())
            .collect()
    };
    assert_eq!(got(1), ["/"]);
    // Sections by their most linked page: blog (90), root (85), docs (60).
    assert_eq!(got(5), ["/", "/blog/a", "/pricing", "/docs/x", "/blog/b"]);
    assert_eq!(
        got(10),
        [
            "/", "/blog/a", "/pricing", "/docs/x", "/blog/b", "/about", "/docs/y", "/blog/c"
        ]
    );
    assert!(got(0).is_empty());
    // The same input, the same pages.
    assert_eq!(got(10), got(10));
}

#[test]
fn a_redirecting_home_page_is_tested_where_it_lands() {
    let origin = Url::parse("https://e.com/").unwrap();
    let mut home = page("/", 50);
    home.status = 301;
    home.indexability = Indexability::Redirected;
    home.redirect_target = Some(Url::parse("https://e.com/en/").unwrap());
    let pages = vec![home, page("/en/", 3), page("/en/shop/x", 40)];
    let got: Vec<String> = main_pages(&pages, &origin, 2)
        .into_iter()
        .map(|u| u.path().to_owned())
        .collect();
    assert_eq!(got, ["/en/", "/en/shop/x"]);
}

fn point(at: i64, performance: u8, lcp_ms: f64) -> TestPoint {
    let mut v = json(NO_FIELD);
    v["lighthouseResult"]["categories"]["performance"]["score"] =
        (f64::from(performance) / 100.0).into();
    v["lighthouseResult"]["audits"]["largest-contentful-paint"]["numericValue"] = lcp_ms.into();
    TestPoint::of(at, &parse(&v).unwrap())
}

#[test]
fn one_bad_lab_run_never_alerts() {
    // pass, fail: lab noise until the next run agrees.
    let tests = [point(1, 90, 2000.0), point(2, 60, 5000.0)];
    assert!(speed_alerts(&tests).is_empty());
    // pass, fail, pass: no alert either.
    let tests = [
        point(1, 90, 2000.0),
        point(2, 60, 5000.0),
        point(3, 90, 2000.0),
    ];
    assert!(speed_alerts(&tests).is_empty());
}

#[test]
fn two_runs_that_agree_alert_once() {
    let tests = [
        point(1, 90, 2000.0),
        point(2, 75, 5000.0),
        point(3, 78, 4800.0),
    ];
    let alerts = speed_alerts(&tests);
    assert_eq!(alerts.len(), 2, "{alerts:?}");
    assert!(matches!(
        alerts[0],
        SpeedAlert::VitalFailed { metric: Metric::Lcp, before, after, source: VitalsSource::Lab }
            if before == 2000.0 && after == 4800.0
    ));
    assert_eq!(
        alerts[1],
        SpeedAlert::PerformanceDropped {
            before: 90,
            after: 78
        }
    );
    // The next run compares with a run that already failed: nothing new.
    let mut more = tests.to_vec();
    more.push(point(4, 77, 4900.0));
    assert!(speed_alerts(&more).is_empty());
}

#[test]
fn a_reused_result_is_not_a_second_opinion() {
    // The same test (same fetched_at) twice is one run.
    let tests = [
        point(1, 90, 2000.0),
        point(2, 70, 5000.0),
        point(2, 70, 5000.0),
    ];
    assert!(speed_alerts(&tests).is_empty());
}

#[test]
fn a_small_drop_is_not_an_alert() {
    let tests = [
        point(1, 90, 2000.0),
        point(2, 90 - PERFORMANCE_DROP + 1, 2000.0),
        point(3, 90 - PERFORMANCE_DROP + 1, 2000.0),
    ];
    assert!(speed_alerts(&tests).is_empty());
}

#[test]
fn strategies_have_stable_slugs() {
    for s in [Strategy::Mobile, Strategy::Desktop] {
        assert_eq!(Strategy::from_slug(s.slug()), Some(s));
        assert_eq!(
            serde_json::to_value(s).unwrap(),
            serde_json::Value::String(s.slug().to_owned())
        );
    }
}
