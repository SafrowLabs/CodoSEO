//! `/admin`: the funnel, the quick-audit queue, the crawl totals and failed jobs, for the people
//! running the instance. In the cloud that is whoever is listed in `ADMIN_EMAILS`; self-hosted,
//! the owner. Everyone else gets the same 404 as a page that doesn't exist.

use askama::Template;
use axum::Router;
use axum::extract::State;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use codoseo_store::accounts::Account;
use codoseo_store::events::{self, EventKind, FunnelCount};
use codoseo_store::interest::{self, SizeBucket};
use codoseo_store::jobs::{self, FailedJob};
use codoseo_store::telemetry::{self, InstallStats};
use codoseo_store::{quick, stats};
use time::OffsetDateTime;

use crate::auth::{CurrentUser, email};
use crate::config::Mode;
use crate::error::AppError;
use crate::fmt;
use crate::layout::{Screen, Shell};
use crate::render::html;
use crate::state::AppState;

/// Failed jobs listed.
const FAILED_JOBS_SHOWN: i64 = 20;

/// "Bigger or JavaScript crawls" requests listed.
const INTEREST_SHOWN: i64 = 100;

pub fn routes() -> Router<AppState> {
    Router::new().route("/admin", get(page))
}

/// Whether `account` runs this instance.
pub fn is_admin(state: &AppState, account: &Account) -> bool {
    match state.config.mode {
        Mode::SelfHost => account.is_owner,
        Mode::Cloud => state
            .config
            .admin_emails
            .contains(&email::canonical(&account.email)),
    }
}

pub struct FunnelRow {
    /// The `events.kind` value.
    pub kind: &'static str,
    pub label: &'static str,
    pub unique: String,
    pub events: String,
    /// Share of the step before that got here, `66.7%`; `—` for the first step or no base.
    pub conversion: String,
    /// The raw unique count, for tests and scripts.
    pub raw: i64,
}

pub struct FunnelTable {
    pub title: &'static str,
    pub rows: Vec<FunnelRow>,
}

pub struct JobRow {
    pub kind: &'static str,
    pub attempts: i16,
    pub error: String,
    pub when: String,
}

/// One "bigger or JavaScript crawls" request, as the admin list shows it.
pub struct InterestRow {
    pub email: String,
    /// `Bigger, JavaScript`
    pub wants: String,
    /// `50,000 to 250,000`; empty when they didn't say.
    pub size: &'static str,
    /// `Pro`, or `signed out`.
    pub who: String,
    pub source: String,
    pub note: String,
    pub when: String,
}

/// Who asked for bigger or JavaScript crawls (`/interest`): totals, then the newest requests.
pub struct InterestView {
    /// `(label, value)`, the first being everyone.
    pub totals: Vec<(String, String)>,
    pub rows: Vec<InterestRow>,
    /// More requests than listed.
    pub more: bool,
}

/// The self-hosted installs that send usage data (`POST /telemetry`).
pub struct InstallsView {
    /// `(label, value)`
    pub totals: Vec<(&'static str, String)>,
    /// `(title, rows)`: the installs active in the last 30 days, split one way each.
    pub splits: Vec<(&'static str, Vec<(String, String)>)>,
}

fn installs_view(s: InstallStats) -> InstallsView {
    let rows = |split: Vec<(String, i64)>| {
        split
            .into_iter()
            .map(|(value, n)| (value, fmt::thousands(n)))
            .collect::<Vec<_>>()
    };
    let splits = if s.active_30d == 0 {
        Vec::new()
    } else {
        vec![
            ("Version", rows(s.versions)),
            ("Platform", rows(s.platforms)),
            ("Sites", rows(s.sites)),
        ]
    };
    InstallsView {
        totals: vec![
            ("active in 7 days", fmt::thousands(s.active_7d)),
            ("active in 30 days", fmt::thousands(s.active_30d)),
            ("new in 30 days", fmt::thousands(s.new_30d)),
        ],
        splits,
    }
}

#[derive(Template)]
#[template(path = "admin/index.html")]
pub struct AdminPage {
    pub shell: Shell,
    pub tables: Vec<FunnelTable>,
    pub queue_depth: i64,
    /// Everything crawled so far, as `(label, value)`; the website count is shown only here.
    pub totals: Vec<(&'static str, String)>,
    pub jobs: Vec<JobRow>,
    pub interest: InterestView,
    /// Cloud only: a self-hosted install receives no usage data.
    pub installs: Option<InstallsView>,
}

fn label(kind: EventKind) -> &'static str {
    match kind {
        EventKind::AuditStarted => "Audit started",
        EventKind::AuditFinished => "Audit finished",
        EventKind::EmailGiven => "Email given",
        EventKind::LinkClicked => "Link clicked",
        EventKind::FirstFullCrawl => "First full crawl",
        EventKind::ActiveAfter4Weeks => "Active after 4 weeks",
        EventKind::RankorgClick => "RankOrg click",
        EventKind::ChannelTest => "Channel test",
    }
}

fn table(title: &'static str, counts: &[FunnelCount]) -> FunnelTable {
    let rows = counts
        .iter()
        .enumerate()
        .map(|(i, c)| {
            let conversion = match i {
                0 => "—".to_owned(),
                // RankOrg clicks branch off the report, and the 4-week step needs the
                // scheduler (M7): neither is a step after the one before it yet.
                _ if matches!(
                    c.kind,
                    EventKind::RankorgClick | EventKind::ActiveAfter4Weeks
                ) =>
                {
                    "—".to_owned()
                }
                _ if counts[i - 1].unique == 0 => "—".to_owned(),
                _ => fmt::percent(c.unique, counts[i - 1].unique),
            };
            FunnelRow {
                kind: c.kind.as_str(),
                label: label(c.kind),
                unique: fmt::thousands(c.unique),
                events: fmt::thousands(c.events),
                conversion,
                raw: c.unique,
            }
        })
        .collect();
    FunnelTable { title, rows }
}

fn job_row(j: &FailedJob) -> JobRow {
    JobRow {
        kind: j.kind.slug(),
        attempts: j.attempt,
        error: j
            .last_error
            .clone()
            .unwrap_or_else(|| "no error recorded".to_owned()),
        when: fmt::ago(j.created_at),
    }
}

fn size_label(size: Option<SizeBucket>) -> &'static str {
    match size {
        Some(SizeBucket::To50k) => "10,000 to 50,000",
        Some(SizeBucket::To250k) => "50,000 to 250,000",
        Some(SizeBucket::Over250k) => "more than 250,000",
        None => "",
    }
}

async fn interest_view(pool: &sqlx::PgPool) -> Result<InterestView, AppError> {
    let t = interest::totals(pool).await?;
    let mut totals = vec![
        ("people asked".to_owned(), fmt::thousands(t.people)),
        ("bigger crawls".to_owned(), fmt::thousands(t.bigger)),
        ("JavaScript pages".to_owned(), fmt::thousands(t.js)),
        ("both".to_owned(), fmt::thousands(t.both)),
        ("signed in".to_owned(), fmt::thousands(t.signed_in)),
    ];
    for (size, n) in &t.by_size {
        let label = match size {
            Some(_) => format!("said {}", size_label(*size)),
            None => "didn't say a size".to_owned(),
        };
        totals.push((label, fmt::thousands(*n)));
    }
    for (plan, n) in &t.by_plan {
        totals.push((format!("on {}", plan_label(*plan)), fmt::thousands(*n)));
    }
    let rows = interest::newest(pool, INTEREST_SHOWN).await?;
    Ok(InterestView {
        totals,
        more: t.people > INTEREST_SHOWN,
        rows: rows
            .into_iter()
            .map(|r| InterestRow {
                wants: [(r.wants_bigger, "Bigger"), (r.wants_js, "JavaScript")]
                    .iter()
                    .filter(|(on, _)| *on)
                    .map(|(_, l)| *l)
                    .collect::<Vec<_>>()
                    .join(", "),
                size: size_label(r.size),
                who: match r.plan {
                    Some(p) => plan_label(p).to_owned(),
                    None if r.signed_in => "signed in".to_owned(),
                    None => "signed out".to_owned(),
                },
                source: r.source,
                note: r.note.unwrap_or_default(),
                when: if r.updated_at > r.created_at {
                    format!(
                        "{}, updated {}",
                        fmt::ago(r.created_at),
                        fmt::ago(r.updated_at)
                    )
                } else {
                    fmt::ago(r.created_at)
                },
                email: r.email,
            })
            .collect(),
    })
}

fn plan_label(plan: codoseo_core::plan::Plan) -> &'static str {
    use codoseo_core::plan::Plan;
    match plan {
        Plan::Free => "Free",
        Plan::Lite => "Lite",
        Plan::Pro => "Pro",
        Plan::SelfHosted => "Self-hosted",
    }
}

async fn page(State(state): State<AppState>, user: CurrentUser) -> Result<Response, AppError> {
    if !is_admin(&state, &user.account) {
        return Err(AppError::NotFound);
    }
    let shell = Shell::load(&state, &user, None, Screen::Admin).await?;
    let pool = &state.pool;
    let week = events::funnel_counts(pool, 7).await?;
    let month = events::funnel_counts(pool, 30).await?;
    let agents = events::agent_funnel_counts(pool, 30).await?;
    let jobs = jobs::failed_jobs(pool, FAILED_JOBS_SHOWN).await?;
    let totals = stats::totals(pool).await?;
    let installs = match state.config.mode {
        Mode::Cloud => {
            let today = OffsetDateTime::now_utc().date();
            Some(installs_view(telemetry::install_stats(pool, today).await?))
        }
        Mode::SelfHost => None,
    };
    Ok(html(&AdminPage {
        shell,
        tables: vec![
            table("Last 7 days", &week),
            table("Last 30 days", &month),
            // Audits and emails that came through the no-key MCP tools, kept out of the
            // website's numbers above.
            table("Agents, last 30 days", &agents),
        ],
        queue_depth: quick::queue_depth(pool).await?,
        totals: vec![
            ("pages crawled", fmt::thousands(totals.pages_crawled)),
            ("crawls", fmt::thousands(totals.crawls)),
            ("websites", fmt::thousands(totals.websites)),
        ],
        jobs: jobs.iter().map(job_row).collect(),
        interest: interest_view(pool).await?,
        installs,
    })?
    .into_response())
}
