//! `/dofollow-link-checker` (cloud only): the public backlink checker. A visitor names their site
//! and up to [`MAX_PAGES`] pages that should link to it; a worker opens each page once
//! ([`codoseo_store::backlink_lookups`]) and `/dofollow-link-checker/{id}` shows which links are
//! there, whether they are dofollow, and what could not be checked.
//!
//! The pages are pasted, or come from the visitor's own Google Search Console links export
//! ([`crate::link_import`]): one page from each linking site first.
//!
//! No account, no email and nothing watched afterwards. It opens pages on other sites for anyone
//! who asks, so it has its own Turnstile action, hourly and daily runs per visitor and a cap on
//! runs waiting; the checker itself keeps to each site's robots.txt and pace.

use askama::Template;
use axum::Router;
use axum::extract::multipart::Field;
use axum::extract::{DefaultBodyLimit, Multipart, Path, Query, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::get;
use codoseo_core::backlink::{BacklinkCheck, LinkState, Reading};
use codoseo_core::plan::{Plan, PlanLimits};
use codoseo_store::backlink_lookups::{
    self as lookups, KEEP_DAYS, LookupStatus, MAX_PAGES, Started,
};
use serde::Deserialize;
use url::Url;
use uuid::Uuid;

use crate::abuse::{self, ClientIp};
use crate::config::UmamiConfig;
use crate::error::AppError;
use crate::fmt;
use crate::link_import::{self, Links, MAX_FILE_BYTES};
use crate::render::{Hx, html};
use crate::routes::backlinks::{AnchorView, badge, linking_pages};
use crate::routes::quick::require_cloud;
use crate::routes::sites::{check_public_target, parse_start_url};
use crate::state::AppState;
use crate::turnstile::{self, Action, Verdict};

pub const PATH: &str = "/dofollow-link-checker";
/// What people also call it; not a page of its own yet, so the redirect is a temporary one.
pub const ALIAS: &str = "/backlink-monitor";
/// The most text the pages box may send.
const MAX_TEXT: usize = 64 * 1024;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route(
            PATH,
            get(page)
                .post(start)
                .layer(DefaultBodyLimit::max(MAX_FILE_BYTES + 128 * 1024)),
        )
        .route(&format!("{PATH}/{{id}}"), get(result))
        .route(ALIAS, get(alias))
}

async fn alias(State(state): State<AppState>) -> Result<Response, AppError> {
    require_cloud(&state)?;
    Ok(Redirect::temporary(PATH).into_response())
}

/// The form, as sent back with an error.
#[derive(Default)]
pub struct FormView {
    pub site: String,
    pub pages: String,
    pub error: Option<String>,
    pub left_out: Vec<String>,
}

#[derive(Template)]
#[template(path = "link_checker/index.html")]
pub struct CheckerPage {
    pub base: String,
    pub umami: Option<UmamiConfig>,
    pub form: FormView,
    pub turnstile_site_key: Option<String>,
    pub max: usize,
    /// The largest file read, in MB.
    pub max_mb: usize,
    /// Links a site has on Lite and on Pro.
    pub lite: String,
    pub pro: String,
}

fn plan_links(plan: Plan) -> String {
    fmt::thousands(PlanLimits::for_plan(plan).backlinks)
}

fn render_form(state: &AppState, status: StatusCode, form: FormView) -> Result<Response, AppError> {
    Ok((
        status,
        html(&CheckerPage {
            base: state.config.origin(),
            umami: state.config.umami.clone(),
            form,
            turnstile_site_key: state.config.turnstile.as_ref().map(|t| t.site_key.clone()),
            max: MAX_PAGES,
            max_mb: MAX_FILE_BYTES / 1024 / 1024,
            lite: plan_links(Plan::Lite),
            pro: plan_links(Plan::Pro),
        })?,
    )
        .into_response())
}

async fn page(State(state): State<AppState>) -> Result<Response, AppError> {
    require_cloud(&state)?;
    render_form(&state, StatusCode::OK, FormView::default())
}

/// What the form sent.
#[derive(Default)]
struct Sent {
    site: String,
    pages: String,
    file: Option<Result<Links, String>>,
    /// Added to the form by Cloudflare's Turnstile script.
    turnstile: Option<String>,
}

/// A text field up to `max` bytes; `None` when it is longer or not text.
async fn text(field: &mut Field<'_>, max: usize) -> Option<String> {
    let mut bytes = Vec::new();
    while let Some(chunk) = field.chunk().await.ok()? {
        if bytes.len() + chunk.len() > max {
            return None;
        }
        bytes.extend_from_slice(&chunk);
    }
    String::from_utf8(bytes).ok()
}

async fn read_form(mut multipart: Multipart) -> Result<Sent, String> {
    let mut sent = Sent::default();
    while let Some(mut field) = multipart
        .next_field()
        .await
        .map_err(|e| link_import::upload_error(&e))?
    {
        match field.name() {
            Some("site") => sent.site = text(&mut field, 4096).await.unwrap_or_default(),
            Some("pages") => sent.pages = text(&mut field, MAX_TEXT).await.unwrap_or_default(),
            Some("cf-turnstile-response") => sent.turnstile = text(&mut field, 4096).await,
            Some("file") if field.file_name().is_some_and(|n| !n.is_empty()) => {
                // The form sends the site before the file.
                let site = parse_start_url(&sent.site).ok();
                let read = link_import::read(&mut field, site.as_ref()).await;
                // A file cut off mid-way ends the form too.
                let failed = read.is_err();
                sent.file = Some(read);
                if failed {
                    break;
                }
            }
            _ => {}
        }
    }
    Ok(sent)
}

async fn start(
    State(state): State<AppState>,
    ClientIp(ip): ClientIp,
    multipart: Multipart,
) -> Result<Response, AppError> {
    require_cloud(&state)?;
    let form = match read_form(multipart).await {
        Ok(form) => form,
        Err(error) => {
            let form = FormView {
                error: Some(error),
                ..FormView::default()
            };
            return render_form(&state, StatusCode::BAD_REQUEST, form);
        }
    };
    let text = form.pages;
    let refuse = |status: StatusCode, error: String, left_out: Vec<String>| {
        render_form(
            &state,
            status,
            FormView {
                site: form.site.trim().chars().take(300).collect(),
                pages: text.clone(),
                error: Some(error),
                left_out,
            },
        )
    };
    let bad = StatusCode::BAD_REQUEST;
    let site = match parse_start_url(&form.site).and_then(|u| check_public_target(&u).map(|()| u)) {
        Ok(u) if u.as_str().len() <= 2048 => u,
        Ok(_) => return refuse(bad, "That address is too long.".to_owned(), Vec::new()),
        Err(e) => return refuse(bad, e, Vec::new()),
    };
    let mut pages = linking_pages(&text, &site, MAX_PAGES, state.config.mode);
    // `of`: how many pages the file listed, when it holds more than are opened.
    let mut of = None;
    match form.file {
        None => {}
        Some(Err(e)) => return refuse(bad, e, Vec::new()),
        Some(Ok(links)) => {
            let room = MAX_PAGES - pages.urls.len();
            let pick = link_import::pick(&links, &site, &pages.urls, room, state.config.mode);
            if pick.usable == 0 && pages.urls.is_empty() {
                let why = link_import::nothing_usable(&links, &site);
                return refuse(bad, why, Vec::new());
            }
            of = (pick.usable > pick.urls.len()).then_some(links.listed);
            pages.urls.extend(pick.urls);
        }
    }
    if pages.urls.is_empty() {
        return refuse(
            bad,
            "Upload your Search Console file, or paste at least one page on another site that \
             should link to yours."
                .to_owned(),
            pages.left_out,
        );
    }
    let (status, why) =
        match turnstile::verify(&state, Action::Backlinks, form.turnstile.as_deref(), ip).await {
            Verdict::Passed => (StatusCode::OK, ""),
            Verdict::Failed => (
                bad,
                "The bot check didn't pass. Reload the page and try again.",
            ),
            Verdict::Unavailable => (
                StatusCode::SERVICE_UNAVAILABLE,
                "The bot check isn't answering. Please try again in a minute.",
            ),
        };
    if status != StatusCode::OK {
        return refuse(status, why.to_owned(), Vec::new());
    }
    let hashes: Vec<Vec<u8>> = ip
        .map(|ip| {
            let (today, yesterday) = abuse::ip_hashes(&state.config.secret_key, ip);
            std::iter::once(today).chain(yesterday).collect()
        })
        .unwrap_or_default();
    let urls: Vec<String> = pages.urls.iter().map(Url::to_string).collect();
    match lookups::start(&state.pool, site.as_str(), &urls, &hashes).await? {
        Started::Queued(id) => {
            let of = of.map(|n| format!("?of={n}")).unwrap_or_default();
            Ok(Redirect::to(&format!("{PATH}/{id}{of}")).into_response())
        }
        Started::Busy => refuse(
            StatusCode::SERVICE_UNAVAILABLE,
            "Many checks are running right now. Please try again in a minute.".to_owned(),
            Vec::new(),
        ),
        Started::Limited { retry_after_secs } => {
            let mut res = refuse(
                StatusCode::TOO_MANY_REQUESTS,
                format!(
                    "The limit is {} checks an hour and {} a day for each visitor, and you've \
                     used them. Try again in {}.",
                    lookups::PER_HOUR,
                    lookups::PER_DAY,
                    abuse::wait_text(retry_after_secs)
                ),
                Vec::new(),
            )?;
            res.headers_mut()
                .insert(header::RETRY_AFTER, HeaderValue::from(retry_after_secs));
            Ok(res)
        }
    }
}

/// One page's result.
pub struct ResultRow {
    pub url: String,
    pub short: String,
    pub tone: &'static str,
    pub label: &'static str,
    pub anchor: Option<AnchorView>,
    pub note: Option<String>,
    pub redirected: Option<String>,
}

fn row(url: &str, check: Option<&BacklinkCheck>, ended: bool) -> ResultRow {
    let (tone, label, anchor, note) = match check.map(|c| &c.reading) {
        None if ended => ("muted", "Couldn't check", None, None),
        None => ("muted", "Checking", None, None),
        Some(Reading::Found { link }) => {
            let state = if link.is_dofollow() {
                LinkState::Dofollow
            } else {
                LinkState::Nofollow
            };
            let (tone, label) = badge(state, Some(link));
            (tone, label, Some(AnchorView::new(link)), None)
        }
        Some(Reading::Missing) => {
            let (tone, label) = badge(LinkState::Missing, None);
            (tone, label, None, None)
        }
        Some(Reading::PageGone { status }) => (
            "err",
            "Page gone",
            None,
            Some(match status {
                0 => "No server answers at this address.".to_owned(),
                s => format!("The page answered HTTP {s}."),
            }),
        ),
        Some(Reading::Unknown { why }) => {
            ("muted", "Couldn't check", None, Some(format!("{why}.")))
        }
    };
    ResultRow {
        url: url.to_owned(),
        short: fmt::bare_url(url).to_owned(),
        tone,
        label,
        anchor,
        note,
        redirected: check
            .and_then(|c| c.final_url.as_deref())
            .map(|u| fmt::bare_url(u).to_owned()),
    }
}

/// One count above the results.
pub struct Tally {
    pub n: usize,
    pub label: &'static str,
    pub tone: &'static str,
}

/// The results so far: what the poll swaps.
pub struct ResultsView {
    pub poll: Option<String>,
    /// `Opening 7 of 20 pages`, while it runs.
    pub progress: Option<String>,
    pub tallies: Vec<Tally>,
    pub rows: Vec<ResultRow>,
    pub failed: bool,
}

#[derive(Template)]
#[template(path = "link_checker/results_partial.html")]
struct ResultsPartial {
    results: ResultsView,
}

#[derive(Template)]
#[template(path = "link_checker/results.html")]
pub struct ResultsPage {
    pub umami: Option<UmamiConfig>,
    pub domain: String,
    pub results: ResultsView,
    /// `9,451`: the pages in the visitor's file, when these are only some of them.
    pub of: Option<String>,
    pub keep_days: i32,
    pub lite: String,
    pub pro: String,
}

fn results_view(l: &lookups::Lookup) -> ResultsView {
    let open = matches!(l.status, LookupStatus::Queued | LookupStatus::Running);
    let rows: Vec<ResultRow> = l
        .pages
        .iter()
        .map(|(url, check)| row(url, check.as_ref(), !open))
        .collect();
    let done = l.pages.iter().filter(|(_, c)| c.is_some()).count();
    let count = |tone: &str| rows.iter().filter(|r| r.tone == tone).count();
    let waiting = rows.iter().filter(|r| r.label == "Checking").count();
    ResultsView {
        poll: open.then(|| format!("{PATH}/{}", l.id)),
        progress: open.then(|| match l.status {
            LookupStatus::Queued => "Waiting for a free checker".to_owned(),
            _ => format!("Opened {done} of {} pages", l.pages.len()),
        }),
        tallies: vec![
            Tally {
                n: count("ok"),
                label: "dofollow",
                tone: "ok",
            },
            Tally {
                n: count("warn"),
                label: "nofollow, sponsored or UGC",
                tone: "warn",
            },
            Tally {
                n: count("err"),
                label: "no link or page gone",
                tone: "err",
            },
            Tally {
                n: count("muted") - waiting,
                label: "couldn't check",
                tone: "muted",
            },
        ],
        rows,
        failed: l.status == LookupStatus::Failed,
    }
}

#[derive(Deserialize)]
struct ResultQuery {
    of: Option<u32>,
}

async fn result(
    State(state): State<AppState>,
    hx: Hx,
    Path(id): Path<String>,
    Query(q): Query<ResultQuery>,
) -> Result<Response, AppError> {
    require_cloud(&state)?;
    let id: Uuid = id.parse().map_err(|_| AppError::NotFound)?;
    let lookup = lookups::get(&state.pool, id)
        .await?
        .ok_or(AppError::NotFound)?;
    let results = results_view(&lookup);
    if hx.partial() {
        return Ok(html(&ResultsPartial { results })?.into_response());
    }
    let domain = Url::parse(&lookup.site)
        .ok()
        .and_then(|u| u.host_str().map(str::to_owned))
        .unwrap_or(lookup.site);
    Ok(html(&ResultsPage {
        umami: state.config.umami.clone(),
        domain,
        of: q
            .of
            .filter(|n| *n as usize > results.rows.len())
            .map(fmt::thousands),
        results,
        keep_days: KEEP_DAYS,
        lite: plan_links(Plan::Lite),
        pro: plan_links(Plan::Pro),
    })?
    .into_response())
}
