//! Recorded-shape answers of the Google PageSpeed Insights v5 API (`runPagespeed`), so no test
//! calls the real API. The JSON files are in `fixtures/psi`.

/// A mobile test of `https://example.com/` with the URL's and the origin's field data and three
/// opportunities. Performance 72, Accessibility 88, Best Practices 96, SEO 92; lab LCP 3.4 s,
/// CLS 0.021, TBT 270 ms; field LCP 2.1 s (good), INP 240 ms (needs improvement), CLS 0.05.
pub const MOBILE: &str = include_str!("../fixtures/psi/mobile.json");
/// A test with no field data at all (too few visits to the URL and the origin). Performance 38,
/// lab LCP 6.1 s and CLS 0.31 (both poor).
pub const NO_FIELD: &str = include_str!("../fixtures/psi/no_field.json");
/// Lighthouse could not load the page (`runtimeError`).
pub const RUNTIME_ERROR: &str = include_str!("../fixtures/psi/runtime_error.json");
/// The API's answer when its quota is used up (HTTP 429).
pub const QUOTA_ERROR: &str = include_str!("../fixtures/psi/quota_error.json");

/// [`MOBILE`] with the Performance score and lab LCP changed, for tests that need runs that
/// differ.
pub fn mobile_with(performance: f64, lcp_ms: f64) -> String {
    let mut v: serde_json::Value = serde_json::from_str(MOBILE).expect("fixture parses");
    v["lighthouseResult"]["categories"]["performance"]["score"] = performance.into();
    v["lighthouseResult"]["audits"]["largest-contentful-paint"]["numericValue"] = lcp_ms.into();
    v.to_string()
}

/// [`mobile_with`] without any field data, so the vitals are judged on the lab values.
pub fn lab_only(performance: f64, lcp_ms: f64) -> String {
    let mut v: serde_json::Value = serde_json::from_str(&mobile_with(performance, lcp_ms))
        .expect("fixture parses");
    let o = v.as_object_mut().expect("an object");
    o.remove("loadingExperience");
    o.remove("originLoadingExperience");
    v.to_string()
}
