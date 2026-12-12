//! `/sites`: the account's sites and the add-site form (onboarding when there are none).

use askama::Template;
use axum::extract::{Path, State};
use axum::http::HeaderName;
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::get;
use axum::{Form, Router};
use codoseo_core::crawl::AddressPolicy;
use codoseo_core::plan::{Plan, PlanLimits, Schedule};
use codoseo_store::sites::CreateOutcome;
use serde::Deserialize;
use url::Url;

use crate::auth::CurrentUser;
use crate::config::Mode;
use crate::error::AppError;
use crate::fmt;
use crate::layout::{Screen, Shell, icon_url, initial};
use crate::render::{Hx, ToastKind, html, toast};
use crate::state::AppState;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/sites", get(index).post(create))
        .route("/s/{site}/delete", axum::routing::post(delete))
}

/// Priority lane for a site's first crawl (spec section 10).
pub const FIRST_CRAWL_PRIORITY: i16 = 1;

pub struct SiteCard {
    pub id: String,
    pub domain: String,
    pub initial: String,
    /// The site's own icon, when its newest crawl found one.
    pub icon: Option<String>,
    pub href: String,
    /// The start URL when it isn't just the homepage, e.g. `example.com/blog`.
    pub start: Option<String>,
    pub added: String,
    pub overall: Option<i16>,
    pub seo: Option<i16>,
    pub geo: Option<i16>,
    /// The accessibility score; `None` before a crawl that kept one.
    pub a11y: Option<i16>,
    /// `240 pages`, once a crawl finished.
    pub pages: Option<String>,
    /// `6 failing checks`, once a crawl finished.
    pub failing: Option<String>,
    /// `crawled 2h ago` or `not crawled yet`.
    pub last_crawl: String,
    /// Dot class (`running`, `queued`, `off` or empty) and label for the status line.
    pub status: (&'static str, &'static str),
    /// The site the sidebar shows.
    pub current: bool,
}

impl SiteCard {
    /// The score's colour, by the same bands as the crawl history.
    pub fn tone(score: &Option<i16>) -> &'static str {
        match score {
            Some(s) if *s >= 90 => "c-ok",
            Some(s) if *s >= 70 => "c-warn",
            Some(_) => "c-err",
            None => "faint",
        }
    }

    pub fn shown(score: &Option<i16>) -> String {
        score.map_or_else(|| "–".to_owned(), |s| s.to_string())
    }
}

#[derive(Template)]
#[template(path = "sites/index.html")]
pub struct SitesPage {
    pub shell: Shell,
    pub cards: Vec<SiteCard>,
    pub form: AddSiteForm,
    pub limit_note: Option<String>,
    /// Cloud only: a site was stopped by the plan, so link to the picker.
    pub stopped_by_plan: bool,
}

#[derive(Template)]
#[template(path = "sites/form.html")]
pub struct AddSiteForm {
    pub url: String,
    pub error: Option<String>,
    pub can_add: bool,
    pub first: bool,
}

async fn index(State(state): State<AppState>, user: CurrentUser) -> Result<Response, AppError> {
    Ok(render_index(&state, &user).await?.into_response())
}

async fn render_index(
    state: &AppState,
    user: &CurrentUser,
) -> Result<axum::response::Html<String>, AppError> {
    let shell = Shell::load(state, user, None, Screen::Sites).await?;
    let pool = &state.pool;
    let sites = codoseo_store::sites::list_for_account(pool, user.id()).await?;
    let icons = codoseo_store::sites::icon_versions_for_account(pool, user.id()).await?;
    let current = shell.current.as_ref().map(|c| c.id);
    let mut cards = Vec::with_capacity(sites.len());
    for s in &sites {
        let latest = codoseo_store::crawls::latest_done(pool, s.id).await?;
        let active = codoseo_store::crawls::active(pool, s.id).await?;
        let summary = latest.as_ref().and_then(|c| c.summary());
        let status = match &active {
            Some(c) if c.status == codoseo_store::crawls::CrawlStatus::Running => {
                ("running", "Crawling now")
            }
            Some(_) => ("queued", "Crawl queued"),
            None if !s.monitoring_active => ("off", "Paused by plan"),
            None => match s.schedule.as_deref() {
                Some("daily") => ("", "Monitored daily"),
                Some("weekly") => ("", "Monitored weekly"),
                Some(_) => ("", "Monitored"),
                None => ("off", "Not monitored"),
            },
        };
        cards.push(SiteCard {
            id: s.id.to_string(),
            domain: s.domain.clone(),
            initial: initial(&s.domain),
            icon: icon_url(&icons, s.id),
            href: format!("/s/{}/audit", s.id),
            start: start_label(&s.start_url),
            added: fmt::date(s.created_at),
            overall: latest
                .as_ref()
                .and_then(|c| c.overall_score.or(c.health_score)),
            seo: latest.as_ref().and_then(|c| c.health_score),
            geo: latest.as_ref().and_then(|c| c.geo_score),
            a11y: latest.as_ref().and_then(|c| c.a11y_score),
            pages: summary.as_ref().map(|x| {
                let n = x.report_summary.pages;
                format!(
                    "{} page{}",
                    fmt::thousands(n),
                    if n == 1 { "" } else { "s" }
                )
            }),
            failing: latest.as_ref().and_then(|c| {
                let failing = c.checks_total? - c.checks_passed?;
                Some(match failing {
                    0 => "all checks pass".to_owned(),
                    1 => "1 failing check".to_owned(),
                    n => format!("{n} failing checks"),
                })
            }),
            last_crawl: match latest.as_ref().and_then(|c| c.finished_at) {
                Some(at) => format!("crawled {}", fmt::ago(at)),
                None => "not crawled yet".to_owned(),
            },
            status,
            current: current == Some(s.id),
        });
    }
    let limit_note = PlanLimits::for_plan(user.account.plan)
        .max_sites
        .map(|max| format!("{} of {max} sites on your plan", sites.len()));
    let form = AddSiteForm {
        url: String::new(),
        error: None,
        can_add: shell.can_add_site,
        first: cards.is_empty(),
    };
    let stopped_by_plan =
        state.config.mode == Mode::Cloud && super::billing::has_stopped_sites(&sites);
    html(&SitesPage {
        shell,
        cards,
        form,
        limit_note,
        stopped_by_plan,
    })
}

/// The start URL without its scheme, when it is more than the bare homepage.
fn start_label(start_url: &str) -> Option<String> {
    let url = Url::parse(start_url).ok()?;
    let rest = &url[url::Position::BeforePath..];
    (rest != "/").then(|| format!("{}{rest}", url.host_str().unwrap_or_default()))
}

#[derive(Deserialize)]
pub struct DeleteSite {
    /// The domain, typed again to confirm.
    #[serde(default)]
    confirm: String,
}

/// `POST /s/{site}/delete`: removes the site and all its data, once its domain is typed back.
async fn delete(
    State(state): State<AppState>,
    user: CurrentUser,
    hx: Hx,
    Path(site): Path<String>,
    Form(form): Form<DeleteSite>,
) -> Result<Response, AppError> {
    let id = super::audit::site_id(&site)?;
    let site = codoseo_store::sites::get_for_account(&state.pool, user.id(), id)
        .await?
        .ok_or(AppError::NotFound)?;
    if !form.confirm.trim().eq_ignore_ascii_case(&site.domain) {
        return Err(AppError::BadRequest(format!(
            "Type {} to confirm deleting it.",
            site.domain
        )));
    }
    if !codoseo_store::sites::delete(&state.pool, user.id(), site.id).await? {
        return Err(AppError::NotFound);
    }
    tracing::info!(site = %site.id, domain = %site.domain, "site deleted");
    if hx.request {
        // A boosted form: show the list in place, with the address bar back on /sites.
        let page = render_index(&state, &user).await?;
        let msg = format!("Deleted {}", site.domain);
        return Ok((
            [
                toast(ToastKind::Ok, &msg),
                (
                    HeaderName::from_static("hx-push-url"),
                    axum::http::HeaderValue::from_static("/sites"),
                ),
            ],
            page,
        )
            .into_response());
    }
    Ok(Redirect::to("/sites").into_response())
}

#[derive(Deserialize)]
pub struct NewSite {
    url: String,
}

/// Turns what the user typed (`example.com`, `https://example.com/blog`) into a start URL.
pub fn parse_start_url(raw: &str) -> Result<Url, String> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Err("Enter your site's address, like example.com.".to_owned());
    }
    let with_scheme = if raw.contains("://") {
        raw.to_owned()
    } else {
        format!("https://{raw}")
    };
    let mut url =
        Url::parse(&with_scheme).map_err(|_| "That isn't a valid web address.".to_owned())?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err("Only http and https sites can be crawled.".to_owned());
    }
    // `example.com.` is `example.com`: the trailing dot would otherwise make a second site and
    // dodge the audit reuse.
    let host = url.host_str().unwrap_or_default().trim_end_matches('.');
    if host.is_empty() || (!host.contains('.') && host != "localhost") {
        return Err("That isn't a valid web address.".to_owned());
    }
    if url.host_str().is_some_and(|h| h.ends_with('.')) {
        let trimmed = host.to_owned();
        url.set_host(Some(&trimmed))
            .map_err(|_| "That isn't a valid web address.".to_owned())?;
    }
    url.set_fragment(None);
    Ok(url)
}

/// How often a new site on `plan` is crawled on a schedule: daily on paid plans, weekly on Free.
pub fn schedule_for(plan: Plan) -> Option<&'static str> {
    match PlanLimits::for_plan(plan).fastest_schedule {
        Some(Schedule::Daily) if plan != Plan::Free => Some("daily"),
        Some(_) => Some("weekly"),
        None => None,
    }
}

/// What the cloud says to an address it won't crawl.
const PRIVATE_TARGET: &str = "That address is private or internal, so we can't audit it.";

/// In the cloud, refuses addresses the crawler would refuse anyway, so the person hears it at
/// the form instead of from a failed crawl. IP literals go through the crawler's own guard;
/// host names are also checked when they are fetched, after DNS (and after every redirect).
pub fn check_public_target(url: &Url) -> Result<(), String> {
    if let Some(host) = url.host_str() {
        let host = host.trim_end_matches('.').to_ascii_lowercase();
        let internal_name = host == "localhost"
            || [".localhost", ".local", ".internal", ".localdomain", ".lan"]
                .iter()
                .any(|suffix| host.ends_with(suffix));
        if internal_name {
            return Err(PRIVATE_TARGET.to_owned());
        }
    }
    codoseo_crawler::guard::check_url(url, AddressPolicy::Public)
        .map_err(|_| PRIVATE_TARGET.to_owned())
}

async fn create(
    State(state): State<AppState>,
    user: CurrentUser,
    hx: Hx,
    Form(form): Form<NewSite>,
) -> Result<Response, AppError> {
    let limits = PlanLimits::for_plan(user.account.plan);
    let count = codoseo_store::sites::count_for_account(&state.pool, user.id()).await?;
    let first = count == 0;
    let invalid = |msg: String| -> Result<Response, AppError> {
        let f = AddSiteForm {
            url: form.url.trim().to_owned(),
            error: Some(msg),
            can_add: true,
            first,
        };
        if hx.request {
            // The form is boosted (a normal navigation on success), so send the corrected form
            // back into its own place rather than over the page.
            Ok((
                [
                    (HeaderName::from_static("hx-retarget"), "#add-site"),
                    (HeaderName::from_static("hx-reswap"), "outerHTML"),
                ],
                html(&f)?,
            )
                .into_response())
        } else {
            Err(AppError::BadRequest(f.error.unwrap_or_default()))
        }
    };

    let max_sites = limits.max_sites.map(i64::from);
    let limit_reached = || {
        let max = max_sites.unwrap_or_default();
        AppError::Limit(format!(
            "Your plan includes {max} site{}. Remove one or upgrade to add more.",
            if max == 1 { "" } else { "s" }
        ))
    };
    let over_limit = |e: AppError| -> Result<Response, AppError> {
        match e {
            AppError::Limit(msg) if hx.request => invalid(msg),
            e => Err(e),
        }
    };
    // A quick check before validating the address; `create_checked` makes the final call.
    if max_sites.is_some_and(|max| count >= max) {
        return over_limit(limit_reached());
    }
    let start = match parse_start_url(&form.url) {
        Ok(u) => u,
        Err(msg) => return invalid(msg),
    };
    if state.config.mode == Mode::Cloud
        && let Err(msg) = check_public_target(&start)
    {
        return invalid(msg);
    }
    let domain = start.host_str().unwrap_or_default().to_lowercase();
    let schedule = schedule_for(user.account.plan);
    let outcome = codoseo_store::sites::create_checked(
        &state.pool,
        user.id(),
        &domain,
        start.as_str(),
        schedule,
        max_sites,
        FIRST_CRAWL_PRIORITY,
        None,
    )
    .await?;
    match outcome {
        CreateOutcome::Created(site) => {
            super::settings_alerts::default_rules_for_site(&state, user.id(), site.id).await;
            Ok(Redirect::to(&format!("/s/{}/audit", site.id)).into_response())
        }
        CreateOutcome::LimitReached => over_limit(limit_reached()),
        CreateOutcome::Duplicate => invalid(format!("{domain} is already one of your sites.")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn public_targets() {
        let ok = |s: &str| check_public_target(&Url::parse(s).unwrap());
        assert!(ok("https://example.com/").is_ok());
        assert!(ok("https://93.184.216.34/").is_ok());
        for bad in [
            "http://localhost/",
            "http://app.localhost/",
            "http://127.0.0.1/",
            "http://10.1.2.3/",
            "http://192.168.0.1/",
            "http://172.16.0.1/",
            "http://169.254.169.254/",
            "http://[::1]/",
            "http://[::ffff:127.0.0.1]/",
            "http://2130706433/",
            "http://nas.local/",
            "http://db.internal/",
        ] {
            assert!(ok(bad).is_err(), "{bad} must be refused");
        }
    }

    #[test]
    fn start_urls() {
        assert_eq!(
            parse_start_url("example.com").unwrap().as_str(),
            "https://example.com/"
        );
        assert_eq!(
            parse_start_url(" http://Example.com/blog#x ")
                .unwrap()
                .as_str(),
            "http://example.com/blog"
        );
        assert!(parse_start_url("").is_err());
        assert!(parse_start_url("ftp://example.com").is_err());
        assert!(parse_start_url("nodot").is_err());
        // A trailing dot is the same host.
        assert_eq!(
            parse_start_url("Example.com.").unwrap().as_str(),
            "https://example.com/"
        );
        assert_eq!(
            parse_start_url("https://example.com.../a?b=1")
                .unwrap()
                .as_str(),
            "https://example.com/a?b=1"
        );
        assert!(parse_start_url("https://.").is_err());
        assert!(parse_start_url("nodot.").is_err());
    }
}
