//! The Access group of `/s/{site}/crawl-settings`: getting into a site that isn't public yet
//! ([`codoseo_core::access`]), and the proof that the account controls it.
//!
//! - `POST /s/{site}/crawl-settings/access` saves the username and password, up to five request
//!   headers, whether to ignore robots.txt, and the user agent. Saved passwords and header values
//!   are never sent back to the browser: the form says they are saved, an empty field keeps them,
//!   and a remove box drops them.
//! - `POST /s/{site}/crawl-settings/verify` checks the site for its code now.
//!
//! In the cloud the settings apply only once the site is verified (and the worker checks again
//! before each crawl that uses them). Self-hosted, the operator owns the tool: they apply as soon
//! as they are saved and there is nothing to verify.

use axum::Form;
use axum::extract::{Path, State};
use axum::http::{HeaderName, HeaderValue};
use axum::response::{IntoResponse, Redirect, Response};
use codoseo_core::access::{
    BasicAuth, Credentials, CustomHeader, MAX_HEADERS, Secret, UserAgentChoice,
};
use codoseo_core::crawl_settings::SettingsError;
use codoseo_crawler::verify::{META_NAME, Proof, VERIFY_PATH, VerifyOutcome, verify};
use codoseo_store::site_access::{CheckClaim, CheckResult, SavedCredentials, SiteAccess};
use codoseo_store::sites::Site;

use crate::auth::{CurrentUser, load_site};
use crate::config::Mode;
use crate::error::AppError;
use crate::fmt;
use crate::render::{Hx, ToastKind, toast};
use crate::routes::audit::site_id;
use crate::state::AppState;

/// What an unproven site's owner hears when the check found no code, whatever the reason.
const NEUTRAL_MISS: &str = "We could not find your code. If the site asks for a password, check the username and password, and make sure the file or tag is in place.";

/// The whole check, redirects included.
const CHECK_BUDGET: std::time::Duration = std::time::Duration::from_secs(30);

/// One header row of the form.
pub struct HeaderRow {
    pub index: usize,
    pub name: String,
    /// A value is saved for this row (never shown).
    pub saved: bool,
}

pub struct AgentOpt {
    pub slug: &'static str,
    pub label: &'static str,
    pub selected: bool,
}

/// The Access group as shown.
pub struct AccessView {
    /// Verification applies (the hosted app).
    pub cloud: bool,
    pub verified: bool,
    /// Something that changes a crawl is saved.
    pub saved_any: bool,
    /// `Active`, `Saved, not active yet` or `Not set`, for the pill.
    pub status: &'static str,
    /// `ok`, `warn` or `muted`.
    pub status_tone: &'static str,
    /// The site's own host, as the file's address needs it: `staging.example.com`.
    pub host: String,
    /// `https://staging.example.com/.well-known/codoseo-verify.txt`.
    pub file_url: String,
    pub file_line: String,
    pub meta_tag: String,
    pub token: String,
    /// `3 days ago, with the file`.
    pub verified_note: Option<String>,
    pub checked_ago: Option<String>,
    /// What the last check found wrong.
    pub check_error: Option<String>,
    pub auth_user: String,
    pub auth_saved: bool,
    pub headers: Vec<HeaderRow>,
    pub ignore_robots: bool,
    pub agents: Vec<AgentOpt>,
    /// The saved credentials can't be opened (the server's key changed): enter them again.
    pub unreadable: bool,
    pub auth_errors: Vec<String>,
    pub header_errors: Vec<String>,
    pub max_headers: usize,
    pub meta_name: &'static str,
}

impl AccessView {
    pub fn has_errors(&self) -> bool {
        !self.auth_errors.is_empty() || !self.header_errors.is_empty()
    }
}

/// A form as it was sent, with the reasons it can't be saved.
type Sent<'a> = (&'a [(String, String)], &'a [SettingsError]);

/// What the form sent, read against what is saved.
struct Parsed {
    credentials: Credentials,
    ignore_robots: bool,
    user_agent: UserAgentChoice,
    /// The names and username typed, to show the form again; never the secrets.
    user: String,
    names: Vec<String>,
    errors: Vec<SettingsError>,
}

fn last<'a>(fields: &'a [(String, String)], key: &str) -> Option<&'a str> {
    fields
        .iter()
        .rev()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.as_str())
}

/// Reads the form. An empty password or header value keeps the saved one (the same header, by
/// row and name); a remove box drops it.
fn parse(fields: &[(String, String)], saved: &Credentials) -> Parsed {
    let mut errors = Vec::new();
    let user = last(fields, "auth_user")
        .unwrap_or_default()
        .trim()
        .to_owned();
    let pass = last(fields, "auth_pass").unwrap_or_default().to_owned();
    let remove_auth = last(fields, "auth_remove") == Some("on");
    let basic_auth = if remove_auth || (user.is_empty() && pass.is_empty()) {
        None
    } else if pass.is_empty() {
        match &saved.basic_auth {
            Some(a) => Some(BasicAuth {
                username: user.clone(),
                password: a.password.clone(),
            }),
            None => {
                errors.push(SettingsError {
                    field: "basic_auth",
                    message: "Enter the password too.".to_owned(),
                });
                None
            }
        }
    } else if user.is_empty() {
        errors.push(SettingsError {
            field: "basic_auth",
            message: "Enter the username too.".to_owned(),
        });
        None
    } else {
        Some(BasicAuth {
            username: user.clone(),
            password: Secret::new(pass),
        })
    };

    let mut headers = Vec::new();
    let mut names = Vec::new();
    for i in 0..MAX_HEADERS {
        let name = last(fields, &format!("h{i}_name"))
            .unwrap_or_default()
            .trim()
            .to_owned();
        let value = last(fields, &format!("h{i}_value")).unwrap_or_default();
        let remove = last(fields, &format!("h{i}_remove")) == Some("on");
        names.push(if remove { String::new() } else { name.clone() });
        if remove || (name.is_empty() && value.is_empty()) {
            continue;
        }
        if name.is_empty() {
            errors.push(SettingsError {
                field: "headers",
                message: format!("Header {}: give it a name.", i + 1),
            });
            continue;
        }
        let value = if value.is_empty() {
            match saved.headers.get(i) {
                Some(h) if h.name.eq_ignore_ascii_case(&name) => h.value.clone(),
                _ => {
                    errors.push(SettingsError {
                        field: "headers",
                        message: format!("Header {}: enter its value.", i + 1),
                    });
                    continue;
                }
            }
        } else {
            Secret::new(value)
        };
        headers.push(CustomHeader { name, value });
    }
    let credentials = Credentials {
        basic_auth,
        headers,
    };
    if let Err(e) = credentials.validate() {
        errors.extend(e);
    }
    Parsed {
        credentials,
        ignore_robots: last(fields, "ignore_robots") == Some("on"),
        user_agent: last(fields, "user_agent")
            .and_then(UserAgentChoice::from_slug)
            .unwrap_or_default(),
        user,
        names,
        errors,
    }
}

fn agents(selected: UserAgentChoice) -> Vec<AgentOpt> {
    UserAgentChoice::ALL
        .into_iter()
        .map(|c| AgentOpt {
            slug: c.slug(),
            label: c.label(),
            selected: c == selected,
        })
        .collect()
}

fn start_host(site: &Site) -> String {
    url::Url::parse(&site.start_url)
        .ok()
        .and_then(|u| {
            let host = u.host_str()?.to_owned();
            Some(match u.port() {
                Some(p) => format!("{host}:{p}"),
                None => host,
            })
        })
        .unwrap_or_else(|| site.domain.clone())
}

fn file_url(site: &Site) -> String {
    url::Url::parse(&site.start_url)
        .ok()
        .and_then(|u| u.join(VERIFY_PATH).ok())
        .map_or_else(
            || format!("https://{}{VERIFY_PATH}", site.domain),
            |u| u.to_string(),
        )
}

fn method_words(method: Option<&str>) -> &'static str {
    match method.and_then(Proof::from_slug) {
        Some(Proof::Meta) => "with the tag on your start page",
        _ => "with the file",
    }
}

/// A fresh verification code: 32 hex characters.
fn fresh_token() -> String {
    let mut bytes = [0u8; 16];
    rand::fill(&mut bytes);
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// The site's access settings, with a verification code made when it has none (cloud only).
async fn load(state: &AppState, user: &CurrentUser, site: &Site) -> Result<SiteAccess, AppError> {
    let get =
        || codoseo_store::site_access::get(&state.pool, &state.access_key, user.id(), site.id);
    let stored = get().await?.ok_or(AppError::NotFound)?;
    // Written once, the first time the cloud screen needs it; never on later views.
    if state.config.mode == Mode::Cloud && stored.verification.token.is_none() {
        codoseo_store::site_access::ensure_token(&state.pool, user.id(), site.id, &fresh_token())
            .await?
            .ok_or(AppError::NotFound)?;
        return get().await?.ok_or(AppError::NotFound);
    }
    Ok(stored)
}

/// The Access group for `site`: the saved settings, or what was just sent with its problems.
pub(crate) async fn view(
    state: &AppState,
    user: &CurrentUser,
    site: &Site,
    sent: Option<Sent<'_>>,
) -> Result<AccessView, AppError> {
    let stored = load(state, user, site).await?;
    Ok(build_view(state, site, &stored, sent))
}

fn build_view(
    state: &AppState,
    site: &Site,
    stored: &SiteAccess,
    sent: Option<Sent<'_>>,
) -> AccessView {
    let cloud = state.config.mode == Mode::Cloud;
    let v = &stored.verification;
    let verified = v.is_verified();
    let saved = stored.credentials.usable();
    let saved_any = !stored.is_empty();
    let (status, status_tone) = match (saved_any, cloud, verified) {
        (false, _, _) => ("Not set", "muted"),
        (true, false, _) | (true, true, true) => ("Active", "ok"),
        (true, true, false) => ("Saved, not active yet", "warn"),
    };
    let token = v.token.clone().unwrap_or_default();
    let (mut auth_user, mut ignore_robots, mut user_agent) = (
        saved
            .basic_auth
            .as_ref()
            .map(|a| a.username.clone())
            .unwrap_or_default(),
        stored.ignore_robots,
        stored.user_agent,
    );
    let mut names: Vec<String> = (0..MAX_HEADERS)
        .map(|i| {
            saved
                .headers
                .get(i)
                .map(|h| h.name.clone())
                .unwrap_or_default()
        })
        .collect();
    let (mut auth_errors, mut header_errors) = (Vec::new(), Vec::new());
    if let Some((fields, errors)) = sent {
        let p = parse(fields, &saved);
        auth_user = p.user;
        names = p.names;
        ignore_robots = p.ignore_robots;
        user_agent = p.user_agent;
        for e in errors {
            match e.field {
                "basic_auth" => auth_errors.push(e.message.clone()),
                _ => header_errors.push(e.message.clone()),
            }
        }
    }
    let headers = names
        .into_iter()
        .enumerate()
        .map(|(index, name)| HeaderRow {
            saved: saved
                .headers
                .get(index)
                .is_some_and(|h| !name.is_empty() && h.name.eq_ignore_ascii_case(&name)),
            index,
            name,
        })
        .collect();
    AccessView {
        cloud,
        verified,
        saved_any,
        status,
        status_tone,
        host: start_host(site),
        file_url: file_url(site),
        file_line: format!("{META_NAME}={token}"),
        meta_tag: format!(r#"<meta name="{META_NAME}" content="{token}">"#),
        token,
        verified_note: v.verified_at.map(|at| {
            format!(
                "Verified {} {}",
                fmt::ago(at),
                method_words(v.method.as_deref())
            )
        }),
        checked_ago: v.checked_at.map(fmt::ago),
        check_error: v.error.clone(),
        auth_saved: saved.basic_auth.is_some(),
        auth_user,
        headers,
        ignore_robots,
        agents: agents(user_agent),
        unreadable: matches!(stored.credentials, SavedCredentials::Unreadable),
        auth_errors,
        header_errors,
        max_headers: MAX_HEADERS,
        meta_name: META_NAME,
    }
}

/// `POST /s/{site}/crawl-settings/access`.
pub(crate) async fn save(
    State(state): State<AppState>,
    user: CurrentUser,
    hx: Hx,
    Path(site): Path<String>,
    Form(fields): Form<Vec<(String, String)>>,
) -> Result<Response, AppError> {
    let site = load_site(&state, &user, site_id(&site)?).await?;
    let stored = load(&state, &user, &site).await?;
    let p = parse(&fields, &stored.credentials.usable());
    if !p.errors.is_empty() {
        let access = build_view(&state, &site, &stored, Some((&fields, &p.errors)));
        return super::crawl_settings::render_with_access(&state, &user, &site, access).await;
    }
    if !codoseo_store::site_access::save(
        &state.pool,
        &state.access_key,
        user.id(),
        site.id,
        p.ignore_robots,
        p.user_agent,
        &p.credentials,
    )
    .await?
    {
        return Err(AppError::NotFound);
    }
    // Which settings, never their values.
    tracing::info!(
        site = %site.id,
        basic_auth = p.credentials.basic_auth.is_some(),
        headers = p.credentials.headers.len(),
        ignore_robots = p.ignore_robots,
        user_agent = p.user_agent.slug(),
        "access settings saved"
    );
    let message = if state.config.mode == Mode::Cloud && !stored.verification.is_verified() {
        "Access settings saved · they start working once you verify the site"
    } else {
        "Access settings saved · they apply from the next crawl"
    };
    respond(&state, &user, &site, &hx, ToastKind::Ok, message).await
}

/// `POST /s/{site}/crawl-settings/verify`: looks for the code on the site now.
pub(crate) async fn verify_now(
    State(state): State<AppState>,
    user: CurrentUser,
    hx: Hx,
    Path(site): Path<String>,
) -> Result<Response, AppError> {
    let site = load_site(&state, &user, site_id(&site)?).await?;
    if state.config.mode != Mode::Cloud {
        return respond(
            &state,
            &user,
            &site,
            &hx,
            ToastKind::Info,
            "Nothing to verify: you run this copy of CodoSEO yourself",
        )
        .await;
    }
    let stored = load(&state, &user, &site).await?;
    let v = &stored.verification;
    // The slot is taken before anything is fetched, so requests at once can't all pass.
    match codoseo_store::site_access::claim_check(&state.pool, user.id(), site.id).await? {
        CheckClaim::Claimed => {}
        CheckClaim::NotFound => return Err(AppError::NotFound),
        CheckClaim::TooSoon => {
            return respond(
                &state,
                &user,
                &site,
                &hx,
                ToastKind::Info,
                "Checked a moment ago · try again in a few seconds",
            )
            .await;
        }
        CheckClaim::AccountCap => {
            return respond(
                &state,
                &user,
                &site,
                &hx,
                ToastKind::Info,
                "That's a lot of checks this hour · try again later",
            )
            .await;
        }
    }
    let token = v.token.clone().unwrap_or_default();
    let start = url::Url::parse(&site.start_url).map_err(AppError::internal)?;
    let wanted = codoseo_core::access::Access {
        credentials: stored.credentials.usable(),
        ..Default::default()
    };
    let first = v.method.as_deref().and_then(Proof::from_slug);
    let outcome = tokio::time::timeout(
        CHECK_BUDGET,
        // The custom headers only for a site verified right now.
        verify(
            &start,
            &token,
            &wanted,
            state.verify_policy,
            first,
            v.is_verified(),
        ),
    )
    .await
    .unwrap_or_else(|_| VerifyOutcome::Unreachable("The check took too long.".to_owned()));
    // Before the site is proven, a refused password and a missing proof read the same, so the
    // check can't be used to try passwords against someone else's site.
    let proven = v.is_verified();
    let outcome = match outcome {
        VerifyOutcome::Missing(_) | VerifyOutcome::AuthRejected if !proven => {
            VerifyOutcome::Missing(NEUTRAL_MISS.to_owned())
        }
        other => other,
    };
    let (record, kind, message) = match outcome {
        VerifyOutcome::Verified(proof) => (
            CheckResult::Proved(proof.slug()),
            ToastKind::Ok,
            "Site verified · your access settings apply from the next crawl".to_owned(),
        ),
        VerifyOutcome::Missing(why) => (
            CheckResult::Missing(why),
            ToastKind::Error,
            "We couldn't find your code on the site · see Access for why".to_owned(),
        ),
        VerifyOutcome::AuthRejected => (
            CheckResult::Inconclusive(
                "The site rejected the username or password saved below, so we couldn't read the file or the page. Check them and save again."
                    .to_owned(),
            ),
            ToastKind::Error,
            "The site rejected the saved username or password".to_owned(),
        ),
        VerifyOutcome::Unreachable(why) => (
            CheckResult::Inconclusive(why),
            ToastKind::Error,
            "We couldn't reach the site · see Access for why".to_owned(),
        ),
    };
    // Proof that is missing from a site that answered drops a verified site back to unverified,
    // as the check before a crawl does; a check that could not judge changes nothing but the note.
    codoseo_store::site_access::record_check(&state.pool, site.id, &record).await?;
    tracing::info!(site = %site.id, verified = matches!(record, CheckResult::Proved(_)), "site verification checked");
    respond(&state, &user, &site, &hx, kind, &message).await
}

/// The screen again (htmx, with a toast) or a redirect to it.
async fn respond(
    state: &AppState,
    user: &CurrentUser,
    site: &Site,
    hx: &Hx,
    kind: ToastKind,
    message: &str,
) -> Result<Response, AppError> {
    let to = format!("/s/{}/crawl-settings#access", site.id);
    if !hx.request {
        return Ok(Redirect::to(&to).into_response());
    }
    let page = super::crawl_settings::render_with_access(
        state,
        user,
        site,
        view(state, user, site, None).await?,
    )
    .await?;
    let url = HeaderValue::from_str(&format!("/s/{}/crawl-settings", site.id))
        .map_err(AppError::internal)?;
    Ok((
        [
            toast(kind, message),
            (HeaderName::from_static("hx-replace-url"), url),
        ],
        page,
    )
        .into_response())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn form(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect()
    }

    fn saved() -> Credentials {
        Credentials {
            basic_auth: Some(BasicAuth {
                username: "preview".into(),
                password: Secret::new("old-pass"),
            }),
            headers: vec![CustomHeader {
                name: "X-Bypass".into(),
                value: Secret::new("old-token"),
            }],
        }
    }

    #[test]
    fn empty_secret_fields_keep_what_is_saved() {
        let p = parse(
            &form(&[
                ("auth_user", "preview"),
                ("auth_pass", ""),
                ("h0_name", "X-Bypass"),
                ("h0_value", ""),
                ("ignore_robots", "off"),
                ("ignore_robots", "on"),
                ("user_agent", "chrome_mobile"),
            ]),
            &saved(),
        );
        assert!(p.errors.is_empty(), "{:?}", p.errors);
        assert_eq!(p.credentials, saved());
        assert!(p.ignore_robots);
        assert_eq!(p.user_agent, UserAgentChoice::ChromeMobile);
    }

    #[test]
    fn remove_boxes_and_cleared_fields_drop_the_saved_values() {
        let p = parse(
            &form(&[
                ("auth_user", "preview"),
                ("auth_remove", "on"),
                ("h0_name", "X-Bypass"),
                ("h0_remove", "on"),
            ]),
            &saved(),
        );
        assert!(p.errors.is_empty());
        assert!(p.credentials.is_empty());
        let p = parse(&form(&[("auth_user", ""), ("h0_name", "")]), &saved());
        assert!(p.credentials.is_empty());
    }

    #[test]
    fn a_renamed_header_needs_its_value_again() {
        let p = parse(&form(&[("h0_name", "X-Other"), ("h0_value", "")]), &saved());
        assert_eq!(p.errors.len(), 1);
        assert!(p.errors[0].message.contains("enter its value"));
    }

    #[test]
    fn a_new_password_or_header_needs_both_halves() {
        let none = Credentials::default();
        let p = parse(&form(&[("auth_user", "u")]), &none);
        assert_eq!(p.errors[0].message, "Enter the password too.");
        let p = parse(&form(&[("auth_pass", "p")]), &none);
        assert_eq!(p.errors[0].message, "Enter the username too.");
        let p = parse(&form(&[("h2_value", "v")]), &none);
        assert!(p.errors[0].message.contains("Header 3"));
        let p = parse(&form(&[("h0_name", "Host"), ("h0_value", "evil")]), &none);
        assert_eq!(p.errors.len(), 1);
        assert!(!p.errors[0].message.contains("evil"));
    }

    #[test]
    fn an_unknown_user_agent_is_the_default() {
        let p = parse(
            &form(&[("user_agent", "Mozilla/5.0 my own")]),
            &Credentials::default(),
        );
        assert_eq!(p.user_agent, UserAgentChoice::Codoseobot);
    }
}
