//! Signed-in screens. Each module owns its routes and merges them in here.

pub mod account;
pub mod admin;
pub mod ai_access;
pub mod ai_access_bots;
pub mod ai_access_robots;
pub mod ai_bots;
pub mod ai_overview;
pub mod api;
pub mod audit;
pub mod audit_a11y;
pub mod audit_ai;
pub mod audit_fix;
pub mod audit_trend;
pub mod backlinks;
pub mod billing;
pub mod bot;
pub mod changes;
pub mod connect;
pub mod crawl_access;
pub mod crawl_settings;
pub mod crawls;
pub mod demo;
pub mod email;
pub mod explorer;
pub mod export;
pub mod exports;
pub mod graph;
pub mod interest;
pub mod landing;
pub mod legal;
pub mod license;
pub mod link_checker;
pub mod list_checks;
pub mod mcp;
pub mod monitoring;
pub mod pagespeed;
pub mod policy;
pub mod policy_seo;
pub mod quick;
pub mod rankorg;
pub mod rendering;
pub mod search;
pub mod seo;
pub mod seo_checks;
pub mod ses_hook;
pub mod settings_alerts;
pub mod settings_keys;
pub mod sites;
pub mod svss;
pub mod telemetry;

use axum::Router;
use axum::extract::{OptionalFromRequestParts, State};
use axum::http::request::Parts;
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::get;

use crate::auth::CurrentUser;
use crate::config::Mode;
use crate::error::AppError;
use crate::state::AppState;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/", get(home))
        .route("/app", get(app_home))
        .merge(account::routes())
        .merge(sites::routes())
        .merge(crawls::routes())
        .merge(list_checks::routes())
        .merge(backlinks::routes())
        .merge(link_checker::routes())
        .merge(explorer::routes())
        .merge(graph::routes())
        .merge(audit::routes())
        .merge(rendering::routes())
        .merge(pagespeed::routes())
        .merge(changes::routes())
        .merge(ai_access::routes())
        .merge(policy::routes())
        .merge(crawl_settings::routes())
        .merge(ai_bots::routes())
        .merge(export::routes())
        .merge(exports::routes())
        .merge(search::routes())
        .merge(quick::routes())
        .merge(monitoring::routes())
        .merge(settings_alerts::routes())
        .merge(settings_keys::routes())
        .merge(api::routes())
        .merge(billing::routes())
        .merge(admin::routes())
        .merge(rankorg::routes())
        .merge(legal::routes())
        .merge(license::routes())
        .merge(connect::routes())
        .merge(demo::routes())
        .merge(email::routes())
        .merge(ses_hook::routes())
        .merge(telemetry::routes())
        .merge(interest::routes())
        .route("/bot", get(bot::page))
        .route("/svss", get(svss::page))
        .route("/Seo", get(seo_checks::page))
        .route("/seo", get(seo_checks::other_case))
        .route("/SEO", get(seo_checks::other_case))
        .route(
            seo_checks::LEGACY[0].0,
            get(|| async { Redirect::permanent(seo_checks::LEGACY[0].1) }),
        )
        .route(
            seo_checks::LEGACY[1].0,
            get(|| async { Redirect::permanent(seo_checks::LEGACY[1].1) }),
        )
        .route(
            seo_checks::LEGACY[2].0,
            get(|| async { Redirect::permanent(seo_checks::LEGACY[2].1) }),
        )
        .route(bot::DIRECTORY_PATH, get(bot::directory))
        .route("/robots.txt", get(seo::robots))
        .route("/llms.txt", get(seo::llms))
        .route("/sitemap.xml", get(seo::sitemap))
}

/// `/`: the landing page on the cloud, the same for everyone, so the session is never looked up
/// there. Elsewhere a signed-in user goes to the app and a signed-out one to the login page.
async fn home(State(state): State<AppState>, mut parts: Parts) -> Result<Response, AppError> {
    if state.config.mode == Mode::Cloud {
        return landing::page(&state).await;
    }
    let user =
        <CurrentUser as OptionalFromRequestParts<AppState>>::from_request_parts(&mut parts, &state)
            .await?;
    match user {
        Some(user) => app_home(State(state), user).await,
        None => Ok(Redirect::to("/login?next=%2Fapp").into_response()),
    }
}

/// `/app`: the first site's audit, or onboarding when there is no site yet.
async fn app_home(State(state): State<AppState>, user: CurrentUser) -> Result<Response, AppError> {
    let sites = codoseo_store::sites::list_for_account(&state.pool, user.id()).await?;
    Ok(match sites.first() {
        Some(s) => Redirect::to(&format!("/s/{}/audit", s.id)).into_response(),
        None => Redirect::to("/sites").into_response(),
    })
}
