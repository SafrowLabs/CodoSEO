//! Web Bot Auth: HTTP Message Signatures (RFC 9421) on the requests CodoSEObot sends, so a site
//! or its CDN can check that a request claiming to be CodoSEObot really comes from us, without
//! relying on an IP address.
//!
//! What is sent, per request and per redirect hop, when a signing key is configured:
//!
//! ```text
//! Signature-Agent: "https://codoseo.example/.well-known/http-message-signatures-directory"
//! Signature-Input: sig1=("@authority" "signature-agent");created=…;keyid="…";alg="ed25519";
//!                  expires=…;nonce="…";tag="web-bot-auth"
//! Signature: sig1=:…:
//! ```
//!
//! - `@authority` is the host (and port, when it is not the default) of the URL being
//!   requested, so each redirect hop is signed for the host it actually goes to.
//! - `keyid` is the key's JWK SHA-256 thumbprint (RFC 7638, RFC 8037 appendix A.3).
//! - `Signature-Agent` is the legacy single-string form. The newer dictionary form
//!   (`sig1="https://…"`) is what the working group draft asks signers to send, but the largest
//!   verifier rejects it today, and the draft lets verifiers accept the string form. Switching
//!   later is a change to [`signature_agent_field`] and [`REQUEST_COMPONENTS`] only.
//! - Signatures expire [`SIGNATURE_LIFETIME`] after they are made.
//!
//! The public keys are published at [`DIRECTORY_PATH`] on the app's own address as a JSON Web
//! Key Set, with one signature per key over the response ([`BotAuth::directory`]), so nobody
//! can re-serve the key set under another name.
//!
//! The private keys come from [`ENV_VAR`] only. [`BotAuth`]'s `Debug` shows key ids, never key
//! material, and no error here repeats what was in the variable.

use std::fmt;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use codoseo_core::access::UserAgentChoice;
use reqwest::header::HeaderValue;
use ring::rand::{SecureRandom, SystemRandom};
use ring::signature::{Ed25519KeyPair, KeyPair};
use url::Url;

/// The variable holding the private key(s).
pub const ENV_VAR: &str = "CODOSEO_BOT_SIGNING_KEY";
/// Where the key directory is served, on the app's own address.
pub const DIRECTORY_PATH: &str = "/.well-known/http-message-signatures-directory";
/// The directory's media type.
pub const DIRECTORY_MEDIA_TYPE: &str = "application/http-message-signatures-directory+json";
/// The `tag` on request signatures.
pub const REQUEST_TAG: &str = "web-bot-auth";
/// The `tag` on the directory's own signatures.
pub const DIRECTORY_TAG: &str = "http-message-signatures-directory";
/// How long a request signature stays valid. Verifiers recommend about a minute: long enough
/// for a slow connection, short enough that a captured signature is soon useless.
pub const SIGNATURE_LIFETIME: Duration = Duration::from_secs(60);
/// How long the directory's own signatures stay valid. Longer than [`DIRECTORY_MAX_AGE`], so a
/// cached copy never carries an expired proof.
pub const DIRECTORY_SIGNATURE_LIFETIME: Duration = Duration::from_secs(7 * 24 * 60 * 60);
/// How long verifiers and caches may keep the directory, in seconds. It also bounds how long a
/// key removed from the directory keeps verifying.
pub const DIRECTORY_MAX_AGE: u64 = 24 * 60 * 60;
/// The most keys the variable may hold: the current one and a next (or previous) one, with room
/// for an overlap.
pub const MAX_KEYS: usize = 4;
/// The label of the request signature.
pub const REQUEST_LABEL: &str = "sig1";
/// The components every request signature covers.
pub const REQUEST_COMPONENTS: &str = r#"("@authority" "signature-agent")"#;
/// The components every directory signature covers.
pub const DIRECTORY_COMPONENTS: &str = r#"("@authority";req "content-digest")"#;
/// Random bytes in each request's nonce.
const NONCE_BYTES: usize = 64;

/// Why [`ENV_VAR`] could not be used. The messages never contain any of the variable's value.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum KeyError {
    #[error("{ENV_VAR} holds no key")]
    Empty,
    #[error(
        "{ENV_VAR} holds {0} keys; at most {MAX_KEYS} are allowed (the current key first, then \
         the next or previous one)"
    )]
    TooMany(usize),
    #[error(
        "key {0} in {ENV_VAR} is a public key; the variable needs the private key (openssl \
         genpkey -algorithm ed25519 -outform DER | base64 -w0)"
    )]
    PublicKey(usize),
    #[error("key {0} in {ENV_VAR} is not valid base64 or PEM")]
    NotBase64(usize),
    #[error(
        "key {0} in {ENV_VAR} is not an Ed25519 private key in PKCS#8 form (openssl genpkey \
         -algorithm ed25519 -outform DER | base64 -w0)"
    )]
    NotEd25519(usize),
    #[error("key {0} in {ENV_VAR} is listed twice")]
    Duplicate(usize),
    #[error("{ENV_VAR} is set, so BASE_URL must be an https address (it names the key directory)")]
    NotHttps,
    #[error(
        "{ENV_VAR} is set, so BASE_URL must be the public address: a localhost or loopback \
         address is only accepted outside the cloud mode, for a local trial"
    )]
    LocalInCloud,
    #[error(
        "{ENV_VAR} is set, but BASE_URL holds a username or password, which would be sent in \
         every request's Signature-Agent; remove it"
    )]
    Credentials,
    #[error("{ENV_VAR} is set, but BASE_URL has no host to publish the key directory on")]
    NoHost,
}

/// One Ed25519 key: signs, and is published in the directory.
pub struct SigningKey {
    pair: Ed25519KeyPair,
    /// The public key, base64url without padding (the JWK `x`).
    x: String,
    /// The JWK SHA-256 thumbprint, base64url without padding: the `keyid` and the JWK `kid`.
    keyid: String,
}

impl SigningKey {
    /// A key from its PKCS#8 DER encoding (v1, as `openssl genpkey` writes it, or v2).
    pub fn from_pkcs8(der: &[u8]) -> Option<SigningKey> {
        let pair = Ed25519KeyPair::from_pkcs8_maybe_unchecked(der).ok()?;
        let x = URL_SAFE_NO_PAD.encode(pair.public_key().as_ref());
        let keyid = thumbprint(&x);
        Some(SigningKey { pair, x, keyid })
    }

    /// The key id: its JWK thumbprint.
    pub fn keyid(&self) -> &str {
        &self.keyid
    }

    /// The public key as the JWK `x` value.
    pub fn public_x(&self) -> &str {
        &self.x
    }

    fn sign(&self, base: &str) -> String {
        STANDARD.encode(self.pair.sign(base.as_bytes()).as_ref())
    }
}

impl fmt::Debug for SigningKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SigningKey")
            .field("keyid", &self.keyid)
            .finish_non_exhaustive()
    }
}

/// The JWK SHA-256 thumbprint of an Ed25519 public key (`x` in base64url): RFC 7638 over the
/// required members `crv`, `kty` and `x`, in that order, with no whitespace.
pub fn thumbprint(x: &str) -> String {
    let canonical = format!(r#"{{"crv":"Ed25519","kty":"OKP","x":"{x}"}}"#);
    let digest = ring::digest::digest(&ring::digest::SHA256, canonical.as_bytes());
    URL_SAFE_NO_PAD.encode(digest.as_ref())
}

/// The signing keys and where they are published.
pub struct BotAuth {
    /// The first signs requests; all are published and sign the directory.
    keys: Vec<SigningKey>,
    /// The key directory's URL: the `Signature-Agent`.
    directory_url: String,
    /// `@authority` of the directory's own signatures: the public address's, never the
    /// request's `Host`, so nobody can get our keys signed for another name.
    directory_authority: String,
    /// Sign plain `http` requests too. Off: a signature sent in the clear could be read on the
    /// way and replayed for a minute. Only tests against local http servers turn it on.
    sign_plain_http: bool,
}

impl fmt::Debug for BotAuth {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BotAuth")
            .field("keyids", &self.keyids())
            .field("directory_url", &self.directory_url)
            .finish()
    }
}

/// The three headers of one signed request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignedHeaders {
    pub signature_agent: HeaderValue,
    pub signature_input: HeaderValue,
    pub signature: HeaderValue,
}

/// The directory response: its body and the headers that prove it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Directory {
    /// The JSON Web Key Set, exactly the bytes [`Directory::content_digest`] covers.
    pub body: String,
    pub content_digest: String,
    /// One member per key, joined.
    pub signature_input: String,
    pub signature: String,
}

impl BotAuth {
    /// The keys in `value` (what [`ENV_VAR`] holds), published under `base_url`. `Ok(None)` when
    /// `value` is unset or blank: signing is off.
    pub fn from_env_value(
        value: Option<&str>,
        base_url: &Url,
        allow_local: bool,
    ) -> Result<Option<BotAuth>, KeyError> {
        let Some(value) = value.filter(|v| !v.trim().is_empty()) else {
            return Ok(None);
        };
        let keys = parse_keys(value)?;
        BotAuth::new(keys, base_url, allow_local).map(Some)
    }

    /// `keys` (the first signs requests) published under `base_url`. `base_url` must be a public
    /// https address without a username or password; with `allow_local` (outside the cloud
    /// mode), a localhost or loopback address is accepted too, http included, for a local trial.
    pub fn new(
        keys: Vec<SigningKey>,
        base_url: &Url,
        allow_local: bool,
    ) -> Result<BotAuth, KeyError> {
        if keys.is_empty() {
            return Err(KeyError::Empty);
        }
        if !base_url.username().is_empty() || base_url.password().is_some() {
            return Err(KeyError::Credentials);
        }
        let authority = authority(base_url).ok_or(KeyError::NoHost)?;
        let local = match base_url.host() {
            Some(url::Host::Domain(d)) => {
                let d = d.trim_end_matches('.');
                d == "localhost" || d.ends_with(".localhost")
            }
            Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
            Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
            None => false,
        };
        if local && !allow_local {
            return Err(KeyError::LocalInCloud);
        }
        if base_url.scheme() != "https" && !local {
            return Err(KeyError::NotHttps);
        }
        let mut directory = base_url.clone();
        directory.set_path(DIRECTORY_PATH);
        directory.set_query(None);
        directory.set_fragment(None);
        Ok(BotAuth {
            keys,
            directory_url: directory.to_string(),
            directory_authority: authority,
            sign_plain_http: false,
        })
    }

    /// This signer, also signing plain `http` requests: for tests against local http servers
    /// only. Real requests are signed over https alone. Compiled only into this crate's tests
    /// and builds with the `test-util` feature, which only the crate's own dev-dependency turns
    /// on, so no production build can call it.
    #[cfg(any(test, feature = "test-util"))]
    pub fn signing_plain_http_for_tests(mut self) -> BotAuth {
        self.sign_plain_http = true;
        self
    }

    /// The key that signs requests.
    pub fn signing_key(&self) -> &SigningKey {
        &self.keys[0]
    }

    /// Every published key id, the signing key's first.
    pub fn keyids(&self) -> Vec<&str> {
        self.keys.iter().map(SigningKey::keyid).collect()
    }

    /// The key directory's URL, sent as `Signature-Agent`.
    pub fn directory_url(&self) -> &str {
        &self.directory_url
    }

    /// The headers that sign a request to `url` at `now`, with a fresh random nonce. `None` for a
    /// URL without a host (nothing to sign for) and for a plain `http` URL: a signature sent in
    /// the clear could be copied on the way and replayed until it expires.
    pub fn sign_request(&self, url: &Url, now: SystemTime) -> Option<SignedHeaders> {
        let mut nonce = [0u8; NONCE_BYTES];
        SystemRandom::new().fill(&mut nonce).ok()?;
        self.sign_request_with(url, unix(now), &STANDARD.encode(nonce))
    }

    /// [`BotAuth::sign_request`] with the time and nonce given, for tests and test vectors.
    pub fn sign_request_with(&self, url: &Url, created: u64, nonce: &str) -> Option<SignedHeaders> {
        if url.scheme() != "https" && !self.sign_plain_http {
            return None;
        }
        let authority = authority(url)?;
        let key = self.signing_key();
        let agent = signature_agent_field(&self.directory_url);
        let params = request_params(
            created,
            key.keyid(),
            created + SIGNATURE_LIFETIME.as_secs(),
            nonce,
        );
        let base = request_base(&authority, &agent, &params);
        let signature = key.sign(&base);
        Some(SignedHeaders {
            signature_agent: HeaderValue::from_str(&agent).ok()?,
            signature_input: HeaderValue::from_str(&format!("{REQUEST_LABEL}={params}")).ok()?,
            signature: HeaderValue::from_str(&format!("{REQUEST_LABEL}=:{signature}:")).ok()?,
        })
    }

    /// The key directory as of `now`: every key, each with its own signature over the response.
    pub fn directory(&self, now: SystemTime) -> Directory {
        let created = unix(now);
        let expires = created + DIRECTORY_SIGNATURE_LIFETIME.as_secs();
        let body = directory_body(&self.keys);
        let content_digest = content_digest(body.as_bytes());
        let mut inputs = Vec::with_capacity(self.keys.len());
        let mut signatures = Vec::with_capacity(self.keys.len());
        for (i, key) in self.keys.iter().enumerate() {
            let label = format!("binding{}", i + 1);
            let params = directory_params(created, expires, key.keyid());
            let base = directory_base(&self.directory_authority, &content_digest, &params);
            inputs.push(format!("{label}={params}"));
            signatures.push(format!("{label}=:{}:", key.sign(&base)));
        }
        Directory {
            body,
            content_digest,
            signature_input: inputs.join(", "),
            signature: signatures.join(", "),
        }
    }
}

/// Reads the keys in `value`: PEM `PRIVATE KEY` blocks, or base64 PKCS#8 DER strings separated
/// by commas or whitespace. A literal `\n` (as some secret stores write newlines) counts as
/// whitespace.
pub fn parse_keys(value: &str) -> Result<Vec<SigningKey>, KeyError> {
    let value = value.replace("\\n", "\n");
    let encoded: Vec<String> = if value.contains("-----BEGIN") {
        pem_blocks(&value)?
    } else {
        value
            .split(|c: char| c == ',' || c.is_whitespace())
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect()
    };
    if encoded.is_empty() {
        return Err(KeyError::Empty);
    }
    if encoded.len() > MAX_KEYS {
        return Err(KeyError::TooMany(encoded.len()));
    }
    let mut keys: Vec<SigningKey> = Vec::with_capacity(encoded.len());
    for (i, text) in encoded.iter().enumerate() {
        let n = i + 1;
        let der = STANDARD
            .decode(text)
            .or_else(|_| base64::engine::general_purpose::STANDARD_NO_PAD.decode(text))
            .map_err(|_| KeyError::NotBase64(n))?;
        let key = match SigningKey::from_pkcs8(&der) {
            Some(k) => k,
            // An Ed25519 SubjectPublicKeyInfo is 44 bytes and starts like this.
            None if der.len() == 44 && der.starts_with(&[0x30, 0x2a, 0x30, 0x05]) => {
                return Err(KeyError::PublicKey(n));
            }
            None => return Err(KeyError::NotEd25519(n)),
        };
        if keys.iter().any(|k| k.keyid == key.keyid) {
            return Err(KeyError::Duplicate(n));
        }
        keys.push(key);
    }
    Ok(keys)
}

/// The base64 bodies of the PEM blocks in `value`, in order. A public key block is refused by
/// name so the message can say what is wrong.
fn pem_blocks(value: &str) -> Result<Vec<String>, KeyError> {
    let mut out = Vec::new();
    let mut current: Option<String> = None;
    for line in value.lines().map(str::trim).filter(|l| !l.is_empty()) {
        if line.starts_with("-----BEGIN") {
            if line.contains("PUBLIC KEY") {
                return Err(KeyError::PublicKey(out.len() + 1));
            }
            if !line.contains("PRIVATE KEY") || current.is_some() {
                return Err(KeyError::NotEd25519(out.len() + 1));
            }
            current = Some(String::new());
        } else if line.starts_with("-----END") {
            match current.take() {
                Some(body) => out.push(body),
                None => return Err(KeyError::NotBase64(out.len() + 1)),
            }
        } else {
            match current.as_mut() {
                // Several base64 lines inside a block.
                Some(body) => body.push_str(line),
                // Text outside a block: commas between blocks are fine, anything else is not.
                None if line.chars().all(|c| c == ',') => {}
                None => return Err(KeyError::NotBase64(out.len() + 1)),
            }
        }
    }
    if current.is_some() {
        return Err(KeyError::NotBase64(out.len() + 1));
    }
    Ok(out)
}

/// `@authority` of `url` (RFC 9421 section 2.2.3): the host in lowercase, with the port only when
/// it is not the scheme's default. The `url` crate already lowercases, punycodes and drops
/// default ports.
pub fn authority(url: &Url) -> Option<String> {
    let host = url.host_str().filter(|h| !h.is_empty())?;
    Some(match url.port() {
        Some(port) => format!("{host}:{port}"),
        None => host.to_owned(),
    })
}

/// The `Signature-Agent` field value: the directory URL as a structured-field string.
pub fn signature_agent_field(directory_url: &str) -> String {
    format!("\"{directory_url}\"")
}

/// The request signature's parameters, as the RFC 9421 serialization of the inner list.
fn request_params(created: u64, keyid: &str, expires: u64, nonce: &str) -> String {
    format!(
        "{REQUEST_COMPONENTS};created={created};keyid=\"{keyid}\";alg=\"ed25519\";\
         expires={expires};nonce=\"{nonce}\";tag=\"{REQUEST_TAG}\""
    )
}

/// The request signature base (RFC 9421 section 2.5).
fn request_base(authority: &str, agent_field: &str, params: &str) -> String {
    format!(
        "\"@authority\": {authority}\n\"signature-agent\": {agent_field}\n\
         \"@signature-params\": {params}"
    )
}

fn directory_params(created: u64, expires: u64, keyid: &str) -> String {
    format!(
        "{DIRECTORY_COMPONENTS};created={created};expires={expires};keyid=\"{keyid}\";\
         tag=\"{DIRECTORY_TAG}\""
    )
}

fn directory_base(authority: &str, content_digest: &str, params: &str) -> String {
    format!(
        "\"@authority\";req: {authority}\n\"content-digest\": {content_digest}\n\
         \"@signature-params\": {params}"
    )
}

/// The JSON Web Key Set, compact, members in a fixed order. Nothing private is in it: only
/// `kty`, `crv`, `kid`, `x` and `use`.
fn directory_body(keys: &[SigningKey]) -> String {
    let members: Vec<String> = keys
        .iter()
        .map(|k| {
            format!(
                r#"{{"kty":"OKP","crv":"Ed25519","kid":"{}","x":"{}","use":"sig"}}"#,
                k.keyid, k.x
            )
        })
        .collect();
    format!(r#"{{"keys":[{}]}}"#, members.join(","))
}

/// The `Content-Digest` field value of `body` (RFC 9530), SHA-256.
pub fn content_digest(body: &[u8]) -> String {
    let digest = ring::digest::digest(&ring::digest::SHA256, body);
    format!("sha-256=:{}:", STANDARD.encode(digest.as_ref()))
}

fn unix(t: SystemTime) -> u64 {
    t.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// Whether a request sent with this `User-Agent` goes out as CodoSEObot, and so is signed:
/// CodoSEObot's own, and the browser-like presets that carry the CodoSEObot token (the rendered
/// sample's raw fetch uses one). Not the presets that borrow a search engine's bot name, not
/// another bot's user agent (the AI access probes), and not a user agent typed into the CLI.
pub fn signs_user_agent(ua: &[u8]) -> bool {
    static SIGNED: OnceLock<Vec<String>> = OnceLock::new();
    SIGNED
        .get_or_init(|| {
            UserAgentChoice::ALL
                .into_iter()
                .filter(|c| c.goes_out_as_codoseobot())
                .map(UserAgentChoice::user_agent)
                .collect()
        })
        .iter()
        .any(|signed| signed.as_bytes() == ua)
}

static INSTALLED: OnceLock<Option<Arc<BotAuth>>> = OnceLock::new();

/// Makes `auth` the signer every [`crate::fetch::FetcherConfig::new`] picks up. The server roles
/// call it once at startup, after reading [`ENV_VAR`]; the first call wins. Returns whether this
/// call set it.
pub fn install(auth: Option<Arc<BotAuth>>) -> bool {
    INSTALLED.set(auth).is_ok()
}

/// The signer [`install`] set, if any.
pub fn installed() -> Option<Arc<BotAuth>> {
    INSTALLED.get().cloned().flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// test-key-ed25519 from RFC 9421 appendix B.1.4 (a published test key, never for use).
    const RFC_KEY: &str = "MC4CAQAwBQYDK2VwBCIEIJ+DYvh6SEqVTm50DFtMDoQikTmiCqirVv9mWG9qfSnF";
    const RFC_PUBLIC: &str = "MCowBQYDK2VwAyEAJrQLj5P/89iXES9+vFgrIy29clF9CC/oPPsw3c5D0bs=";
    const RFC_KEYID: &str = "poqkLGiymh_W0uP6PZFw-dvez3QJT5SolqXBCW38r0U";

    fn rfc_key() -> SigningKey {
        parse_keys(RFC_KEY).unwrap().remove(0)
    }

    #[test]
    fn the_rfc_test_key_has_the_published_thumbprint_and_x() {
        let k = rfc_key();
        assert_eq!(k.keyid(), RFC_KEYID);
        assert_eq!(k.public_x(), "JrQLj5P_89iXES9-vFgrIy29clF9CC_oPPsw3c5D0bs");
    }

    #[test]
    fn rfc_8037_thumbprint_example() {
        // RFC 8037 appendix A.3.
        assert_eq!(
            thumbprint("11qYAYKxCrfVS_7TyWQHOg7hcvPapiMlrwIaaPcHURo"),
            "kPrK_qmxVWaYVA9wwBF6Iuo3vVzz7TxHCTwXBygrS4k"
        );
    }

    /// draft-meunier-web-bot-auth-architecture-05 appendix A.2.3 and
    /// draft-ietf-webbotauth-httpsig-protocol-01 appendix E.2.2: the legacy (string)
    /// `Signature-Agent` sent as a single quoted string rather than a dictionary. Ed25519 is deterministic, so the
    /// signature must match byte for byte.
    #[test]
    fn request_signature_matches_the_draft_test_vector() {
        let created = 1735689600;
        let params = format!(
            "{REQUEST_COMPONENTS};created={created};keyid=\"{RFC_KEYID}\";alg=\"ed25519\";\
             expires=1735693200;nonce=\"e8N7S2MFd/qrd6T2R3tdfAuuANngKI7LFtKYI/vowzk4lAZYadIX6wW25MwG7DCT9RUKAJ0qVkU0mEeLElW1qg==\";tag=\"web-bot-auth\""
        );
        let base = request_base(
            "example.com",
            &signature_agent_field("https://signature-agent.test"),
            &params,
        );
        assert_eq!(
            base,
            "\"@authority\": example.com\n\
             \"signature-agent\": \"https://signature-agent.test\"\n\
             \"@signature-params\": (\"@authority\" \"signature-agent\");created=1735689600;\
             keyid=\"poqkLGiymh_W0uP6PZFw-dvez3QJT5SolqXBCW38r0U\";alg=\"ed25519\";\
             expires=1735693200;nonce=\"e8N7S2MFd/qrd6T2R3tdfAuuANngKI7LFtKYI/vowzk4lAZYadIX6wW25MwG7DCT9RUKAJ0qVkU0mEeLElW1qg==\";\
             tag=\"web-bot-auth\""
        );
        assert_eq!(
            rfc_key().sign(&base),
            "jdq0SqOwHdyHr9+r5jw3iYZH6aNGKijYp/EstF4RQTQdi5N5YYKrD+mCT1HA1nZDsi6nJKuHxUi/5Syp3rLWBA=="
        );
    }

    /// draft-ietf-webbotauth-httpsig-protocol-01 appendix E.2.3: the signed directory response.
    #[test]
    fn directory_signature_matches_the_draft_test_vector() {
        let body = directory_body(&[rfc_key()]);
        assert_eq!(
            body,
            r#"{"keys":[{"kty":"OKP","crv":"Ed25519","kid":"poqkLGiymh_W0uP6PZFw-dvez3QJT5SolqXBCW38r0U","x":"JrQLj5P_89iXES9-vFgrIy29clF9CC_oPPsw3c5D0bs","use":"sig"}]}"#
        );
        let digest = content_digest(body.as_bytes());
        assert_eq!(
            digest,
            "sha-256=:CADMT2aBdV/rqQr/NIru64ERQkCobVvllA4V0fLFDu0=:"
        );
        let params = directory_params(1735689600, 4889289600, RFC_KEYID);
        assert_eq!(
            params,
            "(\"@authority\";req \"content-digest\");created=1735689600;expires=4889289600;\
             keyid=\"poqkLGiymh_W0uP6PZFw-dvez3QJT5SolqXBCW38r0U\";\
             tag=\"http-message-signatures-directory\""
        );
        let base = directory_base("signature-agent.test", &digest, &params);
        assert_eq!(
            rfc_key().sign(&base),
            "l6P8R67tm3kujAxbHWio7ll01qrEZ0dKD/WWlGhNYEmTnFZM8Wt0VQ9zqGfvo7T/UMkBxsigzChM1Gpz7gOVBg=="
        );
    }

    #[test]
    fn authority_keeps_only_a_non_default_port() {
        let a = |u: &str| authority(&Url::parse(u).unwrap()).unwrap();
        assert_eq!(a("https://Example.COM/x?y"), "example.com");
        assert_eq!(a("https://example.com:443/"), "example.com");
        assert_eq!(a("http://example.com:80/"), "example.com");
        assert_eq!(a("https://example.com:8443/"), "example.com:8443");
        assert_eq!(a("http://127.0.0.1:3000/"), "127.0.0.1:3000");
        assert_eq!(a("http://[2001:db8::1]:8080/"), "[2001:db8::1]:8080");
        assert_eq!(a("https://bücher.example/"), "xn--bcher-kva.example");
    }

    #[test]
    fn keys_parse_from_base64_pem_and_lists() {
        assert_eq!(parse_keys(RFC_KEY).unwrap().len(), 1);
        let pem = format!("-----BEGIN PRIVATE KEY-----\n{RFC_KEY}\n-----END PRIVATE KEY-----\n");
        assert_eq!(parse_keys(&pem).unwrap()[0].keyid(), RFC_KEYID);
        // As a secret store may keep it: escaped newlines on one line.
        let escaped = pem.replace('\n', "\\n");
        assert_eq!(parse_keys(&escaped).unwrap()[0].keyid(), RFC_KEYID);
        let other = generated_key();
        let both = parse_keys(&format!("{RFC_KEY}, {other}")).unwrap();
        assert_eq!(both.len(), 2);
        assert_eq!(both[0].keyid(), RFC_KEYID);
        let two_pems =
            format!("{pem}-----BEGIN PRIVATE KEY-----\n{other}\n-----END PRIVATE KEY-----\n");
        assert_eq!(parse_keys(&two_pems).unwrap().len(), 2);
    }

    #[test]
    fn bad_keys_fail_without_repeating_the_value() {
        let secretish = "c2VjcmV0LXZhbHVlLXRoYXQtaXMtbm90LWEta2V5";
        let cases = [
            ("", KeyError::Empty),
            (" , ", KeyError::Empty),
            ("not base64 at all!", KeyError::NotBase64(1)),
            (secretish, KeyError::NotEd25519(1)),
            (RFC_PUBLIC, KeyError::PublicKey(1)),
            (
                "-----BEGIN PUBLIC KEY-----\nMCowBQYDK2VwAyEAJrQLj5P/89iXES9+vFgrIy29clF9CC/oPPsw3c5D0bs=\n-----END PUBLIC KEY-----",
                KeyError::PublicKey(1),
            ),
            (
                "-----BEGIN PRIVATE KEY-----\nMC4CAQAw",
                KeyError::NotBase64(1),
            ),
            (&format!("{RFC_KEY},{RFC_KEY}"), KeyError::Duplicate(2)),
        ];
        for (value, want) in cases {
            let got = parse_keys(value)
                .err()
                .unwrap_or_else(|| panic!("{value:?} parsed"));
            assert_eq!(got, want, "{value:?}");
            let msg = got.to_string();
            assert!(!msg.contains(secretish) && !msg.contains("MC4C"), "{msg}");
        }
        let five = [RFC_KEY; 5].join(",");
        assert_eq!(parse_keys(&five).err(), Some(KeyError::TooMany(5)));
    }

    #[test]
    fn base_url_must_be_public_https_without_credentials() {
        let keys = || parse_keys(RFC_KEY).unwrap();
        let url = |u: &str| Url::parse(u).unwrap();
        let err = |u: &str, local: bool| BotAuth::new(keys(), &url(u), local).err();
        assert_eq!(
            err("http://codoseo.example/", true),
            Some(KeyError::NotHttps)
        );
        assert_eq!(
            err("http://codoseo.example/", false),
            Some(KeyError::NotHttps)
        );
        for local in [
            "http://localhost:8080/",
            "https://localhost/",
            "http://127.0.0.1:8080/",
            "http://127.1.2.3/",
            "http://[::1]:8080/",
            "http://app.localhost/",
        ] {
            assert_eq!(err(local, false), Some(KeyError::LocalInCloud), "{local}");
            assert!(err(local, true).is_none(), "{local}");
        }
        for creds in [
            "https://user@codoseo.example/",
            "https://user:pw@codoseo.example/",
        ] {
            assert_eq!(err(creds, true), Some(KeyError::Credentials), "{creds}");
        }
        let msg = KeyError::Credentials.to_string();
        assert!(!msg.contains("pw"), "{msg}");
        let local = BotAuth::new(keys(), &url("http://localhost:8080/"), true).unwrap();
        assert_eq!(
            local.directory_url(),
            "http://localhost:8080/.well-known/http-message-signatures-directory"
        );
        let cloud = BotAuth::new(keys(), &url("https://codoseo.example/app?x#y"), false).unwrap();
        assert_eq!(
            cloud.directory_url(),
            "https://codoseo.example/.well-known/http-message-signatures-directory"
        );
        let base = url("https://codoseo.example/");
        assert!(
            BotAuth::from_env_value(Some("  "), &base, false)
                .unwrap()
                .is_none()
        );
        assert!(
            BotAuth::from_env_value(None, &base, false)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn only_https_requests_are_signed() {
        let auth = BotAuth::new(
            parse_keys(RFC_KEY).unwrap(),
            &Url::parse("https://codoseo.example/").unwrap(),
            false,
        )
        .unwrap();
        let at = |u: &str| auth.sign_request(&Url::parse(u).unwrap(), SystemTime::now());
        assert!(at("https://example.com/").is_some());
        assert!(at("https://example.com:8443/a?b").is_some());
        assert!(at("http://example.com/").is_none());
        assert!(at("http://example.com:443/").is_none());
        let tests = auth.signing_plain_http_for_tests();
        assert!(
            tests
                .sign_request(
                    &Url::parse("http://127.0.0.1:3000/").unwrap(),
                    SystemTime::now()
                )
                .is_some()
        );
    }

    #[test]
    fn debug_shows_key_ids_only() {
        let auth = BotAuth::new(
            parse_keys(RFC_KEY).unwrap(),
            &Url::parse("https://codoseo.example/").unwrap(),
            false,
        )
        .unwrap();
        let shown = format!("{auth:?} {:?}", auth.signing_key());
        assert!(shown.contains(RFC_KEYID), "{shown}");
        assert!(!shown.contains("MC4C"), "{shown}");
        // The private seed, in any common encoding, is nowhere in it.
        let der = STANDARD.decode(RFC_KEY).unwrap();
        let seed = &der[der.len() - 32..];
        for enc in [
            STANDARD.encode(seed),
            URL_SAFE_NO_PAD.encode(seed),
            seed.iter().map(|b| format!("{b:02x}")).collect::<String>(),
        ] {
            assert!(!shown.contains(&enc), "{shown}");
        }
        assert!(!shown.contains(&format!("{seed:?}")));
    }

    #[test]
    fn the_user_agents_that_sign() {
        let ua = |c: UserAgentChoice| c.user_agent();
        assert!(signs_user_agent(codoseo_core::crawl::USER_AGENT.as_bytes()));
        assert!(signs_user_agent(
            ua(UserAgentChoice::ChromeDesktop).as_bytes()
        ));
        assert!(signs_user_agent(
            ua(UserAgentChoice::ChromeMobile).as_bytes()
        ));
        assert!(!signs_user_agent(ua(UserAgentChoice::Googlebot).as_bytes()));
        assert!(!signs_user_agent(
            ua(UserAgentChoice::GooglebotSmartphone).as_bytes()
        ));
        assert!(!signs_user_agent(ua(UserAgentChoice::Bingbot).as_bytes()));
        assert!(!signs_user_agent(b"Mozilla/5.0 (compatible; GPTBot/1.2)"));
        assert!(!signs_user_agent(b"my own crawler"));
    }

    /// A fresh Ed25519 key in PKCS#8, base64.
    pub(crate) fn generated_key() -> String {
        let doc = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new()).unwrap();
        STANDARD.encode(doc.as_ref())
    }
}
