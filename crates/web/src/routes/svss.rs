//! `/svss`: the Search Visibility Scoring System in the open. How a score is computed, with the
//! weights this build uses, a calculator, every check's vector and score with its working, and
//! a button per check that opens a GitHub issue to suggest a different rating. Everything is
//! read from the code (`codoseo_core::svss`, the check registry, `GeoCheck::svss`), so the page
//! can't drift from the scores the audit shows.

use askama::Template;
use axum::extract::State;
use axum::response::{IntoResponse, Response};
use codoseo_checks::def;
use codoseo_core::check::CheckId;
use codoseo_core::svss::{self, Band, Vector, weights};
use codoseo_geo::score::GeoCheck;

use crate::config::UmamiConfig;
use crate::error::AppError;
use crate::render::html;
use crate::state::AppState;

/// The repository the spec, the scores and the issues live in.
pub const REPO: &str = "https://github.com/SafrowLabs/CodoSEO";
/// The issue form for a suggested rating (`.github/ISSUE_TEMPLATE/svss-rating.yml`).
const ISSUE_FORM: &str = "svss-rating.yml";

/// One metric, with what it measures and the weight of each value.
pub struct MetricView {
    pub code: &'static str,
    pub name: &'static str,
    pub what: &'static str,
    /// `(letter, label, weight)`, mildest first.
    pub values: Vec<(char, &'static str, String)>,
    /// A harm adds to the impact; the other two multiply the score.
    pub kind: &'static str,
}

/// One part of a check's working: the metric, its value and the weight it brings.
pub struct Part {
    pub code: &'static str,
    pub value: &'static str,
    pub weight: String,
}

/// One check in the table.
pub struct RowView {
    pub anchor: String,
    /// `SEO`, `A11y` or `GEO`.
    pub area: &'static str,
    pub title: String,
    pub slug: &'static str,
    pub score: String,
    pub band: Band,
    pub vector: String,
    /// The harms that apply (not `N`), then evidence and intent.
    pub harms: Vec<Part>,
    pub evidence: Part,
    pub intent: Part,
    /// `1 − (1 − 0.80)(1 − 0.35) = 0.870`
    pub impact_line: String,
    /// `10 × 0.870 × 1.00 × 0.70 = 6.09, rounded up to 6.1`
    pub score_line: String,
    pub suggest: String,
}

#[derive(Template)]
#[template(path = "svss/index.html")]
pub struct SvssPage {
    pub version: &'static str,
    pub metrics: Vec<MetricView>,
    pub rows: Vec<RowView>,
    /// Checks per band, most severe first.
    pub counts: Vec<(Band, usize)>,
    /// The weights as JSON, for the calculator.
    pub weights_json: String,
    pub example: RowView,
    pub suggest_general: String,
    pub repo: &'static str,
    pub base: String,
    pub umami: Option<UmamiConfig>,
}

fn w(x: f64) -> String {
    format!("{x:.2}")
}

const REACH: [&str; 4] = ["None", "Low", "Degrades", "Blocks"];
const LEVEL: [&str; 3] = ["None", "Low", "High"];
const EVIDENCE: [&str; 3] = ["Documented", "Observed", "Best practice only"];
const INTENT: [&str; 3] = ["Usually a mistake", "Mixed", "Often deliberate"];

pub fn metrics() -> Vec<MetricView> {
    let reach = |ws: [f64; 4]| -> Vec<(char, &'static str, String)> {
        ['N', 'L', 'D', 'B']
            .into_iter()
            .zip(REACH)
            .zip(ws)
            .map(|((c, l), x)| (c, l, w(x)))
            .collect()
    };
    let level = |ws: [f64; 3]| -> Vec<(char, &'static str, String)> {
        ['N', 'L', 'H']
            .into_iter()
            .zip(LEVEL)
            .zip(ws)
            .map(|((c, l), x)| (c, l, w(x)))
            .collect()
    };
    vec![
        MetricView {
            code: "IX",
            name: "Indexing",
            what: "Can the page get into a search index, as the version you meant?",
            values: reach(weights::IX),
            kind: "harm",
        },
        MetricView {
            code: "AI",
            name: "AI search and answers",
            what: "Can AI search and answer engines reach, read and cite the page?",
            values: reach(weights::AI),
            kind: "harm",
        },
        MetricView {
            code: "RK",
            name: "Ranking signal",
            what: "Does it weaken a signal search engines rank the page by?",
            values: level(weights::RK),
            kind: "harm",
        },
        MetricView {
            code: "CR",
            name: "Crawl and discovery",
            what: "Does it waste crawling or hide pages from discovery?",
            values: level(weights::CR),
            kind: "harm",
        },
        MetricView {
            code: "UX",
            name: "Searcher and visitor experience",
            what: "Does it hurt what people see in results or on the page?",
            values: level(weights::UX),
            kind: "harm",
        },
        MetricView {
            code: "EV",
            name: "Evidence",
            what: "How sure is it that this matters? Documented by a search engine or AI vendor, widely observed, or best practice only.",
            values: ['D', 'O', 'P']
                .into_iter()
                .zip(EVIDENCE)
                .zip(weights::EV)
                .map(|((c, l), x)| (c, l, w(x)))
                .collect(),
            kind: "multiplier",
        },
        MetricView {
            code: "IN",
            name: "Intent",
            what: "How often is the flagged state a mistake rather than a choice?",
            values: ['U', 'M', 'D']
                .into_iter()
                .zip(INTENT)
                .zip(weights::IN)
                .map(|((c, l), x)| (c, l, w(x)))
                .collect(),
            kind: "multiplier",
        },
    ]
}

/// A GitHub issue for a suggested rating, its form filled in with the check and its vector.
pub fn suggest_url(check: &str, title: &str, vector: &str, score: &str) -> String {
    let mut url = url::Url::parse(&format!("{REPO}/issues/new")).expect("valid URL");
    url.query_pairs_mut()
        .append_pair("template", ISSUE_FORM)
        .append_pair("title", &format!("SVSS: rating for {check}"))
        .append_pair("check", &format!("{check}: {title}"))
        .append_pair("current", &format!("{vector} (score {score})"));
    url.into()
}

pub fn row(area: &'static str, slug: &'static str, title: &str, v: Vector) -> RowView {
    let s = v.score();
    let vector = v.to_string();
    let reach = |x: svss::Reach| REACH[x as usize];
    let level = |x: svss::Level| LEVEL[x as usize];
    let labels = [
        reach(v.ix),
        reach(v.ai),
        level(v.rk),
        level(v.cr),
        level(v.ux),
    ];
    let harms: Vec<Part> = v
        .harms()
        .into_iter()
        .zip(labels)
        .filter(|((_, weight), _)| *weight > 0.0)
        .map(|((code, weight), value)| Part {
            code,
            value,
            weight: w(weight),
        })
        .collect();
    let (ev, intent) = v.multipliers();
    let impact = v.impact();
    let impact_line = if harms.is_empty() {
        "No harm applies, so the impact is 0".to_owned()
    } else {
        let factors: String = harms
            .iter()
            .map(|h| format!("(1 − {})", h.weight))
            .collect();
        format!("1 − {factors} = {impact:.3}")
    };
    let raw = v.raw();
    let score_line = format!(
        "10 × {impact:.3} × {} × {} = {raw:.2}, rounded up to {s}",
        w(ev),
        w(intent)
    );
    let anchor = format!("{}-{}", area.to_lowercase(), slug.replace('_', "-"));
    RowView {
        suggest: suggest_url(slug, title, &vector, &s.to_string()),
        anchor,
        area,
        title: title.to_owned(),
        slug,
        score: s.to_string(),
        band: s.band(),
        vector,
        harms,
        evidence: Part {
            code: "EV",
            value: EVIDENCE[v.ev as usize],
            weight: w(ev),
        },
        intent: Part {
            code: "IN",
            value: INTENT[v.intent as usize],
            weight: w(intent),
        },
        impact_line,
        score_line,
    }
}

/// Every check, most severe first; the same order as `docs/svss-scores.md`.
pub fn rows() -> Vec<RowView> {
    let mut rows: Vec<RowView> = CheckId::ALL
        .iter()
        .map(|&id| {
            let d = def(id);
            let area = if id.is_accessibility() { "A11y" } else { "SEO" };
            row(area, id.slug(), d.title, d.svss)
        })
        .chain(
            GeoCheck::ALL
                .iter()
                .map(|&c| row("GEO", c.slug(), c.issue_title(), c.svss())),
        )
        .collect();
    rows.sort_by(|a, b| {
        b.score
            .parse::<f64>()
            .unwrap_or(0.0)
            .total_cmp(&a.score.parse::<f64>().unwrap_or(0.0))
            .then(a.area.cmp(b.area))
            .then(a.slug.cmp(b.slug))
    });
    rows
}

pub fn view(base: String, umami: Option<UmamiConfig>) -> SvssPage {
    let rows = rows();
    let counts = Band::ALL
        .iter()
        .map(|&b| (b, rows.iter().filter(|r| r.band == b).count()))
        .collect();
    let weights_json = serde_json::json!({
        "IX": weights::IX, "AI": weights::AI, "RK": weights::RK, "CR": weights::CR,
        "UX": weights::UX, "EV": weights::EV, "IN": weights::IN,
    })
    .to_string();
    let http_5xx = def(CheckId::Http5xx);
    SvssPage {
        version: svss::VERSION,
        metrics: metrics(),
        example: row(
            "SEO",
            CheckId::Http5xx.slug(),
            http_5xx.title,
            http_5xx.svss,
        ),
        rows,
        counts,
        weights_json,
        suggest_general: {
            let mut url = url::Url::parse(&format!("{REPO}/issues/new")).expect("valid URL");
            url.query_pairs_mut()
                .append_pair("template", ISSUE_FORM)
                .append_pair("title", "SVSS: ")
                .append_pair("check", "The weights or the formula");
            url.into()
        },
        repo: REPO,
        base,
        umami,
    }
}

pub async fn page(State(state): State<AppState>) -> Result<Response, AppError> {
    Ok(html(&view(state.config.origin(), state.config.umami.clone()))?.into_response())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_check_is_listed_with_its_working() {
        let rows = rows();
        assert_eq!(rows.len(), CheckId::ALL.len() + GeoCheck::ALL.len());
        let top = &rows[0];
        assert_eq!(top.score, "9.8");
        assert_eq!(top.band, Band::Critical);
        assert!(
            top.impact_line.starts_with("1 − (1 − 0.80)"),
            "{}",
            top.impact_line
        );
        assert!(
            top.score_line.ends_with("rounded up to 9.8"),
            "{}",
            top.score_line
        );
        // Anchors are unique, even where an SEO and a GEO check share a slug.
        let mut anchors: Vec<&str> = rows.iter().map(|r| r.anchor.as_str()).collect();
        anchors.sort_unstable();
        anchors.dedup();
        assert_eq!(anchors.len(), rows.len());
        // A check with no harm explains its 0.
        let none = rows.iter().find(|r| r.slug == "csp_missing").unwrap();
        assert_eq!(none.score, "0.0");
        assert!(none.harms.is_empty());
    }

    #[test]
    fn a_suggestion_fills_in_the_issue_form() {
        let url = suggest_url(
            "http_4xx",
            "Page returns a 4xx error",
            "SVSS:1.0/IX:B/EV:D/IN:M",
            "5.6",
        );
        assert!(url.starts_with("https://github.com/SafrowLabs/CodoSEO/issues/new?"));
        assert!(url.contains("template=svss-rating.yml"));
        assert!(url.contains("title=SVSS%3A+rating+for+http_4xx"));
        assert!(url.contains("current=SVSS%3A1.0%2FIX%3AB%2FEV%3AD%2FIN%3AM+%28score+5.6%29"));
    }

    #[test]
    fn the_calculator_gets_the_weights_the_scores_use() {
        let v = view(String::new(), None);
        let w: serde_json::Value = serde_json::from_str(&v.weights_json).unwrap();
        assert_eq!(w["IX"][3], 0.8);
        assert_eq!(w["IN"][2], 0.35);
        assert_eq!(v.metrics.len(), 7);
    }
}
