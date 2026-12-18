//! SVSS, the Search Visibility Scoring System: a 0-10 base score for how much one kind of issue
//! hurts a page's visibility in search engines and AI answers, like CVSS for security bugs. The
//! score belongs to the issue, not the site: how many pages it hits is shown beside it, not in
//! it. The specification is `docs/svss.md`.
//!
//! A vector names the metrics that apply, in a fixed order, and leaves out those that don't:
//! `SVSS:1.0/IX:B/CR:H/UX:H/AI:B/EV:D/IN:U` is a server error. Every weight lives in
//! [`weights`], so tuning the scale is a change there and a minor version.

use std::fmt;

/// The specification version every score here is computed with.
pub const VERSION: &str = "1.0";

/// Every weight SVSS 1.0 uses. Each array is indexed by the value's position in its enum.
pub mod weights {
    /// Indexing, by [`super::Reach`]: none, low, degrades, blocks.
    pub const IX: [f64; 4] = [0.0, 0.15, 0.35, 0.80];
    /// AI search and answers, by [`super::Reach`].
    pub const AI: [f64; 4] = [0.0, 0.15, 0.30, 0.70];
    /// Ranking signal, by [`super::Level`]: none, low, high.
    pub const RK: [f64; 3] = [0.0, 0.15, 0.45];
    /// Crawl and discovery, by [`super::Level`].
    pub const CR: [f64; 3] = [0.0, 0.10, 0.35];
    /// Searcher and visitor experience, by [`super::Level`].
    pub const UX: [f64; 3] = [0.0, 0.10, 0.35];
    /// Evidence multiplier, by [`super::Evidence`]: documented, observed, practice.
    pub const EV: [f64; 3] = [1.0, 0.9, 0.7];
    /// Intent multiplier, by [`super::Intent`]: mistake, mixed, deliberate.
    pub const IN: [f64; 3] = [1.0, 0.7, 0.35];
}

/// How far an issue keeps a page out of an index or out of AI answers (`IX`, `AI`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Reach {
    /// `N`
    None,
    /// `L`: a small or indirect effect.
    Low,
    /// `D`: the page is in, but the wrong version, weaker, or partly read.
    Degrades,
    /// `B`: the page is kept out.
    Blocks,
}

/// How much an issue costs one of the other harms (`RK`, `CR`, `UX`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Level {
    /// `N`
    None,
    /// `L`
    Low,
    /// `H`
    High,
}

/// How sure it is that the issue matters (`EV`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Evidence {
    /// `D`: a search engine or AI vendor documents the effect.
    Documented,
    /// `O`: widely observed, not documented.
    Observed,
    /// `P`: best practice only.
    Practice,
}

/// How often the flagged state is a mistake rather than a choice (`IN`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Intent {
    /// `U`: usually a mistake.
    Mistake,
    /// `M`: mixed.
    Mixed,
    /// `D`: often deliberate.
    Deliberate,
}

/// One issue's metrics.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Vector {
    pub ix: Reach,
    pub ai: Reach,
    pub rk: Level,
    pub cr: Level,
    pub ux: Level,
    pub ev: Evidence,
    pub intent: Intent,
}

/// Why a vector string doesn't parse.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ParseError {
    /// Not `XX:V` parts joined by `/`.
    Malformed,
    /// A metric SVSS 1.0 doesn't have.
    UnknownMetric,
    /// A value the metric doesn't take.
    BadValue,
    /// A metric repeated, or out of the order IX, AI, RK, CR, UX, EV, IN.
    OutOfOrder,
    /// `EV` or `IN` is missing.
    Missing,
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            ParseError::Malformed => "not an SVSS vector",
            ParseError::UnknownMetric => "unknown SVSS metric",
            ParseError::BadValue => "value the SVSS metric doesn't take",
            ParseError::OutOfOrder => "SVSS metric repeated or out of order",
            ParseError::Missing => "SVSS vector needs EV and IN",
        })
    }
}

impl std::error::Error for ParseError {}

const PREFIX: &[u8] = b"SVSS:1.0/";
const METRICS: [&[u8; 2]; 7] = [b"IX", b"AI", b"RK", b"CR", b"UX", b"EV", b"IN"];

const fn reach(v: u8) -> Result<Reach, ParseError> {
    match v {
        b'N' => Ok(Reach::None),
        b'L' => Ok(Reach::Low),
        b'D' => Ok(Reach::Degrades),
        b'B' => Ok(Reach::Blocks),
        _ => Err(ParseError::BadValue),
    }
}

const fn level(v: u8) -> Result<Level, ParseError> {
    match v {
        b'N' => Ok(Level::None),
        b'L' => Ok(Level::Low),
        b'H' => Ok(Level::High),
        _ => Err(ParseError::BadValue),
    }
}

impl Vector {
    /// Parses `SVSS:1.0/IX:B/.../EV:D/IN:U`, or the same without the `SVSS:1.0/` prefix.
    /// Metrics come in canonical order, each at most once; a left-out one is `N`, except
    /// `EV` and `IN`, which every vector names. `const`, so a vector in a `static` that
    /// doesn't parse fails the build.
    pub const fn parse(s: &str) -> Result<Vector, ParseError> {
        let b = s.as_bytes();
        let mut i = 0;
        if b.len() >= PREFIX.len() {
            let mut same = true;
            let mut k = 0;
            while k < PREFIX.len() {
                if b[k] != PREFIX[k] {
                    same = false;
                }
                k += 1;
            }
            if same {
                i = PREFIX.len();
            }
        }
        let mut v = Vector {
            ix: Reach::None,
            ai: Reach::None,
            rk: Level::None,
            cr: Level::None,
            ux: Level::None,
            ev: Evidence::Documented,
            intent: Intent::Mistake,
        };
        let (mut ev, mut intent) = (false, false);
        // The next metric index allowed: each must come after the one before it.
        let mut next = 0;
        while i < b.len() {
            // `XX:V`, then `/` or the end.
            if i + 4 > b.len() || b[i + 2] != b':' {
                return Err(ParseError::Malformed);
            }
            if i + 4 < b.len() && b[i + 4] != b'/' {
                return Err(ParseError::Malformed);
            }
            let mut m = 0;
            while m < METRICS.len() && !(METRICS[m][0] == b[i] && METRICS[m][1] == b[i + 1]) {
                m += 1;
            }
            if m == METRICS.len() {
                return Err(ParseError::UnknownMetric);
            }
            if m < next {
                return Err(ParseError::OutOfOrder);
            }
            next = m + 1;
            let val = b[i + 3];
            match m {
                0 => match reach(val) {
                    Ok(r) => v.ix = r,
                    Err(e) => return Err(e),
                },
                1 => match reach(val) {
                    Ok(r) => v.ai = r,
                    Err(e) => return Err(e),
                },
                2..=4 => {
                    let l = match level(val) {
                        Ok(l) => l,
                        Err(e) => return Err(e),
                    };
                    match m {
                        2 => v.rk = l,
                        3 => v.cr = l,
                        _ => v.ux = l,
                    }
                }
                5 => {
                    v.ev = match val {
                        b'D' => Evidence::Documented,
                        b'O' => Evidence::Observed,
                        b'P' => Evidence::Practice,
                        _ => return Err(ParseError::BadValue),
                    };
                    ev = true;
                }
                _ => {
                    v.intent = match val {
                        b'U' => Intent::Mistake,
                        b'M' => Intent::Mixed,
                        b'D' => Intent::Deliberate,
                        _ => return Err(ParseError::BadValue),
                    };
                    intent = true;
                }
            }
            i += 5;
            // A trailing `/` with nothing after it.
            if i == b.len() && b[i - 1] == b'/' {
                return Err(ParseError::Malformed);
            }
        }
        if !(ev && intent) {
            return Err(ParseError::Missing);
        }
        Ok(v)
    }

    /// [`Vector::parse`] for vectors written into the source; panics (at build time in a
    /// `const` or `static`) when one doesn't parse.
    pub const fn of(s: &str) -> Vector {
        match Vector::parse(s) {
            Ok(v) => v,
            Err(_) => panic!("invalid SVSS vector"),
        }
    }

    /// Each harm's weight, in the order IX, AI, RK, CR, UX: 0 for a metric that is `N`.
    pub fn harms(&self) -> [(&'static str, f64); 5] {
        use weights::*;
        [
            ("IX", IX[self.ix as usize]),
            ("AI", AI[self.ai as usize]),
            ("RK", RK[self.rk as usize]),
            ("CR", CR[self.cr as usize]),
            ("UX", UX[self.ux as usize]),
        ]
    }

    /// `1 - (1 - w_IX)(1 - w_AI)(1 - w_RK)(1 - w_CR)(1 - w_UX)`: how much of the page's
    /// visibility the harms take together, 0 to 1.
    pub fn impact(&self) -> f64 {
        1.0 - self.harms().iter().map(|(_, w)| 1.0 - w).product::<f64>()
    }

    /// The evidence and intent multipliers.
    pub fn multipliers(&self) -> (f64, f64) {
        (
            weights::EV[self.ev as usize],
            weights::IN[self.intent as usize],
        )
    }

    /// The score before rounding: `10 x impact x evidence x intent`, at most 10.
    pub fn raw(&self) -> f64 {
        let (ev, intent) = self.multipliers();
        (10.0 * self.impact() * ev * intent).min(10.0)
    }

    /// The base score: [`Vector::raw`] rounded up to one decimal.
    pub fn score(&self) -> Score {
        Score(round_up(self.raw()))
    }
}

/// CVSS 3.1's round-up to one decimal, done in integers so float noise like
/// `1.5000000000000002` doesn't round to 1.6. Returns tenths.
fn round_up(x: f64) -> u8 {
    let n = (x * 100_000.0).round() as i64;
    let tenths = if n % 10_000 == 0 {
        n / 10_000
    } else {
        n / 10_000 + 1
    };
    tenths.clamp(0, 100) as u8
}

impl fmt::Display for Vector {
    /// The canonical string: the prefix, each metric that isn't `N`, then `EV` and `IN`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        const R: [char; 4] = ['N', 'L', 'D', 'B'];
        const L: [char; 3] = ['N', 'L', 'H'];
        f.write_str("SVSS:1.0")?;
        for (name, v) in [
            ("IX", R[self.ix as usize]),
            ("AI", R[self.ai as usize]),
            ("RK", L[self.rk as usize]),
            ("CR", L[self.cr as usize]),
            ("UX", L[self.ux as usize]),
        ] {
            if v != 'N' {
                write!(f, "/{name}:{v}")?;
            }
        }
        write!(
            f,
            "/EV:{}/IN:{}",
            ['D', 'O', 'P'][self.ev as usize],
            ['U', 'M', 'D'][self.intent as usize]
        )
    }
}

/// A base score, 0.0 to 10.0, held in tenths.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Score(u8);

impl Score {
    pub fn tenths(self) -> u8 {
        self.0
    }

    pub fn value(self) -> f64 {
        f64::from(self.0) / 10.0
    }

    pub fn band(self) -> Band {
        match self.0 {
            0 => Band::None,
            1..=39 => Band::Low,
            40..=69 => Band::Medium,
            70..=89 => Band::High,
            _ => Band::Critical,
        }
    }
}

impl fmt::Display for Score {
    /// `9.2`
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}", self.0 / 10, self.0 % 10)
    }
}

/// The rating a score falls in, most severe first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Band {
    Critical,
    High,
    Medium,
    Low,
    None,
}

impl Band {
    pub const ALL: [Band; 5] = [
        Band::Critical,
        Band::High,
        Band::Medium,
        Band::Low,
        Band::None,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Band::Critical => "Critical",
            Band::High => "High",
            Band::Medium => "Medium",
            Band::Low => "Low",
            Band::None => "None",
        }
    }

    pub fn slug(self) -> &'static str {
        match self {
            Band::Critical => "critical",
            Band::High => "high",
            Band::Medium => "medium",
            Band::Low => "low",
            Band::None => "none",
        }
    }
}
