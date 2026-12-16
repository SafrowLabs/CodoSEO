//! The free audit's scores as half-circle meters (`quick/meters.html`): Overall large, then SEO,
//! GEO and Accessibility. Each arc is drawn on the server with `pathLength="100"`, so the score is
//! the dash length as it is; the arc's `id` stays the same between polls, so htmx settles its
//! `style` and the CSS transition eases the arc from the old score to the new one.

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
