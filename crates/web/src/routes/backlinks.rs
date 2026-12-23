//! `/s/{site}/backlinks`: the pages on other sites that the owner says link to theirs, and what
//! the last check of each read ([`codoseo_store::backlinks`]). The worker opens them on the plan's
//! schedule; what changes follows the site's alert rules.
//!
//! - `GET /s/{site}/backlinks`: the list, `?show=` one kind of link, `?page=` further down. While
//!   links are being checked the list polls itself.
//! - `POST /s/{site}/backlinks/import`: adds pages from a file, meant for Google Search Console's
//!   links export ([`crate::link_import`]): one page from each linking site first.
//! - `POST /s/{site}/backlinks`: adds the pages pasted, one a line.
//! - `POST /s/{site}/backlinks/check`: makes the links due now.
//! - `POST /s/{site}/backlinks/{id}/remove`: takes one off the list.

use askama::Template;
use axum::extract::{DefaultBodyLimit, Multipart, Path, Query, State};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::{Form, Router};
use codoseo_core::backlink::{FoundLink, LinkState};
use codoseo_core::plan::{Plan, PlanLimits, Schedule};
use codoseo_crawler::backlinks::site_scope;
use codoseo_crawler::list::{InputKind, ListRules, ParsedList, Rejection, parse_list};
use codoseo_store::backlinks::{self, Added, Backlink, Counts, Show};
use codoseo_store::sites::Site;
use serde::Deserialize;
use time::OffsetDateTime;
use url::Url;

use crate::auth::{CurrentUser, load_site};
use crate::config::Mode;
use crate::error::AppError;
use crate::fmt;
use crate::layout::{Screen, Shell};
use crate::link_import::{self, MAX_FILE_BYTES};
use crate::render::{Hx, html};
use crate::routes::audit::site_id;
use crate::routes::list_checks::{MAX_BODY_BYTES, reading_slot};
use crate::routes::sites::check_public_target;
use crate::state::AppState;

/// Links a page of the list shows.
const PER_PAGE: i64 = 100;
/// Lines left out that the notice names one by one.
const NAMED_LINES: usize = 5;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route(
            "/s/{site}/backlinks",
            get(index)
                .post(add)
                .layer(DefaultBodyLimit::max(MAX_BODY_BYTES)),
        )
        .route(
            "/s/{site}/backlinks/import",
            post(import)
                .get(to_list)
                .layer(DefaultBodyLimit::max(MAX_FILE_BYTES + 64 * 1024)),
        )
        .route("/s/{site}/backlinks/check", post(check).get(to_list))
        .route("/s/{site}/backlinks/{id}/remove", post(remove))
}

/// A link's verdict as a badge: `(tone, label)`, tone `ok`, `warn`, `err` or `muted`.
pub fn badge(state: LinkState, link: Option<&FoundLink>) -> (&'static str, &'static str) {
    match state {
        LinkState::Dofollow => ("ok", "Dofollow"),
        LinkState::Nofollow => ("warn", link.map_or("Nofollow", FoundLink::rel_label)),
        LinkState::Missing if link.is_some() => ("err", "Lost"),
        LinkState::Missing => ("err", "No link found"),
        LinkState::PageGone => ("err", "Page gone"),
    }
}

/// What a link says and where it points, for the table.
pub struct AnchorView {
    /// Its text, or what stands in for it.
    pub text: String,
    /// The text is ours, not the page's.
    pub empty: bool,
    pub target: String,
    pub target_short: String,
    /// `3 links to you on this page`, when it has several.
    pub more: Option<String>,
    /// The page is noindex.
    pub noindex: bool,
    /// The page's robots meta tag makes all its links nofollow.
    pub page_nofollow: bool,
}

impl AnchorView {
    pub fn new(l: &FoundLink) -> AnchorView {
        let empty = l.anchor.trim().is_empty();
        AnchorView {
            text: if empty {
                "Image or icon, no text".to_owned()
            } else {
                l.anchor.clone()
            },
            empty,
            target: l.target.clone(),
            target_short: fmt::bare_url(&l.target).to_owned(),
            more: (l.links > 1).then(|| format!("{} links to you on this page", l.links)),
            noindex: l.noindex,
            page_nofollow: l.page_nofollow,
        }
    }
}

pub struct LinkRow {
    pub id: i64,
    pub url: String,
    pub short: String,
    pub tone: &'static str,
    pub label: &'static str,
    pub anchor: Option<AnchorView>,
    /// `Since Dec 3`, `Lost Dec 20, last seen Dec 19`.
    pub since: String,
    /// `2h ago`, or `Not yet`.
    pub checked: String,
    pub checked_full: String,
    /// What the last check ran into.
    pub note: Option<String>,
    pub redirected: Option<String>,
}

fn row(l: &Backlink, now: OffsetDateTime) -> LinkRow {
    let (tone, label) = match (l.state, &l.note) {
        (Some(s), _) => badge(s, l.link.as_ref()),
        (None, Some(_)) => ("muted", "Couldn't check"),
        (None, None) => ("muted", "Waiting"),
    };
    let live = l.state.is_some_and(LinkState::is_live);
    let note = match &l.note {
        Some(why) if l.state.is_some() => Some(format!("Couldn't check last time. {why}.")),
        Some(why) => Some(format!("{why}.")),
        None if live && l.misses > 0 => {
            Some("Not found on the last check. We look again before calling it lost.".to_owned())
        }
        None => None,
    };
    let since = match (l.state, l.state_since) {
        (Some(s), Some(at)) if s.is_live() => format!("Since {}", fmt::date(at)),
        (Some(_), Some(at)) => match l.last_found_at {
            Some(seen) => format!("Lost {}, last seen {}", fmt::date(at), fmt::date(seen)),
            None => format!("Missing since {}", fmt::date(at)),
        },
        _ => String::new(),
    };
    LinkRow {
        id: l.id,
        short: fmt::bare_url(&l.url).to_owned(),
        url: l.url.clone(),
        tone,
        label,
        anchor: l.link.as_ref().map(AnchorView::new),
        since,
        checked: l
            .checked_at
            .map_or_else(|| "Not yet".to_owned(), |at| fmt::ago_from(at, now)),
        checked_full: l.checked_at.map(fmt::datetime).unwrap_or_default(),
        note,
        redirected: l.final_url.as_ref().map(|u| fmt::bare_url(u).to_owned()),
    }
}

pub struct Chip {
    pub label: &'static str,
    pub count: String,
    pub href: String,
    pub active: bool,
    pub tone: &'static str,
}

/// The list and its filters: what the poll swaps.
pub struct ListView {
    pub base: String,
    /// Set while links are being checked: the list polls this address.
    pub poll: Option<String>,
    /// `Checking 12 links`.
    pub checking: Option<String>,
    pub chips: Vec<Chip>,
    pub rows: Vec<LinkRow>,
    /// The filter has nothing, though the list does.
    pub none_here: bool,
    pub newer: Option<String>,
    pub older: Option<String>,
}

#[derive(Template)]
#[template(path = "backlinks/list_partial.html")]
struct ListPartial {
    list: ListView,
}

/// What adding pages did, in sentences.
pub struct Notice {
    pub text: String,
    /// Lines left out, with why.
    pub left_out: Vec<String>,
}

#[derive(Template)]
#[template(path = "backlinks/index.html")]
pub struct BacklinksPage {
    pub shell: Shell,
    pub base: String,
    pub domain: String,
    /// The plan watches backlinks.
    pub on: bool,
    /// Offer an upgrade (cloud only).
    pub upgrade: bool,
    /// `12 of 100`
    pub used: String,
    pub limit: String,
    /// The most links a site has on Lite and on Pro, for the upgrade card.
    pub lite: String,
    pub pro: String,
    /// `every day`
    pub every: &'static str,
    pub total: i64,
    /// More are listed than the plan watches.
    pub over: Option<String>,
    pub list: ListView,
    pub notice: Option<Notice>,
    pub error: Option<String>,
    pub text: String,
    /// The largest file the import reads, in MB.
    pub max_mb: usize,
}

#[derive(Deserialize, Default)]
pub struct ListQuery {
    show: Option<String>,
    page: Option<i64>,
}

const SHOWS: [(Show, &str, &str, &str); 5] = [
    (Show::All, "", "All", "muted"),
    (Show::Dofollow, "dofollow", "Dofollow", "ok"),
    (Show::Nofollow, "nofollow", "Nofollow", "warn"),
    (Show::Lost, "missing", "Missing", "err"),
    (Show::Unread, "unread", "Couldn't check", "muted"),
];

fn limit_of(plan: Plan) -> u32 {
    PlanLimits::for_plan(plan).backlinks
}

async fn list_view(
    state: &AppState,
    site: &Site,
    limit: u32,
    q: &ListQuery,
) -> Result<(ListView, Counts), AppError> {
    let base = format!("/s/{}", site.id);
    let slug = q.show.as_deref().unwrap_or("");
    let (show, slug, _, _) = SHOWS.into_iter().find(|s| s.1 == slug).unwrap_or(SHOWS[0]);
    let page = q.page.unwrap_or(1).clamp(1, 1_000);
    let counts = backlinks::counts(&state.pool, site.id, limit).await?;
    let mut links = backlinks::list(
        &state.pool,
        site.id,
        show,
        PER_PAGE + 1,
        (page - 1) * PER_PAGE,
    )
    .await?;
    let more = links.len() as i64 > PER_PAGE;
    links.truncate(PER_PAGE as usize);
    let href = |slug: &str, page: i64| {
        let mut parts = Vec::new();
        if !slug.is_empty() {
            parts.push(format!("show={slug}"));
        }
        if page > 1 {
            parts.push(format!("page={page}"));
        }
        let query = if parts.is_empty() {
            String::new()
        } else {
            format!("?{}", parts.join("&"))
        };
        format!("{base}/backlinks{query}")
    };
    let count = |s: Show| match s {
        Show::All => counts.total,
        Show::Dofollow => counts.dofollow,
        Show::Nofollow => counts.nofollow,
        Show::Lost => counts.lost,
        Show::Unread => counts.unread,
    };
    let now = OffsetDateTime::now_utc();
    let checking = counts.checking;
    Ok((
        ListView {
            poll: (checking > 0).then(|| href(slug, page)),
            checking: (checking > 0).then(|| {
                format!(
                    "Checking {} link{}",
                    fmt::thousands(checking),
                    if checking == 1 { "" } else { "s" }
                )
            }),
            chips: SHOWS
                .into_iter()
                .map(|(s, chip, label, tone)| Chip {
                    label,
                    count: fmt::thousands(count(s)),
                    href: href(chip, 1),
                    active: s == show,
                    tone,
                })
                .collect(),
            none_here: links.is_empty() && counts.total > 0,
            rows: links.iter().map(|l| row(l, now)).collect(),
            newer: (page > 1).then(|| href(slug, page - 1)),
            older: more.then(|| href(slug, page + 1)),
            base,
        },
        counts,
    ))
}

#[derive(Default)]
struct Extra {
    notice: Option<Notice>,
    error: Option<String>,
    text: String,
}

async fn render_index(
    state: &AppState,
    user: &CurrentUser,
    site: &Site,
    q: &ListQuery,
    extra: Extra,
) -> Result<Response, AppError> {
    let limits = PlanLimits::for_plan(user.account.plan);
    let limit = limits.backlinks;
    let (list, counts) = list_view(state, site, limit, q).await?;
    let shell = Shell::load(state, user, Some(site), Screen::Backlinks).await?;
    let past = counts.total - i64::from(limit);
    Ok(html(&BacklinksPage {
        shell,
        domain: site.domain.clone(),
        on: limit > 0,
        upgrade: limit == 0 && state.config.mode == Mode::Cloud,
        used: format!(
            "{} of {}",
            fmt::thousands(counts.total),
            fmt::thousands(limit)
        ),
        limit: fmt::thousands(limit),
        lite: fmt::thousands(limit_of(Plan::Lite)),
        pro: fmt::thousands(limit_of(Plan::Pro)),
        every: match limits.fastest_schedule {
            Some(Schedule::Daily) => "every day",
            _ => "every week",
        },
        total: counts.total,
        over: (past > 0 && limit > 0).then(|| {
            format!(
                "Your plan watches {} links a site. The {} added last are not being checked.",
                fmt::thousands(limit),
                fmt::thousands(past)
            )
        }),
        list,
        notice: extra.notice,
        error: extra.error,
        text: extra.text,
        max_mb: MAX_FILE_BYTES / 1024 / 1024,
        base: format!("/s/{}", site.id),
    })?
    .into_response())
}

async fn index(
    State(state): State<AppState>,
    user: CurrentUser,
    hx: Hx,
    Path(site): Path<String>,
    Query(q): Query<ListQuery>,
) -> Result<Response, AppError> {
    let site = load_site(&state, &user, site_id(&site)?).await?;
    if hx.partial() {
        let (list, _) = list_view(&state, &site, limit_of(user.account.plan), &q).await?;
        return Ok(html(&ListPartial { list })?.into_response());
    }
    render_index(&state, &user, &site, &q, Extra::default()).await
}

/// The pages of a list that can be checked, and why the others can't.
pub struct Pages {
    pub urls: Vec<Url>,
    pub left_out: Vec<String>,
}

/// Reads a list of linking pages: any site's but `site`'s own. In the cloud private addresses are
/// left out too, as the checker would refuse them.
pub fn linking_pages(text: &str, site: &Url, max: usize, mode: Mode) -> Pages {
    let parsed: ParsedList = parse_list(
        text,
        InputKind::Lines,
        &ListRules {
            base: None,
            scope: None,
            max_urls: max,
        },
    );
    let mut left_out = Vec::new();
    let mut named = 0;
    let mut bad = 0;
    for r in &parsed.rejected {
        match r.why {
            // Said once, below; a repeated line is nothing to fix.
            Rejection::OverTheLimit | Rejection::Duplicate => {}
            _ if named < NAMED_LINES => {
                named += 1;
                left_out.push(format!("Line {} is not a web address: {}", r.line, r.text));
            }
            _ => bad += 1,
        }
    }
    if bad > 0 {
        left_out.push(format!("{bad} more lines are not web addresses"));
    }
    let over = parsed.count(Rejection::OverTheLimit);
    if over > 0 {
        left_out.push(format!(
            "{over} left out: up to {} pages at a time",
            fmt::thousands(max as i64)
        ));
    }
    let scope = site_scope(site);
    let (mut own, mut private) = (0, 0);
    let urls = parsed
        .urls
        .into_iter()
        .filter(|u| {
            if scope.is_internal(u) {
                own += 1;
                false
            } else if mode == Mode::Cloud && check_public_target(u).is_err() {
                private += 1;
                false
            } else {
                true
            }
        })
        .collect();
    let host = site
        .host_str()
        .unwrap_or_default()
        .trim_start_matches("www.");
    if own > 0 {
        left_out.push(format!(
            "{own} left out: {} on {host} itself. List pages on other sites that link to it.",
            if own == 1 { "a page" } else { "pages" }
        ));
    }
    if private > 0 {
        left_out.push(format!("{private} left out: private or internal addresses"));
    }
    Pages { urls, left_out }
}

/// `Added 18 pages. We are opening them now.`
fn added_text(a: Added, limit: u32) -> String {
    let pages = |n: u32| {
        format!(
            "{} page{}",
            fmt::thousands(n),
            if n == 1 { "" } else { "s" }
        )
    };
    let mut out = match a.added {
        0 => "Nothing new to add.".to_owned(),
        1 => "Added 1 page. We are opening it now.".to_owned(),
        n => format!("Added {}. We are opening them now.", pages(n)),
    };
    if a.known > 0 {
        out.push_str(&format!(
            " {} already on your list.",
            if a.known == 1 {
                "1 page was".to_owned()
            } else {
                format!("{} were", pages(a.known))
            }
        ));
    }
    if a.over > 0 {
        out.push_str(&format!(
            " {} left out: your plan watches {} links a site.",
            pages(a.over),
            fmt::thousands(limit)
        ));
    }
    out
}

/// The address of a form's answer, opened again (after signing in, say): the list.
async fn to_list(Path(site): Path<String>) -> Result<Response, AppError> {
    Ok(Redirect::to(&format!("/s/{}/backlinks", site_id(&site)?)).into_response())
}

/// What a plan without backlinks answers to an add.
fn not_in_plan() -> AppError {
    AppError::Limit("Watching backlinks is part of the Lite and Pro plans.".to_owned())
}

#[derive(Deserialize)]
struct AddForm {
    #[serde(default)]
    urls: String,
}

async fn add(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(site): Path<String>,
    Form(form): Form<AddForm>,
) -> Result<Response, AppError> {
    let site = load_site(&state, &user, site_id(&site)?).await?;
    let limit = limit_of(user.account.plan);
    if limit == 0 {
        return Err(not_in_plan());
    }
    let start = Url::parse(&site.start_url).map_err(AppError::internal)?;
    let pages = linking_pages(&form.urls, &start, limit as usize, state.config.mode);
    let extra = if form.urls.trim().is_empty() {
        Extra {
            error: Some("Paste the pages that link to you first.".to_owned()),
            ..Extra::default()
        }
    } else if pages.urls.is_empty() {
        Extra {
            error: Some("No page to add in that list.".to_owned()),
            notice: (!pages.left_out.is_empty()).then(|| Notice {
                text: String::new(),
                left_out: pages.left_out,
            }),
            text: form.urls,
        }
    } else {
        let added = backlinks::add(&state.pool, site.id, &pages.urls, limit).await?;
        Extra {
            notice: Some(Notice {
                text: added_text(added, limit),
                left_out: pages.left_out,
            }),
            ..Extra::default()
        }
    };
    render_index(&state, &user, &site, &ListQuery::default(), extra).await
}

async fn import(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(site): Path<String>,
    multipart: Multipart,
) -> Result<Response, AppError> {
    let site = load_site(&state, &user, site_id(&site)?).await?;
    let limit = limit_of(user.account.plan);
    if limit == 0 {
        return Err(not_in_plan());
    }
    let extra = match import_file(&state, &user, &site, limit, multipart).await? {
        Ok(text) => Extra {
            notice: Some(Notice {
                text,
                left_out: Vec::new(),
            }),
            ..Extra::default()
        },
        Err(error) => Extra {
            error: Some(error),
            ..Extra::default()
        },
    };
    render_index(&state, &user, &site, &ListQuery::default(), extra).await
}

/// Reads the file and adds what [`link_import::pick`] chooses. What it did, or why it couldn't, in
/// a sentence.
async fn import_file(
    state: &AppState,
    user: &CurrentUser,
    site: &Site,
    limit: u32,
    mut multipart: Multipart,
) -> Result<Result<String, String>, AppError> {
    let start = Url::parse(&site.start_url).map_err(AppError::internal)?;
    let known: Vec<Url> = backlinks::urls(&state.pool, site.id)
        .await?
        .iter()
        .filter_map(|u| Url::parse(u).ok())
        .collect();
    let room = (limit as usize).saturating_sub(known.len());
    if room == 0 {
        return Ok(Err(format!(
            "Your list is full: your plan watches {} links a site. Remove some first.",
            fmt::thousands(limit)
        )));
    }
    let Some(_slot) = reading_slot(user.id()) else {
        return Ok(Err(
            "Another file is being read for your account. Try again in a moment.".to_owned(),
        ));
    };
    let mut links = None;
    loop {
        let mut field = match multipart.next_field().await {
            Ok(Some(field)) => field,
            Ok(None) => break,
            Err(e) => return Ok(Err(link_import::upload_error(&e))),
        };
        if field.name() == Some("file") && field.file_name().is_some_and(|n| !n.is_empty()) {
            match link_import::read(&mut field, Some(&start)).await {
                Ok(read) => links = Some(read),
                Err(e) => return Ok(Err(e)),
            }
        }
    }
    let Some(links) = links else {
        return Ok(Err(
            "Choose the file you downloaded from Search Console first.".to_owned(),
        ));
    };
    let pick = link_import::pick(&links, &start, &known, room, state.config.mode);
    if pick.urls.is_empty() {
        return Ok(Err(link_import::nothing_usable(&links, &start)));
    }
    let added = backlinks::add(&state.pool, site.id, &pick.urls, limit).await?;
    let count = |n: usize, one: &str, many: &str| {
        format!(
            "{} {}",
            fmt::thousands(n as i64),
            if n == 1 { one } else { many }
        )
    };
    let mut text = format!(
        "Your file lists {}. Added {} from {}. We are opening {} now.",
        count(links.listed, "page", "pages"),
        count(added.added as usize, "page", "pages"),
        count(pick.sites, "site", "sites"),
        if added.added == 1 { "it" } else { "them" }
    );
    if pick.usable > pick.urls.len() {
        text.push_str(&format!(
            " Your plan watches {} links a site, so we took one page from each site first.",
            fmt::thousands(limit)
        ));
    }
    Ok(Ok(text))
}

async fn check(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(site): Path<String>,
) -> Result<Response, AppError> {
    let site = load_site(&state, &user, site_id(&site)?).await?;
    let limit = limit_of(user.account.plan);
    if limit > 0 && backlinks::check_now(&state.pool, site.id).await? == 0 {
        // Unless they are being opened right now, which the list shows by itself.
        let counts = backlinks::counts(&state.pool, site.id, limit).await?;
        if counts.total > 0 && counts.checking == 0 {
            let extra = Extra {
                notice: Some(Notice {
                    text: "Every page was checked in the last hour. Try again later.".to_owned(),
                    left_out: Vec::new(),
                }),
                ..Extra::default()
            };
            return render_index(&state, &user, &site, &ListQuery::default(), extra).await;
        }
    }
    Ok(Redirect::to(&format!("/s/{}/backlinks", site.id)).into_response())
}

async fn remove(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((site, id)): Path<(String, i64)>,
) -> Result<Response, AppError> {
    let site = load_site(&state, &user, site_id(&site)?).await?;
    backlinks::remove(&state.pool, site.id, id).await?;
    Ok(Redirect::to(&format!("/s/{}/backlinks", site.id)).into_response())
}
