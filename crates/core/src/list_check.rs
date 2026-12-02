//! List checks ("list mode"): the result of fetching exactly the URLs someone listed, usually the
//! old addresses of a site after a migration, to see where each one ends up.
//!
//! A list check is not a crawl. It follows each listed URL's redirects (every hop is kept) but no
//! link on any page, and its results are stored and shown apart from crawls: nothing here feeds
//! the audit, the scores, change detection or alerts.
//!
//! [`Verdict`] says in plain words what happened to one URL; [`ListSummary`] counts them for the
//! line above the results.

use serde::{Deserialize, Serialize};

use crate::page::Indexability;

/// What happened to one listed URL.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    /// Answered 2xx itself, no redirect.
    Ok,
    /// One redirect, then a 2xx page.
    RedirectsToLive,
    /// Two or more redirects, then a 2xx page.
    RedirectChain,
    /// One or more redirects, then an error (or a final 3xx with nowhere to go).
    RedirectsToError,
    /// No redirect, and the answer was not 2xx.
    Broken,
    /// robots.txt keeps the checker away from it.
    BlockedByRobots,
    /// No answer: time out, connection failure, an address that is not allowed, a bad redirect.
    Unreachable,
    /// The redirects lead back to a URL already visited.
    Loop,
    /// The redirects went on past the most we follow.
    TooManyRedirects,
    /// A redirect led to an address too long to follow.
    RedirectTooLong,
    /// Never fetched: the check ran out of time, or the site blocked it and it stopped.
    NotChecked,
}

impl Verdict {
    /// Every verdict, in the order the filter lists them.
    pub const ALL: [Verdict; 11] = [
        Verdict::Ok,
        Verdict::RedirectsToLive,
        Verdict::RedirectChain,
        Verdict::RedirectsToError,
        Verdict::Broken,
        Verdict::Loop,
        Verdict::TooManyRedirects,
        Verdict::RedirectTooLong,
        Verdict::BlockedByRobots,
        Verdict::Unreachable,
        Verdict::NotChecked,
    ];

    pub fn slug(self) -> &'static str {
        match self {
            Verdict::Ok => "ok",
            Verdict::RedirectsToLive => "redirects_to_live",
            Verdict::RedirectChain => "redirect_chain",
            Verdict::RedirectsToError => "redirects_to_error",
            Verdict::Broken => "broken",
            Verdict::BlockedByRobots => "blocked_by_robots",
            Verdict::Unreachable => "unreachable",
            Verdict::Loop => "loop",
            Verdict::TooManyRedirects => "too_many_redirects",
            Verdict::RedirectTooLong => "redirect_too_long",
            Verdict::NotChecked => "not_checked",
        }
    }

    pub fn from_slug(slug: &str) -> Option<Verdict> {
        Verdict::ALL.into_iter().find(|v| v.slug() == slug)
    }

    /// The verdict in plain words. `hops` is the number of redirects, for the chain's label.
    pub fn label(self, hops: usize) -> String {
        match self {
            Verdict::Ok => "OK".to_owned(),
            Verdict::RedirectsToLive => "Redirects to a live page".to_owned(),
            Verdict::RedirectChain => format!("Redirect chain of {hops} hops"),
            Verdict::RedirectsToError => "Redirects to an error".to_owned(),
            Verdict::Broken => "Broken".to_owned(),
            Verdict::BlockedByRobots => "Blocked by robots.txt".to_owned(),
            Verdict::Unreachable => "Could not be fetched".to_owned(),
            Verdict::Loop => "Loop".to_owned(),
            Verdict::TooManyRedirects => "Too many redirects".to_owned(),
            Verdict::RedirectTooLong => "Redirect address too long".to_owned(),
            Verdict::NotChecked => "Not checked".to_owned(),
        }
    }

    /// The name of the verdict as a filter (no count in it).
    pub fn filter_label(self) -> &'static str {
        match self {
            Verdict::Ok => "OK",
            Verdict::RedirectsToLive => "Redirects to a live page",
            Verdict::RedirectChain => "Redirect chains",
            Verdict::RedirectsToError => "Redirects to an error",
            Verdict::Broken => "Broken",
            Verdict::BlockedByRobots => "Blocked by robots.txt",
            Verdict::Unreachable => "Could not be fetched",
            Verdict::Loop => "Loop",
            Verdict::TooManyRedirects => "Too many redirects",
            Verdict::RedirectTooLong => "Redirect address too long",
            Verdict::NotChecked => "Not checked",
        }
    }

    /// Whether the URL ends on a page that answers 2xx.
    pub fn lands_live(self) -> bool {
        matches!(
            self,
            Verdict::Ok | Verdict::RedirectsToLive | Verdict::RedirectChain
        )
    }

    /// `ok`, `warn` or `err`: the tone the screens draw the verdict in.
    pub fn tone(self) -> &'static str {
        match self {
            Verdict::Ok | Verdict::RedirectsToLive => "ok",
            Verdict::RedirectChain | Verdict::BlockedByRobots | Verdict::NotChecked => "warn",
            Verdict::RedirectsToError
            | Verdict::Broken
            | Verdict::Unreachable
            | Verdict::Loop
            | Verdict::TooManyRedirects
            | Verdict::RedirectTooLong => "err",
        }
    }
}

/// How a fetch of a listed URL ended, before it is judged ([`classify`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ending {
    /// A final response with this status, after `hops` redirects.
    Answered { status: u16 },
    /// robots.txt disallows it.
    RobotsBlocked,
    /// The redirects came back to a URL already visited.
    Loop,
    /// More redirects than we follow.
    TooManyRedirects,
    /// A redirect to an address too long to follow.
    RedirectTooLong,
    /// No response.
    Failed,
    /// Never fetched.
    NotChecked,
}

/// The verdict for a URL that took `hops` redirects and ended as `ending`.
pub fn classify(hops: usize, ending: Ending) -> Verdict {
    match ending {
        Ending::NotChecked => Verdict::NotChecked,
        Ending::RobotsBlocked => Verdict::BlockedByRobots,
        Ending::Loop => Verdict::Loop,
        Ending::TooManyRedirects => Verdict::TooManyRedirects,
        Ending::RedirectTooLong => Verdict::RedirectTooLong,
        Ending::Failed => Verdict::Unreachable,
        Ending::Answered { status } => {
            let live = (200..300).contains(&status);
            match (hops, live) {
                (0, true) => Verdict::Ok,
                (0, false) => Verdict::Broken,
                (1, true) => Verdict::RedirectsToLive,
                (_, true) => Verdict::RedirectChain,
                (_, false) => Verdict::RedirectsToError,
            }
        }
    }
}

/// One redirect: the status a URL answered with, and that URL.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hop {
    pub status: u16,
    pub url: String,
}

/// What a list check found for one listed URL.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListResult {
    /// The URL as listed, normalised.
    pub url: String,
    pub verdict: Verdict,
    /// Every redirect on the way, in order; empty when the URL answered itself.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hops: Vec<Hop>,
    /// Where it ended: the URL that gave the final response.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub final_url: Option<String>,
    /// The final response's status; `None` when no response came.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub final_status: Option<u16>,
    /// Whether search engines may index the final page, and if not why; `None` without a final
    /// response.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub indexability: Option<Indexability>,
    /// The page checks that fail on the final page, by slug, when it answered 2xx with HTML;
    /// `None` when it was not fetched as an HTML page.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub issues: Option<Vec<String>>,
    /// Why there is no final response, in plain words.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

impl ListResult {
    /// A URL that was never fetched, with why.
    pub fn not_checked(url: &str, note: &str) -> ListResult {
        ListResult {
            url: url.to_owned(),
            verdict: Verdict::NotChecked,
            hops: Vec::new(),
            final_url: None,
            final_status: None,
            indexability: None,
            issues: None,
            note: Some(note.to_owned()),
        }
    }

    /// The verdict's words, with the chain's length.
    pub fn verdict_label(&self) -> String {
        self.verdict.label(self.hops.len())
    }

    /// The final page can be indexed.
    pub fn indexable(&self) -> bool {
        self.indexability == Some(Indexability::Indexable)
    }
}

/// The columns of a list check's CSV ([`ListResult::csv_cells`]).
pub const CSV_COLUMNS: [&str; 10] = [
    "Listed address",
    "Verdict",
    "Final status",
    "Final address",
    "Redirects",
    "Redirect chain",
    "Indexability",
    "Issues",
    "Failing checks",
    "Note",
];

impl ListResult {
    /// The row of [`CSV_COLUMNS`], as plain text. Addresses and notes come from the site: the
    /// caller makes text cells safe for spreadsheets.
    pub fn csv_cells(&self) -> [String; 10] {
        let chain: Vec<String> = self
            .hops
            .iter()
            .map(|h| format!("{} {}", h.status, h.url))
            .chain(
                self.final_url
                    .iter()
                    .zip(self.final_status)
                    .filter(|_| !self.hops.is_empty())
                    .map(|(u, s)| format!("{s} {u}")),
            )
            .collect();
        [
            self.url.clone(),
            self.verdict_label(),
            self.final_status.map(|s| s.to_string()).unwrap_or_default(),
            self.final_url.clone().unwrap_or_default(),
            self.hops.len().to_string(),
            chain.join(" > "),
            self.indexability
                .map(|i| indexability_words(i).to_owned())
                .unwrap_or_default(),
            self.issues
                .as_ref()
                .map(|i| i.len().to_string())
                .unwrap_or_default(),
            self.issues
                .as_ref()
                .map(|i| i.join("; "))
                .unwrap_or_default(),
            self.note.clone().unwrap_or_default(),
        ]
    }
}

/// `Indexable`, `Noindex`, ... in words for a site owner.
pub fn indexability_words(i: Indexability) -> &'static str {
    match i {
        Indexability::Indexable => "Indexable",
        Indexability::Noindex => "Not indexable: noindex",
        Indexability::Canonicalised => "Not indexable: canonical points elsewhere",
        Indexability::Redirected => "Not indexable: redirects",
        Indexability::ClientError => "Not indexable: client error",
        Indexability::ServerError => "Not indexable: server error",
        Indexability::BlockedByRobots => "Not indexable: blocked by robots.txt",
    }
}

/// The counts behind the summary line, kept with a finished list check.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListSummary {
    pub total: u32,
    /// By [`Verdict::slug`].
    pub verdicts: Vec<(String, u32)>,
    /// Land on a 2xx page that can't be indexed (noindex, canonical elsewhere).
    #[serde(default)]
    pub not_indexable: u32,
}

impl ListSummary {
    pub fn of(results: &[ListResult]) -> ListSummary {
        let mut verdicts: Vec<(String, u32)> = Vec::new();
        for v in Verdict::ALL {
            let n = results.iter().filter(|r| r.verdict == v).count();
            if n > 0 {
                verdicts.push((v.slug().to_owned(), u32::try_from(n).unwrap_or(u32::MAX)));
            }
        }
        let not_indexable = results
            .iter()
            .filter(|r| r.verdict.lands_live() && !r.indexable())
            .count();
        ListSummary {
            total: u32::try_from(results.len()).unwrap_or(u32::MAX),
            verdicts,
            not_indexable: u32::try_from(not_indexable).unwrap_or(u32::MAX),
        }
    }

    pub fn count(&self, v: Verdict) -> u32 {
        self.verdicts
            .iter()
            .find(|(slug, _)| slug == v.slug())
            .map_or(0, |(_, n)| *n)
    }

    /// URLs that end on a 2xx page.
    pub fn live(&self) -> u32 {
        Verdict::ALL
            .into_iter()
            .filter(|v| v.lands_live())
            .map(|v| self.count(v))
            .sum()
    }

    /// The line above the results: `212 of 240 addresses land on a live page; 20 are broken; 8
    /// redirect more than once`.
    pub fn line(&self) -> String {
        let total = self.total;
        let live = self.live();
        let mut parts = vec![if total == 1 {
            format!(
                "{live} of 1 address {} on a live page",
                if live == 1 { "lands" } else { "land" }
            )
        } else {
            format!("{live} of {total} addresses land on a live page")
        }];
        let is_are = |n: u32| if n == 1 { "is" } else { "are" };
        let broken = self.count(Verdict::Broken) + self.count(Verdict::RedirectsToError);
        if broken > 0 {
            parts.push(format!("{broken} {} broken", is_are(broken)));
        }
        let chains = self.count(Verdict::RedirectChain);
        if chains > 0 {
            let s = if chains == 1 { "s" } else { "" };
            parts.push(format!("{chains} redirect{s} more than once"));
        }
        let never = self.count(Verdict::Loop)
            + self.count(Verdict::TooManyRedirects)
            + self.count(Verdict::RedirectTooLong);
        if never > 0 {
            let s = if never == 1 { "s" } else { "" };
            parts.push(format!("{never} never settle{s}"));
        }
        if self.not_indexable > 0 {
            let n = self.not_indexable;
            parts.push(format!(
                "{n} land{} on a page that can't be indexed",
                if n == 1 { "s" } else { "" }
            ));
        }
        let blocked = self.count(Verdict::BlockedByRobots);
        if blocked > 0 {
            parts.push(format!(
                "{blocked} {} blocked by robots.txt",
                is_are(blocked)
            ));
        }
        let failed = self.count(Verdict::Unreachable);
        if failed > 0 {
            parts.push(format!("{failed} could not be fetched"));
        }
        let skipped = self.count(Verdict::NotChecked);
        if skipped > 0 {
            parts.push(format!(
                "{skipped} {} not checked",
                if skipped == 1 { "was" } else { "were" }
            ));
        }
        parts.join("; ")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn result(verdict: Verdict, indexability: Option<Indexability>) -> ListResult {
        ListResult {
            url: "https://e.com/a".to_owned(),
            verdict,
            hops: Vec::new(),
            final_url: None,
            final_status: None,
            indexability,
            issues: None,
            note: None,
        }
    }

    #[test]
    fn verdicts_follow_hops_and_the_final_status() {
        let ok = Ending::Answered { status: 200 };
        let gone = Ending::Answered { status: 404 };
        assert_eq!(classify(0, ok), Verdict::Ok);
        assert_eq!(classify(0, gone), Verdict::Broken);
        assert_eq!(
            classify(0, Ending::Answered { status: 500 }),
            Verdict::Broken
        );
        assert_eq!(classify(1, ok), Verdict::RedirectsToLive);
        assert_eq!(classify(2, ok), Verdict::RedirectChain);
        assert_eq!(classify(1, gone), Verdict::RedirectsToError);
        assert_eq!(classify(3, gone), Verdict::RedirectsToError);
        assert_eq!(classify(4, Ending::Loop), Verdict::Loop);
        assert_eq!(
            classify(11, Ending::TooManyRedirects),
            Verdict::TooManyRedirects
        );
        assert_eq!(classify(0, Ending::RobotsBlocked), Verdict::BlockedByRobots);
        assert_eq!(classify(0, Ending::Failed), Verdict::Unreachable);
        assert_eq!(classify(0, Ending::NotChecked), Verdict::NotChecked);
    }

    #[test]
    fn labels_are_plain_words() {
        assert_eq!(Verdict::Ok.label(0), "OK");
        assert_eq!(Verdict::RedirectChain.label(3), "Redirect chain of 3 hops");
        assert_eq!(Verdict::Unreachable.label(0), "Could not be fetched");
        for v in Verdict::ALL {
            assert_eq!(Verdict::from_slug(v.slug()), Some(v));
            assert!(!v.label(2).contains('\u{2014}'));
        }
        assert_eq!(Verdict::from_slug("nope"), None);
    }

    #[test]
    fn the_summary_line_counts_what_matters() {
        let mut results = Vec::new();
        for _ in 0..3 {
            results.push(result(Verdict::Ok, Some(Indexability::Indexable)));
        }
        results.push(result(
            Verdict::RedirectsToLive,
            Some(Indexability::Noindex),
        ));
        results.push(result(
            Verdict::RedirectChain,
            Some(Indexability::Indexable),
        ));
        results.push(result(Verdict::Broken, Some(Indexability::ClientError)));
        results.push(result(
            Verdict::RedirectsToError,
            Some(Indexability::ClientError),
        ));
        results.push(result(Verdict::Loop, None));
        let s = ListSummary::of(&results);
        assert_eq!(s.total, 8);
        assert_eq!(s.live(), 5);
        assert_eq!(s.not_indexable, 1);
        assert_eq!(
            s.line(),
            "5 of 8 addresses land on a live page; 2 are broken; 1 redirects more than once; \
             1 never settles; 1 lands on a page that can't be indexed"
        );
        let one = ListSummary::of(&[result(Verdict::Ok, Some(Indexability::Indexable))]);
        assert_eq!(one.line(), "1 of 1 address lands on a live page");
    }

    #[test]
    fn results_round_trip_through_json() {
        let r = ListResult {
            url: "https://e.com/old".to_owned(),
            verdict: Verdict::RedirectsToLive,
            hops: vec![Hop {
                status: 301,
                url: "https://e.com/old".to_owned(),
            }],
            final_url: Some("https://e.com/new".to_owned()),
            final_status: Some(200),
            indexability: Some(Indexability::Indexable),
            issues: Some(vec!["title_missing".to_owned()]),
            note: None,
        };
        let cells = r.csv_cells();
        assert_eq!(cells.len(), CSV_COLUMNS.len());
        assert_eq!(cells[1], "Redirects to a live page");
        assert_eq!(cells[4], "1");
        assert_eq!(cells[5], "301 https://e.com/old > 200 https://e.com/new");
        assert_eq!(cells[6], "Indexable");
        assert_eq!(cells[7], "1");
        assert_eq!(cells[8], "title_missing");
        let json = serde_json::to_value(&r).unwrap();
        assert_eq!(json["verdict"], "redirects_to_live");
        assert_eq!(serde_json::from_value::<ListResult>(json).unwrap(), r);
    }
}
