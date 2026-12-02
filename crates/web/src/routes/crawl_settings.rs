//! `/s/{site}/crawl-settings`: what a crawl of the site fetches and how fast
//! ([`codoseo_core::crawl_settings::CrawlSettings`]), next to the site policy's tabs.
//!
//! One form: paths to skip, paths to keep to, how many clicks deep to follow links, the query
//! parameters to drop, whether subdomains belong to the site, and the speed (only ever slower
//! than the default). A save checks the settings ([`CrawlSettings::validate`]) and shows every
//! problem beside its field, in the form as it was sent; nothing is saved then. Saved settings
//! apply from the next crawl, whatever starts it. The rail shows what the latest crawl fetched
//! and how many URLs the settings kept out of it.
//!
//! No-signup audits have no settings: the worker ignores them for those crawls.

use askama::Template;
use axum::extract::{Path, State};
use axum::http::{HeaderName, HeaderValue};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::{Form, Router};
use codoseo_core::crawl_settings::{
    CrawlSettings, MAX_DEPTH, MAX_PARAMS, MAX_PATTERNS, MAX_RPS, QueryParams, SettingsError,
};
use codoseo_core::output::StopReason;
use codoseo_core::pattern::PathPattern;
use codoseo_store::sites::Site;

use crate::auth::{CurrentUser, load_site};
use crate::error::AppError;
use crate::fmt;
use crate::layout::{Screen, Shell};
use crate::render::{Hx, ToastKind, html, toast};
use crate::routes::audit::site_id;
use crate::routes::crawl_access::{self, AccessView};
use crate::state::AppState;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/s/{site}/crawl-settings", get(page).post(save))
        .route(
            "/s/{site}/crawl-settings/access",
            post(super::crawl_access::save),
        )
        .route(
            "/s/{site}/crawl-settings/verify",
            post(super::crawl_access::verify_now),
        )
}

/// The speeds the form offers, fastest first: the default and two gentler ones.
const SPEEDS: [(u8, &str); 3] = [
    (MAX_RPS, "Normal: 5 pages a second"),
    (2, "Gentle: 2 pages a second"),
    (1, "Slowest: 1 page a second"),
];

pub struct Choice {
    pub id: &'static str,
    pub value: &'static str,
    pub label: &'static str,
    pub checked: bool,
}

pub struct SpeedOpt {
    pub value: u8,
    pub label: &'static str,
    pub selected: bool,
}

/// What the latest finished crawl fetched, for the rail.
pub struct LastCrawl {
    pub number: i64,
    /// `2 h ago`.
    pub when: String,
    /// `240`.
    pub pages: String,
    /// `1,204`; `None` when the settings kept nothing out.
    pub skipped: Option<String>,
    /// Why it stopped, when it didn't simply finish.
    pub stop: Option<&'static str>,
}

/// The form as shown: the saved settings, or what was sent with the reasons it can't be saved.
pub struct FormView {
    /// One path per line.
    pub exclude: String,
    pub include: String,
    /// Empty for no limit.
    pub depth: String,
    pub params: Vec<Choice>,
    /// `utm_*, sort, color`.
    pub param_names: String,
    pub subdomains: bool,
    pub speeds: Vec<SpeedOpt>,
    pub exclude_errors: Vec<String>,
    pub include_errors: Vec<String>,
    pub depth_errors: Vec<String>,
    pub params_errors: Vec<String>,
    pub speed_errors: Vec<String>,
}

#[derive(Template)]
#[template(path = "crawl_settings/index.html")]
pub struct CrawlSettingsPage {
    pub shell: Shell,
    pub base: String,
    pub domain: String,
    /// The site's own host without `www.`, for the subdomain example: `example.com`.
    pub host: String,
    pub form: FormView,
    /// False when the form has problems: the summary above it lists them.
    pub valid: bool,
    /// The saved settings differ from the defaults.
    pub custom: bool,
    pub last: Option<LastCrawl>,
    pub max_patterns: usize,
    pub max_params: usize,
    pub max_depth: u16,
    /// The Access group: basic auth, headers, robots.txt, user agent, and verification.
    pub access: AccessView,
}

/// The settings a form describes, or the problems with it. Lists take one entry per line (commas
/// work too); a path typed without its leading `/`, or as a full address on the site, is read as
/// the path.
fn from_form(fields: &[(String, String)]) -> (CrawlSettings, FormInput, Vec<SettingsError>) {
    let last = |key: &str| {
        fields
            .iter()
            .rev()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
    };
    let input = FormInput {
        exclude: last("exclude").unwrap_or_default().to_owned(),
        include: last("include").unwrap_or_default().to_owned(),
        depth: last("depth").unwrap_or_default().trim().to_owned(),
        params: last("params").unwrap_or("keep").to_owned(),
        param_names: last("param_names").unwrap_or_default().to_owned(),
        subdomains: last("subdomains") == Some("on"),
        speed: last("speed").unwrap_or_default().trim().to_owned(),
    };
    let mut errors = Vec::new();
    let max_depth = if input.depth.is_empty() {
        None
    } else {
        match input.depth.parse::<u16>() {
            Ok(d) => Some(d),
            Err(_) => {
                errors.push(SettingsError {
                    field: "max_depth",
                    message: format!(
                        "Enter a number of clicks from 1 to {MAX_DEPTH}, or leave it empty."
                    ),
                });
                None
            }
        }
    };
    // Names hold no spaces, so spaces separate them too.
    let names: Vec<String> = input
        .param_names
        .split([',', '\n', '\r', ' ', '\t'])
        .map(|n| n.trim().trim_start_matches(['?', '&']))
        .filter(|n| !n.is_empty())
        .map(str::to_owned)
        .collect();
    let query_params = match input.params.as_str() {
        "strip_all" => QueryParams::StripAll,
        "strip" => QueryParams::Strip(dedup(names)),
        _ => QueryParams::Keep,
    };
    let requests_per_sec = match input.speed.parse::<u8>() {
        Ok(r) if r == MAX_RPS => None,
        Ok(r) => Some(r),
        Err(_) if input.speed.is_empty() => None,
        Err(_) => Some(0),
    };
    let settings = CrawlSettings {
        exclude: patterns(&input.exclude),
        include: patterns(&input.include),
        max_depth,
        query_params,
        subdomains: input.subdomains,
        requests_per_sec,
    };
    if let Err(e) = settings.validate() {
        errors.extend(e);
    }
    (settings, input, errors)
}

/// What was typed, kept to show the form again.
struct FormInput {
    exclude: String,
    include: String,
    depth: String,
    params: String,
    param_names: String,
    subdomains: bool,
    speed: String,
}

fn split_list(text: &str) -> impl Iterator<Item = &str> {
    text.split(['\n', '\r', ','])
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn dedup(list: Vec<String>) -> Vec<String> {
    let mut out: Vec<String> = Vec::with_capacity(list.len());
    for s in list {
        if !out.contains(&s) {
            out.push(s);
        }
    }
    out
}

/// The patterns of one list field: `/cart/*`, `cart/*` and `https://shop.example/cart/*` are
/// the same rule.
fn patterns(text: &str) -> Vec<PathPattern> {
    let list = split_list(text)
        .map(|p| {
            let p = match p.split_once("://") {
                Some(("http" | "https", rest)) => rest.find('/').map_or("/", |i| &rest[i..]),
                _ => p,
            };
            if p.starts_with('/') || p.contains(char::is_whitespace) {
                p.to_owned()
            } else {
                format!("/{p}")
            }
        })
        .collect();
    dedup(list).into_iter().map(PathPattern).collect()
}

fn lines(list: &[PathPattern]) -> String {
    list.iter()
        .map(PathPattern::as_str)
        .collect::<Vec<_>>()
        .join("\n")
}

fn params_choices(mode: &str) -> Vec<Choice> {
    [
        ("cs-params-keep", "keep", "Keep them all"),
        ("cs-params-some", "strip", "Remove these"),
        ("cs-params-all", "strip_all", "Remove them all"),
    ]
    .into_iter()
    .map(|(id, value, label)| Choice {
        id,
        value,
        label,
        checked: value == mode,
    })
    .collect()
}

fn speeds(selected: u8) -> Vec<SpeedOpt> {
    SPEEDS
        .iter()
        .map(|&(value, label)| SpeedOpt {
            value,
            label,
            selected: value == selected,
        })
        .collect()
}

fn errors_for(errors: &[SettingsError], field: &str) -> Vec<String> {
    errors
        .iter()
        .filter(|e| e.field == field)
        .map(|e| e.message.clone())
        .collect()
}

/// The form for saved `settings`.
fn view(settings: &CrawlSettings) -> FormView {
    let (mode, names) = match &settings.query_params {
        QueryParams::Keep => ("keep", String::new()),
        QueryParams::StripAll => ("strip_all", String::new()),
        QueryParams::Strip(names) => ("strip", names.join(", ")),
    };
    FormView {
        exclude: lines(&settings.exclude),
        include: lines(&settings.include),
        depth: settings
            .max_depth
            .map(|d| d.to_string())
            .unwrap_or_default(),
        params: params_choices(mode),
        param_names: names,
        subdomains: settings.subdomains,
        speeds: speeds(settings.requests_per_sec.unwrap_or(MAX_RPS)),
        exclude_errors: Vec::new(),
        include_errors: Vec::new(),
        depth_errors: Vec::new(),
        params_errors: Vec::new(),
        speed_errors: Vec::new(),
    }
}

/// The form as it was sent, with its problems beside each field.
fn sent_view(input: FormInput, errors: &[SettingsError]) -> FormView {
    let mode = match input.params.as_str() {
        "strip" => "strip",
        "strip_all" => "strip_all",
        _ => "keep",
    };
    FormView {
        exclude: input.exclude,
        include: input.include,
        depth: input.depth,
        params: params_choices(mode),
        param_names: input.param_names,
        subdomains: input.subdomains,
        speeds: speeds(input.speed.parse().unwrap_or(MAX_RPS)),
        exclude_errors: errors_for(errors, "exclude"),
        include_errors: errors_for(errors, "include"),
        depth_errors: errors_for(errors, "max_depth"),
        params_errors: errors_for(errors, "query_params"),
        speed_errors: errors_for(errors, "requests_per_sec"),
    }
}

fn stop_label(stop: &StopReason) -> Option<&'static str> {
    match stop {
        StopReason::Completed => None,
        StopReason::PageLimit => Some("It stopped at your plan's page limit."),
        StopReason::TimeLimit => Some("It stopped at the time limit."),
        StopReason::SizeLimit => Some(
            "It stopped at the size limit: the pages hold more data than one crawl keeps. Skipping \
             paths you don't need helps.",
        ),
        StopReason::RobotsBlocked => Some("robots.txt blocked the whole site."),
        StopReason::Blocked(r) if r == codoseo_crawler::preflight::AUTH_REJECTED_MSG => {
            Some("The site rejected the username or password saved under Access.")
        }
        StopReason::Blocked(_) => Some("The site blocked the crawler."),
        StopReason::Unreachable(_) => Some("The site could not be reached."),
    }
}

async fn last_crawl(state: &AppState, site: &Site) -> Result<Option<LastCrawl>, AppError> {
    let Some(c) = codoseo_store::crawls::latest_done(&state.pool, site.id).await? else {
        return Ok(None);
    };
    let Some(s) = c.summary() else {
        return Ok(None);
    };
    let skipped = s.report_summary.skipped_by_settings;
    Ok(Some(LastCrawl {
        number: c.number,
        when: c.finished_at.map(fmt::ago).unwrap_or_default(),
        pages: fmt::thousands(s.report_summary.pages),
        skipped: (skipped > 0).then(|| fmt::thousands(skipped)),
        stop: stop_label(&s.stop_reason),
    }))
}

fn host_of(site: &Site) -> String {
    let host = url::Url::parse(&site.start_url)
        .ok()
        .and_then(|u| u.host_str().map(str::to_owned))
        .unwrap_or_else(|| site.domain.clone());
    host.strip_prefix("www.").unwrap_or(&host).to_owned()
}

async fn build(
    state: &AppState,
    user: &CurrentUser,
    site: &Site,
    saved: &CrawlSettings,
    form: FormView,
    valid: bool,
    access: AccessView,
) -> Result<CrawlSettingsPage, AppError> {
    Ok(CrawlSettingsPage {
        shell: Shell::load(state, user, Some(site), Screen::Policy).await?,
        base: format!("/s/{}", site.id),
        domain: site.domain.clone(),
        host: host_of(site),
        form,
        valid,
        custom: !saved.is_default(),
        last: last_crawl(state, site).await?,
        max_patterns: MAX_PATTERNS,
        max_params: MAX_PARAMS,
        max_depth: MAX_DEPTH,
        access,
    })
}

/// The screen with the saved settings and `access` as given (the Access group's own saves).
pub(crate) async fn render_with_access(
    state: &AppState,
    user: &CurrentUser,
    site: &Site,
    access: AccessView,
) -> Result<Response, AppError> {
    let current = saved(state, user, site).await?;
    let valid = !access.has_errors();
    let page = build(state, user, site, &current, view(&current), valid, access).await?;
    Ok(html(&page)?.into_response())
}

async fn saved(
    state: &AppState,
    user: &CurrentUser,
    site: &Site,
) -> Result<CrawlSettings, AppError> {
    codoseo_store::sites::crawl_settings(&state.pool, user.id(), site.id)
        .await?
        .ok_or(AppError::NotFound)
}

async fn page(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(site): Path<String>,
) -> Result<Response, AppError> {
    let site = load_site(&state, &user, site_id(&site)?).await?;
    let current = saved(&state, &user, &site).await?;
    let access = crawl_access::view(&state, &user, &site, None).await?;
    let page = build(&state, &user, &site, &current, view(&current), true, access).await?;
    Ok(html(&page)?.into_response())
}

async fn save(
    State(state): State<AppState>,
    user: CurrentUser,
    hx: Hx,
    Path(site): Path<String>,
    Form(fields): Form<Vec<(String, String)>>,
) -> Result<Response, AppError> {
    let site = load_site(&state, &user, site_id(&site)?).await?;
    let current = saved(&state, &user, &site).await?;
    let (settings, input, errors) = from_form(&fields);
    if !errors.is_empty() {
        // Shown in the form as it was sent; nothing is saved.
        let access = crawl_access::view(&state, &user, &site, None).await?;
        let page = build(
            &state,
            &user,
            &site,
            &current,
            sent_view(input, &errors),
            false,
            access,
        )
        .await?;
        return Ok(html(&page)?.into_response());
    }
    if !codoseo_store::sites::set_crawl_settings(&state.pool, user.id(), site.id, &settings).await?
    {
        return Err(AppError::NotFound);
    }
    tracing::info!(site = %site.id, "crawl settings saved");
    let to = format!("/s/{}/crawl-settings", site.id);
    if !hx.request {
        return Ok(Redirect::to(&to).into_response());
    }
    let access = crawl_access::view(&state, &user, &site, None).await?;
    let page = build(
        &state,
        &user,
        &site,
        &settings,
        view(&settings),
        true,
        access,
    )
    .await?;
    let url = HeaderValue::from_str(&to).map_err(AppError::internal)?;
    Ok((
        [
            toast(
                ToastKind::Ok,
                "Crawl settings saved · they apply from the next crawl",
            ),
            (HeaderName::from_static("hx-replace-url"), url),
        ],
        html(&page)?,
    )
        .into_response())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn form(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect()
    }

    #[test]
    fn an_empty_form_is_the_default() {
        let (s, _, errors) = from_form(&form(&[("subdomains", "off"), ("speed", "5")]));
        assert!(errors.is_empty());
        assert!(s.is_default());
    }

    #[test]
    fn lists_take_lines_or_commas_and_forgive_a_missing_slash() {
        let (s, _, errors) = from_form(&form(&[
            (
                "exclude",
                "/search\r\ncart/*, https://shop.example/tag/*\n\n/search",
            ),
            ("include", ""),
            ("depth", " 3 "),
            ("params", "strip"),
            ("param_names", "utm_*, sort ?color"),
            ("subdomains", "off"),
            ("subdomains", "on"),
            ("speed", "2"),
        ]));
        assert!(errors.is_empty(), "{errors:?}");
        let ex: Vec<&str> = s.exclude.iter().map(PathPattern::as_str).collect();
        assert_eq!(ex, ["/search", "/cart/*", "/tag/*"]);
        assert_eq!(s.max_depth, Some(3));
        assert_eq!(
            s.query_params,
            QueryParams::Strip(vec!["utm_*".into(), "sort".into(), "color".into()])
        );
        assert!(s.subdomains);
        assert_eq!(s.requests_per_sec, Some(2));
    }

    #[test]
    fn problems_are_kept_per_field() {
        let (_, input, errors) = from_form(&form(&[
            ("exclude", "/a b"),
            ("depth", "deep"),
            ("params", "strip"),
            ("param_names", ""),
            ("speed", "9"),
        ]));
        let v = sent_view(input, &errors);
        assert_eq!(v.exclude, "/a b");
        assert_eq!(v.depth, "deep");
        assert_eq!(v.exclude_errors.len(), 1);
        assert_eq!(v.depth_errors.len(), 1);
        assert_eq!(v.params_errors.len(), 1);
        assert_eq!(v.speed_errors.len(), 1);
        assert!(v.params.iter().any(|c| c.value == "strip" && c.checked));
    }
}
