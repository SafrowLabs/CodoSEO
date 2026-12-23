//! Backlinks: pages on other sites that link to a site, listed by its owner and checked on a
//! schedule. What one check read ([`Reading`]), where a link stands ([`Known`]) and what changed
//! between the two ([`advance`]).
//!
//! A link counts as lost only when [`MISSES_TO_LOSE`] checks in a row did not find it, so one bad
//! answer never raises an alert. A check that could not see the page ([`Reading::Unknown`]: the
//! page refused us, timed out, or builds its links with JavaScript) says nothing about the link
//! and changes nothing.

use serde::{Deserialize, Serialize};

use crate::change::ChangeKind;
use crate::check::Severity;

/// Checks in a row that must miss a link before it counts as lost.
pub const MISSES_TO_LOSE: i16 = 2;
/// The most of a link's address and anchor text kept, in characters.
pub const MAX_TEXT: usize = 200;

fn is_false(b: &bool) -> bool {
    !*b
}

/// The link a page has to the site: the best one, when it has several.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FoundLink {
    /// Its text; empty for a link around an image or an icon.
    pub anchor: String,
    /// The address it points to.
    pub target: String,
    #[serde(default, skip_serializing_if = "is_false")]
    pub nofollow: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub sponsored: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub ugc: bool,
    /// The page's robots meta tag or `X-Robots-Tag` header makes every link on it nofollow.
    #[serde(default, skip_serializing_if = "is_false")]
    pub page_nofollow: bool,
    /// The page asks search engines not to index it.
    #[serde(default, skip_serializing_if = "is_false")]
    pub noindex: bool,
    /// How many links to the site the page has.
    pub links: u32,
}

impl FoundLink {
    /// Nothing on the link or its page tells search engines not to count it.
    pub fn is_dofollow(&self) -> bool {
        !(self.nofollow || self.sponsored || self.ugc || self.page_nofollow)
    }

    /// `Dofollow`, `Nofollow`, `Sponsored` or `UGC`.
    pub fn rel_label(&self) -> &'static str {
        if self.sponsored {
            "Sponsored"
        } else if self.ugc {
            "UGC"
        } else if self.nofollow || self.page_nofollow {
            "Nofollow"
        } else {
            "Dofollow"
        }
    }
}

/// What one check of one page read.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "is")]
pub enum Reading {
    /// The page links to the site.
    Found { link: FoundLink },
    /// The page answered and has no link to the site.
    Missing,
    /// The page is gone: 404, 410, or (`status` 0) no server answers at its address.
    PageGone { status: u16 },
    /// The page could not be read, so nothing can be said about the link; `why` in plain words.
    Unknown { why: String },
}

/// One page's check, as stored and shown.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BacklinkCheck {
    pub reading: Reading,
    /// The page's final address, when it redirected.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub final_url: Option<String>,
    /// The check ran out of time before this page: worth trying again soon.
    #[serde(default, skip_serializing_if = "is_false")]
    pub out_of_time: bool,
}

impl BacklinkCheck {
    pub fn unknown(why: impl Into<String>) -> BacklinkCheck {
        BacklinkCheck {
            reading: Reading::Unknown { why: why.into() },
            final_url: None,
            out_of_time: false,
        }
    }
}

/// Where a link stands: the last thing a check could tell.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LinkState {
    Dofollow,
    /// Found, but nofollow, sponsored or UGC.
    Nofollow,
    /// The page is there and the link is not.
    Missing,
    /// The page itself is gone.
    PageGone,
}

impl LinkState {
    /// The name in the database.
    pub fn slug(self) -> &'static str {
        match self {
            LinkState::Dofollow => "dofollow",
            LinkState::Nofollow => "nofollow",
            LinkState::Missing => "missing",
            LinkState::PageGone => "page_gone",
        }
    }

    pub fn from_slug(s: &str) -> Option<LinkState> {
        [
            LinkState::Dofollow,
            LinkState::Nofollow,
            LinkState::Missing,
            LinkState::PageGone,
        ]
        .into_iter()
        .find(|v| v.slug() == s)
    }

    /// The page links to the site.
    pub fn is_live(self) -> bool {
        matches!(self, LinkState::Dofollow | LinkState::Nofollow)
    }
}

/// What is known about a link from the checks so far.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Known {
    pub state: LinkState,
    /// The link as last found.
    pub link: Option<FoundLink>,
    /// Checks in a row that did not find it, 0 while it is live.
    pub misses: i16,
}

/// What a check changed about a link, worth telling its owner.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BacklinkChange {
    pub kind: ChangeKind,
    pub severity: Severity,
    pub before: String,
    pub after: String,
}

/// What is known after `reading`, and what changed. `known` is `None` before the first check that
/// could tell. A first check never reports a change: there is nothing to compare it with.
pub fn advance(
    known: Option<&Known>,
    reading: &Reading,
) -> (Option<Known>, Option<BacklinkChange>) {
    let (gone, gone_words) = match reading {
        Reading::Unknown { .. } => return (known.cloned(), None),
        Reading::Found { link } => return found(known, link),
        Reading::Missing => (LinkState::Missing, "Link removed from the page".to_owned()),
        Reading::PageGone { status: 0 } => (
            LinkState::PageGone,
            "The page's site does not answer".to_owned(),
        ),
        Reading::PageGone { status } => (
            LinkState::PageGone,
            format!("The page is gone (HTTP {status})"),
        ),
    };
    let Some(k) = known else {
        let first = Known {
            state: gone,
            link: None,
            misses: 1,
        };
        return (Some(first), None);
    };
    let misses = k.misses.saturating_add(1);
    if k.state.is_live() && misses < MISSES_TO_LOSE {
        // Not found this once: still live until the next check agrees.
        return (
            Some(Known {
                misses,
                ..k.clone()
            }),
            None,
        );
    }
    let change = k.state.is_live().then(|| BacklinkChange {
        kind: ChangeKind::BacklinkLost,
        severity: Severity::Warning,
        before: k
            .link
            .as_ref()
            .map_or("Live", FoundLink::rel_label)
            .to_owned(),
        after: gone_words,
    });
    let next = Known {
        state: gone,
        link: k.link.clone(),
        misses,
    };
    (Some(next), change)
}

fn found(known: Option<&Known>, link: &FoundLink) -> (Option<Known>, Option<BacklinkChange>) {
    let next = Known {
        state: if link.is_dofollow() {
            LinkState::Dofollow
        } else {
            LinkState::Nofollow
        },
        link: Some(link.clone()),
        misses: 0,
    };
    let change = known.and_then(|k| {
        let weakened = |before: &str, after: &str| {
            Some(BacklinkChange {
                kind: ChangeKind::BacklinkWeakened,
                severity: Severity::Warning,
                before: before.to_owned(),
                after: after.to_owned(),
            })
        };
        if !k.state.is_live() {
            return Some(BacklinkChange {
                kind: ChangeKind::BacklinkFound,
                severity: Severity::Notice,
                before: "Not found".to_owned(),
                after: link.rel_label().to_owned(),
            });
        }
        if k.state == LinkState::Dofollow && next.state == LinkState::Nofollow {
            return weakened("Dofollow", link.rel_label());
        }
        let was_noindex = k.link.as_ref().is_some_and(|l| l.noindex);
        if !was_noindex && link.noindex {
            return weakened("Page can be indexed", "Page is noindex");
        }
        None
    });
    (Some(next), change)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn link() -> FoundLink {
        FoundLink {
            anchor: "Example".to_owned(),
            target: "https://example.com/".to_owned(),
            links: 1,
            ..FoundLink::default()
        }
    }

    fn is_found(link: FoundLink) -> Reading {
        Reading::Found { link }
    }

    fn after(readings: &[Reading]) -> (Option<Known>, Vec<Option<ChangeKind>>) {
        let mut known = None;
        let mut kinds = Vec::new();
        for r in readings {
            let (next, change) = advance(known.as_ref(), r);
            known = next;
            kinds.push(change.map(|c| c.kind));
        }
        (known, kinds)
    }

    #[test]
    fn a_first_check_never_reports_a_change() {
        for r in [
            is_found(link()),
            Reading::Missing,
            Reading::PageGone { status: 404 },
            Reading::Unknown { why: String::new() },
        ] {
            assert_eq!(advance(None, &r).1, None, "{r:?}");
        }
    }

    #[test]
    fn a_link_is_lost_only_after_two_misses_in_a_row() {
        let (known, kinds) = after(&[is_found(link()), Reading::Missing]);
        let known = known.unwrap();
        assert_eq!(kinds, [None, None]);
        assert_eq!((known.state, known.misses), (LinkState::Dofollow, 1));

        // Found again: the miss is forgotten, and nothing was ever said.
        let (known, kinds) = after(&[
            is_found(link()),
            Reading::Missing,
            is_found(link()),
            Reading::Missing,
        ]);
        assert_eq!(kinds, [None, None, None, None]);
        assert_eq!(known.unwrap().misses, 1);

        // Missed twice: lost, told once.
        let (known, kinds) = after(&[
            is_found(link()),
            Reading::Missing,
            Reading::PageGone { status: 410 },
            Reading::Missing,
        ]);
        assert_eq!(kinds, [None, None, Some(ChangeKind::BacklinkLost), None]);
        assert_eq!(known.unwrap().state, LinkState::Missing);
    }

    #[test]
    fn a_page_we_could_not_read_changes_nothing() {
        let blocked = Reading::Unknown {
            why: "refused".to_owned(),
        };
        let (known, kinds) = after(&[
            is_found(link()),
            blocked.clone(),
            blocked.clone(),
            blocked.clone(),
        ]);
        assert_eq!(kinds, [None; 4]);
        let known = known.unwrap();
        assert_eq!((known.state, known.misses), (LinkState::Dofollow, 0));
        // It neither confirms a miss nor clears one.
        let (known, kinds) = after(&[
            is_found(link()),
            Reading::Missing,
            blocked,
            Reading::Missing,
        ]);
        assert_eq!(kinds[3], Some(ChangeKind::BacklinkLost));
        assert!(!known.unwrap().state.is_live());
    }

    #[test]
    fn turning_nofollow_or_noindex_is_a_weakening() {
        let nofollow = FoundLink {
            nofollow: true,
            ..link()
        };
        let sponsored = FoundLink {
            sponsored: true,
            ..link()
        };
        let noindex = FoundLink {
            noindex: true,
            ..link()
        };
        for (weaker, words) in [
            (nofollow.clone(), "Nofollow"),
            (sponsored, "Sponsored"),
            (noindex, "Page is noindex"),
        ] {
            let (known, _) = advance(None, &is_found(link()));
            let (_, change) = advance(known.as_ref(), &is_found(weaker));
            let change = change.expect("a change");
            assert_eq!(change.kind, ChangeKind::BacklinkWeakened);
            assert_eq!(change.after, words);
        }
        // Turning dofollow again is good news nobody has to act on.
        let (_, kinds) = after(&[is_found(nofollow), is_found(link())]);
        assert_eq!(kinds, [None, None]);
    }

    #[test]
    fn a_link_that_appears_is_reported_as_found() {
        // Listed before it went live, or lost and restored.
        let (_, kinds) = after(&[Reading::Missing, is_found(link())]);
        assert_eq!(kinds, [None, Some(ChangeKind::BacklinkFound)]);
        let (known, kinds) = after(&[
            is_found(link()),
            Reading::Missing,
            Reading::Missing,
            is_found(link()),
        ]);
        assert_eq!(kinds[3], Some(ChangeKind::BacklinkFound));
        assert_eq!(known.unwrap().misses, 0);
    }

    #[test]
    fn states_round_trip_and_the_page_can_make_a_link_nofollow() {
        for s in ["dofollow", "nofollow", "missing", "page_gone"] {
            assert_eq!(LinkState::from_slug(s).unwrap().slug(), s);
        }
        assert_eq!(LinkState::from_slug("other"), None);
        let l = FoundLink {
            page_nofollow: true,
            ..link()
        };
        assert!(!l.is_dofollow());
        assert_eq!(l.rel_label(), "Nofollow");
    }
}
