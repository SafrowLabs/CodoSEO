//! The 0-100 accessibility score of a crawl, apart from the SEO health score.
//!
//! It is drawn from automated checks of the raw HTML that find some common problems (WCAG 2.2
//! level AA is the standard each one names). Passing them does not make a site accessible:
//! contrast, keyboard use, focus and much more need a browser or a person to judge, so a manual
//! review is still needed.
//!
//! Ten checks count: the nine [`CheckId::ACCESSIBILITY`] checks and `images_missing_alt`, an SEO
//! check that also counts here (as the GEO score reads a few SEO checks). All are Notices, so
//! each weighs the same: a tenth of the score. A failing check loses
//! `weight x (0.25 + 0.75 x share)`, the SEO score's formula, where `share` is the part of the
//! crawled pages it fails on: one page costs a quarter of its weight, every page all of it. The
//! score is 100 minus everything lost, rounded.
//!
//! The site policy's thresholds and exceptions are not applied here: the counts are the crawl's
//! own (only a policy that switches the alt text check off leaves `images_missing_alt` passing).

use codoseo_core::check::CheckId;
use serde::Serialize;

/// The checks the accessibility score counts, in the order the audit lists them.
pub const SCORE_CHECKS: [CheckId; 10] = [
    CheckId::ImagesMissingAlt,
    CheckId::A11yLinkUnnamed,
    CheckId::A11yButtonUnnamed,
    CheckId::A11yFieldUnlabelled,
    CheckId::A11yLangMissing,
    CheckId::A11yZoomDisabled,
    CheckId::A11yIframeUntitled,
    CheckId::A11yDuplicateIdRef,
    CheckId::A11yTabindexPositive,
    CheckId::A11yRoleInvalid,
];

/// The WCAG 2.2 success criteria a check relates to.
pub fn wcag(id: CheckId) -> &'static str {
    match id {
        CheckId::ImagesMissingAlt => "1.1.1 Non-text Content",
        CheckId::A11yLinkUnnamed => "2.4.4 Link Purpose (In Context), 4.1.2 Name, Role, Value",
        CheckId::A11yButtonUnnamed => "4.1.2 Name, Role, Value",
        CheckId::A11yFieldUnlabelled => "1.3.1 Info and Relationships, 4.1.2 Name, Role, Value",
        CheckId::A11yLangMissing => "3.1.1 Language of Page",
        CheckId::A11yZoomDisabled => "1.4.4 Resize Text",
        CheckId::A11yIframeUntitled => "4.1.2 Name, Role, Value",
        CheckId::A11yDuplicateIdRef => "1.3.1 Info and Relationships",
        CheckId::A11yTabindexPositive => "2.4.3 Focus Order",
        CheckId::A11yRoleInvalid => "4.1.2 Name, Role, Value",
        _ => "",
    }
}

/// A short name for each scored check, as the audit's accessibility section lists them.
pub fn label(id: CheckId) -> &'static str {
    match id {
        CheckId::ImagesMissingAlt => "Images have alt text",
        CheckId::A11yLinkUnnamed => "Links have readable text",
        CheckId::A11yButtonUnnamed => "Buttons have readable text",
        CheckId::A11yFieldUnlabelled => "Form fields have labels",
        CheckId::A11yLangMissing => "Page language is set",
        CheckId::A11yZoomDisabled => "Zoom is allowed",
        CheckId::A11yIframeUntitled => "Iframes have titles",
        CheckId::A11yDuplicateIdRef => "References point at unique ids",
        CheckId::A11yTabindexPositive => "No tabindex above 0",
        CheckId::A11yRoleInvalid => "ARIA roles are valid",
        _ => "",
    }
}

/// One scored check.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct AccessibilityCheck {
    pub check: CheckId,
    /// Pages it fails on; 0 when it passes.
    pub pages: u32,
    /// Score points fixing it alone would give back; 0 when it passes.
    pub points_regained: f64,
}

/// A crawl's accessibility score with its per-check breakdown.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct AccessibilityScore {
    pub score: u8,
    pub checks_passed: u16,
    pub checks_total: u16,
    /// Every scored check, in [`SCORE_CHECKS`] order.
    pub checks: Vec<AccessibilityCheck>,
}

impl AccessibilityScore {
    /// The failing checks, most points first.
    pub fn failing(&self) -> Vec<&AccessibilityCheck> {
        let mut f: Vec<&AccessibilityCheck> = self.checks.iter().filter(|c| c.pages > 0).collect();
        f.sort_by(|a, b| b.points_regained.total_cmp(&a.points_regained));
        f
    }
}

/// The accessibility score of a crawl of `pages` pages whose failing checks are `counts` (the
/// report's counts: every check, SEO ones included, with its affected pages).
pub fn accessibility_score(counts: &[(CheckId, u32)], pages: u32) -> AccessibilityScore {
    let weight = 100.0 / SCORE_CHECKS.len() as f64;
    let checks: Vec<AccessibilityCheck> = SCORE_CHECKS
        .iter()
        .map(|&check| {
            let n = counts
                .iter()
                .find(|(id, _)| *id == check)
                .map_or(0, |&(_, n)| n);
            let share = (f64::from(n) / f64::from(pages.max(1))).min(1.0);
            AccessibilityCheck {
                check,
                pages: n,
                points_regained: if n == 0 {
                    0.0
                } else {
                    weight * (0.25 + 0.75 * share)
                },
            }
        })
        .collect();
    let lost: f64 = checks.iter().map(|c| c.points_regained).sum();
    let failing = checks.iter().filter(|c| c.pages > 0).count();
    AccessibilityScore {
        score: (100.0 - lost).max(0.0).round() as u8,
        checks_passed: (SCORE_CHECKS.len() - failing) as u16,
        checks_total: SCORE_CHECKS.len() as u16,
        checks,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Category, def, health_score};

    #[test]
    fn a_clean_crawl_scores_100() {
        let s = accessibility_score(&[(CheckId::TitleMissing, 3)], 10);
        assert_eq!((s.score, s.checks_passed, s.checks_total), (100, 10, 10));
        assert!(s.failing().is_empty());
    }

    #[test]
    fn each_check_weighs_a_tenth() {
        // One page of ten: a quarter of 10 points plus three quarters of a tenth of them.
        let s = accessibility_score(&[(CheckId::A11yLinkUnnamed, 1)], 10);
        assert_eq!(s.score, 97); // 100 - 10 x (0.25 + 0.075) = 96.75
        assert_eq!(s.checks_passed, 9);
        // Every page: the whole weight.
        let s = accessibility_score(&[(CheckId::A11yLangMissing, 10)], 10);
        assert_eq!(s.score, 90);
        // The SEO alt text check counts here too.
        let s = accessibility_score(
            &[
                (CheckId::ImagesMissingAlt, 10),
                (CheckId::A11yRoleInvalid, 5),
            ],
            10,
        );
        assert_eq!(s.score, 84); // 100 - 10 - 6.25 = 83.75
        assert_eq!(s.failing()[0].check, CheckId::ImagesMissingAlt);
        // Everything failing everywhere is 0.
        let all: Vec<(CheckId, u32)> = SCORE_CHECKS.iter().map(|&c| (c, 4)).collect();
        assert_eq!(accessibility_score(&all, 4).score, 0);
    }

    #[test]
    fn the_accessibility_checks_never_move_the_health_score() {
        let seo = [(CheckId::TitleMissing, 2)];
        let mut both = seo.to_vec();
        both.extend(CheckId::ACCESSIBILITY.iter().map(|&c| (c, 10)));
        assert_eq!(health_score(&seo, 10), health_score(&both, 10));
        assert_eq!(crate::seo_failing(&both), 1);
    }

    #[test]
    fn every_scored_check_names_its_criterion_and_label() {
        for id in SCORE_CHECKS {
            assert!(!wcag(id).is_empty() && !label(id).is_empty(), "{id:?}");
            assert!(def(id).category == Category::Accessibility || id == CheckId::ImagesMissingAlt);
        }
        for id in CheckId::ACCESSIBILITY {
            assert!(SCORE_CHECKS.contains(&id), "{id:?}");
        }
    }
}
