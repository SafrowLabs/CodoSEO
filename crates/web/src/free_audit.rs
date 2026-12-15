//! The no-signup audit as it runs and once it is done (`/audit/{id}`): GEO first, the Overall
//! score large with SEO and GEO under it, every page as it is checked; once done, the site graph's
//! bubble map and AI reach flow under the scores (`routes::quick::Graphs`), then the signed-in
//! audit's "Fix these, in order" list for the pages checked: each fix with the pages it is on,
//! the change and a coding-agent prompt, and the signed-in audit's Accessibility section (an
//! Accessibility score card beside Pages checked). Signing in carries the audit past the free
//! page cap. An audit from before the accessibility checks says they are not available for it.
//!
//! The running view is the live audit's (`live_audit`): the same steps, rows and issue ranking,
//! without the in-app chrome.

use std::collections::HashMap;

use codoseo_checks::{Thresholds, def};
use codoseo_core::check::{CheckId, Severity};
use codoseo_core::output::{LivePhase, LiveProgress, LiveRow, StopReason};
use codoseo_core::plan::PlanLimits;
use codoseo_geo::Intent;
use codoseo_geo::findings::{Finding, findings};
use codoseo_geo::score::{GeoCheck, GeoScore, Status};
use codoseo_store::crawls::{Crawl, CrawlStatus, StoredSummary};
use codoseo_store::geo::Incident;
use time::OffsetDateTime;

use crate::fmt;
use crate::live_audit::{
    IssueView, PhaseView, RowView, clock, expected_pages, issues, phases, row_view, severity_dot,
};
use crate::routes::audit_a11y::{self, A11yExamples, A11yInput, A11ySection};
use crate::routes::audit_fix::{AiFixInput, FixInput, FixList, fix_list, geo_check_label};
use crate::score_bars::ScoreBar;

/// Pages listed while the audit runs: the newest.
pub const ROWS_SHOWN: i64 = 30;

/// The free audit's running or finished view.
pub struct FreeView {
    pub running: bool,
    /// What the audit is doing now, for the pill by the title.
    pub signal: String,
    pub count: String,
    pub bar: u32,
    pub elapsed: String,
    /// `87 pages in 1:48`, once done.
    pub done_line: String,
    pub lede: String,
    pub steps: Vec<PhaseView>,
    /// Overall, GEO and SEO as one bar chart.
    pub bars: Vec<ScoreBar>,
    /// The AI essentials, one line each: (dot, text).
    pub geo_facts: Vec<(&'static str, String)>,
    pub cards: Vec<Card>,
    pub score_note: &'static str,
    pub rows: Vec<RowView>,
    /// `24 of ~100 pages`.
    pub counter: String,
    pub issues: Vec<IssueView>,
    /// What to fix, once the audit is done.
    pub fixes: Option<FixList>,
    /// The audit is done, so the Accessibility section shows: [`FreeView::a11y`], or a line
    /// saying the checks are not available for an audit from before them.
    pub a11y_shown: bool,
    pub a11y: Option<A11ySection>,
    pub stop_chip: Option<String>,
    /// The counted link to RankOrg, once the audit is done.
    pub rankorg: String,
}

pub struct Card {
    pub tag: Option<(&'static str, &'static str)>,
    pub label: &'static str,
    pub value: String,
    pub unit: &'static str,
    pub tags: Vec<(&'static str, String)>,
}

/// The sign-in card's words, which depend on how far the audit got.
pub struct Limit {
    pub title: String,
    /// The site has more pages than the free audit reads: signing in carries on.
    pub more_pages: bool,
    /// `all 9 fixes`, or `every fix` before they are known.
    pub fixes: String,
    /// Pages crawled of the free cap, 0-100.
    pub bar: u32,
    pub line: String,
}

pub struct FreeInput<'a> {
    pub crawl: &'a Crawl,
    /// The audit's start URL, which the AI fixes are written for.
    pub origin: &'a str,
    /// The newest rows, newest first, while it runs.
    pub rows: &'a [LiveRow],
    /// Example URLs per failing check (SEO and accessibility), once it is done.
    pub examples: &'a HashMap<CheckId, Vec<String>>,
    /// Example elements per failing accessibility check, once it is done.
    pub elements: &'a A11yExamples,
    pub now: OffsetDateTime,
}

fn cap() -> u32 {
    PlanLimits::quick_audit().max_pages.unwrap_or(100)
}

/// What the sign-in card says for `crawl`.
pub fn limit(crawl: &Crawl) -> Limit {
    let live = crawl.live_progress();
    let sitemap = live
        .as_ref()
        .and_then(|l| l.files.sitemap_urls)
        .unwrap_or(0);
    let done = live.as_ref().map_or(0, |l| l.progress.pages_done);
    let cap = cap();
    let finished = crawl.status == CrawlStatus::Done;
    let summary = crawl.summary();
    let more_pages = sitemap > cap
        || summary
            .as_ref()
            .is_some_and(|s| matches!(s.stop_reason, StopReason::PageLimit));
    let title = match (finished, sitemap > cap) {
        (true, true) => format!(
            "We audited the first {cap} pages. Your sitemap lists {}.",
            fmt::thousands(sitemap)
        ),
        (true, false) if more_pages => {
            format!("We audited the first {cap} pages. Your site has more.")
        }
        (true, false) => "Keep this audit and watch the site".to_owned(),
        (false, true) => format!(
            "This free audit stops at {cap} pages. Your sitemap lists {}.",
            fmt::thousands(sitemap)
        ),
        (false, false) => format!("This free audit stops at {cap} pages."),
    };
    let fixes = Some(fix_count(crawl))
        .filter(|&n| n > 0 && finished)
        .map_or("every fix".to_owned(), |n| {
            format!("all {n} fix{}", if n == 1 { "" } else { "es" })
        });
    Limit {
        title,
        more_pages,
        fixes,
        bar: (u64::from(done.min(cap)) * 100 / u64::from(cap.max(1))) as u32,
        line: format!(
            "{} of {cap} free pages used · signed in: up to 500",
            fmt::thousands(done.min(cap))
        ),
    }
}

impl FreeView {
    pub fn build(i: FreeInput<'_>) -> FreeView {
        let c = i.crawl;
        let live = c.live_progress();
        let running = c.status != CrawlStatus::Done;
        let summary = c.summary();
        let phase = match (&live, c.status) {
            (_, CrawlStatus::Done) => None,
            (None, _) => Some(LivePhase::Robots),
            (Some(l), _) => Some(l.phase),
        };
        let files = live.as_ref().map(|l| l.files).unwrap_or_default();
        let done = live.as_ref().map_or(0, |l| l.progress.pages_done);
        let pages = summary.as_ref().map_or(done, |s| s.report_summary.pages);
        let queued = live.as_ref().map_or(0, |l| l.progress.queued);
        let total = expected_pages(done, queued, files.sitemap_urls, cap());
        let elapsed_ms = match (c.started_at, c.finished_at) {
            (Some(s), Some(f)) => (f - s).whole_milliseconds().max(0) as u64,
            (Some(s), None) => (i.now - s).whole_milliseconds().max(0) as u64,
            _ => 0,
        };
        let tally = live.as_ref().map(|l| l.tally.clone()).unwrap_or_default();
        let geo = summary.as_ref().and_then(|s| s.geo.clone());

        let (seo, geo_score, overall) = if running {
            (
                live.as_ref().and_then(|l| l.seo_estimate).map(i16::from),
                None,
                None,
            )
        } else {
            (c.health_score, c.geo_score, c.overall_score)
        };
        let a11y = if running {
            None
        } else {
            summary.as_ref().and_then(|s| {
                audit_a11y::section(A11yInput {
                    base: "",
                    demo: true,
                    current: s,
                    previous: None,
                    examples: i.examples,
                    elements: i.elements,
                    thresholds: Thresholds::DEFAULT,
                })
            })
        };
        let mut cards = vec![pages_card(running, live.as_ref(), done, total)];
        if !running {
            cards.push(a11y_card(a11y.as_ref()));
        }
        let bars = score_bars(
            running,
            geo.as_ref(),
            [overall, geo_score, seo],
            summary.as_ref(),
        );

        FreeView {
            running,
            signal: signal(phase),
            count: format!(
                "{} / {}",
                fmt::thousands(done),
                fmt::thousands(total.max(done))
            ),
            bar: if total == 0 {
                0
            } else {
                (u64::from(done) * 100 / u64::from(total)).min(100) as u32
            },
            elapsed: clock(elapsed_ms),
            done_line: format!("{} in {}", fmt::pages(pages), clock(elapsed_ms)),
            lede: if running {
                "Each page is checked as it arrives: can search engines index it, can AI products reach it, and is the content in shape.".to_owned()
            } else {
                "How this site does in AI answers and in search, from the pages we checked."
                    .to_owned()
            },
            steps: phases(phase, files, done, total),
            geo_facts: geo_facts(geo.as_ref(), running),
            bars,
            cards,
            score_note: if running {
                "Scores so far are estimates. GEO and Overall come when the audit is done."
            } else {
                "Overall is 60% SEO and 40% GEO. Points show what a fix gives back to SEO or GEO."
            },
            rows: i
                .rows
                .iter()
                .map(|r| row_view(r, &tally.checks, done))
                .collect(),
            counter: format!(
                "{} of ~{} pages",
                fmt::thousands(done),
                fmt::thousands(total)
            ),
            issues: if running {
                issues(&tally.checks, done)
            } else {
                Vec::new()
            },
            rankorg: format!("/go/rankorg?src=audit&audit={}", c.id),
            a11y_shown: !running,
            a11y,
            fixes: (!running)
                .then(|| fixes(c, i.origin, i.examples, i.now))
                .flatten(),
            stop_chip: summary.as_ref().and_then(|s| match s.stop_reason {
                StopReason::PageLimit => {
                    Some(format!("Stopped at the free limit of {} pages", cap()))
                }
                StopReason::TimeLimit => Some("Stopped at the 2 minute limit".to_owned()),
                StopReason::SizeLimit => {
                    Some("Stopped early: far more data per page than a normal site".to_owned())
                }
                _ => None,
            }),
        }
    }
}

fn signal(phase: Option<LivePhase>) -> String {
    match phase {
        Some(LivePhase::Robots) => "Reading robots.txt",
        Some(LivePhase::Sitemap) => "Reading the sitemap",
        Some(LivePhase::LlmsTxt) => "Reading llms.txt",
        Some(LivePhase::Pages) => "Checking pages",
        Some(LivePhase::Bots | LivePhase::Scoring) => "Working out the scores",
        None => "",
    }
    .to_owned()
}

/// The AI essentials as plain lines: can AI search bots reach the pages, may they be quoted,
/// is the text there without JavaScript.
fn geo_facts(geo: Option<&GeoScore>, running: bool) -> Vec<(&'static str, String)> {
    let Some(geo) = geo else {
        return vec![(
            "is-na",
            if running {
                "AI checks come in when the pages are done".to_owned()
            } else {
                "No AI checks for this audit".to_owned()
            },
        )];
    };
    [
        GeoCheck::BotsBlocked,
        GeoCheck::AnswersRestricted,
        GeoCheck::ContentMissing,
    ]
    .into_iter()
    .filter_map(|check| {
        let line = geo.checks.iter().find(|c| c.check == check)?;
        match line.status {
            Status::Pass => Some(("is-ok", geo_check_label(check).to_owned())),
            // The dot says it fails; the line says what it should be.
            Status::Fail => Some((
                severity_dot(line.severity.unwrap_or(Severity::Warning)),
                geo_check_label(check).to_owned(),
            )),
            Status::Skipped => None,
        }
    })
    .collect()
}

/// Overall, GEO and SEO, each with a short line on what it rests on.
fn score_bars(
    running: bool,
    geo: Option<&GeoScore>,
    [overall, geo_score, seo]: [Option<i16>; 3],
    summary: Option<&StoredSummary>,
) -> Vec<ScoreBar> {
    let geo_detail = match geo {
        Some(g) => {
            let failing = g.checks.iter().filter(|c| c.status == Status::Fail).count();
            let fix = if failing > 0 {
                format!("{failing} to fix")
            } else {
                "nothing to fix".to_owned()
            };
            format!(
                "{} of {} checks pass · {fix}",
                g.checks_passed, g.checks_applicable
            )
        }
        None if running => "at the end".to_owned(),
        None => String::new(),
    };
    let seo_detail = match summary {
        Some(s) => {
            let count = |sev: Severity| {
                s.counts
                    .iter()
                    .filter_map(|(slug, _)| CheckId::from_slug(slug))
                    .filter(|&id| def(id).severity == sev)
                    .count()
            };
            let (crit, warn) = (count(Severity::Critical), count(Severity::Warning));
            let mut parts = Vec::new();
            if crit > 0 {
                parts.push(format!("{crit} critical"));
            }
            if warn > 0 {
                parts.push(format!(
                    "{warn} warning{}",
                    if warn == 1 { "" } else { "s" }
                ));
            }
            if parts.is_empty() {
                "no critical issues".to_owned()
            } else {
                parts.join(" · ")
            }
        }
        None => "estimate".to_owned(),
    };
    vec![
        ScoreBar {
            detail: if running {
                "at the end".to_owned()
            } else {
                "60% SEO + 40% GEO".to_owned()
            },
            ..ScoreBar::new("overall", overall)
        },
        ScoreBar {
            detail: geo_detail,
            ..ScoreBar::new("geo", geo_score)
        },
        ScoreBar {
            detail: seo_detail,
            live: running,
            ..ScoreBar::new("seo", seo)
        },
    ]
}

fn pages_card(running: bool, live: Option<&LiveProgress>, done: u32, total: u32) -> Card {
    let errors = live.map_or(0, |l| l.errors);
    let mut page_tags = vec![if errors > 0 {
        (
            "ck-crit",
            format!("{errors} error{}", if errors == 1 { "" } else { "s" }),
        )
    } else {
        ("ck-ok", "no errors".to_owned())
    }];
    if let Some(blocked) = live.map(|l| l.tally.ai_blocked).filter(|&n| n > 0) {
        page_tags.push(("ck-warn", format!("{blocked} AI can't reach")));
    }
    Card {
        tag: None,
        label: "Pages checked",
        value: fmt::thousands(done),
        unit: "",
        tags: if running {
            let mut t = vec![("ck-run", format!("of ~{}", fmt::thousands(total)))];
            t.extend(page_tags);
            t
        } else {
            page_tags
        },
    }
}

/// The finished audit's Accessibility score, beside Pages checked; an audit from before the
/// checks has none, and says so.
fn a11y_card(a: Option<&A11ySection>) -> Card {
    let (value, unit, tags) = match a {
        Some(a) => {
            let failing = a.total - a.passed;
            let tag = if failing == 0 {
                ("ck-ok", format!("{} of {} checks pass", a.passed, a.total))
            } else {
                (
                    "ck-warn",
                    format!(
                        "{failing} check{} to fix",
                        if failing == 1 { "" } else { "s" }
                    ),
                )
            };
            (a.score.to_string(), "/100", vec![tag])
        }
        None => (
            "–".to_owned(),
            "",
            vec![("ck-note", "Not available for this audit".to_owned())],
        ),
    };
    Card {
        tag: None,
        label: "Accessibility",
        value,
        unit,
        tags,
    }
}

/// The finished audit's fix list, as the signed-in audit draws it: the failing SEO checks with
/// `examples` of their pages, and the AI findings of the access report the audit kept, under the
/// default intent (there is no owner to have another). `None` before the audit has a summary.
pub fn fixes(
    crawl: &Crawl,
    origin: &str,
    examples: &HashMap<CheckId, Vec<String>>,
    now: OffsetDateTime,
) -> Option<FixList> {
    let summary = crawl.summary()?;
    let report = crawl.access_report();
    let intent = Intent::default();
    let at = crawl.finished_at.unwrap_or(now);
    let open: Vec<Incident> = report
        .iter()
        .flat_map(|r| findings(r, &intent))
        .enumerate()
        .map(|(n, f)| incident(n, f, crawl, at))
        .collect();
    let count = |n: Option<i16>| n.and_then(|n| u32::try_from(n).ok()).unwrap_or(0);
    Some(fix_list(FixInput {
        base: "",
        demo: true,
        crawl_id: crawl.id,
        current: Some(&summary),
        previous: None,
        seo_passed: count(crawl.checks_passed),
        seo_total: count(crawl.checks_total),
        examples,
        ai: report.as_ref().map(|report| AiFixInput {
            origin,
            report,
            intent: &intent,
            open: &open,
            now,
        }),
        thresholds: Thresholds::DEFAULT,
    }))
}

/// A finding as the open incident a full crawl would keep for it, first seen by this audit.
fn incident(n: usize, f: Finding, crawl: &Crawl, at: OffsetDateTime) -> Incident {
    Incident {
        id: n as i64 + 1,
        kind: f.kind,
        subject: f.subject,
        severity: f.severity,
        title: f.title,
        summary: f.summary,
        evidence: serde_json::to_value(&f.evidence).expect("evidence always serializes"),
        opened_crawl_id: Some(crawl.id),
        opened_at: at,
        last_seen_at: at,
        resolved_at: None,
        resolution: None,
        quiet: true,
        before: None,
        accepted_at: None,
        accepted_by: None,
        snoozed_until: None,
        recovered_at: None,
        verified_at: None,
        resolved_by: None,
    }
}

/// How many fixes the finished audit lists.
fn fix_count(crawl: &Crawl) -> usize {
    fixes(crawl, "", &HashMap::new(), OffsetDateTime::now_utc()).map_or(0, |f| f.total)
}

#[cfg(test)]
mod tests {
    use super::*;
    use codoseo_core::check::IssueBits;
    use codoseo_core::output::{LiveFiles, Progress};
    use codoseo_core::page::Indexability;
    use codoseo_store::crawl_queue::CrawlTrigger;
    use uuid::Uuid;

    fn crawl(status: CrawlStatus, live: &LiveProgress) -> Crawl {
        let now = OffsetDateTime::now_utc();
        Crawl {
            id: Uuid::nil(),
            site_id: Uuid::nil(),
            number: 1,
            status,
            trigger: CrawlTrigger::Quick,
            queued_at: now - time::Duration::seconds(60),
            started_at: Some(now - time::Duration::seconds(48)),
            finished_at: None,
            health_score: None,
            checks_passed: None,
            checks_total: None,
            geo_score: None,
            geo_checks_passed: None,
            geo_checks_applicable: None,
            overall_score: None,
            a11y_score: None,
            speed_score: None,
            progress: Some(serde_json::to_value(live).unwrap()),
            summary: None,
            failure_reason: None,
        }
    }

    fn live(done: u32, sitemap: u32) -> LiveProgress {
        let mut l = LiveProgress::new(
            Progress {
                pages_done: done,
                queued: 40,
                failures: 0,
                depth: 1,
                elapsed_ms: 48_000,
            },
            &[],
        );
        l.files = LiveFiles {
            robots: Some(200),
            sitemap_urls: Some(sitemap),
            llms_txt: None,
        };
        l.seo_estimate = Some(88);
        l
    }

    #[test]
    fn a_running_audit_shows_its_progress_and_estimates_only_seo() {
        let c = crawl(CrawlStatus::Running, &live(24, 452));
        let row = LiveRow {
            n: 24,
            url: "https://shop.example.com/a".to_owned(),
            status: 200,
            error: None,
            response_ms: 90,
            indexability: Indexability::Indexable,
            issues: IssueBits::default(),
            ai_blocked: 0,
            ai_of: 10,
            probes: Vec::new(),
        };
        let v = FreeView::build(FreeInput {
            crawl: &c,
            origin: "https://shop.example.com/",
            rows: &[row],
            examples: &HashMap::new(),
            elements: &HashMap::new(),
            now: OffsetDateTime::now_utc(),
        });
        assert!(v.running);
        assert_eq!(v.count, "24 / 100", "never past the free cap");
        let bars: Vec<_> = v.bars.iter().map(|b| (b.key, b.shown())).collect();
        assert_eq!(
            bars,
            [
                ("overall", "–".into()),
                ("geo", "–".into()),
                ("seo", "88".into())
            ],
            "GEO before SEO"
        );
        assert_eq!(v.cards[0].label, "Pages checked");
        assert_eq!(v.rows.len(), 1);
        let l = limit(&c);
        assert_eq!(
            l.title,
            "This free audit stops at 100 pages. Your sitemap lists 452."
        );
        assert_eq!(l.fixes, "every fix");
        assert_eq!(l.bar, 24);
    }

    #[test]
    fn no_copy_uses_an_em_dash() {
        let c = crawl(CrawlStatus::Running, &live(5, 20));
        let v = FreeView::build(FreeInput {
            crawl: &c,
            origin: "https://shop.example.com/",
            rows: &[],
            examples: &HashMap::new(),
            elements: &HashMap::new(),
            now: OffsetDateTime::now_utc(),
        });
        for text in [
            &v.lede,
            &v.score_note.to_owned(),
            &limit(&c).title,
            &limit(&c).line,
        ] {
            assert!(!text.contains('—'), "{text}");
        }
    }
}
