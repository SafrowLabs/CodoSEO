//! The site audit's Accessibility section: the accessibility score and the checks behind it,
//! apart from the SEO and AI fix list. These are automated checks of the raw HTML that find some
//! common problems; the section says so, and never that a site is accessible.
//!
//! Built from what the route loaded, with no database access, like the fix list.

use std::collections::HashMap;

use codoseo_checks::accessibility::{SCORE_CHECKS, label, wcag};
use codoseo_checks::{AccessibilityScore, Thresholds, accessibility_score, title_for};
use codoseo_core::check::CheckId;
use codoseo_store::crawls::StoredSummary;

use crate::fmt;
use crate::routes::ai_access::path_of;
use crate::routes::audit_fix::{URLS_SHOWN, known_counts, seo_hint, seo_prompt};

/// Pages listed with their example elements, per check.
pub const ELEMENT_PAGES: usize = 3;

/// The example elements behind each check: per check, pages with the elements found on them.
pub type A11yExamples = HashMap<CheckId, Vec<(String, Vec<String>)>>;

/// One failing check.
pub struct A11yRow {
    /// The row's element id (`a11y-a11y_link_unnamed`).
    pub id: String,
    pub title: String,
    /// `WCAG 2.2: 4.1.2 Name, Role, Value`
    pub wcag: String,
    /// `On 12 of 40 pages. Why it matters.`
    pub evidence: String,
    /// Not failing on the previous crawl, which ran the check.
    pub fresh: bool,
    /// `+3.3 pts`
    pub gain: String,
    pub gain_tip: String,
    pub fix: String,
    pub prompt: String,
    /// `12 pages`
    pub pages: String,
    /// The URL chips, `(path, full URL)`.
    pub urls: Vec<(String, String)>,
    pub more: bool,
    /// Pages with the elements found on them, `(path, [start tag])`.
    pub elements: Vec<(String, Vec<String>)>,
    /// Every page in the URL explorer; `None` on the demo.
    pub all_href: Option<String>,
    /// This check's pages as a download, `(CSV, Excel)`; `None` on the demo.
    pub export: Option<(String, String)>,
}

pub struct A11ySection {
    pub score: u8,
    pub passed: u16,
    pub total: u16,
    /// The failing checks, most points first.
    pub rows: Vec<A11yRow>,
    /// The labels of the checks that pass.
    pub passing: Vec<&'static str>,
}

/// What the section is drawn from.
pub struct A11yInput<'a> {
    pub base: &'a str,
    pub demo: bool,
    pub current: &'a StoredSummary,
    pub previous: Option<&'a StoredSummary>,
    /// Example URLs per failing check.
    pub examples: &'a HashMap<CheckId, Vec<String>>,
    pub elements: &'a A11yExamples,
    pub thresholds: Thresholds,
}

/// A stored crawl's accessibility score; `None` for a crawl from before the checks.
pub fn score_of(s: &StoredSummary) -> Option<AccessibilityScore> {
    s.ran(CheckId::A11yLangMissing)
        .then(|| accessibility_score(&known_counts(s), s.report_summary.pages))
}

/// The section; `None` for a crawl from before the accessibility checks.
pub fn section(input: A11yInput<'_>) -> Option<A11ySection> {
    let s = input.current;
    let score = score_of(s)?;
    let pages = s.report_summary.pages;
    let was_failing = |id: CheckId| -> Option<bool> {
        let prev = input.previous?;
        prev.ran(id)
            .then(|| known_counts(prev).iter().any(|(c, _)| *c == id))
    };
    let rows = score
        .failing()
        .into_iter()
        .map(|c| {
            let id = c.check;
            let n = c.pages;
            let title = title_for(id, &input.thresholds).into_owned();
            let (why, fix) = seo_hint(id);
            // The row names the criterion on a line of its own.
            let why = why.split(" WCAG 2.2:").next().unwrap_or(why);
            let evidence = format!("On {} of {}. {why}", fmt::thousands(n), fmt::pages(pages));
            let urls: Vec<(String, String)> = input
                .examples
                .get(&id)
                .map(|v| {
                    v.iter()
                        .take(URLS_SHOWN)
                        .map(|u| (path_of(u), u.clone()))
                        .collect()
                })
                .unwrap_or_default();
            let elements: Vec<(String, Vec<String>)> = input
                .elements
                .get(&id)
                .map(|v| {
                    v.iter()
                        .take(ELEMENT_PAGES)
                        .map(|(u, html)| (path_of(u), html.clone()))
                        .collect()
                })
                .unwrap_or_default();
            let with_criterion = format!("{evidence} WCAG 2.2: {}.", wcag(id));
            let mut prompt = seo_prompt(&title, &with_criterion, fix, &urls, n);
            if !elements.is_empty() {
                prompt.push_str("\nElements found:\n");
                for (path, html) in &elements {
                    for h in html {
                        prompt.push_str(&format!("- {path}: {h}\n"));
                    }
                }
            }
            A11yRow {
                id: format!("a11y-{}", id.slug()),
                title,
                wcag: format!("WCAG 2.2: {}", wcag(id)),
                evidence,
                fresh: was_failing(id) == Some(false),
                gain: format!("+{:.1} pts", c.points_regained),
                gain_tip: format!(
                    "Fixing this gives back {:.1} accessibility points",
                    c.points_regained
                ),
                fix: fix.to_owned(),
                prompt,
                pages: fmt::pages(n),
                more: n as usize > urls.len(),
                urls,
                elements,
                all_href: (!input.demo)
                    .then(|| format!("{}/explorer?filter=check:{}", input.base, id.slug())),
                export: (!input.demo).then(|| {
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
            }
        })
        .collect();
    let passing = SCORE_CHECKS
        .iter()
        .filter(|id| score.checks.iter().any(|c| c.check == **id && c.pages == 0))
        .map(|id| label(*id))
        .collect();
    Some(A11ySection {
        score: score.score,
        passed: score.checks_passed,
        total: score.checks_total,
        rows,
        passing,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use codoseo_core::output::StopReason;
    use codoseo_core::report::CrawlSummary;

    fn stored(counts: &[(&str, u32)], through: Option<u8>) -> StoredSummary {
        StoredSummary {
            stop_reason: StopReason::Completed,
            report_summary: CrawlSummary {
                pages: 10,
                ..Default::default()
            },
            counts: counts.iter().map(|(s, n)| ((*s).to_owned(), *n)).collect(),
            excluded: Default::default(),
            geo: None,
            checks_through: through,
        }
    }

    fn build<'a>(
        current: &'a StoredSummary,
        previous: Option<&'a StoredSummary>,
        examples: &'a HashMap<CheckId, Vec<String>>,
        elements: &'a A11yExamples,
    ) -> Option<A11ySection> {
        section(A11yInput {
            base: "/s/x",
            demo: false,
            current,
            previous,
            examples,
            elements,
            thresholds: Thresholds::DEFAULT,
        })
    }

    #[test]
    fn a_crawl_from_before_the_checks_has_no_section() {
        let old = stored(&[("title_missing", 1)], Some(CheckId::NearDuplicate.bit()));
        assert!(build(&old, None, &HashMap::new(), &HashMap::new()).is_none());
        assert!(score_of(&old).is_none());
        let old = stored(&[], None);
        assert!(score_of(&old).is_none());
    }

    #[test]
    fn failing_checks_come_with_their_criterion_pages_and_elements() {
        let last = Some(CheckId::LAST.bit());
        let cur = stored(
            &[
                ("title_missing", 3),
                ("a11y_link_unnamed", 10),
                ("images_missing_alt", 2),
                ("a11y_lang_missing", 1),
            ],
            last,
        );
        let prev = stored(&[("a11y_link_unnamed", 4)], last);
        let examples =
            HashMap::from([(CheckId::A11yLinkUnnamed, vec!["https://e.com/a".to_owned()])]);
        let elements: A11yExamples = HashMap::from([(
            CheckId::A11yLinkUnnamed,
            vec![(
                "https://e.com/a".to_owned(),
                vec!["<a href=\"/cart\">".to_owned()],
            )],
        )]);
        let s = build(&cur, Some(&prev), &examples, &elements).unwrap();
        assert_eq!((s.passed, s.total), (7, 10));
        // 100 - 10 - (10 x 0.4) - (10 x 0.325) = 82.75
        assert_eq!(s.score, 83);
        let ids: Vec<&str> = s.rows.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(
            ids,
            [
                "a11y-a11y_link_unnamed",
                "a11y-images_missing_alt",
                "a11y-a11y_lang_missing"
            ]
        );
        let link = &s.rows[0];
        assert!(!link.fresh, "failing before too");
        assert!(s.rows[1].fresh && s.rows[2].fresh);
        assert_eq!(
            link.wcag,
            "WCAG 2.2: 2.4.4 Link Purpose (In Context), 4.1.2 Name, Role, Value"
        );
        assert!(link.evidence.starts_with("On 10 of 10 pages."));
        assert_eq!(link.gain, "+10.0 pts");
        assert_eq!(link.elements[0].0, "/a");
        assert!(link.prompt.contains("/a: <a href=\"/cart\">"));
        assert_eq!(
            link.all_href.as_deref(),
            Some("/s/x/explorer?filter=check:a11y_link_unnamed")
        );
        assert!(
            !s.rows[1].evidence.contains("WCAG"),
            "{}",
            s.rows[1].evidence
        );
        assert_eq!(s.rows[1].wcag, "WCAG 2.2: 1.1.1 Non-text Content");
        assert!(link.prompt.contains("WCAG 2.2: 2.4.4"));
        assert!(s.passing.contains(&"Zoom is allowed"));
        assert!(!s.passing.contains(&"Links have readable text"));
    }

    #[test]
    fn nothing_here_claims_a_site_is_accessible() {
        for id in SCORE_CHECKS {
            let (why, fix) = seo_hint(id);
            for text in [why, fix, label(id)] {
                let lower = text.to_lowercase();
                assert!(
                    !lower.contains("compliant") && !lower.contains("is accessible"),
                    "{id:?}: {text}"
                );
                assert!(!text.contains('\u{2014}'), "{id:?}: no em dash in {text}");
            }
        }
    }
}
