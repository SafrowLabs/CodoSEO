//! `/account`: who is signed in, their plan, sign out, and (self-hosted owner) whether new
//! people may sign up and whether the install sends anonymous usage data.

use askama::Template;
use axum::extract::State;
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::{Form, Router};
use codoseo_store::telemetry;
use serde::Deserialize;
use time::OffsetDateTime;
use uuid::Uuid;

use crate::auth::CurrentUser;
use crate::config::Mode;
use crate::error::AppError;
use crate::layout::{Screen, Shell};
use crate::render::html;
use crate::state::AppState;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/account", get(page))
        .route("/account/signups", post(set_signups))
        .route("/account/telemetry", post(set_telemetry))
}

/// The usage data switch, for the owner of a self-hosted install.
pub struct TelemetryView {
    pub on: bool,
    /// The environment variable that turned it off; the switch can't turn it back on.
    pub off_by: Option<&'static str>,
    /// The JSON the next one would hold, built the way the sent one is.
    pub payload: String,
}

#[derive(Template)]
#[template(path = "account/index.html")]
pub struct AccountPage {
    pub shell: Shell,
    pub email: String,
    pub plan: String,
    pub self_hosted: bool,
    pub billing: bool,
    pub is_owner: bool,
    pub signups_open: bool,
    pub telemetry: Option<TelemetryView>,
    pub is_admin: bool,
}

async fn telemetry_view(state: &AppState) -> Result<TelemetryView, AppError> {
    let off_by = state.config.telemetry_off_by;
    let ping = telemetry::preview(&state.pool, OffsetDateTime::now_utc()).await?;
    let payload = serde_json::to_string_pretty(&ping)
        .map_err(AppError::internal)?
        .replace(&Uuid::nil().to_string(), "random, not made yet");
    Ok(TelemetryView {
        on: off_by.is_none() && telemetry::enabled(&state.pool).await?,
        off_by,
        payload,
    })
}

async fn page(State(state): State<AppState>, user: CurrentUser) -> Result<Response, AppError> {
    let shell = Shell::load(&state, &user, None, Screen::Account).await?;
    let signups_open = codoseo_store::accounts::signups_open(&state.pool).await?;
    let telemetry = if state.config.mode == Mode::SelfHost && user.account.is_owner {
        Some(telemetry_view(&state).await?)
    } else {
        None
    };
    Ok(html(&AccountPage {
        plan: shell.user.plan_label.clone(),
        shell,
        email: user.account.email.clone(),
        self_hosted: state.config.mode == Mode::SelfHost,
        billing: state.config.mode == Mode::Cloud,
        is_owner: user.account.is_owner,
        signups_open,
        telemetry,
        is_admin: super::admin::is_admin(&state, &user.account),
    })?
    .into_response())
}

#[derive(Deserialize)]
struct SignupsForm {
    open: String,
}

async fn set_signups(
    State(state): State<AppState>,
    user: CurrentUser,
    Form(form): Form<SignupsForm>,
) -> Result<Response, AppError> {
    if state.config.mode != Mode::SelfHost || !user.account.is_owner {
        return Err(AppError::Forbidden(
            "Only the instance owner can change signups.".to_owned(),
        ));
    }
    codoseo_store::accounts::set_signups_open(&state.pool, form.open == "true").await?;
    Ok(Redirect::to("/account").into_response())
}

#[derive(Deserialize)]
struct TelemetryForm {
    on: String,
}

async fn set_telemetry(
    State(state): State<AppState>,
    user: CurrentUser,
    Form(form): Form<TelemetryForm>,
) -> Result<Response, AppError> {
    if state.config.mode != Mode::SelfHost || !user.account.is_owner {
        return Err(AppError::Forbidden(
            "Only the instance owner can change usage data.".to_owned(),
        ));
    }
    telemetry::set_enabled(&state.pool, form.on == "true").await?;
    Ok(Redirect::to("/account").into_response())
}
