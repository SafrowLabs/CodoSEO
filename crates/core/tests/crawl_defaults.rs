use std::time::Duration;

use codoseo_core::crawl::{CrawlLimits, Politeness, USER_AGENT};

#[test]
fn crawl_limits_default_to_the_global_constraints() {
    let l = CrawlLimits::default();
    assert_eq!(l.max_pages, 500);
    assert_eq!(l.max_duration, Duration::from_secs(600));
    assert_eq!(l.max_page_bytes, 5 * 1024 * 1024);
    assert_eq!(l.request_timeout, Duration::from_secs(30));
    assert_eq!(l.max_redirects, 10);
    assert_eq!(l.max_sitemap_urls, 50_000);
    assert_eq!(l.llms_link_checks, 20);
}

#[test]
fn old_crawl_limits_json_gets_the_llms_link_default() {
    let mut v = serde_json::to_value(CrawlLimits::default()).unwrap();
    v.as_object_mut().unwrap().remove("llms_link_checks");
    let l: CrawlLimits = serde_json::from_value(v).unwrap();
    assert_eq!(l.llms_link_checks, 20);
}

#[test]
fn politeness_defaults_to_the_global_constraints() {
    let p = Politeness::default();
    assert_eq!(p.requests_per_sec, 5.0);
    assert_eq!(p.per_site_connections, 2);
    assert_eq!(p.max_crawl_delay, Duration::from_secs(10));
    assert_eq!(p.max_in_flight, 64);
    assert_eq!(p.max_consecutive_failures, 20);
    assert_eq!(p.max_blocked_responses, 10);
}

#[test]
fn old_politeness_json_gets_the_blocked_default() {
    let mut v = serde_json::to_value(Politeness::default()).unwrap();
    v.as_object_mut().unwrap().remove("max_blocked_responses");
    let p: Politeness = serde_json::from_value(v).unwrap();
    assert_eq!(p.max_blocked_responses, 10);
}

#[test]
fn an_unproven_site_is_fetched_slower_and_given_up_on_sooner() {
    let p = Politeness::unproven();
    let default = Politeness::default();
    assert_eq!(p.requests_per_sec, 2.0);
    assert_eq!(p.per_site_connections, 1);
    assert_eq!(p.max_consecutive_failures, 5);
    assert_eq!(p.max_blocked_responses, 4);
    assert!(p.requests_per_sec < default.requests_per_sec);
    assert_eq!(p.max_crawl_delay, default.max_crawl_delay);
}

#[test]
fn user_agent_names_the_bot_page() {
    assert_eq!(
        USER_AGENT,
        "Mozilla/5.0 (compatible; CodoSEObot/1.0; +https://codoseo.com/bot)"
    );
}
