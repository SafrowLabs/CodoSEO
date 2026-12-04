//! `/bot`: what CodoSEObot is, so site owners can recognise, allow or block it. The crawler's
//! user agent points here. Also the Web Bot Auth key directory at
//! `/.well-known/http-message-signatures-directory`, which verifiers fetch to check the
//! signatures on CodoSEObot's requests.

use std::time::SystemTime;

use askama::Template;
use axum::extract::State;
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use codoseo_core::access::{BOT_TOKEN, UserAgentChoice};
use codoseo_core::crawl::{PROBE_FROM, USER_AGENT};
use codoseo_core::plan::{Plan, PlanLimits};
use codoseo_crawler::botauth::{self, DIRECTORY_MAX_AGE, DIRECTORY_MEDIA_TYPE};
use codoseo_geo::probe::candidates;

use super::quick::require_cloud;
use crate::config::UmamiConfig;
use crate::error::AppError;
use crate::render::html;
use crate::state::AppState;

#[derive(Template)]
#[template(path = "bot/index.html")]
pub struct BotPage {
    pub user_agent: &'static str,
    /// What every browser-like preset ends with.
    pub bot_token: &'static str,
    /// The browser-like user agents an owner can pick for their own verified site; they end in
    /// [`BOT_TOKEN`] and are signed like CodoSEObot's own.
    pub browser_presets: Vec<String>,
    /// The search engine look-alikes an owner can pick for their own verified site; never
    /// signed.
    pub engine_presets: Vec<String>,
    /// What the rendered sample's headless browser sends.
    pub render_user_agent: String,
    /// The key directory's address when requests are signed.
    pub directory_url: Option<String>,
    /// The published key ids, the signing one first.
    pub keyids: Vec<String>,
    pub contact: &'static str,
    pub ip: Option<String>,
    /// The `From` header on every synthetic AI fetch check.
    pub probe_from: &'static str,
    /// The most pages a cloud plan probes after a crawl.
    pub probe_pages: u8,
    /// The tokens whose documented user agents the fetch checks send.
    pub probe_bots: Vec<String>,
    pub base: String,
    pub umami: Option<UmamiConfig>,
}

pub async fn page(State(state): State<AppState>) -> Result<Response, AppError> {
    require_cloud(&state)?;
    let auth = state.config.bot_auth.as_deref();
    Ok(html(&BotPage {
        user_agent: USER_AGENT,
        bot_token: BOT_TOKEN,
        browser_presets: presets(true),
        engine_presets: presets(false),
        render_user_agent: codoseo_render::renderer::default_user_agent(),
        directory_url: auth.map(|a| a.directory_url().to_owned()),
        keyids: auth
            .map(|a| a.keyids().into_iter().map(str::to_owned).collect())
            .unwrap_or_default(),
        contact: crate::routes::legal::CONTACT,
        ip: state.config.bot_ip.clone(),
        probe_from: PROBE_FROM,
        probe_pages: cloud_probe_pages(),
        probe_bots: candidates().0.into_iter().map(|b| b.token).collect(),
        base: state.config.origin(),
        umami: state.config.umami.clone(),
    })?
    .into_response())
}

/// The preset user agents other than CodoSEObot's own that go out as CodoSEObot (`true`: the
/// browser-like ones) or borrow a search engine's bot name (`false`).
fn presets(as_codoseobot: bool) -> Vec<String> {
    UserAgentChoice::ALL
        .into_iter()
        .filter(|c| *c != UserAgentChoice::Codoseobot)
        .filter(|c| c.goes_out_as_codoseobot() == as_codoseobot)
        .map(UserAgentChoice::user_agent)
        .collect()
}

/// The most pages any cloud plan fetches with the AI bots' user agents after a crawl.
fn cloud_probe_pages() -> u8 {
    [Plan::Free, Plan::Lite, Plan::Pro]
        .into_iter()
        .map(|p| PlanLimits::for_plan(p).probe_urls)
        .max()
        .unwrap_or(0)
}

/// `/.well-known/http-message-signatures-directory`: the public keys that sign CodoSEObot's
/// requests, as a JSON Web Key Set, each key proving itself with a signature over the response.
/// No session, no redirect, on every mode; 404 when no key is configured.
pub async fn directory(State(state): State<AppState>) -> Response {
    let Some(auth) = state.config.bot_auth.as_deref() else {
        return (
            StatusCode::NOT_FOUND,
            [(header::CACHE_CONTROL, "no-store")],
            "No signing key is configured.\n",
        )
            .into_response();
    };
    let dir = auth.directory(SystemTime::now());
    let mut res = (StatusCode::OK, dir.body).into_response();
    let h = res.headers_mut();
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static(DIRECTORY_MEDIA_TYPE),
    );
    // no-transform: the Content-Digest covers these exact bytes, so no proxy may re-encode them.
    if let Ok(v) = HeaderValue::from_str(&format!(
        "public, max-age={DIRECTORY_MAX_AGE}, no-transform"
    )) {
        h.insert(header::CACHE_CONTROL, v);
    }
    // Public key material: any verifier, a browser-based one included, may read it.
    h.insert(
        header::ACCESS_CONTROL_ALLOW_ORIGIN,
        HeaderValue::from_static("*"),
    );
    for (name, value) in [
        ("content-digest", dir.content_digest),
        ("signature-input", dir.signature_input),
        ("signature", dir.signature),
    ] {
        if let Ok(v) = HeaderValue::from_str(&value) {
            h.insert(name, v);
        }
    }
    res
}

/// The directory's path, for the router.
pub const DIRECTORY_PATH: &str = botauth::DIRECTORY_PATH;
