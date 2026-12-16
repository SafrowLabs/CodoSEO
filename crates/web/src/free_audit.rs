//! The no-signup audit as it runs and once it is done (`/audit/{id}`): at the top, how much of the
//! site the free audit covers (a meter of pages checked against the sitemap) beside the sign-in
//! form; then the steps, the scores as meters (Overall large, then SEO, GEO and Accessibility),
//! every page as it is checked; once done, the site graph's bubble map and AI reach flow under
//! the scores (`routes::quick::Graphs`), then the signed-in audit's "Fix these, in order" list for
//! the pages checked: each fix with the pages it is on, the change and a coding-agent prompt, and
//! the signed-in audit's Accessibility section. Signing in carries the audit past the free page
//! cap. An audit from before the accessibility checks says they are not available for it.
//!
//! The running view is the live audit's (`live_audit`): the same steps, rows and issue ranking,
//! without the in-app chrome.

use std::collections::HashMap;

use codoseo_checks::{CHECKS, Thresholds, def};
use codoseo_core::check::{CheckId, Severity};
use codoseo_core::output::{LivePhase, LiveProgress, LiveRow, StopReason};
use codoseo_core::plan::{Plan, PlanLimits};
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
use crate::routes::audit_fix::{AiFixInput, FixInput, FixList, FixRow, fix_list, geo_check_label};
use crate::score_meter::{Line, Meter, dash};

/// Pages listed while the audit runs: the newest.
pub const ROWS_SHOWN: i64 = 30;

/// The free audit's running or finished view.
pub struct FreeView {
    pub running: bool,
    /// The mascot's mood by the pages card: crawling while the audit runs.
    pub mood: &'static str,
    /// What the audit is doing now, for the pill by the title.
    pub signal: String,
    pub count: String,
    pub bar: u32,
    pub elapsed: String,
    /// `87 pages in 1:48`, once done.
    pub done_line: String,
    pub lede: String,
    pub steps: Vec<PhaseView>,
    /// The Overall score's meter, drawn large.
    pub overall: Meter,
    /// SEO, GEO and Accessibility, in that order.
    pub meters: Vec<Meter>,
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

/// The coverage card at the top: how much of the site the free audit checks, which depends on
/// how far the audit got.
pub struct Limit {
    pub title: String,
    /// The site has more pages than the free audit reads: signing in carries on.
    pub more_pages: bool,
    /// The audit is done, so what it shows is the whole result.
    pub finished: bool,
    /// Pages checked, never past the free cap.
    pub done: u32,
    /// The free audit's page cap.
    pub cap: u32,
    /// The pages a signed-in free account audits.
    pub signed_in: u32,
    /// The pages the site has, when known: the sitemap's count, or every page found once the
    /// audit read them all.
    pub total: Option<u32>,
    /// `total` is the sitemap's count.
    pub from_sitemap: bool,
    /// The meter's arc: `done` as a percentage of `total`, or of the free cap when the total
    /// is unknown.
    pub pct: u32,
    /// The arc's `stroke-dasharray`.
    pub dash: String,
    /// What the meter's middle says: `22%` of a known total, else the pages checked.
    pub center: String,
    pub center_label: &'static str,
    /// `100 / 452 pages from sitemap`, under the meter.
    pub under: String,
    /// Known pages not checked yet.
    pub rest: u32,
    /// The bar's parts as percentages of its scale (the signed-in cap, or the sitemap when that
    /// is longer): pages checked, the site's pages, and where the free audit stops.
    pub bar_done: String,
    pub bar_site: String,
    pub bar_cap: String,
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

impl Limit {
    /// `1,250`, for the template.
    pub fn n(&self, which: &str) -> String {
        fmt::thousands(match which {
            "done" => self.done,
            "rest" => self.rest,
            "total" => self.total.unwrap_or(0),
            _ => self.signed_in,
        })
    }
}

/// The pages a signed-in free account audits.
fn signed_in_cap() -> u32 {
    PlanLimits::for_plan(Plan::Free).max_pages.unwrap_or(500)
}

/// `part` as a percentage of `whole`, one decimal, for a CSS width.
fn share(part: u32, whole: u32) -> String {
    format!(
        "{:.1}%",
        (f64::from(part) * 100.0 / f64::from(whole.max(1))).min(100.0)
    )
}

/// What the coverage card says for `crawl`.
pub fn limit(crawl: &Crawl) -> Limit {
    let live = crawl.live_progress();
    let sitemap = live
        .as_ref()
        .and_then(|l| l.files.sitemap_urls)
        .unwrap_or(0);
    let cap = cap();
    let signed_in = signed_in_cap();
    let finished = crawl.status == CrawlStatus::Done;
    let summary = crawl.summary();
    let done = summary
        .as_ref()
        .map(|s| s.report_summary.pages)
        .or_else(|| live.as_ref().map(|l| l.progress.pages_done))
        .unwrap_or(0)
        .min(cap);
    let page_limit = summary
        .as_ref()
        .is_some_and(|s| matches!(s.stop_reason, StopReason::PageLimit));
    let more_pages = sitemap > cap || page_limit;
    // The sitemap's count when it lists more than we checked; else every page, once the audit
    // read them all without reaching a limit.
    let (total, from_sitemap) = if sitemap > 0 && sitemap >= done {
        (Some(sitemap), true)
    } else if finished && !more_pages {
        (Some(done), false)
    } else {
        (None, false)
    };
    let pct = match total {
        Some(t) if t > 0 => {
            let p = (u64::from(done) * 100 / u64::from(t)) as u32;
            // A few pages of a large sitemap still show on the arc.
            if done > 0 { p.max(1) } else { 0 }
        }
        Some(_) => 0,
        None => (u64::from(done) * 100 / u64::from(cap.max(1))) as u32,
    };
    let (center, center_label) = match total {
        Some(_) => (format!("{pct}%"), "checked"),
        None => (fmt::thousands(done), "pages checked"),
    };
    let under = match total {
        Some(t) if from_sitemap => format!(
            "{} / {} pages from sitemap",
            fmt::thousands(done),
            fmt::thousands(t)
        ),
        Some(t) => format!(
            "{} / {} pages found",
            fmt::thousands(done),
            fmt::thousands(t)
        ),
        None => format!("{} of the free {cap} pages", fmt::thousands(done)),
    };
    let title = match (finished, sitemap > cap) {
        (true, true) => format!(
            "CodoSEObot checked {} of the {} pages in your sitemap.",
            fmt::thousands(done),
            fmt::thousands(sitemap)
        ),
        (true, false) if more_pages => {
            format!("CodoSEObot checked the first {cap} pages. Your site has more.")
        }
        (true, false) => format!(
            "CodoSEObot checked all {} pages it found.",
            fmt::thousands(done)
        ),
        (false, true) => format!(
            "This free audit stops at {cap} pages. Your sitemap lists {}.",
            fmt::thousands(sitemap)
        ),
        (false, false) => format!("This free audit stops at {cap} pages."),
    };
    let site = total.unwrap_or(done);
    let scale = signed_in.max(site);
    Limit {
        title,
        more_pages,
        finished,
        done,
        cap,
        signed_in,
        total,
        from_sitemap,
        pct,
        dash: dash(pct),
        center,
        center_label,
        under,
        rest: site.saturating_sub(done),
        bar_done: share(done, scale),
        bar_site: share(site, scale),
        bar_cap: share(cap, scale),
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
        let cards = vec![pages_card(running, live.as_ref(), done, total)];
        let fix_list = (!running)
            .then(|| fixes(c, i.origin, i.examples, i.now))
            .flatten();
        let facts = geo_facts(geo.as_ref(), running);
        let (overall, meters) = meters(
            running,
            geo.as_ref(),
            [overall, geo_score, seo],
            summary.as_ref(),
            a11y.as_ref(),
            fix_list.as_ref(),
            &facts,
        );
        let mut steps = phases(phase, files, done, total);
        // What each page is checked for, beside Pages: the steps are the live audit's.
        if let Some(at) = steps.iter().position(|s| s.title == "Pages") {
            let pages = &steps[at];
            let class = pages.class;
            steps.insert(
                at + 1,
                PhaseView {
                    class,
                    icon: if class == "is-done" {
                        "✓".to_owned()
                    } else {
                        (at + 2).to_string()
                    },
                    title: "Checks",
                    detail: format!("{} checks", CHECKS.len()),
                },
            );
            if class != "is-done" {
                // The steps after it move up one.
                for s in steps.iter_mut().skip(at + 2) {
                    if s.class != "is-done" {
                        s.icon = (s.icon.parse::<usize>().unwrap_or(0) + 1).to_string();
                    }
                }
            }
        }

        FreeView {
            running,
            mood: if running { "crawling" } else { "rest" },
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
            steps,
            geo_facts: facts,
            overall,
            meters,
            cards,
            score_note: if running {
                "The SEO meter moves as pages are checked. GEO, Overall and Accessibility come when the pages are done."
            } else {
                "Points show what a fix gives back to SEO or GEO."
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
            fixes: fix_list,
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

/// Overall, then SEO, GEO and Accessibility, each with a short line on what it rests on or when
/// it comes.
fn meters(
    running: bool,
    geo: Option<&GeoScore>,
    [overall, geo_score, seo]: [Option<i16>; 3],
    summary: Option<&StoredSummary>,
    a11y: Option<&A11ySection>,
    fix_list: Option<&FixList>,
    facts: &[(&'static str, String)],
) -> (Meter, Vec<Meter>) {
    // The fixes that give back the most points: overall, and those of one kind.
    let top = |kind: Option<&str>| -> Vec<Line> {
        let mut rows: Vec<&FixRow> = fix_list
            .map(|f| f.groups.iter().flat_map(|g| g.rows.iter()).collect())
            .unwrap_or_default();
        rows.retain(|r| kind.is_none_or(|k| r.kind == k));
        rows.sort_by(|a, b| b.rank.total_cmp(&a.rank));
        rows.into_iter()
            .take(3)
            .map(|r| Line {
                dot: severity_dot(r.severity),
                text: r.title.clone(),
                pts: match kind {
                    // Overall points, as the ranking counts them.
                    None => format!("+{:.1}", r.rank),
                    // The kind's own points: `+6.1 SEO` without the word.
                    Some(_) => r
                        .gain
                        .as_deref()
                        .and_then(|g| g.split_whitespace().next())
                        .unwrap_or_default()
                        .to_owned(),
                },
                href: format!("#{}", r.id),
            })
            .collect()
    };
    let total = fix_list.map_or(0, |f| f.total);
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
        None if running => "Comes in after the pages.".to_owned(),
        None => "No AI checks for this audit.".to_owned(),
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
        None if seo.is_some() => "Live estimate, settles as pages come in.".to_owned(),
        None => "Starts with the first page.".to_owned(),
    };
    let a11y_detail = match a11y {
        Some(a) => {
            let failing = a.total - a.passed;
            if failing == 0 {
                format!("{} of {} checks pass", a.passed, a.total)
            } else {
                format!("{} of {} checks pass · {failing} to fix", a.passed, a.total)
            }
        }
        None if running => "Comes in after the pages.".to_owned(),
        None => "Not available for this audit".to_owned(),
    };
    let seo_top = top(Some("seo"));
    // The failing checks worth the most points; with none failing, the checks that pass.
    let a11y_top: Vec<Line> = a11y
        .map(|a| {
            if a.rows.is_empty() {
                a.passing
                    .iter()
                    .take(3)
                    .map(|p| Line {
                        dot: "is-ok",
                        text: (*p).to_owned(),
                        pts: String::new(),
                        href: "#a11y".to_owned(),
                    })
                    .collect()
            } else {
                a.rows
                    .iter()
                    .take(3)
                    .map(|r| Line {
                        dot: "is-warning",
                        text: r.title.clone(),
                        pts: r.gain.trim_end_matches(" pts").to_owned(),
                        href: format!("#{}", r.id),
                    })
                    .collect()
            }
        })
        .unwrap_or_default();
    let a11y_failing = a11y.map_or(0, |a| a.rows.len());
    let geo_lines: Vec<Line> = if geo.is_some() {
        facts
            .iter()
            .map(|(dot, text)| Line {
                dot,
                text: text.clone(),
                pts: String::new(),
                href: "#fix".to_owned(),
            })
            .collect()
    } else {
        Vec::new()
    };
    let more = |n: usize, words: &str, href: &str| -> Option<(String, String)> {
        (n > 0).then(|| (words.to_owned(), href.to_owned()))
    };
    (
        Meter {
            note: if overall.is_some() {
                if total > 0 {
                    "SEO and GEO together. These fixes give back the most points.".to_owned()
                } else {
                    "SEO and GEO together. Nothing to fix on the pages we checked.".to_owned()
                }
            } else {
                "Comes in once SEO and GEO are both in.".to_owned()
            },
            lines: top(None),
            more: more(
                total,
                &format!("See all {total} issue{}", if total == 1 { "" } else { "s" }),
                "#fix",
            ),
            ..Meter::new("overall", overall)
        },
        vec![
            Meter {
                note: seo_detail,
                live: running && seo.is_some(),
                more: more(seo_top.len(), "See SEO fixes", "#fix"),
                lines: seo_top,
                ..Meter::new("seo", seo)
            },
            Meter {
                note: geo_detail,
                more: more(fix_list.map_or(0, |f| f.ai), "See GEO fixes", "#fix"),
                lines: geo_lines,
                ..Meter::new("geo", geo_score)
            },
            Meter {
                note: a11y_detail,
                more: if a11y_failing > 0 {
                    more(a11y_failing, "See accessibility fixes", "#a11y")
                } else {
                    more(a11y_top.len(), "See accessibility checks", "#a11y")
                },
                lines: a11y_top,
                ..Meter::new("a11y", a11y.map(|a| i16::from(a.score)))
            },
        ],
    )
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

/// `all 9 fixes`, or `every fix` when there are none to count yet.
pub fn fix_words(crawl: &Crawl) -> String {
    let n = fixes(crawl, "", &HashMap::new(), OffsetDateTime::now_utc()).map_or(0, |f| f.total);
    if n == 0 {
        "every fix".to_owned()
    } else {
        format!("all {n} fix{}", if n == 1 { "" } else { "es" })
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
        let meters: Vec<_> = std::iter::once(&v.overall)
            .chain(&v.meters)
            .map(|m| (m.key, m.shown()))
            .collect();
        assert_eq!(
            meters,
            [
                ("overall", "–".into()),
                ("seo", "88".into()),
                ("geo", "–".into()),
                ("a11y", "–".into())
            ],
            "only SEO moves while the pages come in"
        );
        assert!(v.meters[0].live);
        assert_eq!(v.cards.len(), 1);
        assert_eq!(v.cards[0].label, "Pages checked");
        assert_eq!(v.rows.len(), 1);
        let titles: Vec<_> = v.steps.iter().map(|s| (s.title, s.icon.as_str())).collect();
        assert_eq!(
            titles,
            [
                ("robots.txt", "✓"),
                ("Sitemap", "✓"),
                ("llms.txt", "✓"),
                ("Pages", "4"),
                ("Checks", "5"),
                ("Final score", "6")
            ]
        );
        let l = limit(&c);
        assert_eq!(
            l.title,
            "This free audit stops at 100 pages. Your sitemap lists 452."
        );
        assert_eq!((l.done, l.total, l.pct), (24, Some(452), 5));
        assert_eq!(l.center, "5%");
        assert_eq!(l.under, "24 / 452 pages from sitemap");
        assert_eq!(l.rest, 428);
        assert_eq!(l.bar_cap, "20.0%", "100 of the signed-in 500");
        assert_eq!(l.bar_site, "90.4%");
        assert!(l.more_pages);
    }

    #[test]
    fn without_a_sitemap_the_meter_counts_against_the_free_cap() {
        let c = crawl(CrawlStatus::Running, &live(30, 0));
        let l = limit(&c);
        assert_eq!(l.total, None);
        assert_eq!((l.center.as_str(), l.center_label), ("30", "pages checked"));
        assert_eq!(l.under, "30 of the free 100 pages");
        assert_eq!(l.dash, "30 100");
        assert!(!l.more_pages);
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
            &limit(&c).under,
        ] {
            assert!(!text.contains('—'), "{text}");
        }
    }
}
