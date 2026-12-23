//! `POST /telemetry`: the daily anonymous usage data of self-hosted installs, received by the
//! hosted service (docs/telemetry.md says what it holds and how to turn it off). Anywhere else
//! the page doesn't exist.
//!
//! No session, no `Origin` check and no key: it is anonymous. What bounds it is the shape. The
//! body is small, any field that isn't in [`Ping`] is refused, an install writes at most one row
//! a day, and only so many new installs are taken in a day. The sender's address is never read.

use axum::Router;
use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use codoseo_store::telemetry::{self, Ping};
use time::OffsetDateTime;

use crate::config::Mode;
use crate::error::AppError;
use crate::state::AppState;

pub const PATH: &str = "/telemetry";

/// A real one is about 200 bytes.
const MAX_BODY_BYTES: usize = 1024;

pub fn routes() -> Router<AppState> {
    Router::new().route(
        PATH,
        post(receive).layer(DefaultBodyLimit::max(MAX_BODY_BYTES)),
    )
}

async fn receive(State(state): State<AppState>, body: Bytes) -> Result<Response, AppError> {
    if state.config.mode != Mode::Cloud {
        return Err(AppError::NotFound);
    }
    let Ok(ping) = serde_json::from_slice::<Ping>(&body) else {
        return Ok((StatusCode::BAD_REQUEST, "not usage data").into_response());
    };
    if let Some(problem) = ping.problem() {
        return Ok((StatusCode::BAD_REQUEST, problem).into_response());
    }
    telemetry::record(&state.pool, &ping, OffsetDateTime::now_utc().date()).await?;
    // The same answer for a repeat and past the daily cap: there is nothing to do differently.
    Ok(StatusCode::NO_CONTENT.into_response())
}
