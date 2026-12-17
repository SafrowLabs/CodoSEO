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
use codoseo_core::output::{LivePhase, LiveProgress, LiveRow, PastCap, StopReason};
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
    /// URLs under the coverage meter, once the audit is done: the pages it did not reach, or
    /// for a site checked in full, the pages with the top fixes.
    pub peek: Option<Peek>,
}

/// A few URLs under the coverage meter, with what they are.
pub struct Peek {
    pub title: &'static str,
    /// `from your sitemap`, beside the title.
    pub note: String,
    pub rows: Vec<PeekRow>,
    /// `+349 more in your sitemap`, under the list; empty when the note says it.
    pub more: String,
}

pub struct PeekRow {
    /// The path shown; `url` is the whole address, for its title.
    pub path: String,
    pub url: String,
    /// Not checked yet: a lock instead of a dot.
    pub locked: bool,
    /// `is-crit` or `is-warn`: the dot's and the tag's colour.
    pub tone: &'static str,
    /// What is wrong with the page: the fix's title.
    pub tag: Option<String>,
}

/// `https://shop.example.com/a?b` as `/a?b`.
fn path_of(url: &str) -> String {
    url::Url::parse(url).map_or_else(
        |_| url.to_owned(),
        |u| match u.query() {
            Some(q) => format!("{}?{q}", u.path()),
            None => u.path().to_owned(),
        },
    )
}

/// What the coverage card lists under its meter, for the case `l` tells.
fn peek(l: &Limit, fixes: Option<&FixList>) -> Option<Peek> {
    let locked = |urls: &[String]| -> Vec<PeekRow> {
        urls.iter()
            .map(|u| PeekRow {
                path: path_of(u),
                url: u.clone(),
                locked: true,
                tone: "is-warn",
                tag: None,
            })
            .collect()
    };
    let unchecked = l.total.unwrap_or(l.done).saturating_sub(l.done);
    let more = |shown: usize, words: &str| {
        let left = unchecked.saturating_sub(shown as u32);
        if left == 0 {
            String::new()
        } else {
            let left = fmt::thousands(left);
            if l.case == Coverage::Linked {
                // Links past the cap were never followed: there are at least this many.
                format!("At least {left} more {words}")
            } else {
                format!("+{left} more {words}")
            }
        }
    };
    match l.case {
        Coverage::Running => None,
        Coverage::Sitemap => {
            let rows = locked(&l.past.in_sitemap);
            (!rows.is_empty()).then(|| Peek {
                title: "Not checked yet",
                note: "from your sitemap".to_owned(),
                more: more(rows.len(), "in your sitemap"),
                rows,
            })
        }
        Coverage::Linked => {
            let urls = if l.past.linked.is_empty() {
                &l.past.in_sitemap
            } else {
                &l.past.linked
            };
            let rows = locked(urls);
            (!rows.is_empty()).then(|| Peek {
                title: "Not checked yet",
                note: "found by links".to_owned(),
                more: more(rows.len(), "found by links"),
                rows,
            })
        }
        Coverage::Whole => {
            let fixes = fixes?;
            let mut ranked: Vec<_> = fixes
                .groups
                .iter()
                .flat_map(|g| &g.rows)
                .filter(|r| r.kind == "seo" && !r.urls.is_empty())
                .collect();
            ranked.sort_by(|a, b| b.rank.total_cmp(&a.rank));
            let mut rows: Vec<PeekRow> = Vec::new();
            for r in ranked {
                let (path, url) = &r.urls[0];
                if rows.len() == 3 || rows.iter().any(|p| &p.url == url) {
                    continue;
                }
                rows.push(PeekRow {
                    path: path.clone(),
                    url: url.clone(),
                    locked: false,
                    tone: if r.severity == Severity::Critical {
                        "is-crit"
                    } else {
                        "is-warn"
                    },
                    tag: Some(r.title.clone()),
                });
            }
            if rows.is_empty() {
                return None;
            }
            let left = fixes.total.saturating_sub(rows.len());
            Some(Peek {
                // Warnings alone sit beside a "no errors" chip: they are pages to fix.
                title: if rows.iter().any(|r| r.tone == "is-crit") {
                    "Pages with errors"
                } else {
                    "Pages to fix"
                },
                note: if left == 0 {
                    "emailed when they change".to_owned()
                } else {
                    format!(
                        "+{left} more fix{}, emailed when they change",
                        if left == 1 { "" } else { "es" }
                    )
                },
                more: String::new(),
                rows,
            })
        }
    }
}

pub struct Card {
    pub tag: Option<(&'static str, &'static str)>,
    pub label: &'static str,
    pub value: String,
    pub unit: &'static str,
    pub tags: Vec<(&'static str, String)>,
}

/// The coverage card at the top: how much of the site the free audit checks, which depends on
/// how far the audit got, and what signing in gives.
pub struct Limit {
    pub case: Coverage,
    pub title: String,
    /// The line under the title: what signing in carries on to.
    pub body: String,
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
    /// The pages the site has, when known: the sitemap's count, every page found, or at least
    /// the pages found up to and past the cap.
    pub total: Option<u32>,
    /// The half meter's arc: `done` as a percentage of the site's pages.
    pub pct: u32,
    /// The arc's `stroke-dasharray`.
    pub dash: String,
    /// The whole site was checked: the arc is drawn full and green.
    pub full: bool,
    /// `22%`, in the meter, over `center_label`.
    pub center: String,
    pub center_label: &'static str,
    /// `of 452 in your sitemap`, beside the pages checked.
    pub of: String,
    /// What the count means: `352 not checked yet`, `Whole site checked`.
    pub chip: Option<(&'static str, String)>,
    /// `100 of 452 pages checked`, for the meter's screen-reader text.
    pub under: String,
    /// Known pages not checked yet: `352`, or `40+` when links lead to at least that many.
    pub rest: String,
    /// The bar and its key show; not for a site checked in full.
    pub show_bar: bool,
    /// The bar's parts as percentages of its scale (the signed-in cap, or the site when that
    /// is longer): pages checked, the site's pages, and where the free audit stops.
    pub bar_done: String,
    pub bar_site: String,
    pub bar_cap: String,
    /// The weekly re-checks a signed-in site gets: today and the next three, `(day, what)`.
    pub weeks: Vec<(String, String)>,
    /// `Keep monitoring`, or `Then keep monitoring` after the rest of the audit.
    pub monitor: &'static str,
    /// The sign-in button's words.
    pub cta: String,
    /// The line under the sign-in row.
    pub foot: &'static str,
    /// What the page cap kept out, for the URLs not checked yet.
    pub past: PastCap,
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

/// Which of the coverage card's stories an audit tells.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Coverage {
    /// Still running: the card says where the free audit stops.
    Running,
    /// Done, every page it found checked: the ask is to keep monitoring.
    Whole,
    /// Done, the sitemap lists more pages than the free audit reads.
    Sitemap,
    /// Done at the page cap, though the sitemap fits: links lead past it.
    Linked,
}

impl Limit {
    /// `1,250`, for the template.
    pub fn n(&self, which: &str) -> String {
        fmt::thousands(match which {
            "done" => self.done,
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

/// `part` of `whole` as a whole percentage for the meter; a few pages of a large site still
/// show on the arc.
fn pct_of(part: u32, whole: u32) -> u32 {
    if part == 0 || whole == 0 {
        return 0;
    }
    ((u64::from(part) * 100 / u64::from(whole)) as u32).clamp(1, 100)
}

/// The free audit's coverage line under the sign-in row, for a site checked in full.
const FOOT_WHOLE: &str = "Keep monitoring and know when something breaks.";
/// The same line when the site has more pages than the free audit read.
const FOOT_MORE: &str =
    "Sign in to audit every page, keep monitoring and know when something breaks.";

/// The weekly re-checks a signed-in site gets, from `from`: today and the next three, as
/// `(day, what)`; `first` says what today brought.
fn weeks(from: OffsetDateTime, first: String) -> Vec<(String, String)> {
    let day = time::macros::format_description!("[month repr:short] [day padding:none]");
    std::iter::once(("Today".to_owned(), first))
        .chain((1..=3).map(|n| {
            (
                (from + time::Duration::weeks(n))
                    .format(day)
                    .unwrap_or_default(),
                "re-check".to_owned(),
            )
        }))
        .collect()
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
    let past = summary
        .as_ref()
        .map(|s| s.report_summary.past_cap.clone())
        .unwrap_or_default();
    let more_pages = sitemap > cap || page_limit;
    let case = match (finished, sitemap > cap, page_limit) {
        (false, _, _) => Coverage::Running,
        (true, true, _) => Coverage::Sitemap,
        (true, false, true) => Coverage::Linked,
        (true, false, false) => Coverage::Whole,
    };
    let n = fmt::thousands;
    let from = crawl.finished_at.unwrap_or_else(OffsetDateTime::now_utc);
    let full_audit = || weeks(from, "full audit".to_owned());

    // The site's pages as far as they are known, and whether the count is a floor.
    let (site, floor) = match case {
        Coverage::Running => (if sitemap > 0 { sitemap.max(done) } else { cap }, false),
        Coverage::Whole => (done, false),
        Coverage::Sitemap => (sitemap, false),
        // Every page found: the ones checked and the ones the cap kept out. Links past the
        // cap were never followed, so there are at least this many.
        Coverage::Linked => (done + past.urls.max(1), true),
    };
    let plus = if floor { "+" } else { "" };
    let rest = site.saturating_sub(done);
    let pct = match case {
        Coverage::Whole => 100,
        _ => pct_of(done, site),
    };
    let (of, center_label) = match case {
        Coverage::Running if sitemap > 0 => {
            (format!("of {} in your sitemap", n(sitemap)), "of sitemap")
        }
        Coverage::Running => (format!("of the free {cap} pages"), "of the free limit"),
        Coverage::Whole if sitemap == done => {
            (format!("of {} in your sitemap", n(sitemap)), "of sitemap")
        }
        Coverage::Whole => (format!("of {} pages found", n(done)), "of pages found"),
        Coverage::Sitemap => (format!("of {} in your sitemap", n(sitemap)), "of sitemap"),
        Coverage::Linked => (
            format!("of {}{plus} pages found", n(site)),
            "of pages found",
        ),
    };
    let chip = match case {
        Coverage::Running => None,
        Coverage::Whole => Some(("ck-ok", "Whole site checked".to_owned())),
        Coverage::Sitemap => Some(("ck-warn", format!("{} not checked yet", n(rest)))),
        Coverage::Linked if sitemap > 0 && site > sitemap => Some((
            "ck-warn",
            format!("{}{plus} not in your sitemap", n(site - sitemap)),
        )),
        Coverage::Linked => Some(("ck-warn", format!("{}{plus} not checked yet", n(rest)))),
    };
    let over = sitemap > signed_in;
    let title = match case {
        Coverage::Running if sitemap > cap => format!(
            "This free audit stops at {cap} pages. Your sitemap lists {}.",
            n(sitemap)
        ),
        Coverage::Running => format!("This free audit stops at {cap} pages."),
        Coverage::Whole if sitemap == done => {
            format!("CodoSEObot checked all {} pages in your sitemap.", n(done))
        }
        Coverage::Whole => format!("CodoSEObot checked all {} pages it found.", n(done)),
        Coverage::Sitemap => format!(
            "CodoSEObot checked {} of the {} pages in your sitemap.",
            n(done),
            n(sitemap)
        ),
        Coverage::Linked if sitemap > 0 => format!(
            "Your sitemap lists {} pages. Links lead to at least {}.",
            n(sitemap),
            n(site)
        ),
        Coverage::Linked => format!(
            "CodoSEObot checked the first {cap} pages. Links lead to at least {}.",
            n(site)
        ),
    };
    let body = match case {
        Coverage::Running => {
            "Sign in free to keep this audit, with every page each fix is on and a weekly re-check."
                .to_owned()
        }
        Coverage::Whole => "This is your whole site. Sign in free to keep this audit and keep monitoring it: CodoSEObot re-checks every page each week and emails you when something breaks.".to_owned(),
        Coverage::Sitemap if over => format!(
            "Sign in free to audit the first {} and keep monitoring them every week.",
            n(signed_in)
        ),
        Coverage::Sitemap => format!(
            "Sign in free to run the full site audit on all {} pages, then keep monitoring them every week.",
            n(sitemap)
        ),
        Coverage::Linked => format!(
            "CodoSEObot stopped at the free {cap}. Sign in free to audit the full site, up to {} pages, see which pages your sitemap misses, and keep monitoring every week.",
            n(signed_in)
        ),
    };
    let cta = match case {
        Coverage::Running => "Email me a link".to_owned(),
        Coverage::Whole => "Keep monitoring".to_owned(),
        Coverage::Sitemap if over => format!("Audit {} pages", n(signed_in)),
        Coverage::Sitemap => format!("Audit all {} pages", n(sitemap)),
        Coverage::Linked => "Audit the full site".to_owned(),
    };
    let scale = signed_in.max(site);
    Limit {
        case,
        title,
        body,
        more_pages,
        finished,
        done,
        cap,
        signed_in,
        total: ((site > 0 && case != Coverage::Running) || sitemap > 0).then_some(site),
        pct,
        dash: dash(pct),
        full: case == Coverage::Whole,
        center: format!("{pct}%"),
        center_label,
        of,
        chip,
        under: format!("{} of {}{plus} pages checked", n(done), n(site)),
        rest: format!("{}{plus}", n(rest)),
        show_bar: case != Coverage::Whole,
        bar_done: share(done, scale),
        bar_site: share(site, scale),
        bar_cap: share(cap, scale),
        weeks: match case {
            Coverage::Whole => weeks(
                from,
                crawl
                    .overall_score
                    .map_or("full audit".to_owned(), |s| format!("score {s}")),
            ),
            _ => full_audit(),
        },
        monitor: if case == Coverage::Whole {
            "Keep monitoring"
        } else {
            "Then keep monitoring"
        },
        cta,
        foot: if case == Coverage::Whole {
            FOOT_WHOLE
        } else {
            FOOT_MORE
        },
        past,
    }
}

impl FreeView {
    /// The pages on the scout's lane while the audit runs: the last few checked, newest first,
    /// so the newest sits under the speech line and the oldest fades out on the right. app.js
    /// adds to it as rows play.
    pub fn scout_rows(&self) -> &[RowView] {
        &self.rows[..self.rows.len().min(6)]
    }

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
        let peek = peek(&limit(c), fix_list.as_ref());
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
            peek,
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
        assert_eq!(l.under, "24 of 452 pages checked");
        assert_eq!(l.rest, "428");
        assert_eq!(l.case, Coverage::Running);
        assert_eq!(l.cta, "Email me a link");
        assert_eq!(l.bar_cap, "20.0%", "100 of the signed-in 500");
        assert_eq!(l.bar_site, "90.4%");
        assert!(l.more_pages);
    }

    #[test]
    fn without_a_sitemap_the_meter_counts_against_the_free_cap() {
        let c = crawl(CrawlStatus::Running, &live(30, 0));
        let l = limit(&c);
        assert_eq!(l.total, None);
        assert_eq!(
            (l.center.as_str(), l.center_label),
            ("30%", "of the free limit")
        );
        assert_eq!(l.of, "of the free 100 pages");
        assert_eq!(l.dash, "30 100");
        assert!(!l.more_pages);
    }

    /// A finished audit of `pages` pages that stopped for `stop`, from a sitemap of `sitemap`.
    fn finished(pages: u32, sitemap: u32, stop: &str, past: PastCap) -> Crawl {
        let mut c = crawl(CrawlStatus::Done, &live(pages, sitemap));
        c.finished_at = Some(OffsetDateTime::new_utc(
            time::macros::date!(2026 - 12 - 17),
            time::macros::time!(10:00),
        ));
        c.overall_score = Some(80);
        let summary = codoseo_core::report::CrawlSummary {
            pages,
            past_cap: past,
            ..Default::default()
        };
        c.summary = Some(serde_json::json!({
            "stop_reason": { "kind": stop },
            "report_summary": summary,
            "counts": [],
        }));
        c
    }

    #[test]
    fn a_site_checked_in_full_asks_to_keep_monitoring() {
        let l = limit(&finished(96, 96, "completed", PastCap::default()));
        assert_eq!(l.case, Coverage::Whole);
        assert_eq!(l.title, "CodoSEObot checked all 96 pages in your sitemap.");
        assert_eq!((l.pct, l.full, l.center.as_str()), (100, true, "100%"));
        assert_eq!(l.of, "of 96 in your sitemap");
        assert_eq!(l.chip, Some(("ck-ok", "Whole site checked".to_owned())));
        assert!(!l.show_bar && !l.more_pages);
        assert_eq!(l.cta, "Keep monitoring");
        assert_eq!(l.foot, "Keep monitoring and know when something breaks.");
        let days: Vec<_> = l
            .weeks
            .iter()
            .map(|w| (w.0.as_str(), w.1.as_str()))
            .collect();
        assert_eq!(
            days,
            [
                ("Today", "score 80"),
                ("Dec 24", "re-check"),
                ("Dec 31", "re-check"),
                ("Jan 7", "re-check")
            ]
        );
    }

    #[test]
    fn a_sitemap_past_the_cap_offers_the_rest_with_the_urls_not_checked() {
        let past = PastCap {
            urls: 352,
            in_sitemap: vec![
                "https://shop.example.com/blog/a".to_owned(),
                "https://shop.example.com/sale?p=2".to_owned(),
            ],
            linked: Vec::new(),
        };
        let l = limit(&finished(100, 452, "page_limit", past));
        assert_eq!(l.case, Coverage::Sitemap);
        assert_eq!(
            l.title,
            "CodoSEObot checked 100 of the 452 pages in your sitemap."
        );
        assert_eq!((l.pct, l.rest.as_str()), (22, "352"));
        assert_eq!(l.chip, Some(("ck-warn", "352 not checked yet".to_owned())));
        assert_eq!(l.cta, "Audit all 452 pages");
        assert_eq!(
            l.foot,
            "Sign in to audit every page, keep monitoring and know when something breaks."
        );
        let p = peek(&l, None).expect("the URLs not checked");
        assert_eq!(p.note, "from your sitemap");
        let paths: Vec<_> = p.rows.iter().map(|r| (r.path.as_str(), r.locked)).collect();
        assert_eq!(paths, [("/blog/a", true), ("/sale?p=2", true)]);
        assert_eq!(p.more, "+350 more in your sitemap");

        let big = limit(&finished(100, 1250, "page_limit", PastCap::default()));
        assert_eq!(big.cta, "Audit 500 pages");
        assert!(big.body.contains("the first 500"), "{}", big.body);
        assert!(peek(&big, None).is_none(), "no URLs kept: no list");
    }

    #[test]
    fn links_past_the_cap_count_the_pages_the_sitemap_misses() {
        let past = PastCap {
            urls: 40,
            in_sitemap: Vec::new(),
            linked: vec!["https://shop.example.com/tag/sale".to_owned()],
        };
        let l = limit(&finished(100, 96, "page_limit", past));
        assert_eq!(l.case, Coverage::Linked);
        assert_eq!(
            l.title,
            "Your sitemap lists 96 pages. Links lead to at least 140."
        );
        assert_eq!(l.of, "of 140+ pages found");
        assert_eq!((l.pct, l.rest.as_str()), (71, "40+"));
        assert_eq!(
            l.chip,
            Some(("ck-warn", "44+ not in your sitemap".to_owned()))
        );
        assert_eq!(l.cta, "Audit the full site");
        let p = peek(&l, None).unwrap();
        assert_eq!(p.note, "found by links");
        assert_eq!(p.rows[0].path, "/tag/sale");
        assert_eq!(p.more, "At least 39 more found by links");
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
