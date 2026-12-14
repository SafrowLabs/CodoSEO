//! A site's access settings: the credentials are sealed at rest and open again with the same key
//! for the same site only; another account can neither read nor change them; the verification
//! code is made once; a check that finds the proof gone unverifies the site, one that can't
//! judge changes nothing but the note.

mod support;

use codoseo_core::access::{BasicAuth, Credentials, CustomHeader, Secret, UserAgentChoice};
use codoseo_notify::AccessKey;
use codoseo_store::site_access::{self, CheckResult, SavedCredentials};
use support::TestDb;
use uuid::Uuid;

const PASSWORD: &str = "hunter2-password";
const HEADER_VALUE: &str = "bypass-token-value";

async fn account(db: &TestDb, email: &str) -> Uuid {
    sqlx::query_scalar("INSERT INTO accounts (email) VALUES ($1) RETURNING id")
        .bind(email)
        .fetch_one(&db.pool)
        .await
        .expect("insert account")
}

async fn site(db: &TestDb, account: Uuid) -> Uuid {
    sqlx::query_scalar(
        "INSERT INTO sites (account_id, domain, start_url) \
         VALUES ($1, 'staging.example', 'https://staging.example/') RETURNING id",
    )
    .bind(account)
    .fetch_one(&db.pool)
    .await
    .expect("insert site")
}

fn creds() -> Credentials {
    Credentials {
        basic_auth: Some(BasicAuth {
            username: "preview".into(),
            password: Secret::new(PASSWORD),
        }),
        headers: vec![CustomHeader {
            name: "X-Bypass".into(),
            value: Secret::new(HEADER_VALUE),
        }],
    }
}

#[tokio::test]
async fn credentials_are_sealed_at_rest_and_open_for_the_owner() {
    let db = TestDb::new().await;
    let key = AccessKey::derive("k");
    let ana = account(&db, "ana@example.com").await;
    let s = site(&db, ana).await;
    assert!(
        site_access::save(
            &db.pool,
            &key,
            ana,
            s,
            UserAgentChoice::CodoseobotMobile,
            &creds()
        )
        .await
        .unwrap()
    );

    // Nothing readable in the row.
    let raw: Vec<u8> =
        sqlx::query_scalar("SELECT credentials_sealed FROM site_access WHERE site_id = $1")
            .bind(s)
            .fetch_one(&db.pool)
            .await
            .unwrap();
    for secret in [PASSWORD, HEADER_VALUE, "preview", "X-Bypass"] {
        assert!(
            !raw.windows(secret.len()).any(|w| w == secret.as_bytes()),
            "{secret} is in the clear"
        );
    }

    let got = site_access::get(&db.pool, &key, ana, s)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(got.credentials, SavedCredentials::Readable(creds()));
    assert_eq!(got.user_agent, UserAgentChoice::CodoseobotMobile);
    assert_eq!(
        site_access::for_crawl(&db.pool, &key, s).await.unwrap(),
        got
    );

    // Another SECRET_KEY can't open them: they show as unreadable, never as garbage.
    let other_key = site_access::get(&db.pool, &AccessKey::derive("other"), ana, s)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(other_key.credentials, SavedCredentials::Unreadable);

    // Sealed to their site: copied onto another site's row, they don't open.
    let s2 = site(&db, ana).await;
    sqlx::query(
        "INSERT INTO site_access (site_id, credentials_sealed) \
         SELECT $2, credentials_sealed FROM site_access WHERE site_id = $1",
    )
    .bind(s)
    .bind(s2)
    .execute(&db.pool)
    .await
    .unwrap();
    let copied = site_access::get(&db.pool, &key, ana, s2)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(copied.credentials, SavedCredentials::Unreadable);

    // Saving none clears them.
    site_access::save(
        &db.pool,
        &key,
        ana,
        s,
        UserAgentChoice::Codoseobot,
        &Credentials::default(),
    )
    .await
    .unwrap();
    let cleared = site_access::get(&db.pool, &key, ana, s)
        .await
        .unwrap()
        .unwrap();
    assert!(cleared.is_empty());
}

#[tokio::test]
async fn another_account_can_neither_read_nor_change_them() {
    let db = TestDb::new().await;
    let key = AccessKey::derive("k");
    let ana = account(&db, "ana@example.com").await;
    let bob = account(&db, "bob@example.com").await;
    let s = site(&db, ana).await;
    site_access::save(
        &db.pool,
        &key,
        ana,
        s,
        UserAgentChoice::Codoseobot,
        &creds(),
    )
    .await
    .unwrap();

    assert_eq!(
        site_access::get(&db.pool, &key, bob, s).await.unwrap(),
        None
    );
    assert!(
        !site_access::save(
            &db.pool,
            &key,
            bob,
            s,
            UserAgentChoice::CodoseobotMobile,
            &Credentials::default()
        )
        .await
        .unwrap()
    );
    assert_eq!(
        site_access::ensure_token(&db.pool, bob, s, "bobs-token")
            .await
            .unwrap(),
        None
    );
    let still = site_access::get(&db.pool, &key, ana, s)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(still.credentials, SavedCredentials::Readable(creds()));
    assert!(still.verification.token.is_none());

    // A no-signup audit's site (no account) gives the defaults to the worker.
    let quick: Uuid = sqlx::query_scalar(
        "INSERT INTO sites (domain, start_url) VALUES ('q.example', 'https://q.example/') RETURNING id",
    )
    .fetch_one(&db.pool)
    .await
    .unwrap();
    assert!(
        site_access::for_crawl(&db.pool, &key, quick)
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn the_code_is_made_once_and_checks_move_verification_as_they_should() {
    let db = TestDb::new().await;
    let key = AccessKey::derive("k");
    let ana = account(&db, "ana@example.com").await;
    let s = site(&db, ana).await;
    let first = site_access::ensure_token(&db.pool, ana, s, "first")
        .await
        .unwrap();
    let again = site_access::ensure_token(&db.pool, ana, s, "second")
        .await
        .unwrap();
    assert_eq!(first.as_deref(), Some("first"));
    assert_eq!(again.as_deref(), Some("first"));

    let v = || async {
        site_access::get(&db.pool, &key, ana, s)
            .await
            .unwrap()
            .unwrap()
            .verification
    };
    site_access::record_check(&db.pool, s, &CheckResult::Proved("file"))
        .await
        .unwrap();
    let proved = v().await;
    assert!(proved.is_verified());
    assert_eq!(proved.method.as_deref(), Some("file"));
    assert!(proved.seen_at.is_some() && proved.error.is_none());

    site_access::record_check(&db.pool, s, &CheckResult::Inconclusive("timed out".into()))
        .await
        .unwrap();
    let unsure = v().await;
    assert!(
        unsure.is_verified(),
        "a check that can't judge changes nothing"
    );
    assert_eq!(unsure.error.as_deref(), Some("timed out"));

    site_access::record_check(&db.pool, s, &CheckResult::Missing("file gone".into()))
        .await
        .unwrap();
    let lost = v().await;
    assert!(!lost.is_verified());
    assert_eq!(lost.error.as_deref(), Some("file gone"));
    assert_eq!(
        lost.token.as_deref(),
        Some("first"),
        "the code stays the same"
    );
}

#[tokio::test]
async fn a_check_slot_is_claimed_once_per_ten_seconds_and_twenty_an_hour() {
    use codoseo_store::site_access::{CheckClaim, MAX_CHECKS_PER_HOUR, claim_check};
    let db = TestDb::new().await;
    let ana = account(&db, "ana@example.com").await;
    let bob = account(&db, "bob@example.com").await;
    let s = site(&db, ana).await;
    assert_eq!(
        claim_check(&db.pool, ana, s).await.unwrap(),
        CheckClaim::Claimed
    );
    assert_eq!(
        claim_check(&db.pool, ana, s).await.unwrap(),
        CheckClaim::TooSoon
    );
    assert_eq!(
        claim_check(&db.pool, bob, s).await.unwrap(),
        CheckClaim::NotFound
    );

    // Many at once on a fresh site: exactly one wins.
    let fresh = site(&db, ana).await;
    let tries = (0..8).map(|_| claim_check(&db.pool, ana, fresh));
    let won = futures_util::future::join_all(tries)
        .await
        .into_iter()
        .filter(|r| *r.as_ref().unwrap() == CheckClaim::Claimed)
        .count();
    assert_eq!(won, 1);

    // The hourly cap counts every site of the account.
    sqlx::query(
        "INSERT INTO site_verify_checks (account_id, site_id) \
         SELECT $1, $2 FROM generate_series(1, $3)",
    )
    .bind(ana)
    .bind(s)
    .bind((MAX_CHECKS_PER_HOUR - 2) as i32)
    .execute(&db.pool)
    .await
    .unwrap();
    let third = site(&db, ana).await;
    assert_eq!(
        claim_check(&db.pool, ana, third).await.unwrap(),
        CheckClaim::AccountCap
    );
}

#[tokio::test]
async fn deleting_and_adding_a_site_does_not_reset_the_hourly_cap() {
    use codoseo_store::site_access::{CheckClaim, MAX_CHECKS_PER_HOUR, claim_check};
    let db = TestDb::new().await;
    let ana = account(&db, "ana@example.com").await;
    let s = site(&db, ana).await;
    sqlx::query(
        "INSERT INTO site_verify_checks (account_id, site_id) \
         SELECT $1, $2 FROM generate_series(1, $3)",
    )
    .bind(ana)
    .bind(s)
    .bind((MAX_CHECKS_PER_HOUR - 1) as i32)
    .execute(&db.pool)
    .await
    .unwrap();
    sqlx::query("DELETE FROM sites WHERE id = $1")
        .bind(s)
        .execute(&db.pool)
        .await
        .unwrap();
    let again = site(&db, ana).await;
    assert_eq!(
        claim_check(&db.pool, ana, again).await.unwrap(),
        CheckClaim::Claimed
    );
    let third = site(&db, ana).await;
    assert_eq!(
        claim_check(&db.pool, ana, third).await.unwrap(),
        CheckClaim::AccountCap,
        "the deleted site's checks still count"
    );
}

#[tokio::test]
async fn robots_txt_is_never_skipped_and_retired_choices_read_as_codoseobot() {
    let db = TestDb::new().await;
    let key = AccessKey::derive("k");
    let ana = account(&db, "ana@example.com").await;
    let s = site(&db, ana).await;
    // A row saved before the change, the way the old app wrote it.
    sqlx::query(
        "INSERT INTO site_access (site_id, ignore_robots, user_agent) VALUES ($1, true, 'googlebot_smartphone')",
    )
    .bind(s)
    .execute(&db.pool)
    .await
    .unwrap();
    let got = site_access::get(&db.pool, &key, ana, s)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(got.user_agent, UserAgentChoice::CodoseobotMobile);
    // Any save writes the column false.
    site_access::save(
        &db.pool,
        &key,
        ana,
        s,
        UserAgentChoice::Codoseobot,
        &Credentials::default(),
    )
    .await
    .unwrap();
    let ignore: bool =
        sqlx::query_scalar("SELECT ignore_robots FROM site_access WHERE site_id = $1")
            .bind(s)
            .fetch_one(&db.pool)
            .await
            .unwrap();
    assert!(!ignore);
}
