//! `/connect` and `/support` (cloud only): how to connect an AI assistant to the hosted MCP
//! server at `/mcp`, and where to get help. The first is the connector's public documentation;
//! the reference for every tool stays in `docs/mcp.md`.

use askama::Template;
use axum::Router;
use axum::extract::State;
use axum::response::{IntoResponse, Response};
use axum::routing::get;

use super::quick::require_cloud;
use crate::config::UmamiConfig;
use crate::error::AppError;
use crate::render::html;
use crate::state::AppState;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/connect", get(connect))
        .route("/support", get(support))
}

#[derive(Template)]
#[template(path = "connect/index.html")]
pub struct ConnectPage {
    /// The origin, for the canonical link and the endpoint shown on the page.
    pub base: String,
    pub contact: &'static str,
    pub umami: Option<UmamiConfig>,
}

#[derive(Template)]
#[template(path = "connect/support.html")]
pub struct SupportPage {
    pub base: String,
    pub contact: &'static str,
    pub umami: Option<UmamiConfig>,
}

async fn connect(State(state): State<AppState>) -> Result<Response, AppError> {
    require_cloud(&state)?;
    Ok(html(&ConnectPage {
        base: state.config.origin(),
        contact: super::legal::CONTACT,
        umami: state.config.umami.clone(),
    })?
    .into_response())
}

async fn support(State(state): State<AppState>) -> Result<Response, AppError> {
    require_cloud(&state)?;
    Ok(html(&SupportPage {
        base: state.config.origin(),
        contact: super::legal::CONTACT,
        umami: state.config.umami.clone(),
    })?
    .into_response())
}
