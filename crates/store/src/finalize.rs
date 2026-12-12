//! Writing a finished crawl in one transaction: pages and inlinks via `COPY` (batched, so
//! memory stays flat on a large crawl), the whole link graph as one `crawl_graphs` row (see
//! [`crate::graph`]), one `site_files` row, `changes`, the crawl's own
//! `done`/summary update, queuing the 2-crawl retention cleanup ([`crate::prune`], which runs
//! after the commit), the AI access report and its incidents
//! (see [`crate::geo`]) with the GEO and Overall scores, the alert planning job and the public crawl totals ([`crate::stats`]). A
//! failure partway rolls the whole transaction back, so a crawl never ends up half-written.

use std::collections::HashSet;

use codoseo_core::change::Change;
use codoseo_core::check::CheckId;
use codoseo_core::output::CrawlOutput;
use codoseo_core::page::{AiMeta, Indexability, PageRecord};
use codoseo_core::report::CrawlReport;
use codoseo_core::sitemap::SitemapTree;
use codoseo_policy::PolicyReport;
use serde::Serialize;
use serde_json::json;
use sqlx::{PgPool, Postgres, Transaction};
use uuid::Uuid;

use crate::dbenum::enum_slug;
use crate::events::{self, EventKind};
use crate::geo::{self, GeoInput};
use crate::graph;
use crate::hash;
use crate::stats;

/// Rows per `COPY` chunk, per spec ("COPY in batches of 500").
const COPY_BATCH: usize = 500;

/// Writes a finished crawl. `geo` is the crawl's AI access evaluation, `None` when it has none
/// (a no-signup audit). `worker_id` must match the row's current `worker_id` and the row
/// must still be `running`, or the whole transaction is rolled back instead of committing —
/// this is the guard against a worker whose heartbeat went stale (and was reclaimed by
/// `requeue_stale`, then claimed by another worker) finishing late and overwriting whatever the
/// new owner has written or is about to write.
#[allow(clippy::too_many_arguments)] // one flat call per finished crawl, as every caller reads it
pub async fn finalize(
    pool: &PgPool,
    crawl_id: Uuid,
    site_id: Uuid,
    worker_id: &str,
    out: &CrawlOutput,
    report: &CrawlReport,
    changes: &[Change],
    geo: Option<&GeoInput>,
) -> Result<(), sqlx::Error> {
    finalize_with_policy(
        pool, crawl_id, site_id, worker_id, out, report, changes, geo, None,
    )
    .await
}

/// [`finalize`], also keeping the site policy's comparison with the crawl in
/// `crawls.summary.policy` (a [`PolicyReport`]); `None` keeps none, as for a no-signup audit.
#[allow(clippy::too_many_arguments)] // one flat call per finished crawl, as every caller reads it
pub async fn finalize_with_policy(
    pool: &PgPool,
    crawl_id: Uuid,
    site_id: Uuid,
    worker_id: &str,
    out: &CrawlOutput,
    report: &CrawlReport,
    changes: &[Change],
    geo: Option<&GeoInput>,
    policy: Option<&PolicyReport>,
) -> Result<(), sqlx::Error> {
    let mut tx = pool.begin().await?;

    copy_pages(&mut tx, crawl_id, site_id, &out.pages).await?;
    copy_inlinks(&mut tx, crawl_id, out, report).await?;
    copy_broken_targets(&mut tx, crawl_id, out).await?;
    copy_structured_items(&mut tx, crawl_id, out).await?;
    graph::write(&mut tx, crawl_id, out).await?;
    insert_site_files(&mut tx, crawl_id, site_id, out).await?;
    insert_changes(&mut tx, crawl_id, site_id, changes).await?;
    // The AI access report and what it opens or resolves, in the same transaction, so a crawl
    // never has its changes without its report or the other way round.
    let geo_changes = match geo {
        Some(input) if !input.score_only => {
            geo::apply_geo(&mut tx, site_id, crawl_id, input).await?
        }
        _ => Vec::new(),
    };
    insert_changes(&mut tx, crawl_id, site_id, &geo_changes).await?;

    let mut summary = build_summary(out, report);
    if let Some(p) = policy {
        summary["policy"] = serde_json::to_value(p).expect("a policy report always serializes");
    }
    // A no-signup audit keeps its access report with the crawl (no `ai_reports` row, no
    // incidents), so its public report can say what to change.
    if let Some(input) = geo.filter(|g| g.score_only) {
        summary["access"] = geo::report_json(&input.report);
    }
    let result = sqlx::query(
        "UPDATE crawls SET status = 'done', finished_at = now(), health_score = $2, \
         checks_passed = $3, checks_total = $4, summary = $5, a11y_score = $7 \
         WHERE id = $1 AND status = 'running' AND worker_id = $6",
    )
    .bind(crawl_id)
    .bind(report.health_score as i16)
    .bind(report.checks_passed as i16)
    .bind(report.checks_total as i16)
    .bind(summary)
    .bind(worker_id)
    // From the same counts the stored summary keeps, so it matches the audit's card.
    .bind(crate::crawls::a11y_score(
        &report.counts,
        report.summary.pages,
    ))
    .execute(&mut *tx)
    .await?;
    if result.rows_affected() == 0 {
        // Someone else now owns this crawl_id (requeued and reclaimed while we were still
        // running). Roll back rather than leave orphaned pages/inlinks/changes for their crawl.
        return Err(sqlx::Error::RowNotFound);
    }
    // The GEO and Overall scores, once the AI access evaluation above is complete.
    if let Some(input) = geo {
        geo::score_crawl(
            &mut tx,
            site_id,
            crawl_id,
            &input.report,
            report.health_score,
            &report.counts,
            report.summary.pages,
        )
        .await?;
    }

    // Keep only the latest 2 `done` crawls' per-URL data (spec section 6): the older crawls that
    // still have any are queued here, and the worker's prune task deletes their rows in small
    // batches after the commit (`crate::prune`), rather than in this transaction.
    crate::prune::queue_in(&mut tx, site_id).await?;
    // The site's icon as this crawl found it, or none.
    match &out.signals.icon {
        Some(icon) => {
            sqlx::query(
                "INSERT INTO site_icons (site_id, content_type, bytes) VALUES ($1, $2, $3) \
                 ON CONFLICT (site_id) DO UPDATE SET content_type = EXCLUDED.content_type, \
                   bytes = EXCLUDED.bytes, updated_at = now()",
            )
            .bind(site_id)
            .bind(icon.content_type)
            .bind(&icon.bytes)
            .execute(&mut *tx)
            .await?;
        }
        None => {
            sqlx::query("DELETE FROM site_icons WHERE site_id = $1")
                .bind(site_id)
                .execute(&mut *tx)
                .await?;
        }
    }
    // The live rows only matter to the newest crawl, which the live views show until they turn
    // to the results.
    sqlx::query(
        "DELETE FROM crawl_live_rows WHERE crawl_id IN (\
           SELECT id FROM crawls WHERE site_id = $1 AND id <> $2)",
    )
    .bind(site_id)
    .bind(crawl_id)
    .execute(&mut *tx)
    .await?;

    enqueue_alert_job(
        &mut tx,
        crawl_id,
        !changes.is_empty() || !geo_changes.is_empty(),
    )
    .await?;
    record_funnel_event(&mut tx, crawl_id, site_id, report).await?;
    // Last, so the one totals row stays locked only until the commit just below.
    let domain: String = sqlx::query_scalar("SELECT domain FROM crawls WHERE id = $1")
        .bind(crawl_id)
        .fetch_one(&mut *tx)
        .await?;
    stats::record_crawl(&mut tx, &domain, report.summary.pages).await?;

    tx.commit().await?;
    Ok(())
}

/// Funnel steps the crawl itself marks (spec section 11): a no-signup audit finishing, and the
/// first full crawl of a site that came from an audit finishing. Written in the finalize transaction, so each happens
/// exactly once, and not at all when finalize rolls back.
async fn record_funnel_event(
    tx: &mut Transaction<'_, Postgres>,
    crawl_id: Uuid,
    site_id: Uuid,
    report: &CrawlReport,
) -> Result<(), sqlx::Error> {
    let (trigger, source): (String, Option<String>) =
        sqlx::query_as("SELECT trigger::text, source FROM crawls WHERE id = $1")
            .bind(crawl_id)
            .fetch_one(&mut **tx)
            .await?;
    // Only a first crawl queued by unlocking an audit (`source = 'audit'`) or by an agent's
    // `start_monitoring` (`source = 'agent'`) is a funnel step; sites added directly never saw
    // the audit.
    let kind = match (trigger.as_str(), source.as_deref()) {
        ("quick", _) => EventKind::AuditFinished,
        ("first", Some("audit" | "agent")) => EventKind::FirstFullCrawl,
        _ => return Ok(()),
    };
    let account_id: Option<Uuid> = sqlx::query_scalar("SELECT account_id FROM sites WHERE id = $1")
        .bind(site_id)
        .fetch_one(&mut **tx)
        .await?;
    events::record(
        &mut **tx,
        kind,
        account_id,
        Some(site_id),
        Some(json!({
            "crawl_id": crawl_id,
            "score": report.health_score,
            // Agent audits and agent-added sites have their own funnel row.
            "source": source,
        })),
    )
    .await
}

fn build_summary(out: &CrawlOutput, report: &CrawlReport) -> serde_json::Value {
    let mut summary = json!({
        "stop_reason": out.stop,
        "report_summary": report.summary,
        "counts": report.counts,
        // The highest check ID this crawl ran, so a comparison with a later crawl can tell a
        // check added since then (new to this crawl) from one that started failing.
        "checks_through": CheckId::LAST.bit(),
    });
    // What the site policy leaves out of the score; absent without one, as before policies.
    if !report.excluded.is_empty() {
        summary["excluded"] =
            serde_json::to_value(&report.excluded).expect("counts always serialize");
    }
    summary
}

async fn insert_site_files(
    tx: &mut Transaction<'_, Postgres>,
    crawl_id: Uuid,
    site_id: Uuid,
    out: &CrawlOutput,
) -> Result<(), sqlx::Error> {
    let (robots_status, robots_body, robots_hash) = match &out.robots {
        Some(r) => (
            Some(r.status as i16),
            Some(r.body.clone()),
            Some(hash::to_db(r.hash)),
        ),
        None => (None, None, None),
    };
    // The sitemaps as a tree, each file's URLs classified against the pages (see `sitemaps`).
    let tree = SitemapTree::build(&out.sitemap_files, &out.pages);
    sqlx::query(
        "INSERT INTO site_files (crawl_id, site_id, robots_status, robots_body, robots_hash, \
         sitemap_url_count, sitemap_hash, sitemap_tree) VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
    )
    .bind(crawl_id)
    .bind(site_id)
    .bind(robots_status)
    .bind(robots_body)
    .bind(robots_hash)
    .bind(out.sitemap.url_count as i32)
    .bind(hash::to_db(out.sitemap.hash))
    .bind(sqlx::types::Json(&tree))
    .execute(&mut **tx)
    .await?;
    Ok(())
}

pub(crate) async fn insert_changes(
    tx: &mut Transaction<'_, Postgres>,
    crawl_id: Uuid,
    site_id: Uuid,
    changes: &[Change],
) -> Result<(), sqlx::Error> {
    for c in changes {
        sqlx::query(
            "INSERT INTO changes (crawl_id, site_id, kind, severity, url, before_value, after_value) \
             VALUES ($1, $2, $3::change_kind, $4::severity, $5, $6, $7)",
        )
        .bind(crawl_id)
        .bind(site_id)
        .bind(enum_slug(&c.kind))
        .bind(enum_slug(&c.severity))
        .bind(c.url.as_ref().map(|u| u.as_str()))
        .bind(&c.before)
        .bind(&c.after)
        .execute(&mut **tx)
        .await?;
    }
    Ok(())
}

/// One `send_alert` planning job for the crawl when it recorded any change. The planner (the
/// worker's `plan_alert`) matches the changes against the site's rules, so a crawl with 400
/// changes is still one job. A no-signup audit never alerts: nobody has subscribed to it.
pub(crate) async fn enqueue_alert_job(
    tx: &mut Transaction<'_, Postgres>,
    crawl_id: Uuid,
    any_changes: bool,
) -> Result<(), sqlx::Error> {
    if !any_changes {
        return Ok(());
    }
    sqlx::query(
        "INSERT INTO jobs (kind, payload) \
         SELECT 'send_alert', jsonb_build_object('crawl_id', c.id) \
         FROM crawls c WHERE c.id = $1 AND c.trigger <> 'quick'",
    )
    .bind(crawl_id)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

async fn copy_pages(
    tx: &mut Transaction<'_, Postgres>,
    crawl_id: Uuid,
    site_id: Uuid,
    pages: &[PageRecord],
) -> Result<(), sqlx::Error> {
    if pages.is_empty() {
        return Ok(());
    }
    let mut copy = tx
        .copy_in_raw(&format!(
            "COPY pages (crawl_id, site_id, url, url_hash, status, redirect_chain, response_ms, \
             size_bytes, content_type, depth, in_sitemap, indexability, title, \
             meta_description, meta_robots, x_robots_tag, canonical, hreflang, h1, h2, \
             word_count, content_hash, images_missing_alt, og, jsonld_status, mixed_content, \
             inlinks, outlinks_internal, outlinks_external, {}, key_hash, redirect_target, \
             ai_meta, page_flags, structured, rich_found, rich_eligible, content_simhash, a11y) \
             FROM STDIN WITH (FORMAT text)",
            crate::issues::columns(""),
        ))
        .await?;

    let mut buf = String::new();
    for (i, p) in pages.iter().enumerate() {
        write_page_row(&mut buf, crawl_id, site_id, p);
        if (i + 1) % COPY_BATCH == 0 {
            copy.send(buf.as_bytes()).await?;
            buf.clear();
        }
    }
    if !buf.is_empty() {
        copy.send(buf.as_bytes()).await?;
    }
    copy.finish().await?;
    Ok(())
}

async fn copy_inlinks(
    tx: &mut Transaction<'_, Postgres>,
    crawl_id: Uuid,
    out: &CrawlOutput,
    report: &CrawlReport,
) -> Result<(), sqlx::Error> {
    let mut seen: HashSet<(u32, u32)> = HashSet::new();
    let mut rows: Vec<(u64, String, Option<String>, bool)> = Vec::new();

    for sample in &report.inlink_samples {
        let (Some(target_page), Some(source_page)) = (
            out.pages.get(sample.target as usize),
            out.pages.get(sample.source as usize),
        ) else {
            continue;
        };
        seen.insert((sample.target, sample.source));
        rows.push((
            target_page.url_hash,
            source_page.url.to_string(),
            Some(sample.anchor.clone()),
            sample.nofollow,
        ));
    }

    for edge in &out.links.edges {
        let Some(target_page) = out.pages.get(edge.to as usize) else {
            continue;
        };
        let broken_or_redirect = matches!(
            target_page.indexability,
            Indexability::ClientError | Indexability::ServerError | Indexability::Redirected
        );
        if !broken_or_redirect || seen.contains(&(edge.to, edge.from)) {
            continue;
        }
        let Some(source_page) = out.pages.get(edge.from as usize) else {
            continue;
        };
        seen.insert((edge.to, edge.from));
        rows.push((
            target_page.url_hash,
            source_page.url.to_string(),
            Some(out.links.anchor(edge).to_string()),
            edge.nofollow,
        ));
    }

    if rows.is_empty() {
        return Ok(());
    }

    let mut copy = tx
        .copy_in_raw(
            "COPY inlinks (crawl_id, target_url_hash, from_url, anchor_text, nofollow) \
             FROM STDIN WITH (FORMAT text)",
        )
        .await?;
    let mut buf = String::new();
    for (i, (target_hash, from_url, anchor, nofollow)) in rows.into_iter().enumerate() {
        buf.push_str(&crawl_id.to_string());
        buf.push('\t');
        buf.push_str(&hash::to_db(target_hash).to_string());
        buf.push('\t');
        buf.push_str(&escape(&from_url));
        buf.push('\t');
        buf.push_str(&field_opt(anchor.as_deref()));
        buf.push('\t');
        buf.push_str(if nofollow { "t" } else { "f" });
        buf.push('\n');
        if (i + 1) % COPY_BATCH == 0 {
            copy.send(buf.as_bytes()).await?;
            buf.clear();
        }
    }
    if !buf.is_empty() {
        copy.send(buf.as_bytes()).await?;
    }
    copy.finish().await?;
    Ok(())
}

/// The most `broken_targets` rows one crawl stores: a dead footer link on a large site would
/// otherwise write a row per page. The page bits still mark every affected page.
const MAX_BROKEN_TARGET_ROWS: usize = 20_000;

async fn copy_broken_targets(
    tx: &mut Transaction<'_, Postgres>,
    crawl_id: Uuid,
    out: &CrawlOutput,
) -> Result<(), sqlx::Error> {
    if out.outbound.broken.is_empty() {
        return Ok(());
    }
    let mut copy = tx
        .copy_in_raw(
            "COPY broken_targets (crawl_id, from_url_hash, kind, status, target_url) \
             FROM STDIN WITH (FORMAT text)",
        )
        .await?;
    let mut buf = String::new();
    let mut rows = 0usize;
    'targets: for target in &out.outbound.broken {
        for &from in &target.from {
            let Some(page) = out.pages.get(from as usize) else {
                continue;
            };
            if rows >= MAX_BROKEN_TARGET_ROWS {
                break 'targets;
            }
            rows += 1;
            buf.push_str(&crawl_id.to_string());
            buf.push('\t');
            buf.push_str(&hash::to_db(page.url_hash).to_string());
            buf.push('\t');
            buf.push_str(target.kind.slug());
            buf.push('\t');
            buf.push_str(&target.status.to_string());
            buf.push('\t');
            buf.push_str(&escape(target.url.as_str()));
            buf.push('\n');
            if rows.is_multiple_of(COPY_BATCH) {
                copy.send(buf.as_bytes()).await?;
                buf.clear();
            }
        }
    }
    if !buf.is_empty() {
        copy.send(buf.as_bytes()).await?;
    }
    copy.finish().await?;
    Ok(())
}

async fn copy_structured_items(
    tx: &mut Transaction<'_, Postgres>,
    crawl_id: Uuid,
    out: &CrawlOutput,
) -> Result<(), sqlx::Error> {
    if out.structured.items.is_empty() {
        return Ok(());
    }
    let mut copy = tx
        .copy_in_raw(
            "COPY structured_items (crawl_id, from_url_hash, position, format, types, features, \
             eligible, problems, more_problems) FROM STDIN WITH (FORMAT text)",
        )
        .await?;
    let mut buf = String::new();
    let mut last_page = None;
    let mut position = 0i16;
    for (n, (page, item)) in out.structured.iter().enumerate() {
        let Some(p) = out.pages.get(page as usize) else {
            continue;
        };
        position = if last_page == Some(page) {
            position.saturating_add(1)
        } else {
            0
        };
        last_page = Some(page);
        // The names in it are cut and cleaned of control characters by the extractor, so jsonb
        // never sees a `\u0000`.
        let problems = serde_json::to_string(&item.problems).expect("problems always serialize");
        let cols = [
            crawl_id.to_string(),
            hash::to_db(p.url_hash).to_string(),
            position.to_string(),
            item.format.slug().to_owned(),
            escape(&item.types),
            (item.features as i32).to_string(),
            (item.eligible as i32).to_string(),
            escape(&problems),
            i16::try_from(item.more).unwrap_or(i16::MAX).to_string(),
        ];
        buf.push_str(&cols.join("\t"));
        buf.push('\n');
        if (n + 1) % COPY_BATCH == 0 {
            copy.send(buf.as_bytes()).await?;
            buf.clear();
        }
    }
    if !buf.is_empty() {
        copy.send(buf.as_bytes()).await?;
    }
    copy.finish().await?;
    Ok(())
}

fn write_page_row(buf: &mut String, crawl_id: Uuid, site_id: Uuid, p: &PageRecord) {
    let fields = &p.fields;
    let [issues, issues_64, issues_128, issues_192] = crate::issues::to_db(p.issues);
    let cols: [String; 42] = [
        crawl_id.to_string(),
        site_id.to_string(),
        escape(p.url.as_str()),
        hash::to_db(p.url_hash).to_string(),
        p.status.to_string(),
        escape_json(&p.redirect_chain),
        p.response_ms.to_string(),
        p.size_bytes.to_string(),
        field_opt(p.content_type.as_deref()),
        field_opt_num(p.depth),
        bool_field(p.in_sitemap),
        enum_slug(&p.indexability),
        field_opt(fields.title.as_deref()),
        field_opt(fields.meta_description.as_deref()),
        field_opt(fields.meta_robots.as_deref()),
        field_opt(fields.x_robots_tag.as_deref()),
        field_opt(fields.canonical.as_ref().map(|u| u.as_str())),
        escape_json(&fields.hreflang),
        escape_json(&fields.h1),
        escape_json(&fields.h2),
        fields.word_count.to_string(),
        hash::to_db(fields.content_hash).to_string(),
        fields.images_missing_alt.to_string(),
        escape_json(&fields.og),
        escape_json(&fields.jsonld),
        fields.mixed_content.to_string(),
        p.inlinks.to_string(),
        p.outlinks_internal.to_string(),
        p.outlinks_external.to_string(),
        issues.to_string(),
        issues_64.to_string(),
        issues_128.to_string(),
        issues_192.to_string(),
        hash::to_db(p.key_hash).to_string(),
        field_opt(p.redirect_target.as_ref().map(|u| u.as_str())),
        // NULL for the many pages with no AI markup, so the column costs nothing there.
        if fields.ai.is_empty() {
            "\\N".to_string()
        } else {
            escape_json(&without_nul(&fields.ai))
        },
        // The flags as a signed 32-bit integer; only the low bits are in use.
        (fields.flags.bits() as i32).to_string(),
        fields.structured.packed().to_string(),
        (fields.structured.features as i32).to_string(),
        (fields.structured.eligible as i32).to_string(),
        field_opt_num(fields.content_simhash.map(hash::to_db)),
        // NULL for a page with no accessibility problem found, and for non-HTML pages.
        if fields.a11y.is_empty() {
            "\\N".to_string()
        } else {
            escape_json(&fields.a11y)
        },
    ];
    buf.push_str(&cols.join("\t"));
    buf.push('\n');
}

/// `\N` is the `COPY` TEXT-format NULL marker; a real value is always backslash-escaped first,
/// so a literal two-character `\N` in data is never confused with it.
fn field_opt(v: Option<&str>) -> String {
    match v {
        Some(s) => escape(s),
        None => "\\N".to_string(),
    }
}

fn field_opt_num<T: ToString>(v: Option<T>) -> String {
    match v {
        Some(n) => n.to_string(),
        None => "\\N".to_string(),
    }
}

fn bool_field(b: bool) -> String {
    if b { "t".to_string() } else { "f".to_string() }
}

/// Escapes a value for `COPY ... WITH (FORMAT text)`: backslash, tab, newline and carriage
/// return need it; NUL is dropped outright since Postgres `text` data can never contain one
/// (and nothing upstream filters it — a NUL can reach here from malformed/binary content
/// mislabeled as `text/html`).
fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\0' => {}
            _ => out.push(c),
        }
    }
    out
}

/// jsonb rejects `\u0000`, which serde writes for a NUL byte in a meta value.
fn without_nul(ai: &AiMeta) -> AiMeta {
    let clean = |s: &str| s.replace('\0', "");
    AiMeta {
        bot_meta: ai
            .bot_meta
            .iter()
            .map(|(n, c)| (clean(n), clean(c)))
            .collect(),
        nosnippet_words: ai.nosnippet_words,
        tdm_reservation: ai.tdm_reservation.as_deref().map(clean),
        tdm_policy: ai.tdm_policy.as_deref().map(clean),
    }
}

fn escape_json<T: Serialize>(v: &T) -> String {
    escape(&serde_json::to_string(v).expect("value always serializes"))
}
