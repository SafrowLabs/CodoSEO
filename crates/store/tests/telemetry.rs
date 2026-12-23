//! Anonymous usage data: when an install's is due and what it holds, and what the hosted service
//! keeps of it.

mod support;

use codoseo_store::telemetry::{self, NEW_INSTALLS_A_DAY, Ping, Range, SCHEMA};
use sqlx::PgPool;
use support::TestDb;
use time::macros::{date, datetime};
use time::{Date, Duration};
use uuid::Uuid;

fn ping(install_id: Uuid, version: &str) -> Ping {
    Ping {
        schema: SCHEMA,
        install_id,
        version: version.into(),
        os: "linux".into(),
        arch: "x86_64".into(),
        sites: Range::To5,
        users: Range::One,
        crawls_30d: Range::To20,
    }
}

async fn rows(pool: &PgPool) -> Vec<(Uuid, Date, Date, String)> {
    sqlx::query_as(
        "SELECT install_id, first_seen, last_seen, version FROM telemetry_installs \
         ORDER BY first_seen, version",
    )
    .fetch_all(pool)
    .await
    .unwrap()
}

#[tokio::test]
async fn the_first_is_due_a_day_after_the_first_start_and_then_once_a_day() {
    let db = TestDb::new().await;
    let start = datetime!(2026-10-05 12:00 UTC);
    let due = async |at| telemetry::take_due(&db.pool, at).await.unwrap();

    assert_eq!(due(start).await, None);
    assert_eq!(due(start + Duration::minutes(1)).await, None);
    assert_eq!(due(start + Duration::hours(23)).await, None);
    let first = due(start + Duration::days(1)).await.expect("a day on");
    assert_eq!(first.problem(), None, "the receiver takes what we build");

    // The day is used up, whoever asks; the next one has the same ID.
    assert_eq!(due(start + Duration::days(1)).await, None);
    let next = due(start + Duration::days(2)).await.expect("the next day");
    assert_eq!(next.install_id, first.install_id);
}

#[tokio::test]
async fn nothing_is_due_once_the_owner_turns_it_off() {
    let db = TestDb::new().await;
    let start = datetime!(2026-10-05 12:00 UTC);
    assert!(telemetry::enabled(&db.pool).await.unwrap(), "on by default");
    telemetry::take_due(&db.pool, start).await.unwrap();

    telemetry::set_enabled(&db.pool, false).await.unwrap();
    assert!(!telemetry::enabled(&db.pool).await.unwrap());
    let later = start + Duration::days(3);
    assert_eq!(telemetry::take_due(&db.pool, later).await.unwrap(), None);

    telemetry::set_enabled(&db.pool, true).await.unwrap();
    assert!(
        telemetry::take_due(&db.pool, later)
            .await
            .unwrap()
            .is_some()
    );
}

#[tokio::test]
async fn an_install_that_starts_turned_off_never_gets_an_id() {
    let db = TestDb::new().await;
    telemetry::set_enabled(&db.pool, false).await.unwrap();
    let now = datetime!(2026-10-05 12:00 UTC);
    telemetry::take_due(&db.pool, now).await.unwrap();
    let shown = telemetry::preview(&db.pool, now).await.unwrap();
    assert!(shown.install_id.is_nil());
}

#[tokio::test]
async fn it_counts_sites_users_and_a_month_of_finished_crawls() {
    let db = TestDb::new().await;
    let now = datetime!(2026-10-05 12:00 UTC);
    let account: Uuid =
        sqlx::query_scalar("INSERT INTO accounts (email) VALUES ('ana@example.com') RETURNING id")
            .fetch_one(&db.pool)
            .await
            .unwrap();
    let mut site = Uuid::nil();
    for domain in ["a.example", "b.example"] {
        site = sqlx::query_scalar(
            "INSERT INTO sites (account_id, domain, start_url) VALUES ($1, $2, 'https://x/') \
             RETURNING id",
        )
        .bind(account)
        .bind(domain)
        .fetch_one(&db.pool)
        .await
        .unwrap();
    }
    // Six recent, one too old, one that failed.
    for (status, days) in [1, 2, 3, 4, 5, 29]
        .map(|d| ("done", d))
        .into_iter()
        .chain([("done", 31), ("failed", 1)])
    {
        sqlx::query(
            "INSERT INTO crawls (site_id, domain, trigger, priority, status, finished_at) \
             VALUES ($1, 'b.example', 'manual', 2, $2::crawl_status, $3)",
        )
        .bind(site)
        .bind(status)
        .bind(now - Duration::days(days))
        .execute(&db.pool)
        .await
        .unwrap();
    }

    let ping = telemetry::preview(&db.pool, now).await.unwrap();
    assert_eq!(
        (ping.sites, ping.users, ping.crawls_30d),
        (Range::To5, Range::One, Range::To20)
    );
    // Neither the addresses nor the exact counts are anywhere in it.
    let json = serde_json::to_string(&ping).unwrap();
    for private in ["example", "https", "@"] {
        assert!(!json.contains(private), "{private}: {json}");
    }
}

#[tokio::test]
async fn the_newest_ping_of_each_install_is_kept() {
    let db = TestDb::new().await;
    let id = Uuid::new_v4();
    let day = date!(2026 - 10 - 05);
    let record = async |v: &str, on| telemetry::record(&db.pool, &ping(id, v), on).await.unwrap();
    assert!(record("0.1.0", day).await);
    assert!(!record("0.9.9", day).await, "one a day");
    assert_eq!(rows(&db.pool).await, [(id, day, day, "0.1.0".to_owned())]);

    let next = day + Duration::days(1);
    assert!(record("0.2.0", next).await);
    assert_eq!(rows(&db.pool).await, [(id, day, next, "0.2.0".to_owned())]);
}

#[tokio::test]
async fn made_up_installs_are_capped_and_known_ones_still_update() {
    let db = TestDb::new().await;
    let day = date!(2026 - 10 - 05);
    let known = Uuid::new_v4();
    telemetry::record(&db.pool, &ping(known, "0.1.0"), day)
        .await
        .unwrap();
    let next = day + Duration::days(1);
    sqlx::query(
        "INSERT INTO telemetry_installs \
         SELECT gen_random_uuid(), $1, $1, '0.1.0', 'linux', 'x86_64', '1', '1', '1' \
         FROM generate_series(1, $2)",
    )
    .bind(next)
    .bind(NEW_INSTALLS_A_DAY)
    .execute(&db.pool)
    .await
    .unwrap();

    let record = async |id, on| {
        telemetry::record(&db.pool, &ping(id, "0.2.0"), on)
            .await
            .unwrap()
    };
    assert!(!record(Uuid::new_v4(), next).await, "past the cap");
    assert!(record(known, next).await, "known before today");
    assert!(record(Uuid::new_v4(), next + Duration::days(1)).await);
}

#[tokio::test]
async fn the_admin_numbers_count_installs_by_when_they_were_last_heard_from() {
    let db = TestDb::new().await;
    let today = date!(2026 - 12 - 01);
    assert_eq!(
        telemetry::install_stats(&db.pool, today).await.unwrap(),
        Default::default()
    );
    for (version, first, last) in [
        ("0.2.0", 100, 0),
        ("0.2.0", 5, 6),
        ("0.1.0", 90, 7),
        ("0.0.1", 90, 30),
    ] {
        sqlx::query(
            "INSERT INTO telemetry_installs \
             VALUES (gen_random_uuid(), $1, $2, $3, 'linux', 'aarch64', '2-5', '1', '0')",
        )
        .bind(today - Duration::days(first))
        .bind(today - Duration::days(last))
        .bind(version)
        .execute(&db.pool)
        .await
        .unwrap();
    }
    let s = telemetry::install_stats(&db.pool, today).await.unwrap();
    assert_eq!((s.active_7d, s.active_30d, s.new_30d), (2, 3, 1));
    assert_eq!(
        s.versions,
        [("0.2.0".to_owned(), 2), ("0.1.0".to_owned(), 1)]
    );
    assert_eq!(s.platforms, [("linux aarch64".to_owned(), 3)]);
    assert_eq!(s.sites, [("2-5".to_owned(), 3)]);
}

#[tokio::test]
async fn an_install_quiet_for_a_year_is_forgotten_by_the_daily_cleanup() {
    let db = TestDb::new().await;
    for days in [0, 364, 367] {
        sqlx::query(
            "INSERT INTO telemetry_installs SELECT gen_random_uuid(), current_date - $1, \
             current_date - $1, '0.1.0', 'linux', 'x86_64', '1', '1', '1'",
        )
        .bind(days)
        .execute(&db.pool)
        .await
        .unwrap();
    }
    let report = codoseo_store::retention::run(&db.pool, None).await.unwrap();
    assert_eq!(report.quiet_installs_forgotten, 1);
    assert_eq!(rows(&db.pool).await.len(), 2);
}
