//! Which of a site's access settings a crawl or a list check uses ([`codoseo_core::access`]).
//!
//! Self-hosted (the crawler may reach private addresses): every saved setting applies, since the
//! operator owns the tool. In the cloud they apply only to a site its account has proved it
//! controls, and the proof is checked again before every crawl or list check that would use them
//! (which writes the check's outcome to the site's `verify_*` columns): one or two
//! small requests to the site's own host (the file, then the start page's tag). What the check
//! finds:
//!
//! - the proof is there: the settings apply;
//! - the site answered and the proof is gone: the site drops back to unverified and the crawl
//!   runs without the settings (it doesn't fail; the settings screen says why);
//! - nothing could be judged (time out, server error, the password refused): verification stays
//!   as it was, and the settings apply only when the proof was seen within [`GRACE`].
//!
//! A no-signup audit never gets here. Nothing logged holds a credential.

use std::time::Duration;

use codoseo_core::access::{Access, UserAgentChoice};
use codoseo_core::crawl::AddressPolicy;
use codoseo_crawler::verify::{Proof, VerifyOutcome, verify};
use codoseo_notify::AccessKey;
use codoseo_store::site_access::{self, CheckResult, SiteAccess};
use sqlx::PgPool;
use time::OffsetDateTime;
use url::Url;

/// How long a proof seen once still counts when a later check can't reach the site.
pub const GRACE: Duration = Duration::from_secs(7 * 24 * 3600);
/// The whole check before a crawl, redirects included.
const CHECK_BUDGET: Duration = Duration::from_secs(30);

/// The access settings this crawl of `site_id` uses; the default (nothing) when there are none,
/// when they can't be read, or when the cloud can't confirm the site's owner.
pub async fn for_crawl(
    pool: &PgPool,
    key: Option<&AccessKey>,
    site_id: uuid::Uuid,
    start: &Url,
    policy: AddressPolicy,
) -> Access {
    // The cloud asks for proof; self-hosted, the operator owns the tool.
    let require_proof = policy == AddressPolicy::Public;
    for_crawl_with(pool, key, site_id, start, policy, require_proof).await
}

/// [`for_crawl`], with whether proof is required given apart from the address policy, so the
/// check can be exercised against local sites.
#[doc(hidden)]
pub async fn for_crawl_with(
    pool: &PgPool,
    key: Option<&AccessKey>,
    site_id: uuid::Uuid,
    start: &Url,
    policy: AddressPolicy,
    require_proof: bool,
) -> Access {
    let Some(key) = key else {
        return Access::default();
    };
    let stored = match site_access::for_crawl(pool, key, site_id).await {
        Ok(s) => s,
        Err(e) => {
            tracing::warn!(error = %e, "could not read the site's access settings; crawling without them");
            return Access::default();
        }
    };
    if stored.is_empty() {
        return Access::default();
    }
    let wanted = wanted(&stored);
    if !require_proof {
        log_applied(&wanted, "self-hosted");
        return wanted;
    }
    let (Some(token), true) = (
        stored.verification.token.as_deref(),
        stored.verification.is_verified(),
    ) else {
        tracing::info!("access settings saved but the site is not verified; crawling without them");
        return Access::default();
    };
    let first = stored
        .verification
        .method
        .as_deref()
        .and_then(Proof::from_slug);
    // Verified, so it has proved itself before: the headers may go with the check.
    let outcome = tokio::time::timeout(
        CHECK_BUDGET,
        verify(start, token, &wanted, policy, first, true),
    )
    .await
    .unwrap_or_else(|_| VerifyOutcome::Unreachable("the check took too long".to_owned()));
    let (record, apply) = match outcome {
        VerifyOutcome::Verified(proof) => (CheckResult::Proved(proof.slug()), true),
        VerifyOutcome::Missing(why) => (
            CheckResult::Missing(format!(
                "The proof was gone when CodoSEO checked it before a crawl or list check, so the access settings were switched off. {why}"
            )),
            false,
        ),
        VerifyOutcome::AuthRejected => (
            CheckResult::Inconclusive(
                "The site rejected the saved username or password while checking the proof."
                    .to_owned(),
            ),
            seen_recently(&stored),
        ),
        VerifyOutcome::Unreachable(why) => (CheckResult::Inconclusive(why), seen_recently(&stored)),
    };
    if let Err(e) = site_access::record_check(pool, site_id, &record).await {
        tracing::warn!(error = %e, "could not record the verification check");
    }
    match (&record, apply) {
        (CheckResult::Proved(_), _) => log_applied(&wanted, "verified"),
        (CheckResult::Missing(_), _) => {
            tracing::info!("the site's proof of ownership is gone; access settings switched off");
        }
        (_, true) => log_applied(&wanted, "proof seen recently, check inconclusive"),
        (_, false) => tracing::info!(
            "the site's proof of ownership could not be checked and is stale; crawling without access settings"
        ),
    }
    if apply { wanted } else { Access::default() }
}

/// What the stored settings ask for.
fn wanted(stored: &SiteAccess) -> Access {
    Access {
        credentials: stored.credentials.usable(),
        // The hosted service keeps to robots.txt on every request, whoever owns the site.
        ignore_robots: false,
        user_agent: user_agent_override(
            stored.user_agent,
            codoseo_crawler::fetch::process_user_agent(),
        ),
    }
}

/// The site's CodoSEObot variant (on a phone), only from a process that crawls as CodoSEObot:
/// a deployment with a name of its own never sends CodoSEObot's.
fn user_agent_override(choice: UserAgentChoice, process_ua: &str) -> Option<String> {
    (process_ua == codoseo_core::crawl::USER_AGENT)
        .then(|| choice.override_string())
        .flatten()
}

fn seen_recently(stored: &SiteAccess) -> bool {
    stored
        .verification
        .seen_at
        .is_some_and(|at| OffsetDateTime::now_utc() - at <= GRACE)
}

/// Which settings apply, never their values.
fn log_applied(access: &Access, why: &str) {
    tracing::info!(
        basic_auth = access.credentials.basic_auth.is_some(),
        headers = access.credentials.headers.len(),
        ignore_robots = access.ignore_robots,
        user_agent = access.user_agent.is_some(),
        why,
        "crawling with the site's access settings"
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use codoseo_core::crawl::{SELF_HOSTED_USER_AGENT, USER_AGENT, USER_AGENT_MOBILE};

    #[test]
    fn the_phone_variant_goes_out_only_from_codoseobot() {
        let phone = UserAgentChoice::CodoseobotMobile;
        assert_eq!(
            user_agent_override(phone, USER_AGENT).as_deref(),
            Some(USER_AGENT_MOBILE)
        );
        for other in [
            SELF_HOSTED_USER_AGENT,
            "ExampleBot/1.0 (+https://example.com/bot)",
        ] {
            assert_eq!(user_agent_override(phone, other), None, "{other}");
        }
        assert_eq!(
            user_agent_override(UserAgentChoice::Codoseobot, USER_AGENT),
            None
        );
    }
}
