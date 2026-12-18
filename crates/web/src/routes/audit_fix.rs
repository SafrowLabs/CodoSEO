//! The site audit's "Fix these, in order" list: one ranked list of the SEO checks that fail and
//! the open AI access issues, grouped and ranked by SVSS score (`docs/svss.md`), each with
//! whether it is new since the previous crawl, the fix and a coding-agent prompt.
//! Its footer says which blocks the owner marked as intended (they cost nothing), what the
//! crawl fixed since the previous one, and what passes.
//!
//! Everything is built here from what the route loaded, with no database access, so the demo
//! (no GEO score) and the unit tests draw it the same way.

use std::collections::{BTreeSet, HashMap};

use codoseo_checks::{Scope, Thresholds, def, points_regained, title_for};
use codoseo_core::check::{CheckId, Severity};
use codoseo_core::svss::{Band, Score, Vector};
use codoseo_geo::findings::{Evidence, FindingKind};
use codoseo_geo::llms::LlmsState;
use codoseo_geo::remedy::{agent_prompt, copy_fix};
use codoseo_geo::report::AccessReport;
use codoseo_geo::score::{GEO_WEIGHT, GeoCheck, GeoScore, SEO_WEIGHT, Status};
use codoseo_geo::{Intent, Stance, registry};
use codoseo_store::crawls::StoredSummary;
use codoseo_store::geo::Incident;
use time::OffsetDateTime;

use crate::ai_incident::{self, asks_attention};
use crate::fmt;
use crate::routes::ai_access::{Seg, intend_confirm, intended_change, path_of, summary_segments};

/// URL chips a row shows when its pages are expanded.
pub const URLS_SHOWN: usize = 5;

/// One row of the list.
pub struct FixRow {
    /// The row's element id (`fx-seo-http_4xx`, `fx-ai-12`, `fx-ai-llms`).
    pub id: String,
    pub severity: Severity,
    /// `seo` or `ai`.
    pub kind: &'static str,
    /// Not failing on the previous crawl (never on a site's first crawl).
    pub fresh: bool,
    pub title: String,
    pub evidence: Vec<Seg>,
    /// The issue's SVSS base score (`docs/svss.md`), which the row shows and ranks by.
    pub svss: Score,
    /// The vector, and the health score points the fix gives back, for the score's title.
    pub svss_tip: String,
    /// The check on `/svss`, with its working.
    pub svss_href: String,
    /// Overall points the fix gives back, to rank rows with the same score.
    pub rank: f64,
    /// "Mark intended": the form's action and the question it confirms with.
    pub intend: Option<(String, String)>,
    pub fix: String,
    pub prompt: String,
    /// `3 pages`, `site-wide`.
    pub pages: String,
    /// The URL chips, `(path, full URL)`.
    pub urls: Vec<(String, String)>,
    /// More pages are affected than `urls` lists.
    pub more: bool,
    /// Every page in the URL explorer; `None` on the demo, on the no-signup audit and for
    /// site-wide checks.
    pub all_href: Option<String>,
    /// This issue's pages as a download, `(CSV, Excel)`; `None` where `all_href` is.
    pub export: Option<(String, String)>,
}

impl FixRow {
    pub fn band(&self) -> Band {
        self.svss.band()
    }

    pub fn kind_label(&self) -> &'static str {
        if self.kind == "ai" { "AI" } else { "SEO" }
    }
}

pub fn severity_slug(s: Severity) -> &'static str {
    match s {
        Severity::Critical => "critical",
        Severity::Warning => "warning",
        Severity::Notice => "notice",
    }
}

pub fn severity_label(s: Severity) -> &'static str {
    match s {
        Severity::Critical => "Critical",
        Severity::Warning => "Warning",
        Severity::Notice => "Notice",
    }
}

/// One SVSS band's rows under its sticky header.
pub struct FixGroup {
    pub band: Band,
    pub hint: &'static str,
    pub rows: Vec<FixRow>,
}

impl FixGroup {
    pub fn slug(&self) -> &'static str {
        self.band.slug()
    }

    pub fn label(&self) -> &'static str {
        self.band.label()
    }
}

pub struct FixList {
    pub groups: Vec<FixGroup>,
    pub total: usize,
    /// Rows scored Critical or High, for the "Critical & High" filter.
    pub urgent: usize,
    pub seo: usize,
    pub ai: usize,
    /// Bots blocked as the owner intended: not counted.
    pub intended: Vec<String>,
    /// Failing on the previous crawl, passing now.
    pub fixed: Vec<String>,
    /// Facts that pass, such as `0 broken links`.
    pub passing: Vec<&'static str>,
    pub checks_passed: u32,
    pub checks_total: u32,
    /// Every row's prompt, for "Copy all fix prompts".
    pub all_prompts: String,
}

impl FixList {
    pub fn is_clear(&self) -> bool {
        self.total == 0
    }

    pub fn count(&self, b: Band) -> usize {
        self.groups
            .iter()
            .filter(|g| g.band == b)
            .map(|g| g.rows.len())
            .sum()
    }
}

/// The AI side of the list: the latest access report, the intent and the open incidents.
pub struct AiFixInput<'a> {
    /// The site's start URL, which the remedies are written for.
    pub origin: &'a str,
    pub report: &'a AccessReport,
    pub intent: &'a Intent,
    pub open: &'a [Incident],
    pub now: OffsetDateTime,
}

pub struct FixInput<'a> {
    /// `/s/{site}`, or `/demo`.
    pub base: &'a str,
    /// No site to link into or to keep an intent for: the demo and the no-signup audit.
    pub demo: bool,
    pub crawl_id: uuid::Uuid,
    pub current: Option<&'a StoredSummary>,
    /// The previous finished crawl's summary; `None` on the first crawl.
    pub previous: Option<&'a StoredSummary>,
    /// SEO check totals of the crawl.
    pub seo_passed: u32,
    pub seo_total: u32,
    /// Example URLs per failing SEO check.
    pub examples: &'a HashMap<CheckId, Vec<String>>,
    pub ai: Option<AiFixInput<'a>>,
    /// The site policy's thresholds, which the check titles name.
    pub thresholds: Thresholds,
}

/// The checks of a stored summary this version knows, with their counts.
pub fn known_counts(s: &StoredSummary) -> Vec<(CheckId, u32)> {
    s.counts
        .iter()
        .filter_map(|(slug, n)| Some((CheckId::from_slug(slug)?, *n)))
        .collect()
}

/// What changed between two crawls' failing checks: the SEO checks and GEO checks failing now
/// that did not fail before (`new`), and the labels of those that failed before and pass now
/// (`fixed`). With no previous crawl nothing is new and nothing fixed. GEO checks are compared
/// only when both crawls have a breakdown; the four Recommended checks that read SEO checks are
/// left to the SEO side.
#[derive(Debug, Default, PartialEq)]
pub struct CheckDiff {
    pub new_seo: BTreeSet<CheckId>,
    pub new_geo: BTreeSet<GeoCheck>,
    pub fixed: Vec<String>,
}

pub fn diff_checks(previous: Option<&StoredSummary>, current: Option<&StoredSummary>) -> CheckDiff {
    let (Some(prev), Some(cur)) = (previous, current) else {
        return CheckDiff::default();
    };
    // SEO checks only: the accessibility section compares its own.
    let seo = |s: &StoredSummary| -> BTreeSet<CheckId> {
        known_counts(s)
            .into_iter()
            .map(|c| c.0)
            .filter(|id| id.is_seo())
            .collect()
    };
    let (before, now) = (seo(prev), seo(cur));
    let mut fixed: Vec<String> = before
        .difference(&now)
        .map(|id| def(*id).title.to_owned())
        .collect();
    let mut new_geo = BTreeSet::new();
    if let (Some(pg), Some(cg)) = (&prev.geo, &cur.geo) {
        let failing = |g: &GeoScore| -> BTreeSet<GeoCheck> {
            g.checks
                .iter()
                .filter(|c| c.status == Status::Fail && !reads_seo(c.check))
                .map(|c| c.check)
                .collect()
        };
        let passing = |g: &GeoScore| -> BTreeSet<GeoCheck> {
            g.checks
                .iter()
                .filter(|c| c.status == Status::Pass)
                .map(|c| c.check)
                .collect()
        };
        let (was, is, ok) = (failing(pg), failing(cg), passing(cg));
        new_geo = is.difference(&was).copied().collect();
        fixed.extend(
            was.iter()
                .filter(|c| ok.contains(c))
                .map(|c| geo_check_label(*c).to_owned()),
        );
    }
    CheckDiff {
        // A check the previous crawl did not run (it was added since) is newly checked, not
        // newly failing.
        new_seo: now
            .difference(&before)
            .copied()
            .filter(|id| prev.ran(*id))
            .collect(),
        new_geo,
        fixed,
    }
}

/// The Recommended GEO checks that read SEO checks' counts: the SEO rows stand for them.
pub(crate) fn reads_seo(c: GeoCheck) -> bool {
    matches!(
        c,
        GeoCheck::JsonldInvalid
            | GeoCheck::TitleMissing
            | GeoCheck::DescriptionMissing
            | GeoCheck::Sitemap
    )
}

pub fn geo_check_label(c: GeoCheck) -> &'static str {
    match c {
        GeoCheck::RobotsUnavailable => "robots.txt can be read",
        GeoCheck::BotsBlocked => "AI search bots can reach your pages",
        GeoCheck::BotsNotBlocked => "Bots you block stay out",
        GeoCheck::AnswersRestricted => "Pages can appear in AI answers",
        GeoCheck::FetchBlocked => "A fetch as each AI bot works",
        GeoCheck::ContentMissing => "Text is in the HTML without JavaScript",
        GeoCheck::JsonldInvalid => "Structured data parses",
        GeoCheck::TitleMissing => "Every page has a title",
        GeoCheck::DescriptionMissing => "Every page has a description",
        GeoCheck::Sitemap => "Sitemap is there and answers",
        GeoCheck::LlmsTxt => "llms.txt",
        GeoCheck::ContentSignals => "robots.txt declares Content Signals",
        GeoCheck::MarkdownNegotiation => "Markdown for AI agents",
    }
}

/// The GEO check an incident of `kind` counts against.
pub fn geo_check_of(kind: FindingKind) -> GeoCheck {
    match kind {
        FindingKind::RobotsUnavailable => GeoCheck::RobotsUnavailable,
        FindingKind::BotsBlocked => GeoCheck::BotsBlocked,
        FindingKind::BotsNotBlocked => GeoCheck::BotsNotBlocked,
        FindingKind::AnswersRestricted => GeoCheck::AnswersRestricted,
        FindingKind::FetchBlocked => GeoCheck::FetchBlocked,
        FindingKind::ContentMissing => GeoCheck::ContentMissing,
        FindingKind::LlmsTxtUnavailable => GeoCheck::LlmsTxt,
        FindingKind::ContentSignalsMissing => GeoCheck::ContentSignals,
        FindingKind::MarkdownUnavailable => GeoCheck::MarkdownNegotiation,
    }
}

/// The score's title: the band, the vector, and the health score points fixing it gives back
/// when they are known and big enough to name.
fn svss_tip(v: Vector, points: Option<f64>, score: &str) -> String {
    let s = v.score();
    let mut tip = format!("SVSS {s} {}: {v}", s.band().label());
    if let Some(p) = points.filter(|p| *p >= 0.05) {
        tip.push_str(&format!(". Fixing it gives back {p:.1} {score} points"));
    }
    tip
}

/// A check's row on `/svss` (`routes::svss::row` names the anchors).
fn svss_href(area: &str, slug: &str) -> String {
    format!("/svss#{area}-{}", slug.replace('_', "-"))
}

/// The `.sdot` class of a band.
pub fn band_dot(b: Band) -> &'static str {
    match b {
        Band::Critical => "is-critical",
        Band::High => "is-high",
        Band::Medium => "is-medium",
        Band::Low => "is-low",
        Band::None => "is-none",
    }
}

/// What a band's header says under its name.
pub fn band_hint(b: Band) -> &'static str {
    match b {
        Band::Critical => "Fix these first. They keep pages out of search or AI answers.",
        Band::High => "Costing you rankings, traffic or AI visibility.",
        Band::Medium => "Worth fixing soon.",
        Band::Low => "Small wins when you have time.",
        Band::None => "No effect on search visibility.",
    }
}

pub fn fix_list(input: FixInput<'_>) -> FixList {
    let diff = diff_checks(input.previous, input.current);
    let has_previous = input.previous.is_some();
    let geo = input.current.and_then(|s| s.geo.as_ref());
    let mut rows: Vec<FixRow> = Vec::new();

    // SEO: every failing check this version knows.
    if let Some(s) = input.current {
        let counts = known_counts(s);
        let pages = s.report_summary.pages;
        // The score leaves out what the site policy excludes, so the points do too.
        let scored: Vec<(CheckId, u32)> = counts
            .iter()
            .filter_map(|&(id, n)| {
                let left = n.saturating_sub(s.excluded.of(id));
                (left > 0).then_some((id, left))
            })
            .collect();
        let regained: HashMap<CheckId, f64> =
            points_regained(&scored, pages.saturating_sub(s.excluded.pages))
                .into_iter()
                .collect();
        // The accessibility checks have a section of their own.
        for &(id, n) in counts.iter().filter(|(id, _)| id.is_seo()) {
            let points = regained.get(&id).copied().unwrap_or(0.0);
            let d = def(id);
            let title = title_for(id, &input.thresholds);
            let site_wide = d.scope == Scope::SiteWide;
            let (why, fix) = seo_hint(id);
            let left_out = s.excluded.of(id);
            let evidence = if site_wide {
                format!("Site-wide. {why}")
            } else if left_out > 0 {
                format!(
                    "On {} of {} ({} excluded from the health score by the site policy). {why}",
                    fmt::thousands(n),
                    fmt::pages(pages),
                    fmt::thousands(left_out)
                )
            } else {
                format!("On {} of {}. {why}", fmt::thousands(n), fmt::pages(pages))
            };
            let urls: Vec<(String, String)> = if id == CheckId::HomeVariantBroken {
                // Not pages of the crawl: the addresses themselves, with what each answered.
                s.report_summary
                    .broken_home_variants
                    .iter()
                    .map(|v| {
                        (
                            format!("{} answered {}", v.url, v.status),
                            v.url.to_string(),
                        )
                    })
                    .collect()
            } else {
                input
                    .examples
                    .get(&id)
                    .map(|v| {
                        v.iter()
                            .take(URLS_SHOWN)
                            .map(|u| (path_of(u), u.clone()))
                            .collect()
                    })
                    .unwrap_or_default()
            };
            let prompt = seo_prompt(&title, &evidence, fix, &urls, n);
            rows.push(FixRow {
                id: format!("fx-seo-{}", id.slug()),
                severity: d.severity,
                kind: "seo",
                fresh: has_previous && diff.new_seo.contains(&id),
                title: title.into_owned(),
                evidence: summary_segments(&evidence),
                svss: d.svss.score(),
                svss_href: svss_href("seo", id.slug()),
                svss_tip: svss_tip(d.svss, Some(points), "SEO"),
                rank: points * SEO_WEIGHT,
                intend: None,
                fix: fix.to_owned(),
                prompt,
                pages: if site_wide {
                    "site-wide".to_owned()
                } else {
                    fmt::pages(n)
                },
                more: !site_wide && n as usize > urls.len(),
                urls,
                all_href: (!site_wide && !input.demo)
                    .then(|| format!("{}/explorer?filter=check:{}", input.base, id.slug())),
                export: (!site_wide && !input.demo).then(|| {
                    let kind = crate::routes::exports::Kind::Issue(id);
                    let href = |f| {
                        crate::routes::exports::href(
                            input.base,
                            kind,
                            f,
                            codoseo_store::explorer::PageFilter::All,
                            "",
                        )
                    };
                    (
                        href(crate::routes::exports::Format::Csv),
                        href(crate::routes::exports::Format::Xlsx),
                    )
                }),
            });
        }
    }

    // AI: the open incidents that ask for attention, then llms.txt when it is missing.
    let mut intended = Vec::new();
    if let Some(ai) = &input.ai {
        let asking: Vec<&Incident> = ai
            .open
            .iter()
            .filter(|i| asks_attention(i, ai.now))
            .collect();
        let points_of = |c: GeoCheck| -> Option<f64> {
            geo.and_then(|g| g.checks.iter().find(|x| x.check == c))
                .filter(|x| x.status == Status::Fail)
                .map(|x| x.points_regained)
        };
        for i in &asking {
            let ev: Evidence = serde_json::from_value(i.evidence.clone()).unwrap_or_default();
            let check = geo_check_of(i.kind);
            // A check's points are shared by the incidents that fail it.
            let sharing = asking
                .iter()
                .filter(|o| geo_check_of(o.kind) == check)
                .count()
                .max(1);
            let points = points_of(check).map(|p| p / sharing as f64);
            let f = ai_incident::fix(ai.origin, Some(ai.report), i, &ev);
            let urls: Vec<(String, String)> = ai_incident::affected_urls(&ev)
                .into_iter()
                .take(URLS_SHOWN)
                .map(|u| (path_of(&u), u))
                .collect();
            let total = (ev.urls.total as usize).max(urls.len());
            // An advisory check the previous crawl could not judge (it predates the check) is
            // newly checked, not newly broken.
            let judged_before = !i.kind.is_advisory()
                || input
                    .previous
                    .and_then(|p| p.geo.as_ref())
                    .and_then(|g| g.checks.iter().find(|c| c.check == check))
                    .is_some_and(|c| c.status != Status::Skipped);
            let fresh = has_previous && judged_before && i.opened_crawl_id == Some(input.crawl_id);
            rows.push(FixRow {
                id: format!("fx-ai-{}", i.id),
                severity: i.severity,
                kind: "ai",
                fresh,
                title: i.title.clone(),
                evidence: summary_segments(&i.summary),
                svss: check.svss().score(),
                svss_href: svss_href("geo", check.slug()),
                svss_tip: svss_tip(check.svss(), points, "GEO"),
                rank: points.unwrap_or(0.0) * GEO_WEIGHT,
                intend: (!input.demo)
                    .then(|| intended_change(i.kind, &i.subject, &ev))
                    .flatten()
                    .map(|c| {
                        (
                            format!(
                                "{}/ai-access/incidents/{}/intended?back=audit",
                                input.base, i.id
                            ),
                            intend_confirm(i.kind, &c),
                        )
                    }),
                fix: copy_fix(&f.remedy),
                prompt: agent_prompt(&f.remedy, &f.facts),
                pages: match total {
                    0 => "site-wide".to_owned(),
                    n => fmt::pages(n as u32),
                },
                more: total > urls.len(),
                urls,
                all_href: None,
                export: None,
            });
        }
        let llms_incident = asking
            .iter()
            .any(|i| i.kind == FindingKind::LlmsTxtUnavailable);
        let missing = ai.report.llms_txt.as_ref().is_some_and(|l| {
            matches!(
                l.state,
                LlmsState::Absent | LlmsState::SoftNotFound | LlmsState::Unavailable
            )
        });
        if missing && !llms_incident {
            let rank = points_of(GeoCheck::LlmsTxt).unwrap_or(0.0) * GEO_WEIGHT;
            let llms_url = format!("{}/llms.txt", ai.origin.trim_end_matches('/'));
            let fix = format!(
                "# Your site name\n> One or two sentences on what the site offers.\n\n## Key pages\n- [Home]({})\n",
                ai.origin
            );
            let evidence = "/llms.txt is missing. Optional, but it gives AI tools a short list of your key pages.".to_owned();
            rows.push(FixRow {
                id: "fx-ai-llms".to_owned(),
                severity: Severity::Notice,
                kind: "ai",
                fresh: has_previous && diff.new_geo.contains(&GeoCheck::LlmsTxt),
                title: "llms.txt is missing".to_owned(),
                prompt: seo_prompt(
                    "llms.txt is missing",
                    &evidence,
                    &format!("Publish a Markdown file at {llms_url}:\n{fix}"),
                    &[],
                    0,
                ),
                evidence: summary_segments(&evidence),
                svss: GeoCheck::LlmsTxt.svss().score(),
                svss_href: svss_href("geo", GeoCheck::LlmsTxt.slug()),
                svss_tip: svss_tip(
                    GeoCheck::LlmsTxt.svss(),
                    points_of(GeoCheck::LlmsTxt),
                    "GEO",
                ),
                rank,
                intend: None,
                fix,
                pages: "site-wide".to_owned(),
                urls: Vec::new(),
                more: false,
                all_href: None,
                export: None,
            });
        }
        intended = intended_blocks(ai.report, ai.intent);
    } else if let Some(geo) = geo {
        // A GEO score with no access report behind it (a no-signup audit from before its report
        // was kept): the failing checks are named, and the exact change comes with a new audit.
        for c in &geo.checks {
            if c.status != Status::Fail || reads_seo(c.check) {
                continue;
            }
            let title = geo_check_label(c.check);
            let evidence = "This check fails. It costs you in AI answers.";
            let fix = "Audit the site again to get the exact change for this check.";
            rows.push(FixRow {
                id: format!("fx-ai-{}", rows.len()),
                severity: c.severity.unwrap_or(Severity::Warning),
                kind: "ai",
                fresh: false,
                title: title.to_owned(),
                evidence: summary_segments(evidence),
                svss: c.check.svss().score(),
                svss_href: svss_href("geo", c.check.slug()),
                svss_tip: svss_tip(c.check.svss(), Some(c.points_regained), "GEO"),
                rank: c.points_regained * GEO_WEIGHT,
                intend: None,
                fix: fix.to_owned(),
                prompt: seo_prompt(title, evidence, fix, &[], 0),
                pages: "site-wide".to_owned(),
                urls: Vec::new(),
                more: false,
                all_href: None,
                export: None,
            });
        }
    }

    // Highest SVSS score first; with the same score, the most points back first.
    rows.sort_by(|a, b| {
        b.svss
            .cmp(&a.svss)
            .then(b.rank.total_cmp(&a.rank))
            .then(a.kind.cmp(b.kind))
            .then(a.title.cmp(&b.title))
    });
    let total = rows.len();
    let urgent = rows.iter().filter(|r| r.band() <= Band::High).count();
    let seo = rows.iter().filter(|r| r.kind == "seo").count();
    let all_prompts = rows
        .iter()
        .map(|r| r.prompt.as_str())
        .collect::<Vec<_>>()
        .join("\n\n---\n\n");
    let mut groups: Vec<FixGroup> = Vec::new();
    for r in rows {
        match groups.last_mut() {
            Some(g) if g.band == r.band() => g.rows.push(r),
            _ => groups.push(FixGroup {
                band: r.band(),
                hint: band_hint(r.band()),
                rows: vec![r],
            }),
        }
    }

    let failing: BTreeSet<CheckId> = input
        .current
        .map(|s| known_counts(s).into_iter().map(|c| c.0).collect())
        .unwrap_or_default();
    let mut passing = Vec::new();
    if input.current.is_some() {
        if !failing.contains(&CheckId::LinksToBroken) {
            passing.push("0 broken links");
        }
        if !failing.contains(&CheckId::Http5xx) {
            passing.push("0 server errors");
        }
        if !failing.contains(&CheckId::SitemapMissing) && !failing.contains(&CheckId::SitemapNon200)
        {
            passing.push("Sitemap OK");
        }
    }
    let (geo_passed, geo_applicable) = geo.map_or((0, 0), |g| {
        (u32::from(g.checks_passed), u32::from(g.checks_applicable))
    });

    FixList {
        groups,
        total,
        urgent,
        seo,
        ai: total - seo,
        intended,
        fixed: diff.fixed,
        passing,
        checks_passed: input.seo_passed + geo_passed,
        checks_total: input.seo_total + geo_applicable,
        all_prompts,
    }
}

/// Bots kept out as the owner intends (`Block`, and blocked on the home page): not counted.
pub fn intended_blocks(report: &AccessReport, intent: &Intent) -> Vec<String> {
    if !report.has_verdicts() {
        return Vec::new();
    }
    registry()
        .bots
        .iter()
        .filter(|b| intent.effective(b) == Stance::Block)
        .filter(|b| report.bot(&b.token).and_then(|a| a.home_allowed) == Some(false))
        .map(|b| b.token.clone())
        .collect()
}

/// A coding-agent prompt for an SEO check, in the shape of the AI access prompts.
pub(crate) fn seo_prompt(
    title: &str,
    evidence: &str,
    fix: &str,
    urls: &[(String, String)],
    pages: u32,
) -> String {
    let mut out = format!("Issue: {title}\nWhat the crawl found: {evidence}\n");
    if !urls.is_empty() {
        out.push_str("Example URLs:\n");
        for (_, u) in urls {
            out.push_str(&format!("- {u}\n"));
        }
        if pages as usize > urls.len() {
            out.push_str(&format!("and {} more\n", pages as usize - urls.len()));
        }
    }
    out.push_str(&format!(
        "Change:\n{fix}\nKeep every other page as it is. Make the smallest change that fixes this."
    ));
    out
}

/// Why an SEO check matters, and how to fix it.
pub fn seo_hint(id: CheckId) -> (&'static str, &'static str) {
    match id {
        CheckId::Http4xx => (
            "Visitors and crawlers hit a dead end.",
            "Restore each page, or 301-redirect it to its closest live page, and update the internal links that point to it.",
        ),
        CheckId::Http5xx => (
            "The server failed to answer, so the page can't rank or be cited.",
            "Check the server error log for these URLs at the time of the crawl, fix the cause, then run a crawl.",
        ),
        CheckId::FetchFailed => (
            "No answer at all: a timeout, a reset connection or a TLS error.",
            "Check that these URLs answer within a few seconds over HTTPS, and that no firewall drops the crawler.",
        ),
        CheckId::RedirectLoop => (
            "The redirects never reach a page.",
            "Follow the redirects for each URL and point it straight at one final 200 page.",
        ),
        CheckId::Redirected => (
            "Each redirect costs crawlers a hop.",
            "Link to the final URL directly, and keep the redirect only for old links from outside.",
        ),
        CheckId::RedirectChain => (
            "Two or more hops slow crawlers down and leak link value.",
            "Point each old URL straight at its final page with a single 301.",
        ),
        CheckId::Noindex => (
            "Search engines leave these pages out.",
            "Remove the noindex robots meta tag or X-Robots-Tag header from pages that should be found.",
        ),
        CheckId::Canonicalised => (
            "The page asks to be replaced by another URL in search.",
            "Point the canonical at the page itself, unless it really is a copy of the other URL.",
        ),
        CheckId::CanonicalMissing => (
            "Without a canonical, copies of the page can compete with it.",
            "Add <link rel=\"canonical\" href=\"…\"> with the page's own URL to each page.",
        ),
        CheckId::BlockedByRobots => (
            "robots.txt keeps search engines from reading these pages.",
            "Remove or narrow the robots.txt Disallow rule that matches these URLs.",
        ),
        CheckId::CanonicalToNon200 => (
            "The canonical points at a page that doesn't answer 200.",
            "Point each canonical at a live 200 URL.",
        ),
        CheckId::RobotsBlocksSite => (
            "Search engines may not crawl any page.",
            "Remove \"Disallow: /\" for User-agent: * in robots.txt, unless the site should stay out of search.",
        ),
        CheckId::TitleMissing => (
            "Search and AI tools fall back to other text for the page's name.",
            "Add a unique <title> of 30 to 60 characters to each page.",
        ),
        CheckId::TitleTooLong => (
            "Search engines cut it off.",
            "Shorten each title to 60 characters or fewer, with the key words first.",
        ),
        CheckId::TitleTooShort => (
            "A short title says little about the page.",
            "Write a title of 30 to 60 characters that says what the page is about.",
        ),
        CheckId::TitleMultiple => (
            "Crawlers have to guess which title counts.",
            "Keep one <title> element in each page's <head>.",
        ),
        CheckId::TitleDuplicate => (
            "Pages with the same title compete with each other.",
            "Give each page its own title, or canonicalise the duplicates.",
        ),
        CheckId::DescriptionMissing => (
            "Search and AI snippets fall back to random page text.",
            "Add a <meta name=\"description\"> of 70 to 160 characters to each page.",
        ),
        CheckId::DescriptionTooLong => (
            "Search engines cut it off.",
            "Shorten each description to 160 characters or fewer.",
        ),
        CheckId::DescriptionTooShort => (
            "A short description says little about the page.",
            "Write a description of 70 to 160 characters.",
        ),
        CheckId::DescriptionDuplicate => (
            "Pages with the same description look alike in results.",
            "Write a description for each page of its own.",
        ),
        CheckId::H1Missing => (
            "The page has no main heading.",
            "Add one <h1> that says what the page is about.",
        ),
        CheckId::H1Multiple => (
            "More than one main heading blurs the page's topic.",
            "Keep one <h1> per page and make the others <h2>.",
        ),
        CheckId::H1Duplicate => (
            "Pages with the same heading look like duplicates.",
            "Give each page a main heading of its own.",
        ),
        CheckId::ThinContent => (
            "Little text gives search and AI little to go on.",
            "Add useful text, or merge the page into a fuller one and redirect it.",
        ),
        CheckId::ContentDuplicate => (
            "Copies split ranking signals between URLs.",
            "Canonicalise the copies to one URL, or rewrite them so each page is distinct.",
        ),
        CheckId::NearDuplicate => (
            "The page says nearly the same as another page of the site, with only a few words changed (a town name, a product size). Search engines tend to show one of them and leave the others out, and the pages compete with each other.",
            "Merge pages that do the same job into one and redirect the others to it, or point their canonical at the page to keep. If each page should rank on its own, rewrite it so it says something the others don't: local details, prices, examples, answers to its own questions.",
        ),
        CheckId::A11yLangMissing => (
            "Screen readers choose the voice and pronunciation from the page language. Without it they guess, and may read the page in the wrong language. WCAG 2.2: 3.1.1 Language of Page.",
            "Add the page's language to the html element, for example <html lang=\"en\">, in the template every page uses.",
        ),
        CheckId::A11yZoomDisabled => (
            "The viewport meta tag stops visitors from pinching to zoom, so people who need larger text can't get it. WCAG 2.2: 1.4.4 Resize Text.",
            "Remove user-scalable=no and any maximum-scale below 2 from <meta name=\"viewport\">. width=device-width, initial-scale=1 is enough.",
        ),
        CheckId::A11yFieldUnlabelled => (
            "A screen reader announces the field with no name, so visitors don't know what to enter. A placeholder is not a label: it disappears as soon as they type. WCAG 2.2: 1.3.1 Info and Relationships, 4.1.2 Name, Role, Value.",
            "Give each field a <label for=\"field-id\"> with visible text, or put the field inside its <label>. Where a visible label really doesn't fit, add aria-label=\"...\" to the field.",
        ),
        CheckId::A11yLinkUnnamed => (
            "The link has no text, so a screen reader says only \"link\" or reads out the address. Icon links (social icons, a logo image without alt text) are the usual cause. WCAG 2.2: 2.4.4 Link Purpose (In Context), 4.1.2 Name, Role, Value.",
            "Give each link text that says where it goes: visible text, alt text on the image inside it, or aria-label=\"...\" on an icon link.",
        ),
        CheckId::A11yButtonUnnamed => (
            "The button has no text, so a screen reader says only \"button\". Icon buttons (menu, close, search) are the usual cause. WCAG 2.2: 4.1.2 Name, Role, Value.",
            "Put text in the button, or add aria-label=\"...\" to an icon button. An <input type=\"button\"> needs a value, and an <input type=\"image\"> needs alt text.",
        ),
        CheckId::A11yIframeUntitled => (
            "Screen readers announce an embedded frame by its title. Without one, visitors can't tell a video from a map or a form. WCAG 2.2: 4.1.2 Name, Role, Value.",
            "Add a short title to each <iframe> that says what it holds, for example title=\"Video: product tour\".",
        ),
        CheckId::A11yDuplicateIdRef => (
            "A label or ARIA reference points at an id that more than one element has, so it may name or describe the wrong element. WCAG 2.2: 1.3.1 Info and Relationships.",
            "Make every id on the page unique, and point each <label for>, aria-labelledby and aria-describedby at the element it is meant for.",
        ),
        CheckId::A11yTabindexPositive => (
            "A tabindex above 0 moves the element ahead of everything else when visitors use the Tab key, so the keyboard order no longer follows the page. WCAG 2.2: 2.4.3 Focus Order.",
            "Use tabindex=\"0\" (or none) and put the elements in the order you want in the HTML. Use tabindex=\"-1\" for elements that only scripts move the focus to.",
        ),
        CheckId::A11yRoleInvalid => (
            "The role attribute names no WAI-ARIA role (a typo, or a made-up or abstract role), so assistive technology ignores it or misreads the element. WCAG 2.2: 4.1.2 Name, Role, Value.",
            "Use a valid WAI-ARIA role (button, navigation, dialog and so on), or remove the role and use the matching HTML element instead.",
        ),
        CheckId::ImagesMissingAlt => (
            "Screen readers and image search can't tell what the images show.",
            "Add a short alt text describing each image (alt=\"\" for decoration).",
        ),
        CheckId::LinksToBroken => (
            "Visitors and crawlers follow links to dead pages.",
            "Update or remove the links that point to broken URLs.",
        ),
        CheckId::LinksToBrokenExternal => (
            "Visitors who click through land on a page that is gone.",
            "Point each link at a page that still exists, or remove it.",
        ),
        CheckId::BrokenImages => (
            "The image does not load, so visitors see a gap and image search has nothing to show.",
            "Upload the missing image again, or fix or remove the image address.",
        ),
        CheckId::BrokenResources => (
            "A script or stylesheet does not load, so the page can look or behave wrong.",
            "Restore the missing file, or fix or remove the tag that loads it.",
        ),
        CheckId::HomeVariantBroken => (
            "Someone who types or follows the http or www address of the home page gets an error or a second copy of the site.",
            "Redirect every http and www address of the home page to the one you use (a 301 at the server or CDN).",
        ),
        CheckId::LinksToRedirect => (
            "Each link costs crawlers an extra hop.",
            "Update the links to point at the final URLs.",
        ),
        CheckId::Orphan => (
            "No page links here, so crawlers may never find it.",
            "Link to each page from a related page or the navigation, or remove it from the sitemap.",
        ),
        CheckId::NoInternalOutlinks => (
            "A dead end for crawlers and visitors.",
            "Link from each page to related pages on the site.",
        ),
        CheckId::NofollowInternalLinks => (
            "nofollow on your own links holds back crawling.",
            "Remove rel=\"nofollow\" from links to your own pages.",
        ),
        CheckId::DeepPage => (
            "Pages far from the homepage get crawled less.",
            "Link to these pages from higher up, such as category pages or the navigation.",
        ),
        CheckId::SitemapNon200 => (
            "The sitemap lists URLs that don't answer 200.",
            "Remove redirected and missing URLs from the sitemap, or fix the pages.",
        ),
        CheckId::SitemapNoindex => (
            "The sitemap asks for pages that say not to index them.",
            "Drop noindex pages from the sitemap, or remove their noindex.",
        ),
        CheckId::SitemapCanonicalised => (
            "The sitemap lists URLs that point to another canonical.",
            "List only canonical URLs in the sitemap.",
        ),
        CheckId::NotInSitemap => (
            "Indexable pages missing from the sitemap are found later.",
            "Add every indexable page to the sitemap.",
        ),
        CheckId::SitemapMissing => (
            "A sitemap helps search and AI crawlers find every page.",
            "Publish /sitemap.xml listing the site's indexable URLs, and name it in robots.txt with a Sitemap: line.",
        ),
        CheckId::MixedContent => (
            "Browsers block or warn about HTTP resources on HTTPS pages.",
            "Load every script, style and image over HTTPS.",
        ),
        CheckId::NotHttps => (
            "Pages over plain HTTP are marked not secure.",
            "Serve the site over HTTPS and 301-redirect HTTP to it.",
        ),
        CheckId::SlowResponse => (
            "Slow pages get crawled less and lose visitors.",
            "Find what makes these pages slow (database, uncached rendering) and cache or speed it up.",
        ),
        CheckId::OgMissing => (
            "Shared links show no title or picture.",
            "Add og:title and og:image meta tags to each page.",
        ),
        CheckId::JsonldInvalid => (
            "Search and AI tools can't read the structured data.",
            "Fix the JSON-LD so it parses (check it with a JSON validator).",
        ),
        CheckId::HreflangMissingSelf => (
            "Hreflang sets need an entry for the page itself.",
            "Add a hreflang link for each page's own language and URL.",
        ),
        CheckId::HreflangInvalidCode => (
            "Search engines ignore a hreflang value they can't read, so that language version isn't matched to its readers.",
            "Use a language code, optionally with a region: en, en-GB, pt-BR, or x-default. Hyphen, not underscore; GB, not UK.",
        ),
        CheckId::HreflangToBroken => (
            "The alternate version doesn't load or can't be indexed, so the hreflang entry is ignored.",
            "Point each hreflang link at a page that answers 200 and is indexable, or remove the entry.",
        ),
        CheckId::HreflangNoReturn => (
            "Hreflang only counts when both pages name each other.",
            "Add a hreflang link on the target page that points back to this page.",
        ),
        CheckId::UrlUppercase => (
            "Web addresses are case-sensitive, so /About and /about can count as two pages, and people who type the address in lower case may land on an error.",
            "Use lower-case addresses. 301-redirect each upper-case address to its lower-case form and update the links that point to it.",
        ),
        CheckId::UrlUnderscores => (
            "Search engines read a hyphen as a space between words and an underscore as part of one word, so blue_shoes reads as one word.",
            "Use hyphens between words in new addresses. For existing pages that already rank, change the address only with a 301 redirect from the old one.",
        ),
        CheckId::UrlSpaces => (
            "A space in an address turns into %20, which looks broken when shared and can break when copied or typed.",
            "Replace spaces in the address with hyphens, 301-redirect the old address and update the links to it.",
        ),
        CheckId::UrlNonAscii => (
            "Letters outside plain English (é, ü, 東) turn into long %-codes in many places, which makes the address hard to read, share and type.",
            "Use plain letters in addresses where you can (cafe instead of café). If the language needs its own letters, make sure every link uses one consistent form of the address.",
        ),
        CheckId::UrlRepeatedSlashes => (
            "An address with // in its path is a different address from the one with a single slash, so the same page can be crawled and counted twice.",
            "Fix the links or template that build the address with a double slash, and 301-redirect the // address to the single-slash one.",
        ),
        CheckId::UrlRepeatedPath => (
            "A folder repeated in the address (/blog/blog/ or /a/b/a/b/) usually comes from a relative link that keeps adding to itself, which can create endless copies of pages.",
            "Find the link that produces the repeated address (often a link without a leading slash) and make it absolute. Redirect the repeated address to the right page.",
        ),
        CheckId::UrlTooLong => (
            "Long addresses are cut off in search results and are hard to read and share.",
            "Keep addresses short and readable: a few words that describe the page. Change existing ones only with a 301 redirect from the old address.",
        ),
        CheckId::UrlParameters => (
            "Addresses with ?parameters can make many versions of the same page (sorted, filtered, tracked), which spreads search engines' attention across copies. Pagination such as ?page=2 is fine.",
            "Link to the clean address where you can. For filtered or sorted versions, point the canonical at the main page or set them to noindex. If these pages are meant to be found, add an exception for them in the site policy.",
        ),
        CheckId::UrlInternalSearch => (
            "Pages of your own site search results can be indexed. They are thin, near-endless copies of your content, and Google asks sites to keep them out of search.",
            "Add a noindex robots meta tag to search results pages, and don't link to search results from other pages.",
        ),
        CheckId::UrlTrackingParameters => (
            "Your own pages link to your site with tracking tags such as utm_source or gclid. Each click starts a new visit in your analytics and makes extra copies of the page for search engines.",
            "Remove the tracking parameters from links between your own pages. Keep them only on links in ads, emails and posts on other sites.",
        ),
        CheckId::HstsMissing => (
            "Without the Strict-Transport-Security header, a visitor who types your address without https can be sent to the unencrypted version first, where the connection can be tampered with.",
            "Send the header Strict-Transport-Security: max-age=31536000 on every HTTPS response (your host or CDN usually has a setting for it). Add includeSubDomains only once every subdomain works over HTTPS.",
        ),
        CheckId::CspMissing => (
            "A Content-Security-Policy tells the browser which scripts and files your page may load, which limits the damage if someone manages to inject code into it.",
            "Add a Content-Security-Policy header. Start with a report-only policy to see what your pages load, then turn it on. Your developer or host can set it.",
        ),
        CheckId::ContentTypeOptionsMissing => (
            "Without X-Content-Type-Options: nosniff, a browser may guess the type of a file and run something you served as plain text as a script.",
            "Send the header X-Content-Type-Options: nosniff on every response. Most hosts and CDNs have a setting for it.",
        ),
        CheckId::FrameOptionsMissing => (
            "Another site can show your page inside a frame and trick visitors into clicking things on it (clickjacking).",
            "Send X-Frame-Options: SAMEORIGIN, or a Content-Security-Policy header with frame-ancestors 'self'. Leave it out only on pages that are meant to be embedded.",
        ),
        CheckId::ReferrerPolicyMissing => (
            "Without a referrer policy, older browsers send the full address of your page, query included, to every site you link to.",
            "Send the header Referrer-Policy: strict-origin-when-cross-origin, or add <meta name=\"referrer\" content=\"strict-origin-when-cross-origin\"> to the page head.",
        ),
        CheckId::InsecureForm => (
            "What a visitor types into this form goes over plain HTTP, where it can be read on the way. Browsers warn visitors before they send it.",
            "Serve the page over HTTPS and make every form's action an https:// address (or a relative one on an HTTPS page).",
        ),
        CheckId::UnsafeCrossOriginLinks => (
            "A link that opens another site in a new tab can, in older browsers, let that site change your page behind the visitor's back.",
            "Add rel=\"noopener\" (or rel=\"noopener noreferrer\") to links with target=\"_blank\" that go to other sites.",
        ),
        CheckId::ProtocolRelativeUrls => (
            "Addresses that start with // load over plain HTTP when the page is opened over HTTP, and are an old pattern that is no longer needed.",
            "Write these addresses out with https:// in full.",
        ),
        CheckId::TitleTooWide => (
            "Search results show about 561 pixels of a title on desktop, so the end of this one is cut off with an ellipsis.",
            "Shorten the title, with the most important words first. The SERP preview in the URL explorer shows where it gets cut.",
        ),
        CheckId::DescriptionTooWide => (
            "Search results show about 985 pixels of a description on desktop (around two lines), so the rest is cut off.",
            "Shorten the description so its main point fits in the first two lines. The SERP preview in the URL explorer shows where it gets cut.",
        ),
        CheckId::TitleSameAsH1 => (
            "The title and the main heading say exactly the same thing, which misses a chance to describe the page in a second way.",
            "Optional: make the title the search-result version (key words first, maybe your brand at the end) and keep the heading written for the reader.",
        ),
        CheckId::DescriptionMultiple => (
            "The page has more than one meta description, so search engines have to guess which one to use.",
            "Keep one <meta name=\"description\"> in the page head. A plugin or theme often adds a second one; turn one of them off.",
        ),
        CheckId::TitleOutsideHead => (
            "The title tag sits in the visible part of the page instead of the head, where browsers and search engines may not read it as the page's title.",
            "Move the <title> into the <head>. Something before it (often a script or tag that belongs in the body) can end the head early.",
        ),
        CheckId::DescriptionOutsideHead => (
            "The meta description sits in the visible part of the page instead of the head, where search engines don't read it.",
            "Move the <meta name=\"description\"> into the <head>. Something before it (often a tag that belongs in the body) can end the head early.",
        ),
        CheckId::H1TooLong => (
            "A main heading this long is hard to take in at a glance and usually tries to say too much.",
            "Keep the H1 to a short statement of what the page is about, up to about 70 characters, and move the rest into the text below it.",
        ),
        CheckId::H2Missing => (
            "Subheadings break the page into sections that readers can scan and that search and AI tools use to understand and quote it.",
            "Add H2 subheadings for the main sections of the page.",
        ),
        CheckId::H2Duplicate => (
            "These pages have exactly the same set of H2 subheadings, which usually means they say the same thing or share one template's text.",
            "Give each page section headings that fit its own content, or merge pages that cover the same thing. A shared block's heading (a sidebar or newsletter box) is fine as long as each page also has headings of its own.",
        ),
        CheckId::H2TooLong => (
            "Subheadings this long are hard to scan and read more like paragraphs.",
            "Keep each H2 short, up to about 70 characters, and move the detail into the text below it.",
        ),
        CheckId::HeadingsOutOfOrder => (
            "Headings work like an outline. Skipping a level (an H1 followed by an H3) or putting headings before the H1 makes the page harder to follow for screen readers and for search and AI tools.",
            "Start the page's headings with the H1 and go down one level at a time (H1, H2, H3). Use CSS to change how a heading looks instead of picking a level for its size.",
        ),
        CheckId::SchemaTypeUnknown => (
            "The page's structured data names a type that Schema.org doesn't have (often a typo or wrong capital letter, like 'product' for 'Product'), so search engines don't know what the item is and ignore it.",
            "Open the page in the URL explorer: its Structured data tab names the type and suggests the right spelling. Change it in your theme, plugin or page template to the exact Schema.org type name.",
        ),
        CheckId::SchemaPropertyUnknown => (
            "The structured data uses a property that Schema.org doesn't define for that kind of item (or at all), so search engines skip that piece of information.",
            "Open the page's Structured data tab in the URL explorer to see which property and item. Fix the spelling, move the property to the item it belongs to (opening hours belong on a local business, not on an organization), or remove it.",
        ),
        CheckId::RichResultMissingRequired => (
            "The page's markup is for a Google rich result (stars, prices, breadcrumbs, recipes, events, jobs) but leaves out something Google requires, so the page can't get that rich result.",
            "Open the page's Structured data tab in the URL explorer: it lists each missing property and what the page loses without it. Add them in your theme, shop or SEO plugin settings, then check the page in Google's Rich Results Test.",
        ),
        CheckId::RichResultMissingRecommended => (
            "The page can already get its rich result, but leaves out properties Google recommends, so the result shows less (no rating, no date, no image) than it could.",
            "Optional: open the page's Structured data tab in the URL explorer to see which properties are suggested, and add the ones that are true for the page. Don't add values that aren't on the page.",
        ),
        CheckId::StructuredDataUnreadable => (
            "Part of the page's structured data is written in a way search engines can't read (JSON-LD without @context, Microdata with an incomplete itemtype or an itemprop outside any item), so it is ignored.",
            "Open the page's Structured data tab in the URL explorer to see the exact markup. Add \"@context\": \"https://schema.org\" to JSON-LD, use full addresses like https://schema.org/Product in itemtype, and put each itemprop inside the element that has itemscope.",
        ),
        CheckId::CanonicalMultiple => (
            "The page has more than one canonical tag. They point to the same URL today, but a later edit to only one of them would leave search engines with two answers.",
            "Keep one <link rel=\"canonical\"> in the <head>. Two usually come from the theme and an SEO plugin both adding one; turn one of them off.",
        ),
        CheckId::CanonicalConflicting => (
            "The page's canonical tags point to different URLs. When they disagree, search engines may ignore all of them and pick the canonical themselves.",
            "Keep one <link rel=\"canonical\"> that points to the right URL and remove the others. Check the theme, SEO plugin and any tag manager that adds one.",
        ),
        CheckId::CanonicalRelative => (
            "The canonical is written as a relative address (/page). Search engines accept it, but a wrong base tag or a copy of the page on another host can make it point somewhere you didn't mean.",
            "Write the canonical as a full address, with https:// and the host, such as https://example.com/page.",
        ),
        CheckId::CanonicalFragment => (
            "Search engines ignore everything after # in an address, so a canonical with a #fragment points to the page without it, which is rarely what was meant.",
            "Remove the # and what follows it from the canonical URL.",
        ),
        CheckId::CanonicalOutsideHead => (
            "The canonical tag comes after the body has started, and search engines only read it in the head, so it is ignored.",
            "Move <link rel=\"canonical\"> into the <head>. Something before it (often a script, image or tag that belongs in the body) can end the head early.",
        ),
        CheckId::CanonicalHeaderMismatch => (
            "The HTTP Link header names one canonical and the HTML names another. With two answers, search engines may ignore both.",
            "Make the Link header and the <link rel=\"canonical\"> name the same URL, or remove one of them. The header usually comes from the server, CDN or a plugin.",
        ),
        CheckId::CanonicalChain => (
            "The canonical points to a page whose own canonical points somewhere else. Search engines may not follow the chain to its end and can pick the wrong page.",
            "Point the canonical straight at the final URL, the one whose canonical points to itself.",
        ),
        CheckId::HreflangXDefaultMissing => (
            "Without an x-default entry, visitors whose language none of your versions match get whichever version search engines choose.",
            "Add <link rel=\"alternate\" hreflang=\"x-default\" href=\"…\"> to each page of the set, pointing to the version for everyone else (often the language picker or the main version).",
        ),
        CheckId::HreflangDuplicate => (
            "The same language code points to two different URLs, so search engines can't tell which one to show and may ignore both.",
            "Keep one hreflang entry per language and region, and point it to the right URL.",
        ),
        CheckId::HreflangLangMismatch => (
            "The page's hreflang entry for itself names a different language from its <html lang>, so one of them is wrong.",
            "Make the page's own hreflang code and its <html lang> attribute name the same language, the one the page is written in.",
        ),
        CheckId::HreflangReturnCodeMismatch => (
            "This page lists another page under one language, but that page lists itself under a different one. Search engines need the codes to match before they use the pair.",
            "Use the same language code for each URL on every page of the set. The code a page gives itself is usually the right one.",
        ),
        CheckId::PaginationMultiple => (
            "The page has more than one rel next or rel prev link, pointing to different pages, so the order of the series is unclear.",
            "Keep one <link rel=\"next\"> and one <link rel=\"prev\"> per page, pointing to the pages right after and before it.",
        ),
        CheckId::PaginationToBroken => (
            "A rel next or prev link points to a page that is broken, redirects or is set to noindex, which breaks the series.",
            "Point rel next and prev to the live, indexable pages of the series, or remove the link on the last and first page.",
        ),
        CheckId::PaginationCanonicalToFirst => (
            "A later page of a series points its canonical to the first page, so search engines may skip the items listed only on the later pages.",
            "Give each page of the series a canonical to itself (page 2 to page 2). Point them all to one page only if it is a view-all page that lists everything.",
        ),
        CheckId::OgIncomplete => (
            "Shared links fall back on guesses for what is missing, so the preview can show the wrong address, type or text.",
            "Add og:url (the page's canonical URL), og:type (website or article) and og:description to each page.",
        ),
        CheckId::OgUrlMismatch => (
            "The og:url names a different URL from the canonical, so shares and likes can be counted for another URL.",
            "Set og:url to the same URL as the page's canonical.",
        ),
        CheckId::OgDuplicate => (
            "An Open Graph tag that should appear once (og:title, og:description, og:url or og:type) appears more than once, and sharing sites may pick the wrong one.",
            "Keep one of each. Two sets usually come from the theme and an SEO plugin both adding them; turn one of them off.",
        ),
        CheckId::TwitterCardMissing => (
            "Without a twitter:card tag, X may show a plain link or a small preview instead of a card.",
            "Add <meta name=\"twitter:card\" content=\"summary_large_image\"> to each page. X reads the title, description and image from the Open Graph tags.",
        ),
        CheckId::TwitterCardInvalid => (
            "X only knows the card types summary, summary_large_image, app and player, so this one is ignored.",
            "Set twitter:card to summary_large_image (a large picture) or summary (a small one).",
        ),
        CheckId::OgImageInsecure => (
            "Sharing sites need a full https:// address for the picture. A relative or plain http:// address may show no picture at all.",
            "Write og:image as a full address starting with https://, such as https://example.com/images/share.png.",
        ),
        CheckId::NofollowPage => (
            "The page tells search engines not to follow any of its links, so the pages it links to get no credit from it and may be found later or not at all.",
            "Remove nofollow (or none) from the robots meta tag or X-Robots-Tag header, unless the page really should pass nothing on. Use rel=\"nofollow\" on single links instead.",
        ),
        CheckId::Noarchive => (
            "Google ignores noarchive, but Bing reads it as a request to keep the page out of Copilot and other AI answers, while it stays in search results.",
            "Remove noarchive from the robots meta tag or X-Robots-Tag header if the page should appear in AI answers.",
        ),
        CheckId::Nosnippet => (
            "Search results show no text from the page, and Google and Bing leave it out of AI answers, which usually means fewer clicks.",
            "Remove nosnippet from the robots meta tag or X-Robots-Tag header. To hide only part of the page, wrap that part in data-nosnippet.",
        ),
        CheckId::MaxSnippetZero => (
            "max-snippet:0 allows no text in search results, which works like nosnippet and keeps the page out of Google's AI answers.",
            "Remove max-snippet:0, or set a length such as max-snippet:160 or max-snippet:-1 (no limit).",
        ),
        CheckId::UnavailableAfterPast => (
            "The page's unavailable_after date has passed, so Google stops showing it in search results.",
            "Remove unavailable_after from the robots meta tag or X-Robots-Tag header, or set a date in the future if the page should still expire.",
        ),
        CheckId::MetaRefresh => (
            "The page reloads itself with a meta refresh. Visitors lose their place, screen readers start again and the page is fetched over and over.",
            "Remove the <meta http-equiv=\"refresh\"> and update the content with a script instead, if it needs updating at all.",
        ),
        CheckId::MetaRefreshRedirect => (
            "The page sends visitors on with a meta refresh. Search engines treat it like a slow redirect at best, and it is a poor experience.",
            "Replace the meta refresh with a 301 redirect on the server, and update the links that point to this page.",
        ),
        CheckId::RobotsMetaOutsideHead => (
            "The robots meta tag comes after the body has started. Search engines expect it in the head and may not apply it.",
            "Move <meta name=\"robots\"> into the <head>. Something before it (often a script or tag that belongs in the body) can end the head early.",
        ),
        CheckId::RobotsConflict => (
            "The robots meta tag and the X-Robots-Tag header say opposite things (index and noindex, or follow and nofollow). Search engines follow the stricter one.",
            "Decide what the page should say and make the meta tag and the header agree, or remove one of them. The header usually comes from the server, CDN or a plugin.",
        ),
        CheckId::RenderTitleChanged => (
            "The title in the HTML as served is not the one the page shows once its JavaScript runs. Crawlers that don't run scripts, and Google before it renders, see the first one.",
            "Put the final title in the HTML the server sends (server-side rendering or prerendering), and keep scripts from replacing it.",
        ),
        CheckId::RenderH1Changed => (
            "The H1 in the HTML as served differs from the one shown after JavaScript runs, or only exists after it.",
            "Render the page's main heading on the server so the HTML as served already has it.",
        ),
        CheckId::RenderCanonicalChanged => (
            "JavaScript adds, removes or changes the canonical. Search engines may use the one in the HTML as served, so the two can disagree about which address to index.",
            "Set the canonical once, in the HTML the server sends, and don't change it from scripts.",
        ),
        CheckId::RenderRobotsChanged => (
            "JavaScript adds, removes or changes the robots meta tag. A noindex in the HTML as served can keep the page out even if a script removes it later.",
            "Set the robots meta tag on the server, with the value you want indexed, and don't change it from scripts.",
        ),
        CheckId::RenderContentJsOnly => (
            "Most of the page's text appears only after JavaScript runs. AI crawlers and other bots that don't run scripts see a nearly empty page.",
            "Server-side render or prerender the page's main content, so it is in the HTML as served.",
        ),
        CheckId::RenderLinksJsOnly => (
            "Many internal links exist only after JavaScript runs, so crawlers that don't run scripts can't follow them to your other pages.",
            "Render navigation and in-content links as plain <a href> elements in the HTML the server sends.",
        ),
        CheckId::RenderEmptyShell => (
            "The HTML as served is an empty app shell: the page's content only exists once JavaScript runs, so bots that don't run scripts see nothing.",
            "Use server-side rendering, static generation or prerendering for this page, so its content is in the HTML as served.",
        ),
        CheckId::RenderResourcesBlocked => (
            "robots.txt blocks scripts or stylesheets on your own site that the page loads. Google doesn't fetch them either, so it may render the page without them.",
            "Allow the script and stylesheet paths in robots.txt (for example Allow: /assets/), and keep blocking only what should not be crawled.",
        ),
        CheckId::PolicyAddress => (
            "Your site policy names one preferred address; other forms split signals and cost a redirect hop.",
            "301-redirect every other host and trailing-slash form to the preferred one, and point canonicals and internal links straight at it.",
        ),
        CheckId::PolicyIndexMismatch => (
            "Your site policy says these pages should be indexed, or kept out, and they aren't.",
            "Add noindex to pages to keep out; remove noindex or the robots.txt block from pages to index. Or change the rule on the Site policy screen.",
        ),
        CheckId::PolicyKeepOutPartial => (
            "robots.txt stops crawling, not indexing: search engines can still list these URLs from links.",
            "Allow crawling these URLs in robots.txt and add a noindex tag or X-Robots-Tag header.",
        ),
        CheckId::PolicyParamCanonical => (
            "URLs that differ only by a parameter that doesn't change the page compete with the clean URL.",
            "Point each one's canonical at the URL without the parameter (keep the pagination parameter).",
        ),
        CheckId::MustWorkFailed => (
            "Your site policy says this page must always work, and on this crawl it didn't.",
            "Make the page answer 200 without noindex, or take it off the must-work list if it moved for good.",
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use codoseo_core::output::StopReason;
    use codoseo_core::report::CrawlSummary;
    use codoseo_geo::score::{Outcome, geo_score};

    fn stored(counts: &[(&str, u32)], geo: Option<GeoScore>) -> StoredSummary {
        StoredSummary {
            stop_reason: StopReason::Completed,
            report_summary: CrawlSummary {
                pages: 100,
                ..Default::default()
            },
            counts: counts.iter().map(|(s, n)| ((*s).to_owned(), *n)).collect(),
            excluded: Default::default(),
            geo,
            checks_through: Some(CheckId::LAST.bit()),
        }
    }

    fn geo(fail: &[GeoCheck]) -> GeoScore {
        let outcomes: Vec<(GeoCheck, Outcome)> = GeoCheck::ALL
            .into_iter()
            .filter(|c| !matches!(c, GeoCheck::ContentSignals | GeoCheck::MarkdownNegotiation))
            .map(|c| {
                (
                    c,
                    if fail.contains(&c) {
                        Outcome::Fail {
                            severity: c.nominal(),
                            share: 1.0,
                        }
                    } else {
                        Outcome::Pass
                    },
                )
            })
            .collect();
        geo_score(&outcomes).unwrap()
    }

    #[test]
    fn new_and_fixed_compare_with_the_previous_crawl() {
        let before = stored(
            &[("http_4xx", 3), ("title_missing", 2)],
            Some(geo(&[GeoCheck::BotsBlocked])),
        );
        let after = stored(
            &[("http_4xx", 1), ("http_5xx", 1), ("from_the_future", 1)],
            Some(geo(&[GeoCheck::LlmsTxt])),
        );
        let d = diff_checks(Some(&before), Some(&after));
        assert_eq!(d.new_seo, BTreeSet::from([CheckId::Http5xx]));
        assert_eq!(d.new_geo, BTreeSet::from([GeoCheck::LlmsTxt]));
        assert_eq!(
            d.fixed,
            vec![
                "Title is missing".to_owned(),
                "AI search bots can reach your pages".to_owned()
            ]
        );
        // The first crawl: nothing is new, nothing fixed.
        assert_eq!(diff_checks(None, Some(&after)), CheckDiff::default());
        // Without a GEO breakdown on either side, only the SEO checks compare.
        let old = stored(&[("http_4xx", 3)], None);
        let d = diff_checks(Some(&old), Some(&after));
        assert!(d.new_geo.is_empty());
        assert!(d.fixed.is_empty());
        assert_eq!(d.new_seo, BTreeSet::from([CheckId::Http5xx]));
    }

    #[test]
    fn a_check_added_since_the_previous_crawl_is_not_new() {
        // The previous crawl was stored before crawls recorded the checks they ran.
        let mut before = stored(&[("http_4xx", 3)], None);
        before.checks_through = None;
        let after = stored(
            &[("http_4xx", 3), ("hsts_missing", 90), ("http_5xx", 1)],
            None,
        );
        let d = diff_checks(Some(&before), Some(&after));
        assert_eq!(d.new_seo, BTreeSet::from([CheckId::Http5xx]));
        // Once a crawl has run it, the check is compared like any other.
        let before = stored(&[("http_4xx", 3)], None);
        let d = diff_checks(Some(&before), Some(&after));
        assert_eq!(
            d.new_seo,
            BTreeSet::from([CheckId::Http5xx, CheckId::HstsMissing])
        );
    }

    #[test]
    fn every_check_has_its_texts() {
        for id in CheckId::ALL {
            let (why, fix) = seo_hint(id);
            assert!(!why.is_empty() && !fix.is_empty(), "{id:?}");
            for text in [why, fix, def(id).title] {
                assert!(!text.contains('\u{2014}'), "{id:?}: no em dash in {text:?}");
            }
        }
    }

    #[test]
    fn a_geo_check_reading_an_seo_check_is_left_to_the_seo_row() {
        let before = stored(
            &[("title_missing", 2)],
            Some(geo(&[GeoCheck::TitleMissing])),
        );
        let after = stored(&[], Some(geo(&[])));
        let d = diff_checks(Some(&before), Some(&after));
        assert_eq!(d.fixed, vec!["Title is missing".to_owned()]);
    }

    fn list(current: &StoredSummary, previous: Option<&StoredSummary>) -> FixList {
        fix_list(FixInput {
            base: "/s/x",
            demo: false,
            crawl_id: uuid::Uuid::nil(),
            current: Some(current),
            previous,
            seo_passed: 41,
            seo_total: 44,
            examples: &HashMap::from([(
                CheckId::Http4xx,
                vec!["https://example.com/gone".to_owned()],
            )]),
            thresholds: Thresholds::DEFAULT,
            ai: None,
        })
    }

    #[test]
    fn the_list_groups_by_svss_band_and_ranks_by_score() {
        let prev = stored(&[("http_4xx", 2)], None);
        let cur = stored(
            &[
                ("og_missing", 40),
                ("http_4xx", 2),
                ("description_missing", 9),
                ("title_missing", 3),
                ("links_to_broken", 1),
            ],
            None,
        );
        let l = list(&cur, Some(&prev));
        assert_eq!(l.total, 5);
        assert_eq!((l.urgent, l.seo, l.ai), (1, 5, 0));
        let slugs: Vec<&str> = l.groups.iter().map(FixGroup::slug).collect();
        assert_eq!(slugs, ["high", "medium", "low"]);
        // Inside a band the higher score comes first, whatever the page counts.
        let low: Vec<&str> = l.groups[2].rows.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(
            low,
            [
                "fx-seo-links_to_broken",
                "fx-seo-description_missing",
                "fx-seo-og_missing"
            ]
        );
        let scores: Vec<String> = l.groups[2]
            .rows
            .iter()
            .map(|r| r.svss.to_string())
            .collect();
        assert_eq!(scores, ["3.8", "2.4", "1.0"]);
        let gone = &l.groups[1].rows[0];
        assert_eq!(gone.id, "fx-seo-http_4xx");
        assert_eq!(gone.svss.to_string(), "6.8");
        assert!(
            gone.svss_tip.starts_with("SVSS 6.8 Medium: SVSS:1.0/IX:B/"),
            "{}",
            gone.svss_tip
        );
        assert!(gone.svss_tip.contains("SEO points"), "{}", gone.svss_tip);
        assert!(!gone.fresh, "failing on the previous crawl too");
        assert!(l.groups[0].rows.iter().all(|r| r.fresh));
        assert!(l.groups[2].rows.iter().all(|r| r.fresh));
        assert_eq!(
            gone.urls,
            vec![("/gone".to_owned(), "https://example.com/gone".to_owned())]
        );
        assert_eq!(
            gone.all_href.as_deref(),
            Some("/s/x/explorer?filter=check:http_4xx")
        );
        assert!(gone.prompt.contains("https://example.com/gone"));
        assert!(l.all_prompts.contains("Issue: Page returns a 4xx error"));
        // The broken link fails, so it's not among the passing facts.
        assert_eq!(l.passing, vec!["0 server errors", "Sitemap OK"]);
        assert_eq!((l.checks_passed, l.checks_total), (41, 44));
    }

    #[test]
    fn a_clean_crawl_is_all_clear() {
        let l = list(&stored(&[], None), None);
        assert!(l.is_clear());
        assert!(l.groups.is_empty());
        assert_eq!(l.passing.len(), 3);
    }

    #[test]
    fn every_check_has_a_hint() {
        for d in codoseo_checks::CHECKS.iter() {
            let (why, fix) = seo_hint(d.id);
            assert!(!why.is_empty() && !fix.is_empty(), "{:?}", d.id);
        }
    }
}
