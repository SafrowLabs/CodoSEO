//! The CodoSEO web app: axum routes, askama templates and htmx partials, in one crate the
//! `codoseo` binary serves as its `web` role.

pub mod abuse;
pub mod agent;
pub mod ai_incident;
pub mod assets;
pub mod auth;
pub mod badges;
pub mod billing;
pub mod config;
pub mod crawl_policy;
pub mod crawl_stats;
pub mod error;
pub mod fmt;
pub mod free_audit;
pub mod health;
pub mod layout;
pub mod link_import;
pub mod live;
pub mod live_audit;
pub mod metrics;
pub mod operator_logo;
pub mod rankorg;
pub mod render;
pub mod routes;
pub mod score_bars;
pub mod score_meter;
pub mod serp;
pub mod sns;
pub mod state;
pub mod turnstile;
pub mod unsubscribe;

use std::net::SocketAddr;

use axum::Router;
use axum::extract::{Request, State};
use axum::http::{HeaderValue, header};
use axum::middleware::{self, Next};
use axum::response::Response;
use axum::routing::get;
use tokio::net::TcpListener;

pub use config::{Config, Mode};
pub use state::AppState;

/// The whole app as a router, ready to serve or to drive in tests with `oneshot`.
pub fn app(state: AppState) -> Router {
    Router::new()
        .merge(auth::router())
        .merge(routes::router())
        .merge(routes::mcp::routes(&state))
        .route("/healthz", get(health::healthz))
        .route("/readyz", get(health::readyz))
        .route("/assets/{file}", get(assets::serve))
        // Icons and the manifest, on the cloud and self-hosted alike.
        .route("/favicon.ico", get(assets::favicon_ico))
        .route("/apple-touch-icon.png", get(assets::apple_touch_icon))
        .route("/site.webmanifest", get(assets::manifest))
        .route("/og.png", get(assets::og_image))
        .route("/email/{file}", get(assets::email_image))
        .fallback(error::not_found)
        .layer(middleware::from_fn_with_state(
            state.clone(),
            layout::remember_site,
        ))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            auth::origin::check_origin,
        ))
        .layer(middleware::from_fn(error::error_pages))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            security_headers,
        ))
        .with_state(state)
}

/// Serves the app until `shutdown` resolves.
pub async fn serve(
    state: AppState,
    listener: TcpListener,
    shutdown: impl Future<Output = ()> + Send + 'static,
) -> std::io::Result<()> {
    // The MCP service runs each call in its own task, which graceful shutdown can't see; its
    // token is cancelled as soon as shutdown begins so open calls finish instead of holding it.
    let token = state.shutdown.clone();
    // The landing counter is read in the background, so no landing request waits on the database.
    if state.config.mode == config::Mode::Cloud {
        crawl_stats::spawn_refresh(state.crawl_stats.clone(), state.pool.clone(), token.clone());
    }
    let shutdown = async move {
        shutdown.await;
        token.cancel();
    };
    // Connect info gives the abuse limits the socket's address when no proxy header applies.
    axum::serve(
        listener,
        app(state).into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown)
    .await
}

/// Headers every response gets: no framing, no MIME sniffing, a strict referrer policy, and
/// no caching of signed-in HTML.
async fn security_headers(State(state): State<AppState>, req: Request, next: Next) -> Response {
    let mut res = next.run(req).await;
    let h = res.headers_mut();
    // Browsers only honour HSTS over HTTPS; an instance served over plain HTTP sends none, so a
    // self-hoster who adds HTTPS later isn't pinned to it by accident.
    if state.config.origin().starts_with("https://") {
        h.insert(
            header::STRICT_TRANSPORT_SECURITY,
            HeaderValue::from_static("max-age=31536000"),
        );
    }
    // A policy that limits what can never be needed (plugins, a moved <base>, being framed, as
    // X-Frame-Options says) without restricting scripts, styles or images, so no page breaks.
    if !h.contains_key(header::CONTENT_SECURITY_POLICY) {
        h.insert(
            header::CONTENT_SECURITY_POLICY,
            HeaderValue::from_static("object-src 'none'; base-uri 'self'; frame-ancestors 'none'"),
        );
    }
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    h.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    h.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("strict-origin-when-cross-origin"),
    );
    let is_html = h
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.starts_with("text/html"));
    if is_html && !h.contains_key(header::CACHE_CONTROL) {
        h.insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static("private, no-cache"),
        );
    }
    res
}
