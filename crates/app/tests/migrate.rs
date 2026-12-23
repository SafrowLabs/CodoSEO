//! `codoseo migrate` against a real, throwaway Postgres database.

use assert_cmd::cargo::cargo_bin_cmd;
use sqlx::{Connection, Executor, PgConnection, Row};

fn admin_url() -> String {
    std::env::var("TEST_DATABASE_URL").unwrap_or_else(|_| "postgres://127.0.0.1/postgres".into())
}

#[tokio::test]
async fn migrate_creates_every_table() {
    let name = format!("codoseo_cli_test_{}", uuid::Uuid::new_v4().simple());
    let mut admin = PgConnection::connect(&admin_url())
        .await
        .expect("connect to admin database");
    admin
        .execute(format!(r#"CREATE DATABASE "{name}""#).as_str())
        .await
        .expect("create test database");

    let mut db_url = url::Url::parse(&admin_url()).expect("valid admin url");
    db_url.set_path(&format!("/{name}"));

    cargo_bin_cmd!("codoseo")
        .arg("migrate")
        .env("DATABASE_URL", db_url.as_str())
        .assert()
        .success()
        .stdout(predicates::str::contains("migrations applied"));

    let mut check = PgConnection::connect(db_url.as_str())
        .await
        .expect("connect to migrated database");
    let count: i64 =
        sqlx::query("SELECT count(*) FROM information_schema.tables WHERE table_schema = 'public'")
            .fetch_one(&mut check)
            .await
            .expect("count tables")
            .get(0);
    // 14 data tables from 0001, instance_settings from 0002, billing_events from 0008,
    // api_usage from 0010, ai_reports and ai_incidents from 0011, ai_rechecks from 0014,
    // deploy_hooks from 0016, crawl_stats and crawled_websites from 0017, policy_history from
    // 0019, crawl_live_rows from 0021, site_icons from 0022, crawl_graphs from 0023,
    // email_suppressions from 0025, broken_targets from 0028, crawl_interest from 0031,
    // site_access and site_verify_checks from 0033, list_checks, list_check_urls and
    // list_check_starts from 0034, structured_items from 0035, render_samples, render_pages and
    // render_accounts from 0036, audit_records from 0037, crawl_detail_prunes from 0039,
    // psi_runs, psi_results and psi_usage from 0044, telemetry_installs from 0045, backlinks and
    // backlink_lookups from 0046, and sqlx's own _sqlx_migrations bookkeeping table.
    assert_eq!(count, 48);

    // 0046: the backlink change kinds.
    let backlink_kinds: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM unnest(enum_range(NULL::change_kind)) k \
         WHERE k::text IN ('backlink_lost', 'backlink_weakened', 'backlink_found')",
    )
    .fetch_one(&mut check)
    .await
    .expect("count change kinds");
    assert_eq!(backlink_kinds, 3);

    // 0044: the crawl's speed score, nullable with no default (catalog-only), and the page
    // speed change kinds.
    let (kind, nullable, default): (String, String, Option<String>) = sqlx::query_as(
        "SELECT data_type::text, is_nullable::text, column_default::text \
         FROM information_schema.columns \
         WHERE table_name = 'crawls' AND column_name = 'speed_score'",
    )
    .fetch_one(&mut check)
    .await
    .expect("crawls.speed_score exists");
    assert_eq!(kind, "smallint");
    assert_eq!(nullable, "YES");
    assert_eq!(default, None);
    let speed_kinds: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM unnest(enum_range(NULL::change_kind)) k \
         WHERE k::text IN ('speed_vital_failed', 'speed_performance_dropped')",
    )
    .fetch_one(&mut check)
    .await
    .expect("count change kinds");
    assert_eq!(speed_kinds, 2);

    // 0042: the crawl's accessibility score, nullable with no default (catalog-only; older
    // crawls stay NULL).
    let (kind, nullable, default): (String, String, Option<String>) = sqlx::query_as(
        "SELECT data_type::text, is_nullable::text, column_default::text \
         FROM information_schema.columns \
         WHERE table_name = 'crawls' AND column_name = 'a11y_score'",
    )
    .fetch_one(&mut check)
    .await
    .expect("crawls.a11y_score exists");
    assert_eq!(kind, "smallint");
    assert_eq!(nullable, "YES");
    assert_eq!(default, None);

    // 0012: the per-site switch for synthetic agent fetch probes, on unless switched off.
    let (nullable, default): (String, Option<String>) = sqlx::query_as(
        "SELECT is_nullable, column_default FROM information_schema.columns \
         WHERE table_name = 'sites' AND column_name = 'ai_probes'",
    )
    .fetch_one(&mut check)
    .await
    .expect("sites.ai_probes exists");
    assert_eq!(nullable, "NO");
    assert_eq!(default.as_deref(), Some("true"));
    let kind: bool = sqlx::query_scalar(
        "SELECT 'ai_fetch_blocked' = ANY(enum_range(NULL::change_kind)::text[])",
    )
    .fetch_one(&mut check)
    .await
    .expect("read change_kind");
    assert!(kind, "change_kind has ai_fetch_blocked");

    // 0013: the content and llms.txt change kinds.
    for slug in ["ai_content_missing", "ai_llms_txt_unavailable"] {
        let has: bool =
            sqlx::query_scalar("SELECT $1 = ANY(enum_range(NULL::change_kind)::text[])")
                .bind(slug)
                .fetch_one(&mut check)
                .await
                .expect("read change_kind");
        assert!(has, "change_kind has {slug}");
    }

    // 0014: the repair columns, the recheck table and the job kind that runs one.
    let columns: Vec<String> = sqlx::query_scalar(
        "SELECT column_name::text FROM information_schema.columns \
         WHERE table_name = 'ai_incidents' AND column_name = ANY($1) ORDER BY column_name",
    )
    .bind(vec![
        "before",
        "accepted_at",
        "accepted_by",
        "snoozed_until",
        "recovered_at",
        "verified_at",
        "resolved_by",
        "snooze_escalated",
    ])
    .fetch_all(&mut check)
    .await
    .expect("read ai_incidents columns");
    assert_eq!(columns.len(), 8, "{columns:?}");
    let rechecks: Vec<String> = sqlx::query_scalar(
        "SELECT column_name::text FROM information_schema.columns \
         WHERE table_name = 'ai_rechecks' ORDER BY ordinal_position",
    )
    .fetch_all(&mut check)
    .await
    .expect("read ai_rechecks columns");
    assert_eq!(
        rechecks,
        [
            "id",
            "site_id",
            "incident_id",
            "origin",
            "requested_by",
            "status",
            "due_at",
            "started_at",
            "finished_at",
            "outcome",
            "failure",
            "observations",
            "created_at",
        ]
    );
    let indexes: Vec<String> = sqlx::query_scalar(
        "SELECT indexname::text FROM pg_indexes WHERE tablename = 'ai_rechecks' ORDER BY indexname",
    )
    .fetch_all(&mut check)
    .await
    .expect("read ai_rechecks indexes");
    assert_eq!(
        indexes,
        [
            "ai_rechecks_active_idx",
            "ai_rechecks_pkey",
            "ai_rechecks_site_idx"
        ]
    );
    let job: bool =
        sqlx::query_scalar("SELECT 'ai_recheck' = ANY(enum_range(NULL::job_kind)::text[])")
            .fetch_one(&mut check)
            .await
            .expect("read job_kind");
    assert!(job, "job_kind has ai_recheck");

    // 0015: the cloud plans are Free, Lite and Pro.
    let plans: Vec<String> = sqlx::query_scalar("SELECT unnest(enum_range(NULL::plan))::text")
        .fetch_all(&mut check)
        .await
        .expect("read plan");
    assert_eq!(plans, ["free", "lite", "pro", "self_hosted"]);
    drop(check);

    admin
        .execute(format!(r#"DROP DATABASE "{name}" WITH (FORCE)"#).as_str())
        .await
        .expect("drop test database");
}

/// Accounts made before 0015 keep what they pay for: the old $9 Pro becomes Lite and the old
/// Agency becomes Pro. An Agency account over the new Pro's 10 sites keeps its 10 oldest
/// monitored, and nothing is deleted.
#[tokio::test]
async fn the_plan_rename_maps_old_pro_to_lite_and_agency_to_pro() {
    let name = format!("codoseo_cli_test_{}", uuid::Uuid::new_v4().simple());
    let mut admin = PgConnection::connect(&admin_url())
        .await
        .expect("connect to admin database");
    admin
        .execute(format!(r#"CREATE DATABASE "{name}""#).as_str())
        .await
        .expect("create test database");
    let mut db_url = url::Url::parse(&admin_url()).expect("valid admin url");
    db_url.set_path(&format!("/{name}"));
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(2)
        .connect(db_url.as_str())
        .await
        .expect("connect to test database");

    // Everything up to 0014, as on a server that hasn't deployed 0015 yet. (`migrations` is a
    // hidden field of sqlx's migrator, and the only way to stop short of the newest.)
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../store/migrations");
    let mut before = sqlx::migrate::Migrator::new(dir)
        .await
        .expect("read migrations");
    before.migrations = before
        .migrations
        .iter()
        .filter(|m| m.version < 15)
        .cloned()
        .collect::<Vec<_>>()
        .into();
    before.run(&pool).await.expect("migrate to 0014");

    let mut ids = Vec::new();
    for (email, plan) in [
        ("free@example.test", "free"),
        ("pro@example.test", "pro"),
        ("agency@example.test", "agency"),
        ("self@example.test", "self_hosted"),
    ] {
        let id: uuid::Uuid = sqlx::query_scalar(
            "INSERT INTO accounts (email, plan) VALUES ($1, $2::plan) RETURNING id",
        )
        .bind(email)
        .bind(plan)
        .fetch_one(&pool)
        .await
        .expect("insert account");
        ids.push(id);
    }
    let (old_pro, agency) = (ids[1], ids[2]);
    // 12 monitored sites on the Agency account and 5 on the old Pro, `s0` the oldest.
    for (account, count) in [(agency, 12), (old_pro, 5)] {
        for i in 0..count {
            sqlx::query(
                "INSERT INTO sites (account_id, domain, start_url, created_at) \
                 VALUES ($1, $2, 'https://x/', now() - make_interval(days => $3))",
            )
            .bind(account)
            .bind(format!("s{i}.test"))
            .bind(100 - i)
            .execute(&pool)
            .await
            .expect("insert site");
        }
    }

    codoseo_store::pool::migrate(&pool)
        .await
        .expect("apply 0015");

    let mut plans = Vec::new();
    for id in &ids {
        let plan: String = sqlx::query_scalar("SELECT plan::text FROM accounts WHERE id = $1")
            .bind(id)
            .fetch_one(&pool)
            .await
            .expect("read plan");
        plans.push(plan);
    }
    assert_eq!(plans, ["free", "lite", "pro", "self_hosted"]);

    let monitored = |account: uuid::Uuid| {
        sqlx::query_scalar::<_, String>(
            "SELECT domain FROM sites WHERE account_id = $1 AND monitoring_active \
             ORDER BY created_at",
        )
        .bind(account)
        .fetch_all(&pool)
    };
    assert_eq!(
        monitored(agency).await.expect("sites"),
        (0..10).map(|i| format!("s{i}.test")).collect::<Vec<_>>(),
        "the 10 oldest stay monitored"
    );
    let total: i64 = sqlx::query_scalar("SELECT count(*) FROM sites WHERE account_id = $1")
        .bind(agency)
        .fetch_one(&pool)
        .await
        .expect("count sites");
    assert_eq!(total, 12, "nothing is deleted");
    assert_eq!(
        monitored(old_pro).await.expect("sites").len(),
        5,
        "Lite keeps the old Pro's 5 sites"
    );
    pool.close().await;

    admin
        .execute(format!(r#"DROP DATABASE "{name}" WITH (FORCE)"#).as_str())
        .await
        .expect("drop test database");
}

/// 0017 starts the crawl totals from the finished crawls still in the database: their stored page
/// counts, and each domain once. Queued and failed crawls count for nothing.
#[tokio::test]
async fn the_crawl_totals_start_from_the_finished_crawls() {
    let name = format!("codoseo_cli_test_{}", uuid::Uuid::new_v4().simple());
    let mut admin = PgConnection::connect(&admin_url())
        .await
        .expect("connect to admin database");
    admin
        .execute(format!(r#"CREATE DATABASE "{name}""#).as_str())
        .await
        .expect("create test database");
    let mut db_url = url::Url::parse(&admin_url()).expect("valid admin url");
    db_url.set_path(&format!("/{name}"));
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(2)
        .connect(db_url.as_str())
        .await
        .expect("connect to test database");

    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../store/migrations");
    let all = sqlx::migrate::Migrator::new(dir.clone())
        .await
        .expect("read migrations");
    let mut before = sqlx::migrate::Migrator::new(dir)
        .await
        .expect("read migrations");
    before.migrations = before
        .migrations
        .iter()
        .filter(|m| m.version < 17)
        .cloned()
        .collect::<Vec<_>>()
        .into();
    before.run(&pool).await.expect("migrate to 0016");

    // Two finished crawls of one domain, one of another, a failed and a queued crawl.
    for (domain, status, pages) in [
        ("a.test", "done", Some(120)),
        ("a.test", "done", Some(80)),
        ("b.test", "done", Some(7)),
        ("c.test", "failed", None),
        ("d.test", "queued", None),
    ] {
        let site: uuid::Uuid = sqlx::query_scalar(
            "INSERT INTO sites (domain, start_url) VALUES ($1, 'https://' || $1 || '/') RETURNING id",
        )
        .bind(domain)
        .fetch_one(&pool)
        .await
        .expect("insert site");
        sqlx::query(
            "INSERT INTO crawls (site_id, domain, trigger, priority, status, summary) \
             VALUES ($1, $2, 'quick', 0, $3::crawl_status, $4)",
        )
        .bind(site)
        .bind(domain)
        .bind(status)
        .bind(pages.map(|p: i64| serde_json::json!({"report_summary": {"pages": p}})))
        .execute(&pool)
        .await
        .expect("insert crawl");
    }
    all.run(&pool).await.expect("migrate to the newest");

    let totals: (i64, i64, i64) =
        sqlx::query_as("SELECT pages_crawled, crawls, websites FROM crawl_stats")
            .fetch_one(&pool)
            .await
            .expect("read totals");
    assert_eq!(totals, (207, 3, 2));
    pool.close().await;

    admin
        .execute(format!(r#"DROP DATABASE "{name}" WITH (FORCE)"#).as_str())
        .await
        .expect("drop test database");
}

/// 0037 rebuilds a record for each audit the cleanup already deleted, from the events it left:
/// the domain and time from `audit_started`, the score from `audit_finished`. An audit whose
/// crawl still exists, and a repeat that only joined one, get no row.
#[tokio::test]
async fn deleted_audits_are_rebuilt_from_their_events() {
    let name = format!("codoseo_cli_test_{}", uuid::Uuid::new_v4().simple());
    let mut admin = PgConnection::connect(&admin_url())
        .await
        .expect("connect to admin database");
    admin
        .execute(format!(r#"CREATE DATABASE "{name}""#).as_str())
        .await
        .expect("create test database");
    let mut db_url = url::Url::parse(&admin_url()).expect("valid admin url");
    db_url.set_path(&format!("/{name}"));
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(2)
        .connect(db_url.as_str())
        .await
        .expect("connect to test database");

    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../store/migrations");
    let all = sqlx::migrate::Migrator::new(dir.clone())
        .await
        .expect("read migrations");
    let mut before = sqlx::migrate::Migrator::new(dir)
        .await
        .expect("read migrations");
    before.migrations = before
        .migrations
        .iter()
        .filter(|m| m.version < 37)
        .cloned()
        .collect::<Vec<_>>()
        .into();
    before.run(&pool).await.expect("migrate to before 0037");

    // An audit that still exists.
    let site: uuid::Uuid = sqlx::query_scalar(
        "INSERT INTO sites (domain, start_url) VALUES ('live.test', 'https://live.test/') \
         RETURNING id",
    )
    .fetch_one(&pool)
    .await
    .expect("insert site");
    let live: uuid::Uuid = sqlx::query_scalar(
        "INSERT INTO crawls (site_id, domain, trigger, priority) \
         VALUES ($1, 'live.test', 'quick', 0) RETURNING id",
    )
    .bind(site)
    .fetch_one(&pool)
    .await
    .expect("insert crawl");
    let finished = uuid::Uuid::new_v4();
    let unfinished = uuid::Uuid::new_v4();
    for (kind, payload) in [
        (
            "audit_started",
            serde_json::json!({"crawl_id": live, "domain": "live.test", "outcome": "started"}),
        ),
        (
            "audit_started",
            serde_json::json!({"crawl_id": finished, "domain": "gone.test", "outcome": "started"}),
        ),
        (
            "audit_started",
            serde_json::json!({"crawl_id": finished, "domain": "gone.test", "outcome": "joined"}),
        ),
        (
            "audit_finished",
            serde_json::json!({"crawl_id": finished, "score": 74, "source": "web"}),
        ),
        (
            "audit_started",
            serde_json::json!({
                "crawl_id": unfinished, "domain": "agent.test", "outcome": "started",
                "source": "agent",
            }),
        ),
    ] {
        sqlx::query("INSERT INTO events (kind, payload) VALUES ($1, $2)")
            .bind(kind)
            .bind(payload)
            .execute(&pool)
            .await
            .expect("insert event");
    }
    all.run(&pool).await.expect("migrate to the newest");

    type Row = (
        String,
        Option<uuid::Uuid>,
        Option<String>,
        Option<String>,
        Option<i16>,
    );
    let rows: Vec<Row> = sqlx::query_as(
        "SELECT domain, crawl_id, source, status, health_score FROM audit_records ORDER BY domain",
    )
    .fetch_all(&pool)
    .await
    .expect("read records");
    assert_eq!(
        rows,
        vec![
            (
                "agent.test".to_owned(),
                Some(unfinished),
                Some("agent".to_owned()),
                None,
                None
            ),
            (
                "gone.test".to_owned(),
                Some(finished),
                Some("web".to_owned()),
                Some("done".to_owned()),
                Some(74)
            ),
        ]
    );
    pool.close().await;

    admin
        .execute(format!(r#"DROP DATABASE "{name}" WITH (FORCE)"#).as_str())
        .await
        .expect("drop test database");
}
