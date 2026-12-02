//! Proof that whoever set a site's access settings controls the site: a token from CodoSEO,
//! published on the site's own host.
//!
//! Two ways to publish it:
//! - [`Proof::File`]: the file [`VERIFY_PATH`] holds the token (on a line of its own or anywhere
//!   in it, as `codoseo-verify=TOKEN` or bare).
//! - [`Proof::Meta`]: the start page has `<meta name="codoseo-verify" content="TOKEN">`.
//!
//! The check goes through the same address guard as a crawl, at most [`MAX_HOPS`] redirects, and
//! only redirects that stay on the site's own host (its `www.` twin included, never down from
//! `https` to `http`): a token served by another site proves nothing. A staging site is often
//! behind a password from the first page, so the check may carry the basic auth and headers the
//! owner entered (still inactive for crawls), on the same host rule as a crawl. The owner's user
//! agent choice is not used: the check is CodoSEObot.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use codoseo_core::access::{Access, AccessScope};
use codoseo_core::crawl::AddressPolicy;
use lol_html::{HtmlRewriter, Settings, element};
use reqwest::header::LOCATION;
use url::Url;

use crate::fetch::{FetchAccess, FetchError, FetchResult, Fetcher, FetcherConfig};

/// Where the file goes.
pub const VERIFY_PATH: &str = "/.well-known/codoseo-verify.txt";
/// The `<meta name>` the token goes in, and the prefix of the file's line.
pub const META_NAME: &str = "codoseo-verify";
/// Redirects followed, each one staying on the site's own host.
pub const MAX_HOPS: usize = 3;
/// Per request.
const TIMEOUT: Duration = Duration::from_secs(10);
/// The file is small; the page's `<head>` is near the top.
const MAX_FILE_BYTES: usize = 16 * 1024;
const MAX_PAGE_BYTES: usize = 512 * 1024;

/// How a site proved it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Proof {
    File,
    Meta,
}

impl Proof {
    pub fn slug(self) -> &'static str {
        match self {
            Proof::File => "file",
            Proof::Meta => "meta",
        }
    }

    pub fn from_slug(s: &str) -> Option<Proof> {
        match s {
            "file" => Some(Proof::File),
            "meta" => Some(Proof::Meta),
            _ => None,
        }
    }
}

/// What one check found. The messages are for the site's owner and never hold a credential.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VerifyOutcome {
    Verified(Proof),
    /// The site answered and the token is in neither place: the proof is missing.
    Missing(String),
    /// The site refused the username or password that was sent.
    AuthRejected,
    /// No answer worth judging (time out, connection, server error, address refused): says
    /// nothing either way.
    Unreachable(String),
}

/// One answer, or why there was none.
enum Fetched {
    Answer(FetchResult),
    /// A redirect to another host (or down to `http`): not followed.
    OffSite(Url),
    Failed(String),
}

/// Checks `start`'s host for `token`, the method `first` first (the one that worked before),
/// then the other. `access` is what the owner entered: its credentials go with the requests to
/// the site's own host.
pub async fn verify(
    start: &Url,
    token: &str,
    access: &Access,
    address_policy: AddressPolicy,
    first: Option<Proof>,
) -> VerifyOutcome {
    let scope = AccessScope::new(start, false);
    let creds = Access {
        credentials: access.credentials.clone(),
        ..Access::default()
    };
    let fetch_access = match FetchAccess::new(&creds, scope.clone()) {
        Ok(a) => a.map(Arc::new),
        Err(e) => {
            return VerifyOutcome::Unreachable(format!("The saved settings can't be sent: {e}."));
        }
    };
    let fetcher = match Fetcher::new(FetcherConfig {
        request_timeout: TIMEOUT,
        connect_timeout: TIMEOUT,
        max_redirects: 0,
        max_body_bytes: MAX_PAGE_BYTES,
        access: fetch_access,
        ..FetcherConfig::new(address_policy)
    }) {
        Ok(f) => f,
        Err(e) => return VerifyOutcome::Unreachable(e.to_string()),
    };
    let order = match first {
        Some(Proof::Meta) => [Proof::Meta, Proof::File],
        _ => [Proof::File, Proof::Meta],
    };
    let mut findings = Vec::new();
    for proof in order {
        let (url, cap) = match proof {
            Proof::File => match start.join(VERIFY_PATH) {
                Ok(u) => (u, MAX_FILE_BYTES),
                Err(_) => continue,
            },
            Proof::Meta => (start.clone(), MAX_PAGE_BYTES),
        };
        let fetched = get_on_site(&fetcher, &scope, &url, cap).await;
        if let Fetched::Answer(res) = &fetched
            && (200..300).contains(&res.status)
        {
            let body = res.body.as_deref().unwrap_or_default();
            let found = match proof {
                Proof::File => file_holds(body, token),
                Proof::Meta => meta_holds(body, token),
            };
            if found {
                return VerifyOutcome::Verified(proof);
            }
        }
        findings.push((proof, fetched));
    }
    judge(&fetcher, &findings)
}

/// Why neither place held the token, in the owner's words.
fn judge(fetcher: &Fetcher, findings: &[(Proof, Fetched)]) -> VerifyOutcome {
    let mut answered = false;
    let mut unreachable = None;
    for (_, f) in findings {
        match f {
            Fetched::Answer(res)
                if res.status == 401 && fetcher.sends_basic_auth_to(&res.final_url) =>
            {
                return VerifyOutcome::AuthRejected;
            }
            Fetched::Answer(res) if res.status >= 500 || res.status == 429 => {
                unreachable.get_or_insert_with(|| {
                    format!(
                        "The site answered with an error (HTTP {}). Try again in a minute.",
                        res.status
                    )
                });
            }
            Fetched::Answer(_) | Fetched::OffSite(_) => answered = true,
            Fetched::Failed(why) => {
                unreachable.get_or_insert_with(|| why.clone());
            }
        }
    }
    if !answered && let Some(why) = unreachable {
        return VerifyOutcome::Unreachable(why);
    }
    let mut parts = Vec::new();
    for (proof, f) in findings {
        let place = match proof {
            Proof::File => "The file",
            Proof::Meta => "The start page",
        };
        let what = match f {
            Fetched::Answer(res) if (200..300).contains(&res.status) => match proof {
                Proof::File => "doesn't hold the code".to_owned(),
                Proof::Meta => "has no codoseo-verify tag with the code".to_owned(),
            },
            Fetched::Answer(res) if res.status == 401 || res.status == 403 => format!(
                "asked for a password or was refused (HTTP {}); add the username and password or the header below first",
                res.status
            ),
            Fetched::Answer(res) if res.status == 404 || res.status == 410 => {
                "was not found (HTTP 404)".to_owned()
            }
            Fetched::Answer(res) => format!("answered HTTP {}", res.status),
            Fetched::OffSite(to) => format!(
                "redirects to {}, another site, so it can't count",
                to.host_str().unwrap_or("another address")
            ),
            Fetched::Failed(why) => format!("could not be fetched ({why})"),
        };
        parts.push(format!("{place} {what}."));
    }
    VerifyOutcome::Missing(parts.join(" "))
}

/// Fetches `url`, following at most [`MAX_HOPS`] redirects, each of which must stay in `scope`.
async fn get_on_site(fetcher: &Fetcher, scope: &AccessScope, url: &Url, cap: usize) -> Fetched {
    let mut current = url.clone();
    for _ in 0..=MAX_HOPS {
        let res = match fetcher.fetch_raw_once(&current, cap).await {
            Ok(res) => res,
            Err(e) => return Fetched::Failed(failure(&e)),
        };
        if !(300..400).contains(&res.status) {
            return Fetched::Answer(res);
        }
        let Some(next) = res
            .headers
            .get(LOCATION)
            .and_then(|l| l.to_str().ok())
            .and_then(|l| current.join(l).ok())
        else {
            return Fetched::Answer(res);
        };
        if !scope.applies(&next) {
            return Fetched::OffSite(next);
        }
        current = next;
    }
    Fetched::Failed("too many redirects".to_owned())
}

fn failure(e: &FetchError) -> String {
    match e {
        FetchError::Timeout => "the site took too long to answer".to_owned(),
        FetchError::Blocked(_) => {
            "the address is private or internal, which CodoSEO can't reach".to_owned()
        }
        FetchError::Connect(_) => "the site could not be reached".to_owned(),
        _ => "the request failed".to_owned(),
    }
}

/// The file holds the token: anywhere, since a token is long and random.
fn file_holds(body: &[u8], token: &str) -> bool {
    !token.is_empty() && String::from_utf8_lossy(body).contains(token)
}

/// The page has `<meta name="codoseo-verify" content="TOKEN">` (name in any case).
fn meta_holds(body: &[u8], token: &str) -> bool {
    if token.is_empty() {
        return false;
    }
    let found = Rc::new(RefCell::new(false));
    let seen = Rc::clone(&found);
    let token = token.to_owned();
    let settings =
        Settings::new().append_element_content_handler(element!("meta[name]", move |el| {
            let named = el
                .get_attribute("name")
                .is_some_and(|n| n.trim().eq_ignore_ascii_case(META_NAME));
            if named
                && el
                    .get_attribute("content")
                    .is_some_and(|c| c.trim() == token)
            {
                *seen.borrow_mut() = true;
            }
            Ok(())
        }));
    let mut rewriter = HtmlRewriter::new(settings, |_: &[u8]| {});
    if rewriter.write(body).is_err() {
        return *found.borrow();
    }
    let _ = rewriter.end();
    let found = *found.borrow();
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_file_and_the_tag_are_read_leniently_but_need_the_exact_code() {
        let token = "0123456789abcdef0123456789abcdef";
        assert!(file_holds(
            format!("codoseo-verify={token}\n").as_bytes(),
            token
        ));
        assert!(file_holds(format!("  {token}  ").as_bytes(), token));
        assert!(!file_holds(b"codoseo-verify=", token));
        assert!(!file_holds(b"anything", ""));
        let page =
            |head: &str| format!("<!doctype html><html><head>{head}</head><body>x</body></html>");
        assert!(meta_holds(
            page(&format!(
                r#"<meta name="codoseo-verify" content="{token}">"#
            ))
            .as_bytes(),
            token
        ));
        assert!(meta_holds(
            page(&format!(
                r#"<META NAME="CodoSEO-Verify" CONTENT=" {token} ">"#
            ))
            .as_bytes(),
            token
        ));
        assert!(!meta_holds(
            page(r#"<meta name="codoseo-verify" content="someone-else">"#).as_bytes(),
            token
        ));
        assert!(!meta_holds(
            page(&format!(r#"<meta name="description" content="{token}">"#)).as_bytes(),
            token
        ));
    }
}
