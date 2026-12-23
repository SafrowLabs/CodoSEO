//! A difference between two crawls of the same site.

use serde::{Deserialize, Serialize};
use url::Url;

use crate::check::Severity;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChangeKind {
    NewUrl,
    RemovedUrl,
    StatusChanged,
    BecameNoindex,
    TitleChanged,
    TitleRemoved,
    CanonicalChanged,
    RedirectChainGrew,
    RobotsTxtChanged,
    SitemapShrank,
    ErrorSpike,
    SiteMoved,
    /// AI search or answer bots the owner wants are kept out (robots.txt), or robots.txt fails.
    AiBotBlocked,
    /// Page markup (nosnippet, noarchive, ...) takes pages out of an engine's AI answers.
    AiAnswersRestricted,
    /// A bot the owner wants blocked can still crawl the site.
    AiBlockNotApplied,
    /// An AI access incident is gone.
    AiIssueResolved,
    /// The site's declared AI preferences (Content-Signal, Content-Usage, TDM) changed.
    AiPreferencesChanged,
    /// A synthetic fetch with an AI bot's user agent was blocked, challenged, diverted or
    /// degraded where CodoSEObot's own fetch was not.
    AiFetchBlocked,
    /// A page's content is missing from its server-rendered HTML, which AI crawlers read.
    AiContentMissing,
    /// The llms.txt the site adopted stopped serving (5xx, 429 or no answer); with `after`
    /// `resolved`, it serves again or was removed on purpose.
    AiLlmsTxtUnavailable,
    /// A page the site policy says must always work (a must-work path, a starred page or the home
    /// page) did not answer 200 or was not indexable. Recorded on every crawl it keeps failing.
    MustWorkFailed,
    /// A page other pages of the site link to stopped answering (4xx, 5xx or no response), or
    /// was first seen that way. `before` is the status it had, empty when the page is new.
    BrokenLink,
    /// The meta description is different (added, removed or reworded).
    DescriptionChanged,
    /// The first H1 is different (added, removed or reworded).
    H1Changed,
    /// The page is listed in the sitemap and was not on the earlier crawl.
    AddedToSitemap,
    /// A Core Web Vital of a main page passed and now fails, on two page speed tests in a row
    /// (`codoseo_core::pagespeed::speed_alerts`).
    SpeedVitalFailed,
    /// A main page's Lighthouse Performance score dropped by 10 points or more, on two page
    /// speed tests in a row.
    SpeedPerformanceDropped,
    /// A page the owner listed as linking to the site no longer does (the link was removed or the
    /// page is gone), on two checks in a row (`codoseo_core::backlink`).
    BacklinkLost,
    /// A listed backlink still exists but counts for less: it turned nofollow, sponsored or UGC,
    /// or its page is now noindex.
    BacklinkWeakened,
    /// A listed page that had no link to the site has one now.
    BacklinkFound,
}

impl ChangeKind {
    /// The stable machine name (`became_noindex`), the same as in the database and in webhooks.
    pub fn slug(self) -> &'static str {
        match self {
            ChangeKind::NewUrl => "new_url",
            ChangeKind::RemovedUrl => "removed_url",
            ChangeKind::StatusChanged => "status_changed",
            ChangeKind::BecameNoindex => "became_noindex",
            ChangeKind::TitleChanged => "title_changed",
            ChangeKind::TitleRemoved => "title_removed",
            ChangeKind::CanonicalChanged => "canonical_changed",
            ChangeKind::RedirectChainGrew => "redirect_chain_grew",
            ChangeKind::RobotsTxtChanged => "robots_txt_changed",
            ChangeKind::SitemapShrank => "sitemap_shrank",
            ChangeKind::ErrorSpike => "error_spike",
            ChangeKind::SiteMoved => "site_moved",
            ChangeKind::AiBotBlocked => "ai_bot_blocked",
            ChangeKind::AiAnswersRestricted => "ai_answers_restricted",
            ChangeKind::AiBlockNotApplied => "ai_block_not_applied",
            ChangeKind::AiIssueResolved => "ai_issue_resolved",
            ChangeKind::AiPreferencesChanged => "ai_preferences_changed",
            ChangeKind::AiFetchBlocked => "ai_fetch_blocked",
            ChangeKind::AiContentMissing => "ai_content_missing",
            ChangeKind::AiLlmsTxtUnavailable => "ai_llms_txt_unavailable",
            ChangeKind::MustWorkFailed => "must_work_failed",
            ChangeKind::BrokenLink => "broken_link",
            ChangeKind::DescriptionChanged => "description_changed",
            ChangeKind::H1Changed => "h1_changed",
            ChangeKind::AddedToSitemap => "added_to_sitemap",
            ChangeKind::SpeedVitalFailed => "speed_vital_failed",
            ChangeKind::SpeedPerformanceDropped => "speed_performance_dropped",
            ChangeKind::BacklinkLost => "backlink_lost",
            ChangeKind::BacklinkWeakened => "backlink_weakened",
            ChangeKind::BacklinkFound => "backlink_found",
        }
    }

    /// What a person reads in an alert or the settings grid.
    pub fn label(self) -> &'static str {
        match self {
            ChangeKind::NewUrl => "New URL",
            ChangeKind::RemovedUrl => "URL removed",
            ChangeKind::StatusChanged => "Status changed",
            ChangeKind::BecameNoindex => "Became noindex",
            ChangeKind::TitleChanged => "Title changed",
            ChangeKind::TitleRemoved => "Title removed",
            ChangeKind::CanonicalChanged => "Canonical changed",
            ChangeKind::RedirectChainGrew => "Redirect chain grew",
            ChangeKind::RobotsTxtChanged => "robots.txt changed",
            ChangeKind::SitemapShrank => "Sitemap shrank",
            ChangeKind::ErrorSpike => "Error spike (4xx/5xx)",
            ChangeKind::SiteMoved => "Site moved",
            ChangeKind::AiBotBlocked => "AI bot blocked",
            ChangeKind::AiAnswersRestricted => "AI answers restricted",
            ChangeKind::AiBlockNotApplied => "AI block not applied",
            ChangeKind::AiIssueResolved => "AI issue resolved",
            ChangeKind::AiPreferencesChanged => "AI preferences changed",
            ChangeKind::AiFetchBlocked => "AI fetch blocked (synthetic)",
            ChangeKind::AiContentMissing => "Content missing from HTML (AI)",
            ChangeKind::AiLlmsTxtUnavailable => "llms.txt unavailable",
            ChangeKind::MustWorkFailed => "Must-work page failed",
            ChangeKind::BrokenLink => "Broken link",
            ChangeKind::DescriptionChanged => "Meta description changed",
            ChangeKind::H1Changed => "H1 changed",
            ChangeKind::AddedToSitemap => "Added to sitemap",
            ChangeKind::SpeedVitalFailed => "Core Web Vital failing",
            ChangeKind::SpeedPerformanceDropped => "Performance score dropped",
            ChangeKind::BacklinkLost => "Backlink lost",
            ChangeKind::BacklinkWeakened => "Backlink weakened",
            ChangeKind::BacklinkFound => "Backlink found",
        }
    }

    /// The page speed kinds (Google PageSpeed Insights), recorded only on an install with a
    /// PageSpeed Insights key.
    pub fn is_speed(self) -> bool {
        matches!(
            self,
            ChangeKind::SpeedVitalFailed | ChangeKind::SpeedPerformanceDropped
        )
    }

    /// The backlink kinds: `url` is the page on the other site, and they live on the Backlinks
    /// screen, not on a page of the crawl.
    pub fn is_backlink(self) -> bool {
        matches!(
            self,
            ChangeKind::BacklinkLost | ChangeKind::BacklinkWeakened | ChangeKind::BacklinkFound
        )
    }

    /// The AI access kinds (findings of `codoseo-geo` and the declared preferences): they live on
    /// the AI access screen, not on a page of the crawl.
    pub fn is_ai(self) -> bool {
        matches!(
            self,
            ChangeKind::AiBotBlocked
                | ChangeKind::AiAnswersRestricted
                | ChangeKind::AiBlockNotApplied
                | ChangeKind::AiIssueResolved
                | ChangeKind::AiPreferencesChanged
                | ChangeKind::AiFetchBlocked
                | ChangeKind::AiContentMissing
                | ChangeKind::AiLlmsTxtUnavailable
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Change {
    pub kind: ChangeKind,
    pub severity: Severity,
    pub url: Option<Url>,
    pub before: String,
    pub after: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slugs_match_the_serialized_names_and_labels_are_distinct() {
        let all = [
            ChangeKind::NewUrl,
            ChangeKind::RemovedUrl,
            ChangeKind::StatusChanged,
            ChangeKind::BecameNoindex,
            ChangeKind::TitleChanged,
            ChangeKind::TitleRemoved,
            ChangeKind::CanonicalChanged,
            ChangeKind::RedirectChainGrew,
            ChangeKind::RobotsTxtChanged,
            ChangeKind::SitemapShrank,
            ChangeKind::ErrorSpike,
            ChangeKind::SiteMoved,
            ChangeKind::AiBotBlocked,
            ChangeKind::AiAnswersRestricted,
            ChangeKind::AiBlockNotApplied,
            ChangeKind::AiIssueResolved,
            ChangeKind::AiPreferencesChanged,
            ChangeKind::AiFetchBlocked,
            ChangeKind::AiContentMissing,
            ChangeKind::AiLlmsTxtUnavailable,
            ChangeKind::MustWorkFailed,
            ChangeKind::BrokenLink,
            ChangeKind::DescriptionChanged,
            ChangeKind::H1Changed,
            ChangeKind::AddedToSitemap,
            ChangeKind::SpeedVitalFailed,
            ChangeKind::SpeedPerformanceDropped,
            ChangeKind::BacklinkLost,
            ChangeKind::BacklinkWeakened,
            ChangeKind::BacklinkFound,
        ];
        for kind in all {
            assert_eq!(
                serde_json::to_value(kind).unwrap(),
                serde_json::Value::String(kind.slug().to_owned())
            );
        }
        let labels: std::collections::HashSet<_> = all.iter().map(|k| k.label()).collect();
        assert_eq!(labels.len(), all.len());
        // The AI kinds are the `ai_` ones.
        for kind in all {
            assert_eq!(kind.is_ai(), kind.slug().starts_with("ai_"), "{kind:?}");
            assert_eq!(
                kind.is_backlink(),
                kind.slug().starts_with("backlink_"),
                "{kind:?}"
            );
        }
    }
}
