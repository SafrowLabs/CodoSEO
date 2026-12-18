//! `/bot`: what CodoSEObot is, so site owners can recognise, allow or block it. The crawler's
//! user agent points here. Also the Web Bot Auth key directory at
//! `/.well-known/http-message-signatures-directory`, which verifiers fetch to check the
//! signatures on CodoSEObot's requests.

use std::time::SystemTime;

use askama::Template;
use axum::extract::State;
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use codoseo_core::crawl::{
    CLI_USER_AGENT, RENDER_USER_AGENT, SELF_HOSTED_USER_AGENT, USER_AGENT, USER_AGENT_MOBILE,
};
use codoseo_crawler::botauth::{self, DIRECTORY_CACHE_CONTROL, DIRECTORY_MEDIA_TYPE};
use codoseo_crawler::politeness::MAX_RETRY_AFTER;

use super::quick::require_cloud;
use crate::config::UmamiConfig;
use crate::error::AppError;
use crate::render::html;
use crate::state::AppState;

#[derive(Template)]
#[template(path = "bot/index.html")]
pub struct BotPage {
    /// CodoSEObot on a computer, and on a phone (a site's owner may pick it for their site).
    pub user_agent: &'static str,
    pub mobile_user_agent: &'static str,
    /// The names that are not CodoSEObot and never signed.
    pub render_user_agent: &'static str,
    pub cli_user_agent: &'static str,
    pub self_hosted_user_agent: &'static str,
    /// What every signed request names as its `Signature-Agent`, when requests are signed.
    pub agent_origin: Option<String>,
    /// The key directory's address when requests are signed.
    pub directory_url: Option<String>,
    /// The published key ids, the signing one first.
    pub keyids: Vec<String>,
    pub contact: &'static str,
    pub ip: Option<String>,
    /// The longest `Crawl-delay` kept to, in seconds; a longer one stops the crawl.
    pub max_crawl_delay: u64,
    /// The longest `Retry-After` waited out, in seconds; a longer one stops the crawl.
    pub max_retry_after: u64,
    pub base: String,
    pub umami: Option<UmamiConfig>,
    /// CodoSEObot is listed as a verified bot in Cloudflare Radar on this deployment.
    pub cloudflare_verified: bool,
}

pub async fn page(State(state): State<AppState>) -> Result<Response, AppError> {
    require_cloud(&state)?;
    let auth = state.config.bot_auth.as_deref();
    Ok(html(&BotPage {
        user_agent: USER_AGENT,
        mobile_user_agent: USER_AGENT_MOBILE,
        render_user_agent: RENDER_USER_AGENT,
        cli_user_agent: CLI_USER_AGENT,
        self_hosted_user_agent: SELF_HOSTED_USER_AGENT,
        agent_origin: auth.map(|a| a.agent_origin().to_owned()),
        directory_url: auth.map(|a| a.directory_url().to_owned()),
        keyids: auth
            .map(|a| a.keyids().into_iter().map(str::to_owned).collect())
            .unwrap_or_default(),
        contact: crate::routes::legal::CONTACT,
        ip: state.config.bot_ip.clone(),
        max_crawl_delay: codoseo_core::crawl::Politeness::default()
            .max_crawl_delay
            .as_secs(),
        max_retry_after: MAX_RETRY_AFTER.as_secs(),
        base: state.config.origin(),
        umami: state.config.umami.clone(),
        cloudflare_verified: state.config.cloudflare_verified_bot(),
    })?
    .into_response())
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
    if let Ok(v) = HeaderValue::from_str(&format!("{DIRECTORY_CACHE_CONTROL}, no-transform")) {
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
