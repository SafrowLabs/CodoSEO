//! The Web Bot Auth key directory at `/.well-known/http-message-signatures-directory`, the key
//! variable at startup, and what the bot page says. The directory's signatures are checked here
//! from the response alone, with ring's verifier, as a verifier fetching it would.

mod support;

use axum::http::StatusCode;
use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use codoseo_web::Config;
use ring::rand::SystemRandom;
use ring::signature::{ED25519, Ed25519KeyPair, UnparsedPublicKey};
use support::{TestApp, cloud_config, cloud_config_with};

const PATH: &str = "/.well-known/http-message-signatures-directory";

fn new_key() -> String {
    STANDARD.encode(
        Ed25519KeyPair::generate_pkcs8(&SystemRandom::new())
            .unwrap()
            .as_ref(),
    )
}

fn thumbprint(x: &str) -> String {
    let json = format!(r#"{{"crv":"Ed25519","kty":"OKP","x":"{x}"}}"#);
    URL_SAFE_NO_PAD.encode(ring::digest::digest(&ring::digest::SHA256, json.as_bytes()))
}

/// Checks every signature on a directory response for `authority`; returns the key ids it
/// verified, in order.
fn verify_directory(headers: &axum::http::HeaderMap, body: &str, authority: &str) -> Vec<String> {
    let header = |n: &str| headers.get(n).unwrap().to_str().unwrap().to_owned();
    assert_eq!(
        header("content-type"),
        "application/http-message-signatures-directory+json"
    );
    assert_eq!(header("cache-control"), "no-store, no-transform");
    assert_eq!(header("access-control-allow-origin"), "*");
    assert!(headers.get("set-cookie").is_none());
    let digest = header("content-digest");
    let want = format!(
        "sha-256=:{}:",
        STANDARD.encode(ring::digest::digest(&ring::digest::SHA256, body.as_bytes()))
    );
    assert_eq!(digest, want);

    let jwks: serde_json::Value = serde_json::from_str(body).unwrap();
    let keys = jwks["keys"].as_array().unwrap();
    for k in keys {
        let mut names: Vec<&str> = k.as_object().unwrap().keys().map(String::as_str).collect();
        names.sort_unstable();
        assert_eq!(
            names,
            ["crv", "kid", "kty", "use", "x"],
            "nothing private: {k}"
        );
        assert_eq!(k["kty"], "OKP");
        assert_eq!(k["crv"], "Ed25519");
        assert_eq!(k["kid"], thumbprint(k["x"].as_str().unwrap()));
    }

    let inputs = header("signature-input");
    let sigs = header("signature");
    let inputs: Vec<&str> = inputs.split(", ").collect();
    let sigs: Vec<&str> = sigs.split(", ").collect();
    assert_eq!(inputs.len(), keys.len(), "one signature per key");
    assert_eq!(sigs.len(), keys.len());
    let mut verified = Vec::new();
    for (input, sig) in inputs.iter().zip(&sigs) {
        let (label, params) = input.split_once('=').unwrap();
        assert!(
            params.starts_with(r#"("@authority";req "content-digest");"#),
            "{params}"
        );
        assert!(params.contains(r#";tag="http-message-signatures-directory""#));
        let keyid = params
            .split(';')
            .find_map(|p| p.strip_prefix("keyid="))
            .unwrap()
            .trim_matches('"');
        let created: u64 = params
            .split(';')
            .find_map(|p| p.strip_prefix("created="))
            .unwrap()
            .parse()
            .unwrap();
        let expires: u64 = params
            .split(';')
            .find_map(|p| p.strip_prefix("expires="))
            .unwrap()
            .parse()
            .unwrap();
        assert!(expires > created + 86400, "outlives the cache");
        let key = keys.iter().find(|k| k["kid"] == keyid).unwrap();
        let public = URL_SAFE_NO_PAD.decode(key["x"].as_str().unwrap()).unwrap();
        let value = sig
            .strip_prefix(&format!("{label}=:"))
            .and_then(|s| s.strip_suffix(':'))
            .unwrap();
        let base = format!(
            "\"@authority\";req: {authority}\n\"content-digest\": {digest}\n\"@signature-params\": {params}"
        );
        UnparsedPublicKey::new(&ED25519, &public)
            .verify(base.as_bytes(), &STANDARD.decode(value).unwrap())
            .unwrap_or_else(|_| panic!("{label} does not verify"));
        verified.push(keyid.to_owned());
    }
    verified
}

#[tokio::test]
async fn without_a_key_the_directory_is_404_and_the_bot_page_says_unsigned() {
    let app = TestApp::with_config(cloud_config()).await;
    let res = app.get(PATH, None).await;
    assert_eq!(res.status, StatusCode::NOT_FOUND);
    assert!(res.headers.get("signature").is_none());
    let page = app.get("/bot", None).await;
    assert_eq!(page.status, StatusCode::OK);
    assert!(page.body.contains("CodoSEObot's requests are not signed."));
    assert!(!page.body.contains("Signature-Agent"));
    assert!(!page.body.contains("did not come from the CodoSEO service"));
}

#[tokio::test]
async fn the_directory_publishes_the_key_with_its_own_signature() {
    let key = new_key();
    let app = TestApp::with_config(cloud_config_with(&[("CODOSEO_BOT_SIGNING_KEY", &key)])).await;
    // Whatever Host the request names, the proof is for the public address only.
    let res = app
        .get_with_headers(PATH, None, &[("host", "evil.example")])
        .await;
    assert_eq!(res.status, StatusCode::OK, "{}", res.body);
    let verified = verify_directory(&res.headers, &res.body, "codoseo.com");
    assert_eq!(verified.len(), 1);
    // The bot page names the directory and the key.
    let page = app.get("/bot", None).await;
    assert!(
        page.body
            .contains("https://codoseo.com/.well-known/http-message-signatures-directory")
    );
    assert!(page.body.contains(&verified[0]));
    assert!(!page.body.contains("CodoSEObot's requests are not signed."));
    // The list of signed requests is complete.
    assert!(page.body.contains("list checks, AI access rechecks"));
    // Every CodoSEObot request is signed, under the origin, against a never-cached key set.
    for needle in [
        "and signs every request with Web Bot Auth",
        "no one else can send a request signed as CodoSEObot",
        r#"Signature-Agent: "https://codoseo.com""#,
        "every request with a CodoSEObot user agent, whether over https or plain http",
        "<code>Cache-Control: no-store</code>",
        "carries no valid signature is not from CodoSEO",
    ] {
        assert!(page.body.contains(needle), "{needle}");
    }
    assert!(
        !page
            .body
            .contains("Don't treat every unsigned CodoSEObot request as fake")
    );
    // HEAD answers too, for verifiers that check before fetching.
    let head = app
        .send(
            axum::http::Request::head(PATH)
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(head.status, StatusCode::OK);
}

#[tokio::test]
async fn two_keys_are_both_published_and_both_sign_the_directory() {
    let (current, next) = (new_key(), new_key());
    let value = format!("{current},{next}");
    let config = cloud_config_with(&[("CODOSEO_BOT_SIGNING_KEY", &value)]);
    let signer = config.bot_auth.as_ref().unwrap().keyids()[0].to_owned();
    let app = TestApp::with_config(config).await;
    let res = app.get(PATH, None).await;
    let verified = verify_directory(&res.headers, &res.body, "codoseo.com");
    assert_eq!(verified.len(), 2);
    assert_eq!(verified[0], signer, "the signing key first");
    assert_ne!(verified[0], verified[1]);
    // Swapping the order (the rotation step) changes which key signs requests, not the set.
    let swapped = cloud_config_with(&[("CODOSEO_BOT_SIGNING_KEY", &format!("{next},{current}"))]);
    let auth = swapped.bot_auth.as_ref().unwrap();
    assert_eq!(
        auth.keyids(),
        vec![verified[1].as_str(), verified[0].as_str()]
    );
}

/// A config read the way the server roles read it, with `key` and `base`.
fn config_with(mode: &str, base: &str, key: &str) -> Config {
    Config::from_lookup(|k| match k {
        "CODOSEO_MODE" => Some(mode.into()),
        "BASE_URL" => Some(base.into()),
        "SECRET_KEY" => Some("test-secret".into()),
        "SMTP_URL" => Some("smtp://127.0.0.1:2525".into()),
        "CODOSEO_BOT_SIGNING_KEY" => Some(key.into()),
        _ => None,
    })
    .expect("a bad signing configuration never stops startup")
}

#[test]
fn a_malformed_key_turns_signing_off_with_a_reason_and_is_never_echoed() {
    let secret = "c2VjcmV0LXZhbHVlLXRoYXQtaXMtbm90LWEta2V5";
    for bad in [
        secret,
        "-----BEGIN PRIVATE KEY-----\nnope",
        "x,y,z,w,v",
        ",",
        " , ,",
    ] {
        let config = config_with("cloud", "https://codoseo.com", bad);
        assert!(config.bot_auth.is_none(), "{bad:?} was accepted");
        let why = config.bot_auth_error.clone().unwrap();
        assert!(!why.contains(secret) && !why.contains("nope"), "{why}");
        let shown = format!("{config:?}");
        assert!(
            !shown.contains(secret) && !shown.contains("nope"),
            "{shown}"
        );
    }
    // Blank is simply off, with no error.
    let blank = config_with("cloud", "https://codoseo.com", "  ");
    assert!(blank.bot_auth.is_none() && blank.bot_auth_error.is_none());
    // A key needs an https BASE_URL, since it names the key directory.
    let config = config_with("selfhost", "http://codoseo.example", &new_key());
    assert!(config.bot_auth.is_none());
    assert!(config.bot_auth_error.unwrap().contains("https"));
}

#[test]
fn the_cloud_needs_a_public_https_address_without_credentials() {
    let key = new_key();
    for (base, mode, signs) in [
        ("https://codoseo.com", "cloud", true),
        ("http://localhost:8080", "cloud", false),
        ("https://127.0.0.1", "cloud", false),
        ("https://user:pw@codoseo.com", "cloud", false),
        ("http://localhost:8080", "selfhost", true),
        ("https://user:pw@codoseo.example", "selfhost", false),
    ] {
        let config = config_with(mode, base, &key);
        assert_eq!(config.bot_auth.is_some(), signs, "{base} in {mode}");
        assert_eq!(config.bot_auth_error.is_some(), !signs, "{base} in {mode}");
        if let Some(e) = &config.bot_auth_error {
            assert!(!e.contains("pw"), "{e}");
        }
    }
}

#[tokio::test]
async fn with_a_malformed_key_the_app_serves_unsigned() {
    let app = TestApp::with_config(cloud_config_with(&[(
        "CODOSEO_BOT_SIGNING_KEY",
        "-----BEGIN PRIVATE KEY-----\ntruncated",
    )]))
    .await;
    // No signer, so the server role installs none and no request is signed.
    assert!(app.state.config.bot_auth.is_none());
    assert!(app.state.config.bot_auth_error.is_some());
    assert_eq!(app.get("/healthz", None).await.status, StatusCode::OK);
    let dir = app.get(PATH, None).await;
    assert_eq!(dir.status, StatusCode::NOT_FOUND);
    assert!(dir.headers.get("signature").is_none());
    let page = app.get("/bot", None).await;
    assert_eq!(page.status, StatusCode::OK);
    assert!(page.body.contains("CodoSEObot's requests are not signed."));
    assert!(!page.body.contains("Signature-Agent"));
}

#[test]
fn rebasing_moves_the_key_directory_with_the_address() {
    let key = new_key();
    let lookup = |k: &str| (k == "CODOSEO_BOT_SIGNING_KEY").then(|| key.clone());
    let mut config = Config::from_lookup(lookup).unwrap();
    assert_eq!(
        config.bot_auth.as_ref().unwrap().directory_url(),
        "http://localhost:8080/.well-known/http-message-signatures-directory"
    );
    config.rebase(url::Url::parse("http://localhost:9191").unwrap(), lookup);
    assert_eq!(config.base_url.as_str(), "http://localhost:9191/");
    assert_eq!(
        config.bot_auth.as_ref().unwrap().directory_url(),
        "http://localhost:9191/.well-known/http-message-signatures-directory"
    );
}

#[test]
fn the_config_never_prints_the_key() {
    let key = new_key();
    let config = cloud_config_with(&[("CODOSEO_BOT_SIGNING_KEY", &key)]);
    let shown = format!("{config:?}");
    let keyid = config.bot_auth.as_ref().unwrap().keyids()[0].to_owned();
    assert!(shown.contains(&keyid), "{shown}");
    let der = STANDARD.decode(&key).unwrap();
    let seed = &der[der.len() - 32..];
    for needle in [
        key.clone(),
        key[..24].to_owned(),
        STANDARD.encode(seed),
        URL_SAFE_NO_PAD.encode(seed),
        format!("{seed:?}"),
    ] {
        assert!(!shown.contains(&needle), "{shown}");
    }
}

const RADAR: &str = "https://radar.cloudflare.com/bots/directory/codoseobot";

#[tokio::test]
async fn the_hosted_signed_bot_shows_the_cloudflare_verified_badge() {
    let key = new_key();
    let app = TestApp::with_config(cloud_config_with(&[("CODOSEO_BOT_SIGNING_KEY", &key)])).await;
    for path in ["/", "/bot"] {
        let body = app.get(path, None).await.body;
        assert!(body.contains(RADAR), "{path}: {body}");
        assert!(body.contains("class=\"cf-verified\""), "{path}: {body}");
    }
    // The landing row leads with it even without LANDING_BADGES.
    let landing = app.get("/", None).await.body;
    assert!(landing.contains("data-badge-rail"));
    // And the line under the hero's audit form says it in plain text.
    let note = landing
        .split(r#"id="audit-hint">"#)
        .nth(1)
        .and_then(|s| s.split("</p>").next())
        .unwrap();
    assert!(note.starts_with("Free · up to "), "{note}");
    assert!(note.contains(r#"class="cf-inline""#), "{note}");
    assert!(note.contains(RADAR), "{note}");
    assert!(note.contains("Verified on Cloudflare</a>"), "{note}");
}

#[tokio::test]
async fn no_other_install_claims_the_cloudflare_verified_badge() {
    let key = new_key();
    let unsigned = cloud_config();
    let elsewhere = config_with("cloud", "https://audit.example", &key);
    let renamed = cloud_config_with(&[
        ("CODOSEO_BOT_SIGNING_KEY", &key),
        (
            "CRAWLER_USER_AGENT",
            "AcmeAudit/1.0 (+https://acme.example/bot)",
        ),
    ]);
    for config in [unsigned, elsewhere, renamed] {
        assert!(!config.cloudflare_verified_bot());
        let app = TestApp::with_config(config).await;
        for path in ["/", "/bot"] {
            let body = app.get(path, None).await.body;
            assert!(!body.contains(RADAR), "{path}: {body}");
        }
    }
}
