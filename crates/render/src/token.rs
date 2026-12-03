//! The secrets the render gateway checks: a per-page proxy credential and the CDP relay's
//! bearer token. Both are derived from one shared secret (`CODOSEO_RENDER_TOKEN`), which never
//! travels itself.
//!
//! - **Proxy credential** ([`Keys::sign`], [`Keys::verify`]): the username carries the page's
//!   claims in clear (`v2.<page>.<expires>.<max_bytes>.<max_conns>.<port>.<host>`, port 0 and
//!   no host when there is no extra port), the password is the
//!   hex HMAC-SHA256 of the username under the proxy key. The browser hands it to the proxy
//!   when the proxy answers 407 (the renderer answers `Fetch.authRequired` with it). A forged,
//!   altered or expired credential is refused; the signature is compared in constant time
//!   before anything in the username is believed.
//! - **Relay token** ([`Keys::relay_token`], [`Keys::verify_relay`]): a fixed HMAC of the secret,
//!   sent as `Authorization: Bearer <hex>` by the worker; compared in constant time.

use hmac::{Hmac, KeyInit, Mac};
use sha2::Sha256;

type HmacSha256 = Hmac<Sha256>;

/// The shortest shared secret accepted, in bytes.
pub const MIN_SECRET_LEN: usize = 32;
/// Longest page ID a credential carries.
pub const MAX_PAGE_ID_LEN: usize = 64;
/// Longest username [`Keys::verify`] reads; anything longer is refused unread.
pub const MAX_USERNAME_LEN: usize = 400;

const PROXY_LABEL: &[u8] = b"codoseo-render proxy v1";
const RELAY_LABEL: &[u8] = b"codoseo-render relay v1";

/// What a proxy credential allows one page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Claims {
    /// Which page the connections count against: letters, digits, `-` and `_` only.
    pub page: String,
    /// Unix seconds after which the credential is refused and its tunnels are cut.
    pub expires: u64,
    /// Bytes the page's connections may move, both directions together.
    pub max_bytes: u64,
    /// Connections the page may open in all.
    pub max_conns: u32,
    /// One port allowed besides 80 and 443, on one host only (the site's own explicit port on
    /// its own host), if any.
    pub port: Option<ExtraPort>,
}

/// A port allowed on one host only.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtraPort {
    pub port: u16,
    /// Lowercase, without a trailing dot: letters, digits, `.` and `-` (an IPv4 literal is
    /// fine; an IPv6 one can't be carried, since a Basic username has no `:`).
    pub host: String,
}

impl ExtraPort {
    /// `None` for port 0, 80 or 443 (nothing extra) or a host that can't be carried.
    pub fn new(port: u16, host: &str) -> Option<ExtraPort> {
        let host = host.trim_end_matches('.').to_ascii_lowercase();
        (port != 0 && port != 80 && port != 443 && valid_host(&host))
            .then_some(ExtraPort { port, host })
    }
}

fn valid_host(host: &str) -> bool {
    !host.is_empty()
        && host.len() <= 253
        && host
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'.' || b == b'-')
}

/// Why a credential was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum TokenError {
    #[error("malformed credential")]
    Malformed,
    #[error("bad signature")]
    BadSignature,
    #[error("expired credential")]
    Expired,
}

/// The two keys, derived from the shared secret.
#[derive(Clone)]
pub struct Keys {
    proxy: [u8; 32],
    relay: [u8; 32],
}

impl std::fmt::Debug for Keys {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Keys(..)")
    }
}

fn hmac(key: &[u8], msg: &[u8]) -> [u8; 32] {
    let mut mac = HmacSha256::new_from_slice(key).expect("HMAC accepts keys of any length");
    mac.update(msg);
    mac.finalize().into_bytes().into()
}

impl Keys {
    /// The keys for `secret`, which must be at least [`MIN_SECRET_LEN`] bytes.
    pub fn from_secret(secret: &str) -> Result<Keys, String> {
        let secret = secret.trim();
        if secret.len() < MIN_SECRET_LEN {
            return Err(format!(
                "CODOSEO_RENDER_TOKEN must be at least {MIN_SECRET_LEN} characters"
            ));
        }
        Ok(Keys {
            proxy: hmac(secret.as_bytes(), PROXY_LABEL),
            relay: hmac(secret.as_bytes(), RELAY_LABEL),
        })
    }

    /// The proxy username and password for `claims`. Panics on a page ID that is empty, too
    /// long or not made of letters, digits, `-` and `_`: the worker makes them.
    pub fn sign(&self, claims: &Claims) -> (String, String) {
        assert!(valid_page(&claims.page), "invalid page id");
        let (port, host) = match &claims.port {
            Some(p) => {
                assert!(valid_host(&p.host), "invalid host");
                (p.port, p.host.as_str())
            }
            None => (0, ""),
        };
        let user = format!(
            "v2.{}.{}.{}.{}.{port}.{host}",
            claims.page, claims.expires, claims.max_bytes, claims.max_conns,
        );
        let pass = hex::encode(hmac(&self.proxy, user.as_bytes()));
        (user, pass)
    }

    /// The claims of a credential, if its signature holds and it has not expired at `now`
    /// (Unix seconds).
    pub fn verify(&self, user: &str, pass: &str, now: u64) -> Result<Claims, TokenError> {
        if user.len() > MAX_USERNAME_LEN || pass.len() != 64 {
            return Err(TokenError::Malformed);
        }
        let sig = hex::decode(pass).map_err(|_| TokenError::Malformed)?;
        let mut mac = HmacSha256::new_from_slice(&self.proxy).expect("any key length");
        mac.update(user.as_bytes());
        // Constant time; nothing in `user` is read before this holds.
        mac.verify_slice(&sig)
            .map_err(|_| TokenError::BadSignature)?;
        let claims = parse_user(user).ok_or(TokenError::Malformed)?;
        if now >= claims.expires {
            return Err(TokenError::Expired);
        }
        Ok(claims)
    }

    /// The relay's bearer token.
    pub fn relay_token(&self) -> String {
        hex::encode(self.relay)
    }

    /// Whether `presented` is the relay token, compared in constant time.
    pub fn verify_relay(&self, presented: &str) -> bool {
        if presented.len() != 64 {
            return false;
        }
        let Ok(bytes) = hex::decode(presented) else {
            return false;
        };
        // An HMAC check of the presented bytes against the key under a fixed message: the
        // comparison inside `verify_slice` is constant time.
        let mut expected = HmacSha256::new_from_slice(&self.relay).expect("any key length");
        expected.update(b"relay");
        let mut got = HmacSha256::new_from_slice(&bytes).expect("any key length");
        got.update(b"relay");
        expected.verify_slice(&got.finalize().into_bytes()).is_ok()
    }
}

fn valid_page(page: &str) -> bool {
    !page.is_empty()
        && page.len() <= MAX_PAGE_ID_LEN
        && page
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// A plain decimal number: digits only, no sign, no leading zero (but "0"), at most 20 digits.
fn number(s: &str) -> Option<u64> {
    let ok = !s.is_empty()
        && s.len() <= 20
        && s.bytes().all(|b| b.is_ascii_digit())
        && (s == "0" || !s.starts_with('0'));
    if ok { s.parse().ok() } else { None }
}

fn parse_user(user: &str) -> Option<Claims> {
    // The host comes last and may hold dots: seven parts at most.
    let mut parts = user.splitn(7, '.');
    if parts.next()? != "v2" {
        return None;
    }
    let page = parts.next()?;
    if !valid_page(page) {
        return None;
    }
    let expires = number(parts.next()?)?;
    let max_bytes = number(parts.next()?)?;
    let max_conns = u32::try_from(number(parts.next()?)?).ok()?;
    let port = u16::try_from(number(parts.next()?)?).ok()?;
    let host = parts.next()?;
    let port = match (port, host) {
        (0, "") => None,
        (0, _) | (_, "") => return None,
        (p, h) if valid_host(h) => Some(ExtraPort {
            port: p,
            host: h.to_owned(),
        }),
        _ => return None,
    };
    Some(Claims {
        page: page.to_owned(),
        expires,
        max_bytes,
        max_conns,
        port,
    })
}

/// The username and password of a `Proxy-Authorization: Basic ...` value, if it is one.
/// Values longer than 1024 bytes are refused unread.
pub fn basic_credentials(value: &[u8]) -> Option<(String, String)> {
    use base64::Engine as _;
    if value.len() > 1024 {
        return None;
    }
    let value = std::str::from_utf8(value).ok()?.trim();
    let (scheme, rest) = value.split_once(' ')?;
    if !scheme.eq_ignore_ascii_case("basic") {
        return None;
    }
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(rest.trim())
        .ok()?;
    let decoded = String::from_utf8(decoded).ok()?;
    let (user, pass) = decoded.split_once(':')?;
    Some((user.to_owned(), pass.to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys() -> Keys {
        Keys::from_secret(&"s".repeat(40)).unwrap()
    }

    fn claims() -> Claims {
        Claims {
            page: "abc-1_2".to_owned(),
            expires: 1_000,
            max_bytes: 15_000_000,
            max_conns: 150,
            port: ExtraPort::new(8443, "Shop.Example.COM."),
        }
    }

    #[test]
    fn a_signed_credential_verifies_until_it_expires() {
        let k = keys();
        let (user, pass) = k.sign(&claims());
        assert_eq!(user, "v2.abc-1_2.1000.15000000.150.8443.shop.example.com");
        assert_eq!(k.verify(&user, &pass, 999), Ok(claims()));
        assert_eq!(k.verify(&user, &pass, 1_000), Err(TokenError::Expired));
    }

    #[test]
    fn an_extra_port_is_for_one_plain_host() {
        assert_eq!(ExtraPort::new(443, "a.com"), None);
        assert_eq!(ExtraPort::new(80, "a.com"), None);
        assert_eq!(ExtraPort::new(0, "a.com"), None);
        assert_eq!(ExtraPort::new(8080, "::1"), None);
        assert_eq!(ExtraPort::new(8080, ""), None);
        assert_eq!(
            ExtraPort::new(8080, "10.0.0.1"),
            Some(ExtraPort {
                port: 8080,
                host: "10.0.0.1".into()
            })
        );
        let k = keys();
        let c = Claims {
            port: None,
            ..claims()
        };
        let (u, p) = k.sign(&c);
        assert_eq!(u, "v2.abc-1_2.1000.15000000.150.0.");
        assert_eq!(k.verify(&u, &p, 0), Ok(c));
    }

    #[test]
    fn a_short_secret_is_refused() {
        assert!(Keys::from_secret("short").is_err());
        assert!(Keys::from_secret(&" ".repeat(40)).is_err());
    }

    #[test]
    fn forged_altered_and_malformed_credentials_are_refused() {
        let k = keys();
        let (user, pass) = k.sign(&claims());
        // More bytes, a later expiry: the signature no longer holds.
        let more = user.replace("15000000", "99000000");
        assert_eq!(k.verify(&more, &pass, 0), Err(TokenError::BadSignature));
        let later = user.replace(".1000.", ".9000.");
        assert_eq!(k.verify(&later, &pass, 0), Err(TokenError::BadSignature));
        // Signed with another secret.
        let other = Keys::from_secret(&"t".repeat(40)).unwrap();
        let (u2, p2) = other.sign(&claims());
        assert_eq!(k.verify(&u2, &p2, 0), Err(TokenError::BadSignature));
        // Not hex, wrong length, empty.
        assert_eq!(
            k.verify(&user, &"z".repeat(64), 0),
            Err(TokenError::Malformed)
        );
        assert_eq!(k.verify(&user, &pass[..63], 0), Err(TokenError::Malformed));
        assert_eq!(k.verify("", "", 0), Err(TokenError::Malformed));
        assert_eq!(
            k.verify(&"v".repeat(MAX_USERNAME_LEN + 1), &pass, 0),
            Err(TokenError::Malformed)
        );
    }

    #[test]
    fn a_signed_but_odd_username_is_still_refused() {
        // A username the key signed but that does not read (as if the worker had a bug).
        let k = keys();
        for user in [
            "v1.p.1.1.1.0.",
            "v2..1.1.1.0.",
            "v2.p.01.1.1.0.",
            "v2.p.+1.1.1.0.",
            "v2.p.1.1.1.70000.a.com",
            "v2.p.1.1.1.0.extra",
            "v2.p.1.1.1.8443.",
            "v2.p.1.1.1.8443.A.com",
            "v2.p.1.1.1.8443.a:b",
            "v2.p q.1.1.1.0.",
            "v2.p.1.1.1",
        ] {
            let pass = hex::encode(hmac(&k.proxy, user.as_bytes()));
            assert_eq!(
                k.verify(user, &pass, 0),
                Err(TokenError::Malformed),
                "{user}"
            );
        }
    }

    #[test]
    fn the_relay_token_is_compared_whole() {
        let k = keys();
        let t = k.relay_token();
        assert!(k.verify_relay(&t));
        let mut flipped = t.clone().into_bytes();
        flipped[63] = if flipped[63] == b'0' { b'1' } else { b'0' };
        assert!(!k.verify_relay(std::str::from_utf8(&flipped).unwrap()));
        assert!(!k.verify_relay(&t[..62]));
        assert!(!k.verify_relay(""));
        assert!(!k.verify_relay(&"g".repeat(64)));
        // The secret itself is not the token.
        assert!(!k.verify_relay(&hex::encode("s".repeat(32))));
    }

    #[test]
    fn basic_credentials_read_only_basic() {
        use base64::Engine as _;
        let b = base64::engine::general_purpose::STANDARD.encode("u.1:p:2");
        assert_eq!(
            basic_credentials(format!("Basic {b}").as_bytes()),
            Some(("u.1".to_owned(), "p:2".to_owned()))
        );
        assert_eq!(basic_credentials(format!("Bearer {b}").as_bytes()), None);
        assert_eq!(basic_credentials(b"Basic !!!"), None);
        assert_eq!(basic_credentials(&[b'a'; 600]), None);
    }
}
