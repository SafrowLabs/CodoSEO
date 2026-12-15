//! Page speed from Google PageSpeed Insights (the v5 `runPagespeed` API): what one test of one
//! URL found ([`PsiResult`], read from the API's JSON by [`parse`]), Google's Core Web Vitals
//! thresholds, which pages of a crawl are tested ([`main_pages`]), the crawl's summary score
//! ([`summary_score`]) and when a run is worth an alert ([`speed_alerts`]).
//!
//! PageSpeed Insights runs Lighthouse on Google's side (the lab test) and adds what the Chrome
//! UX Report knows about real visits over the last 28 days (the field data), for the URL when it
//! has enough visits and for the whole origin. Nothing here does I/O.
//!
//! The speed score never counts toward the SEO health score: it is kept and shown apart, like
//! the accessibility score.

use std::cmp::Reverse;
use std::collections::{BTreeMap, HashSet};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use url::Url;

use crate::page::{Indexability, PageRecord};
use crate::url::url_hash;

/// The device PageSpeed Insights emulates.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Strategy {
    Mobile,
    Desktop,
}

impl Strategy {
    /// The API's and the database's name: `mobile`, `desktop`.
    pub fn slug(self) -> &'static str {
        match self {
            Strategy::Mobile => "mobile",
            Strategy::Desktop => "desktop",
        }
    }

    pub fn from_slug(s: &str) -> Option<Strategy> {
        match s {
            "mobile" => Some(Strategy::Mobile),
            "desktop" => Some(Strategy::Desktop),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Strategy::Mobile => "Mobile",
            Strategy::Desktop => "Desktop",
        }
    }
}

/// Google's three bands for a metric.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Rating {
    Good,
    NeedsImprovement,
    Poor,
}

impl Rating {
    /// The Chrome UX Report's category (`FAST`, `AVERAGE`, `SLOW`).
    pub fn from_crux(s: &str) -> Option<Rating> {
        match s {
            "FAST" => Some(Rating::Good),
            "AVERAGE" => Some(Rating::NeedsImprovement),
            "SLOW" => Some(Rating::Poor),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Rating::Good => "Good",
            Rating::NeedsImprovement => "Needs improvement",
            Rating::Poor => "Poor",
        }
    }

    /// A metric passes the Core Web Vitals assessment only when it is good.
    pub fn passes(self) -> bool {
        self == Rating::Good
    }
}

/// The three Core Web Vitals, and the lab metrics shown beside them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Metric {
    /// Largest Contentful Paint, milliseconds.
    Lcp,
    /// Interaction to Next Paint, milliseconds (field data only: a lab test has no visitor).
    Inp,
    /// Cumulative Layout Shift, unitless.
    Cls,
}

impl Metric {
    pub const ALL: [Metric; 3] = [Metric::Lcp, Metric::Inp, Metric::Cls];

    pub fn slug(self) -> &'static str {
        match self {
            Metric::Lcp => "lcp",
            Metric::Inp => "inp",
            Metric::Cls => "cls",
        }
    }

    pub fn short(self) -> &'static str {
        match self {
            Metric::Lcp => "LCP",
            Metric::Inp => "INP",
            Metric::Cls => "CLS",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Metric::Lcp => "Largest Contentful Paint",
            Metric::Inp => "Interaction to Next Paint",
            Metric::Cls => "Cumulative Layout Shift",
        }
    }

    /// Google's thresholds at the 75th percentile: good up to the first, poor above the second.
    /// LCP 2.5 s and 4 s, INP 200 ms and 500 ms, CLS 0.1 and 0.25.
    pub fn thresholds(self) -> (f64, f64) {
        match self {
            Metric::Lcp => (2500.0, 4000.0),
            Metric::Inp => (200.0, 500.0),
            Metric::Cls => (0.1, 0.25),
        }
    }

    /// The band `value` falls in.
    pub fn rate(self, value: f64) -> Rating {
        let (good, poor) = self.thresholds();
        if value <= good {
            Rating::Good
        } else if value <= poor {
            Rating::NeedsImprovement
        } else {
            Rating::Poor
        }
    }

    /// `2.3 s`, `180 ms`, `0.05`.
    pub fn format(self, value: f64) -> String {
        match self {
            Metric::Lcp => seconds(value),
            Metric::Inp => format!("{} ms", value.round() as i64),
            Metric::Cls => format!("{value:.2}"),
        }
    }
}

/// Milliseconds as seconds with one decimal (`2.3 s`); under a second as milliseconds.
pub fn seconds(ms: f64) -> String {
    if ms < 1000.0 {
        format!("{} ms", ms.round() as i64)
    } else {
        format!("{:.1} s", ms / 1000.0)
    }
}

/// One Core Web Vital from the Chrome UX Report: its 75th percentile and Google's band for it.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct FieldMetric {
    /// Milliseconds for LCP and INP, unitless for CLS.
    pub p75: f64,
    pub rating: Rating,
}

/// What real Chrome users saw over the last 28 days, for a URL or a whole origin.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct FieldData {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lcp: Option<FieldMetric>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inp: Option<FieldMetric>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cls: Option<FieldMetric>,
    /// The report's own overall band (`overall_category`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub overall: Option<Rating>,
}

impl FieldData {
    pub fn get(&self, metric: Metric) -> Option<FieldMetric> {
        match metric {
            Metric::Lcp => self.lcp,
            Metric::Inp => self.inp,
            Metric::Cls => self.cls,
        }
    }

    /// Google's Core Web Vitals assessment: passed when every vital with data is good; `None`
    /// with no LCP and no CLS (INP alone is not enough to judge).
    pub fn assessment(&self) -> Option<bool> {
        if self.lcp.is_none() && self.cls.is_none() {
            return None;
        }
        Some(
            Metric::ALL
                .iter()
                .filter_map(|m| self.get(*m))
                .all(|f| f.rating.passes()),
        )
    }

    fn is_empty(&self) -> bool {
        self.lcp.is_none() && self.inp.is_none() && self.cls.is_none()
    }
}

/// What the lab test measured, once, on Google's emulated device and network.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct LabData {
    pub lcp_ms: Option<f64>,
    pub cls: Option<f64>,
    pub tbt_ms: Option<f64>,
    pub fcp_ms: Option<f64>,
    pub si_ms: Option<f64>,
}

impl LabData {
    /// The lab value of a vital; INP has none (Total Blocking Time is its lab stand-in, but not
    /// the same metric, so it is never judged as INP).
    pub fn get(&self, metric: Metric) -> Option<f64> {
        match metric {
            Metric::Lcp => self.lcp_ms,
            Metric::Inp => None,
            Metric::Cls => self.cls,
        }
    }
}

/// Lighthouse's four category scores, 0 to 100.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Scores {
    pub performance: Option<u8>,
    pub accessibility: Option<u8>,
    pub best_practices: Option<u8>,
    pub seo: Option<u8>,
}

/// One of Lighthouse's suggestions with what it estimates fixing it saves.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Opportunity {
    /// Lighthouse's audit id (`render-blocking-resources`).
    pub id: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub savings_ms: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub savings_bytes: Option<u64>,
}

/// Opportunities kept per test.
pub const MAX_OPPORTUNITIES: usize = 6;
/// Longest audit title kept.
const MAX_TITLE: usize = 160;

/// What one PageSpeed Insights test of one URL found.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct PsiResult {
    pub scores: Scores,
    pub lab: LabData,
    /// The URL's own field data; `None` when the Chrome UX Report has too few visits to it
    /// (including when Google fell back to the origin's data for it).
    pub field_url: Option<FieldData>,
    /// The origin's field data; `None` when the origin has too few visits too.
    pub field_origin: Option<FieldData>,
    /// The suggestions with the largest estimated savings, largest first.
    pub opportunities: Vec<Opportunity>,
}

/// Reads one `runPagespeed` answer. An answer without a Lighthouse result, or whose Lighthouse
/// run failed (`runtimeError`), is an error with a plain reason.
pub fn parse(v: &Value) -> Result<PsiResult, String> {
    let lh = v
        .get("lighthouseResult")
        .filter(|l| l.is_object())
        .ok_or("PageSpeed Insights returned no Lighthouse result")?;
    if let Some(err) = lh.get("runtimeError")
        && let Some(code) = err.get("code").and_then(Value::as_str)
        && code != "NO_ERROR"
    {
        let msg = err
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or(code)
            .trim();
        return Err(format!(
            "Lighthouse could not test the page: {}",
            clip(msg, 160)
        ));
    }
    let category = |id: &str| -> Option<u8> {
        lh.pointer(&format!("/categories/{id}/score"))
            .and_then(Value::as_f64)
            .map(|s| (s.clamp(0.0, 1.0) * 100.0).round() as u8)
    };
    let scores = Scores {
        performance: category("performance"),
        accessibility: category("accessibility"),
        best_practices: category("best-practices"),
        seo: category("seo"),
    };
    if scores == Scores::default() {
        return Err("Lighthouse returned no scores for the page".to_owned());
    }
    let numeric = |id: &str| -> Option<f64> {
        lh.pointer(&format!("/audits/{id}/numericValue"))
            .and_then(Value::as_f64)
            .filter(|n| n.is_finite() && *n >= 0.0)
    };
    let lab = LabData {
        lcp_ms: numeric("largest-contentful-paint"),
        cls: numeric("cumulative-layout-shift"),
        tbt_ms: numeric("total-blocking-time"),
        fcp_ms: numeric("first-contentful-paint"),
        si_ms: numeric("speed-index"),
    };
    // With too few visits to the URL Google fills `loadingExperience` with the origin's data
    // and says so: that is not the URL's own.
    let url_level = v.get("loadingExperience").filter(|l| {
        !l.get("origin_fallback")
            .and_then(Value::as_bool)
            .unwrap_or(false)
    });
    Ok(PsiResult {
        scores,
        lab,
        field_url: url_level.and_then(field),
        field_origin: v.get("originLoadingExperience").and_then(field),
        opportunities: opportunities(lh),
    })
}

/// One `loadingExperience` block; `None` with no Core Web Vital in it.
fn field(v: &Value) -> Option<FieldData> {
    let metrics = v.get("metrics")?;
    let metric = |key: &str, scale: f64| -> Option<FieldMetric> {
        let m = metrics.get(key)?;
        let p75 = m.get("percentile").and_then(Value::as_f64)? / scale;
        let rating = m
            .get("category")
            .and_then(Value::as_str)
            .and_then(Rating::from_crux)?;
        Some(FieldMetric { p75, rating })
    };
    let data = FieldData {
        lcp: metric("LARGEST_CONTENTFUL_PAINT_MS", 1.0),
        inp: metric("INTERACTION_TO_NEXT_PAINT", 1.0),
        // The report gives CLS times 100.
        cls: metric("CUMULATIVE_LAYOUT_SHIFT_SCORE", 100.0),
        overall: v
            .get("overall_category")
            .and_then(Value::as_str)
            .and_then(Rating::from_crux),
    };
    (!data.is_empty()).then_some(data)
}

/// The failing audits that estimate a saving: Lighthouse's opportunities (`details.type` of
/// `opportunity`) and any audit with `metricSavings`, largest time saving first, then bytes.
fn opportunities(lh: &Value) -> Vec<Opportunity> {
    let Some(audits) = lh.get("audits").and_then(Value::as_object) else {
        return Vec::new();
    };
    let mut out: Vec<Opportunity> = audits
        .iter()
        .filter_map(|(id, a)| {
            // Passed (0.9 and up), informative or not applicable: nothing to fix.
            let score = a.get("score").and_then(Value::as_f64)?;
            if score >= 0.9 {
                return None;
            }
            let details = a.get("details");
            let ms = details
                .and_then(|d| d.get("overallSavingsMs"))
                .and_then(Value::as_f64)
                .or_else(|| {
                    a.get("metricSavings")
                        .and_then(Value::as_object)
                        .map(|m| m.values().filter_map(Value::as_f64).fold(0.0, f64::max))
                })
                .filter(|n| n.is_finite() && *n >= 1.0)
                .map(|n| n.round() as u32);
            let bytes = details
                .and_then(|d| d.get("overallSavingsBytes"))
                .and_then(Value::as_f64)
                .filter(|n| n.is_finite() && *n >= 1.0)
                .map(|n| n.round() as u64);
            if ms.is_none() && bytes.is_none() {
                return None;
            }
            let title = a.get("title").and_then(Value::as_str)?.trim();
            if title.is_empty() {
                return None;
            }
            Some(Opportunity {
                id: clip(id, 80),
                title: clip(&strip_markdown(title), MAX_TITLE),
                savings_ms: ms,
                savings_bytes: bytes,
            })
        })
        .collect();
    out.sort_by(|a, b| {
        (
            Reverse(a.savings_ms.unwrap_or(0)),
            Reverse(a.savings_bytes.unwrap_or(0)),
            &a.id,
        )
            .cmp(&(
                Reverse(b.savings_ms.unwrap_or(0)),
                Reverse(b.savings_bytes.unwrap_or(0)),
                &b.id,
            ))
    });
    out.truncate(MAX_OPPORTUNITIES);
    out
}

/// Lighthouse titles use backticks for code (`` Avoid `document.write()` ``): kept as plain text.
fn strip_markdown(s: &str) -> String {
    s.replace('`', "")
}

fn clip(s: &str, max: usize) -> String {
    match s.char_indices().nth(max) {
        Some((i, _)) => s[..i].to_owned(),
        None => s.to_owned(),
    }
}

/// Where a test's Core Web Vitals verdict comes from: the URL's own field data when the Chrome UX
/// Report has it, else the lab test (LCP and CLS only).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VitalsSource {
    Field,
    Lab,
}

/// A vital's verdict on one test: passes or not, and the value it was judged on.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Verdict {
    pub pass: bool,
    pub value: f64,
    pub source: VitalsSource,
}

impl PsiResult {
    /// The verdict on `metric`: the URL's field data when it has the metric, else the lab
    /// value (none for INP). The origin's field data is shown but never judged per page.
    pub fn verdict(&self, metric: Metric) -> Option<Verdict> {
        if let Some(f) = self.field_url.as_ref().and_then(|f| f.get(metric)) {
            return Some(Verdict {
                pass: f.rating.passes(),
                value: f.p75,
                source: VitalsSource::Field,
            });
        }
        self.lab.get(metric).map(|value| Verdict {
            pass: metric.rate(value).passes(),
            value,
            source: VitalsSource::Lab,
        })
    }
}

/// The pages a crawl's page speed run tests, at most `max`, in this order:
///
/// 1. the home page (the crawl's origin, or the page it redirects to on the same origin);
/// 2. the other pages, taking turns between top-level path sections (`/blog/...`, `/docs/...`,
///    the root's own pages): each section's most linked page first, sections ordered by their
///    most linked page, then each section's second, and so on. Sections usually share a
///    template, so this covers more of the site's templates than the most linked pages alone.
///
/// Only pages that answered 200 with HTML, are indexable and are on the crawl's origin are
/// taken. Ties break on the URL, so the same crawl always gives the same pages.
pub fn main_pages(pages: &[PageRecord], origin: &Url, max: usize) -> Vec<Url> {
    if max == 0 {
        return Vec::new();
    }
    let testable = |p: &&PageRecord| {
        p.status == 200
            && p.is_html_ok()
            && p.indexability == Indexability::Indexable
            && same_origin(&p.url, origin)
    };
    let mut candidates: Vec<&PageRecord> = pages.iter().filter(testable).collect();
    candidates.sort_by(|a, b| {
        (Reverse(a.inlinks), a.url.as_str()).cmp(&(Reverse(b.inlinks), b.url.as_str()))
    });

    let mut out: Vec<Url> = Vec::new();
    let mut seen: HashSet<u64> = HashSet::new();
    // The home page, or where it redirects to on the same origin.
    let home_hash = url_hash(origin);
    let home = pages.iter().find(|p| url_hash(&p.url) == home_hash);
    let home = match home {
        Some(p) if testable(&p) => Some(p),
        Some(p) => p
            .redirect_target
            .as_ref()
            .and_then(|t| candidates.iter().find(|c| c.url == *t).copied()),
        None => None,
    };
    if let Some(home) = home {
        seen.insert(url_hash(&home.url));
        out.push(home.url.clone());
    }

    // Sections in the order of their most linked page (candidates are sorted already).
    let mut sections: BTreeMap<usize, Vec<&PageRecord>> = BTreeMap::new();
    let mut order: Vec<String> = Vec::new();
    for p in candidates {
        if seen.contains(&url_hash(&p.url)) {
            continue;
        }
        let key = section(&p.url);
        let i = match order.iter().position(|k| *k == key) {
            Some(i) => i,
            None => {
                order.push(key);
                order.len() - 1
            }
        };
        sections.entry(i).or_default().push(p);
    }
    let mut round = 0;
    while out.len() < max {
        let mut took = false;
        for list in sections.values() {
            if let Some(p) = list.get(round) {
                took = true;
                if out.len() < max {
                    out.push(p.url.clone());
                }
            }
        }
        if !took {
            break;
        }
        round += 1;
    }
    out.truncate(max);
    out
}

/// The top-level path section of a URL: its first path segment when more follows it
/// (`/blog/post` is `blog`), else the root's own pages (`/about` and `/` are ``).
fn section(url: &Url) -> String {
    let mut segs = url.path().trim_start_matches('/').split('/');
    match (segs.next(), segs.next()) {
        (Some(first), Some(_)) if !first.is_empty() => first.to_ascii_lowercase(),
        _ => String::new(),
    }
}

fn same_origin(url: &Url, origin: &Url) -> bool {
    url.scheme() == origin.scheme()
        && url.host_str() == origin.host_str()
        && url.port_or_known_default() == origin.port_or_known_default()
}

/// A crawl's speed score: the mean Performance score of its pages tested on mobile (desktop
/// when none was), rounded. Mobile first because every plan tests on mobile, so the trend
/// compares like with like. `None` when no test gave a Performance score.
pub fn summary_score(tests: &[(Strategy, Option<u8>)]) -> Option<u8> {
    let mean = |strategy: Strategy| -> Option<u8> {
        let scores: Vec<u32> = tests
            .iter()
            .filter(|(s, _)| *s == strategy)
            .filter_map(|(_, p)| p.map(u32::from))
            .collect();
        (!scores.is_empty()).then(|| {
            let n = scores.len() as u32;
            ((scores.iter().sum::<u32>() * 2 + n) / (2 * n)) as u8
        })
    };
    mean(Strategy::Mobile).or_else(|| mean(Strategy::Desktop))
}

/// A Performance drop worth an alert, in points, when two tests in a row agree on it.
pub const PERFORMANCE_DROP: u8 = 10;

/// One test of one URL and strategy, as the alert rule reads it.
#[derive(Debug, Clone, PartialEq)]
pub struct TestPoint {
    /// When Google ran the test (Unix seconds): a reused result has its source's time, so it
    /// is the same test and never a second opinion.
    pub fetched_at: i64,
    pub performance: Option<u8>,
    /// LCP, INP, CLS, as [`PsiResult::verdict`] gives them.
    pub vitals: [Option<Verdict>; 3],
}

impl TestPoint {
    pub fn of(fetched_at: i64, r: &PsiResult) -> TestPoint {
        TestPoint {
            fetched_at,
            performance: r.scores.performance,
            vitals: Metric::ALL.map(|m| r.verdict(m)),
        }
    }
}

/// What a page's tests say is worth telling the owner.
#[derive(Debug, Clone, PartialEq)]
pub enum SpeedAlert {
    /// A Core Web Vital that passed now fails, on the last two tests.
    VitalFailed {
        metric: Metric,
        /// The value on the test that passed.
        before: f64,
        /// The value on the newest test.
        after: f64,
        source: VitalsSource,
    },
    /// Performance is down at least [`PERFORMANCE_DROP`] points on the last two tests.
    PerformanceDropped { before: u8, after: u8 },
}

/// The alerts for one URL and strategy from its tests, oldest first. Lab tests vary from run
/// to run, so one bad test is never enough: the newest two distinct tests must both fail a
/// vital the test before them passed (on the same source), or both score at least
/// [`PERFORMANCE_DROP`] below it. Each drop is told once: the next test compares with a test
/// that already failed. A reused result (the same `fetched_at`) counts once.
pub fn speed_alerts(tests: &[TestPoint]) -> Vec<SpeedAlert> {
    let mut distinct: Vec<&TestPoint> = Vec::new();
    for t in tests {
        if distinct.last().is_none_or(|l| l.fetched_at != t.fetched_at) {
            distinct.push(t);
        }
    }
    let [.., base, prev, last] = distinct.as_slice() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (i, metric) in Metric::ALL.iter().enumerate() {
        let (Some(b), Some(p), Some(l)) = (base.vitals[i], prev.vitals[i], last.vitals[i]) else {
            continue;
        };
        if b.pass && !p.pass && !l.pass && b.source == p.source && p.source == l.source {
            out.push(SpeedAlert::VitalFailed {
                metric: *metric,
                before: b.value,
                after: l.value,
                source: l.source,
            });
        }
    }
    if let (Some(b), Some(p), Some(l)) = (base.performance, prev.performance, last.performance)
        && p.saturating_add(PERFORMANCE_DROP) <= b
        && l.saturating_add(PERFORMANCE_DROP) <= b
    {
        out.push(SpeedAlert::PerformanceDropped {
            before: b,
            after: l,
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thresholds_are_googles() {
        assert_eq!(Metric::Lcp.rate(2500.0), Rating::Good);
        assert_eq!(Metric::Lcp.rate(2501.0), Rating::NeedsImprovement);
        assert_eq!(Metric::Lcp.rate(4001.0), Rating::Poor);
        assert_eq!(Metric::Inp.rate(200.0), Rating::Good);
        assert_eq!(Metric::Inp.rate(500.0), Rating::NeedsImprovement);
        assert_eq!(Metric::Inp.rate(501.0), Rating::Poor);
        assert_eq!(Metric::Cls.rate(0.1), Rating::Good);
        assert_eq!(Metric::Cls.rate(0.11), Rating::NeedsImprovement);
        assert_eq!(Metric::Cls.rate(0.26), Rating::Poor);
        assert_eq!(Metric::Lcp.format(2345.0), "2.3 s");
        assert_eq!(Metric::Lcp.format(800.0), "800 ms");
        assert_eq!(Metric::Cls.format(0.051), "0.05");
    }

    #[test]
    fn the_summary_is_the_mobile_mean() {
        let tests = [
            (Strategy::Mobile, Some(90)),
            (Strategy::Mobile, Some(71)),
            (Strategy::Desktop, Some(99)),
            (Strategy::Mobile, None),
        ];
        assert_eq!(summary_score(&tests), Some(81));
        assert_eq!(summary_score(&[(Strategy::Desktop, Some(70))]), Some(70));
        assert_eq!(summary_score(&[(Strategy::Mobile, None)]), None);
    }

    #[test]
    fn sections_are_first_segments_with_more_after() {
        let u = |s: &str| Url::parse(s).unwrap();
        assert_eq!(section(&u("https://a.com/")), "");
        assert_eq!(section(&u("https://a.com/about")), "");
        assert_eq!(section(&u("https://a.com/blog/")), "blog");
        assert_eq!(section(&u("https://a.com/Blog/x")), "blog");
    }
}
