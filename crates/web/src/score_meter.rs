//! The free audit's scores as ring meters (`quick/meters.html`): Overall large, then SEO, GEO and
//! Accessibility, each with its top fixes. Each ring is drawn on the server with `pathLength="100"`,
//! so the score is the dash length as it is; the ring keeps its `id` between polls, so htmx settles
//! its `style` and the CSS transition eases it from the old score to the new one.

/// One line under a meter: a fix with the points it gives back, or a fact.
pub struct Line {
    /// The dot's class (`is-critical`, `is-warning`, `is-notice`, `is-ok`).
    pub dot: &'static str,
    pub text: String,
    /// `+2.0`, or empty for a fact.
    pub pts: String,
    /// Where the line leads, such as the fix's row (`#fx-seo-http_4xx`).
    pub href: String,
}

/// One meter: a score out of 100, or none yet.
pub struct Meter {
    /// `overall`, `seo`, `geo` or `a11y`: the arc's `id` and the meter's class.
    pub key: &'static str,
    pub label: &'static str,
    pub value: Option<i16>,
    /// One line under the meter: what the score rests on, or when it comes.
    pub note: String,
    /// Still moving: a live dot by the label.
    pub live: bool,
    /// Up to three lines under the meter: its top fixes, or its facts.
    pub lines: Vec<Line>,
    /// The link under the lines, `(words, href)`: `See all 21 issues`, `#fix`.
    pub more: Option<(String, String)>,
}

impl Meter {
    pub fn new(key: &'static str, value: Option<i16>) -> Meter {
        Meter {
            key,
            label: match key {
                "seo" => "SEO",
                "geo" => "GEO",
                "a11y" => "Accessibility",
                _ => "Overall",
            },
            value,
            note: String::new(),
            live: false,
            lines: Vec::new(),
            more: None,
        }
    }

    /// The score kept within 0 to 100.
    pub fn width(&self) -> i16 {
        self.value.unwrap_or(0).clamp(0, 100)
    }

    pub fn shown(&self) -> String {
        self.value.map_or_else(|| "–".to_owned(), |v| v.to_string())
    }

    /// The arc's `stroke-dasharray` on a path of length 100.
    pub fn dash(&self) -> String {
        format!("{} 100", self.width())
    }

    /// The colour band, as Lighthouse draws it: 90 and up good, 50 to 89 middling, under 50 poor.
    pub fn zone(&self) -> &'static str {
        match self.value {
            None => "is-none",
            Some(v) if v >= 90 => "is-good",
            Some(v) if v >= 50 => "is-mid",
            Some(_) => "is-poor",
        }
    }

    /// The mascot's mood for the score: pleased when good, worried when middling, alarmed when
    /// poor, at rest with no score yet.
    pub fn mood(&self) -> &'static str {
        match self.value {
            None => "rest",
            Some(v) if v >= 90 => "ok",
            Some(v) if v >= 50 => "warning",
            Some(_) => "error",
        }
    }

    /// The zone in words, for the chip by the Overall score.
    pub fn verdict(&self) -> &'static str {
        match self.value {
            None => "",
            Some(v) if v >= 90 => "Good",
            Some(v) if v >= 50 => "Needs work",
            Some(_) => "Poor",
        }
    }
}

/// An arc on a path of length 100, for the coverage meter: `pct` of it drawn.
pub fn dash(pct: u32) -> String {
    format!("{} 100", pct.min(100))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_mascot_mood_follows_the_zone() {
        let mood = |v| Meter::new("overall", v).mood();
        assert_eq!(mood(None), "rest");
        assert_eq!(mood(Some(95)), "ok");
        assert_eq!(mood(Some(72)), "warning");
        assert_eq!(mood(Some(30)), "error");
    }

    #[test]
    fn the_arc_is_the_score_on_a_path_of_100() {
        assert_eq!(Meter::new("seo", Some(78)).dash(), "78 100");
        assert_eq!(Meter::new("seo", Some(140)).dash(), "100 100");
        assert_eq!(Meter::new("geo", None).dash(), "0 100");
        assert_eq!(Meter::new("geo", None).shown(), "–");
        assert_eq!(Meter::new("a11y", Some(5)).label, "Accessibility");
        assert_eq!(dash(140), "100 100");
    }

    #[test]
    fn zones_follow_the_lighthouse_bands() {
        let zone = |v| Meter::new("overall", v).zone();
        assert_eq!(zone(None), "is-none");
        assert_eq!(zone(Some(49)), "is-poor");
        assert_eq!(zone(Some(50)), "is-mid");
        assert_eq!(zone(Some(89)), "is-mid");
        assert_eq!(zone(Some(90)), "is-good");
        assert_eq!(Meter::new("overall", Some(78)).verdict(), "Needs work");
    }
}
