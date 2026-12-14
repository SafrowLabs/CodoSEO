//! `LocalBackend`: runs crawls directly against the crawler/checks/diff crates, with
//! no database. Running audits live in memory; finished ones are read back from the
//! `AuditCache`, so a backend restart still finds them (not expected to matter for
//! `codoseo mcp`'s process lifetime, but cheap to support).

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use codoseo_checks::{def, run_checks};
use codoseo_core::audit::{AUDIT_FORMAT_VERSION, Audit};
use codoseo_core::change::Change;
use codoseo_core::check::CheckId;
use codoseo_core::crawl::{AddressPolicy, CLI_USER_AGENT, CrawlConfig, CrawlLimits, Politeness};
use codoseo_core::output::StopReason;
use codoseo_core::page::PageRecord;
use codoseo_core::snapshot::Snapshot;
use codoseo_crawler::crawl::{crawl, inspect_page};
use codoseo_crawler::fetch::{FetchError, Fetcher, FetcherConfig, Hop};
use codoseo_crawler::llms::{PAGE_CHECK_DEADLINE, check_llms_txt};
use codoseo_crawler::probe::{DEFAULT_MIN_GAP, PAGE_PROBE_DEADLINE, probe_from_env, probe_page};
use codoseo_crawler::robots::fetch_robots;
use codoseo_diff::{diff, key_pages};
use codoseo_geo::eligibility::{Effect, engines, record_effect};
use codoseo_geo::findings::{FindingKind, findings};
use codoseo_geo::probe::{InconclusiveReason, ProbeReport, Verdict};
use codoseo_geo::report::{BotVerdict, RobotsDeclared, bot_verdicts};
use codoseo_geo::robots::{RobotsTxt, availability};
use url::Url;

use crate::backend::{Backend, BackendError};
use crate::cache::{AuditCache, CacheError};
use crate::types::{
    AccessibilitySummary, AiAccessReport, AiEngine, AiLlmsTxtReport, AiProbeReport, AiRobots,
    AuditHandle, AuditId, AuditState, AuditStatus, AuditSummary, FailingCheck, MAX_FAILING_CHECKS,
    RedirectReport, RobotsReport, UrlRow, rank_failing,
};

pub struct LocalBackend {
    cache: AuditCache,
    running: Arc<Mutex<HashMap<AuditId, Arc<Mutex<AuditState>>>>>,
}

impl LocalBackend {
    pub fn new(cache: AuditCache) -> LocalBackend {
        LocalBackend {
            cache,
            running: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// Distinguishes "no such audit" from a real I/O or corruption problem, so a
    /// corrupted cache file doesn't get reported as a typo'd id.
    fn load_finished(&self, id: &AuditId) -> Result<Audit, BackendError> {
        self.cache.load(id).map_err(|e| match e {
            CacheError::NotFound(id) => BackendError::AuditNotFound(id),
            other => BackendError::Other(format!("could not load the cached audit: {other}")),
        })
    }
}

impl Backend for LocalBackend {
    async fn audit(&self, url: Url, max_pages: u32) -> Result<AuditHandle, BackendError> {
        let id = AuditId::new();
        let state = Arc::new(Mutex::new(AuditState {
            id: id.clone(),
            status: AuditStatus::Running,
            progress: None,
            summary: None,
        }));
        self.running
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(id.clone(), Arc::clone(&state));

        let cache = self.cache.clone();
        let running = Arc::clone(&self.running);
        let task_id = id.clone();
        let cfg = CrawlConfig {
            start_url: url,
            limits: CrawlLimits {
                max_pages,
                ..CrawlLimits::default()
            },
            politeness: Politeness::default(),
            address_policy: AddressPolicy::AllowPrivate,
            user_agent: CLI_USER_AGENT.to_owned(),
            site_signals: true,
            extra_seeds: Vec::new(),
            settings: Default::default(),
            access: Default::default(),
        };
        let progress_state = Arc::clone(&state);
        tokio::spawn(async move {
            let result = crawl(cfg.clone(), move |p| {
                progress_state
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .progress = Some(p);
            })
            .await;
            // Resolved fully before taking the lock, so a concurrent `get_audit` never
            // observes `summary` set while `status` is still `Running` (or vice versa).
            let (status, summary) = match result {
                Ok(mut out) => {
                    let report = run_checks(&mut out);
                    // The same section `codoseo crawl` saves, under the default intent.
                    let ai_access = codoseo_geo::assess_with_defaults(&out);
                    let broken_targets = std::mem::take(&mut out.outbound.broken);
                    let audit = Audit {
                        broken_targets,
                        format_version: AUDIT_FORMAT_VERSION,
                        tool_version: env!("CARGO_PKG_VERSION").to_owned(),
                        created_at: now_secs(),
                        duration_ms: out.duration_ms,
                        start_url: cfg.start_url.clone(),
                        report,
                        snapshot: Snapshot::from_output_owned(out),
                        ai_access: Some(ai_access),
                        policy: None,
                    };
                    match cache.save(&task_id, &audit) {
                        Ok(()) => (AuditStatus::Done, Some(build_summary(&task_id, &audit))),
                        Err(e) => (
                            AuditStatus::Failed(format!("could not cache audit: {e}")),
                            None,
                        ),
                    }
                }
                Err(e) => (AuditStatus::Failed(e.to_string()), None),
            };
            let is_done = matches!(status, AuditStatus::Done);
            {
                let mut guard = state.lock().unwrap_or_else(|e| e.into_inner());
                guard.status = status;
                guard.summary = summary;
            }
            // A `Done` audit is now safely served from the cache (which correctly
            // reports no progress), so drop it here - otherwise a long-lived `codoseo
            // mcp` process accumulates one entry per audit forever. `Failed` audits
            // were never written to the cache, so they stay in memory; it's the only
            // record of why they failed.
            if is_done {
                running
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(&task_id);
            }
        });

        Ok(AuditHandle {
            id,
            status: AuditStatus::Running,
        })
    }

    async fn get_audit(&self, id: &AuditId) -> Result<AuditState, BackendError> {
        let running = {
            let map = self.running.lock().unwrap_or_else(|e| e.into_inner());
            map.get(id)
                .map(|s| s.lock().unwrap_or_else(|e| e.into_inner()).clone())
        };
        if let Some(state) = running {
            return Ok(state);
        }
        let audit = self.load_finished(id)?;
        Ok(AuditState {
            id: id.clone(),
            status: AuditStatus::Done,
            progress: None,
            summary: Some(build_summary(id, &audit)),
        })
    }

    async fn issue_urls(
        &self,
        id: &AuditId,
        check: CheckId,
        limit: u32,
        offset: u32,
    ) -> Result<Vec<UrlRow>, BackendError> {
        let audit = self.load_finished(id)?;
        Ok(audit
            .snapshot
            .pages
            .iter()
            .filter(|p| p.issues.contains(check))
            .skip(offset as usize)
            .take(limit as usize)
            .map(|p| UrlRow {
                url: p.url.clone(),
                status: p.status,
                title: p.fields.title.clone(),
                indexability: p.indexability,
            })
            .collect())
    }

    async fn page(&self, id: &AuditId, url: &Url) -> Result<PageRecord, BackendError> {
        let audit = self.load_finished(id)?;
        audit
            .snapshot
            .pages
            .into_iter()
            .find(|p| &p.url == url)
            .ok_or_else(|| BackendError::PageNotFound(url.to_string()))
    }

    async fn check_page(&self, url: Url) -> Result<PageRecord, BackendError> {
        let cfg = CrawlConfig {
            start_url: url,
            limits: CrawlLimits::default(),
            politeness: Politeness::default(),
            address_policy: AddressPolicy::AllowPrivate,
            user_agent: CLI_USER_AGENT.to_owned(),
            site_signals: true,
            extra_seeds: Vec::new(),
            settings: Default::default(),
            access: Default::default(),
        };
        let mut page = inspect_page(&cfg)
            .await
            .map_err(|e| BackendError::Fetch(e.to_string()))?;
        codoseo_checks::check_page(&mut page);
        Ok(page)
    }

    async fn check_robots(
        &self,
        url: Url,
        path: Option<String>,
    ) -> Result<RobotsReport, BackendError> {
        let fetcher = Fetcher::new(FetcherConfig::new(AddressPolicy::AllowPrivate))
            .map_err(|e| BackendError::Fetch(e.to_string()))?;
        let (rules, file) = fetch_robots(&fetcher, &url)
            .await
            .map_err(|e| BackendError::Fetch(e.to_string()))?;
        let path = path.unwrap_or_else(|| url.path().to_owned());
        Ok(RobotsReport {
            status: file.status,
            allowed: rules.allowed(&path),
            path,
            crawl_delay_secs: rules.crawl_delay().map(|d| d.as_secs_f64()),
            sitemaps: rules.sitemaps().to_vec(),
        })
    }

    async fn check_ai_access(&self, url: Url) -> Result<AiAccessReport, BackendError> {
        let fetcher = Fetcher::new(FetcherConfig::new(AddressPolicy::AllowPrivate))
            .map_err(|e| BackendError::Fetch(e.to_string()))?;
        let (_, file) = fetch_robots(&fetcher, &url)
            .await
            .map_err(|e| BackendError::Fetch(e.to_string()))?;
        // The path the verdicts are for includes the query, as robots.txt patterns see it.
        let path = match url.query() {
            Some(q) => format!("{}?{q}", url.path()),
            None => url.path().to_owned(),
        };
        let parsed = RobotsTxt::from_response(Some(file.status), file.body.as_bytes());
        let (bots, declared) = match &parsed {
            Some(txt) => (bot_verdicts(txt, &path), RobotsDeclared::of(txt)),
            None => (Vec::new(), RobotsDeclared::default()),
        };

        // A page that cannot be fetched still gets the robots answer; only the engines are empty.
        let cfg = CrawlConfig {
            start_url: url.clone(),
            limits: CrawlLimits::default(),
            politeness: Politeness::default(),
            address_policy: AddressPolicy::AllowPrivate,
            user_agent: CLI_USER_AGENT.to_owned(),
            site_signals: true,
            extra_seeds: Vec::new(),
            settings: Default::default(),
            access: Default::default(),
        };
        let page = inspect_page(&cfg).await.ok();
        let engines: Vec<AiEngine> = page
            .iter()
            .flat_map(|p| {
                engines().iter().filter_map(move |e| {
                    record_effect(e, p).map(|(effect, causes)| AiEngine {
                        id: e.id,
                        name: e.name.to_owned(),
                        effect,
                        causes,
                        note: e.note().map(str::to_owned),
                    })
                })
            })
            .collect();

        let content = page
            .as_ref()
            .and_then(|p| codoseo_geo::content::raw_content(0, p));
        let mut summary = ai_access_summary(&path, file.status, parsed.is_some(), &bots, &engines);
        if let Some(c) = content.as_ref().filter(|c| c.verdict.is_shell()) {
            summary.push_str(&format!(
                " In the HTML as served (before JavaScript runs) the page has {} words and looks like an empty app shell; AI crawlers like GPTBot, ClaudeBot and PerplexityBot don't run JavaScript.",
                c.words
            ));
        }
        Ok(AiAccessReport {
            url: url.to_string(),
            path,
            summary,
            robots: AiRobots {
                status: file.status,
                availability: availability(Some(file.status)),
            },
            bots,
            declared,
            engines,
            page_status: page.map(|p| p.status),
            content,
        })
    }

    async fn check_llms_txt(&self, url: Url) -> Result<AiLlmsTxtReport, BackendError> {
        let found = check_llms_txt(
            &url,
            AddressPolicy::AllowPrivate,
            CrawlLimits::default().llms_link_checks,
            PAGE_CHECK_DEADLINE,
        )
        .await
        .map_err(BackendError::Other)?;
        let report = codoseo_geo::llms::assess(&found.fetch, false);
        Ok(AiLlmsTxtReport {
            url: found.url,
            informational: true,
            summary: report.summary(),
            report,
        })
    }

    async fn probe_ai_fetch(
        &self,
        url: Url,
        bots: Option<Vec<String>>,
    ) -> Result<AiProbeReport, BackendError> {
        // Local, like the other tools: private and internal addresses are allowed.
        let probed = probe_page(
            &url,
            bots.as_deref(),
            AddressPolicy::AllowPrivate,
            &probe_from_env(),
            DEFAULT_MIN_GAP,
            PAGE_PROBE_DEADLINE,
        )
        .await
        .map_err(BackendError::Other)?;
        let found = findings(&probed.report, &codoseo_geo::Intent::default())
            .into_iter()
            .filter(|f| f.kind == FindingKind::FetchBlocked)
            .collect::<Vec<_>>();
        let remedies =
            codoseo_geo::remedy::finding_remedies(probed.page_url(), &probed.report, &found);
        let page = probed.page_url().to_owned();
        Ok(AiProbeReport {
            summary: probe_summary(&page, probed.probes()),
            url: page,
            report: probed.probes().clone(),
            pages: probed
                .report
                .important
                .iter()
                .map(|u| u.url.clone())
                .collect(),
            findings: found,
            remedies,
        })
    }

    async fn check_redirects(&self, url: Url) -> Result<RedirectReport, BackendError> {
        let fetcher = Fetcher::new(FetcherConfig::new(AddressPolicy::AllowPrivate))
            .map_err(|e| BackendError::Fetch(e.to_string()))?;
        match fetcher.fetch(&url).await {
            Ok(res) => Ok(RedirectReport {
                hops: hops(res.chain),
                final_status: Some(res.status),
                final_url: Some(res.final_url),
                problem: None,
            }),
            Err(FetchError::RedirectLoop { chain }) => Ok(settled_not(chain, "redirect_loop")),
            Err(FetchError::TooManyRedirects { chain }) => {
                Ok(settled_not(chain, "too_many_redirects"))
            }
            Err(e) => Err(BackendError::Fetch(e.to_string())),
        }
    }

    async fn compare(&self, a: &AuditId, b: &AuditId) -> Result<Vec<Change>, BackendError> {
        let before = self.load_finished(a)?;
        let after = self.load_finished(b)?;
        let key = key_pages(&before.snapshot, &HashSet::new());
        Ok(diff(&before.snapshot, &after.snapshot, &key))
    }
}

/// A few lines an agent can relay: who is blocked and which engines the page is held back from.
fn ai_access_summary(
    path: &str,
    robots_status: u16,
    has_verdicts: bool,
    bots: &[BotVerdict],
    engines: &[AiEngine],
) -> String {
    if !has_verdicts {
        return format!(
            "robots.txt answered HTTP {robots_status}, so crawlers are told to stay away for now; \
             no per-bot verdicts."
        );
    }
    let blocked: Vec<&str> = bots
        .iter()
        .filter(|b| !b.allowed)
        .map(|b| b.token.as_str())
        .collect();
    let mut text = if blocked.is_empty() {
        format!(
            "robots.txt allows all {} known AI bots on {path}.",
            bots.len()
        )
    } else {
        format!(
            "robots.txt blocks {} of {} known AI bots on {path}: {}.",
            blocked.len(),
            bots.len(),
            blocked.join(", ")
        )
    };
    let held: Vec<&str> = engines
        .iter()
        .filter(|e| e.effect != Effect::Eligible)
        .map(|e| e.name.as_str())
        .collect();
    if !held.is_empty() {
        text.push_str(&format!(
            " The page's own controls limit or exclude it in: {}.",
            held.join(", ")
        ));
    }
    text
}

/// One line for `probe_ai_fetch`, starting "Synthetic check:": which bots the page treats worse
/// than CodoSEObot and how, and how many got the same page.
fn probe_summary(url: &str, r: &ProbeReport) -> String {
    let Some(page) = r.urls.first() else {
        return format!("Synthetic check: nothing was probed on {url}.");
    };
    let results = &page.results;
    if !results.is_empty()
        && results.iter().all(|x| {
            matches!(
                x.verdict,
                Verdict::Inconclusive {
                    reason: InconclusiveReason::BaselineFailed
                        | InconclusiveReason::BaselineChallenged
                }
            )
        })
    {
        let got = match (page.baseline.status, &page.baseline.challenge) {
            (_, Some(c)) => format!("a {} challenge", c.vendor.label()),
            (Some(s), None) => format!("HTTP {s} without an HTML page"),
            (None, None) => "no response".to_owned(),
        };
        return format!(
            "Synthetic check: CodoSEObot itself got {got} on {url}, so there is nothing to compare \
             the AI bots with."
        );
    }
    let worse: Vec<String> = results
        .iter()
        .filter(|x| x.verdict.is_positive())
        .map(|x| format!("{} ({})", x.token, verdict_words(&x.verdict)))
        .collect();
    let count = |f: fn(&Verdict) -> bool| results.iter().filter(|x| f(&x.verdict)).count();
    let same = count(|v| *v == Verdict::Same);
    let robots = count(|v| *v == Verdict::SkippedRobots);
    let unsure = count(|v| matches!(v, Verdict::Inconclusive { .. }));
    let mut text = if worse.is_empty() {
        format!(
            "Synthetic check: all {same} AI bots probed on {url} got the same page as CodoSEObot."
        )
    } else {
        format!(
            "Synthetic check: {} of {} AI bots probed on {url} were treated worse than CodoSEObot: {}.",
            worse.len(),
            results.len(),
            worse.join(", ")
        )
    };
    if !worse.is_empty() && same > 0 {
        text.push_str(&format!(" {same} got the same page."));
    }
    if robots > 0 {
        text.push_str(&format!(
            " {robots} not requested: robots.txt disallows them."
        ));
    }
    if unsure > 0 {
        text.push_str(&format!(" {unsure} inconclusive."));
    }
    text.push_str(
        " The requests came from this machine with each bot's documented user agent; real bots \
         come from their own addresses and may be treated differently.",
    );
    text
}

fn verdict_words(v: &Verdict) -> String {
    match v {
        Verdict::Blocked { status: Some(s) } => format!("blocked, HTTP {s}"),
        Verdict::Blocked { status: None } => "connection dropped".to_owned(),
        Verdict::Challenged { vendor } => format!("{} challenge", vendor.label()),
        Verdict::Diverted { to } => format!("redirected to {to}"),
        Verdict::Degraded => "a different, smaller page".to_owned(),
        Verdict::Throttled => "rate limited".to_owned(),
        Verdict::Same | Verdict::Inconclusive { .. } | Verdict::SkippedRobots => String::new(),
    }
}

fn hops(chain: Vec<Hop>) -> Vec<(u16, Url)> {
    chain.into_iter().map(|h| (h.status, h.url)).collect()
}

fn settled_not(chain: Vec<Hop>, problem: &str) -> RedirectReport {
    RedirectReport {
        hops: hops(chain),
        final_status: None,
        final_url: None,
        problem: Some(problem.to_owned()),
    }
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// A stop reason as a stable machine name, for callers that branch on it.
pub fn stop_reason_code(stop: &StopReason) -> &'static str {
    match stop {
        StopReason::Completed => "completed",
        StopReason::PageLimit => "page_limit",
        StopReason::TimeLimit => "time_limit",
        StopReason::SizeLimit => "size_limit",
        StopReason::Unreachable(_) => "unreachable",
        StopReason::Blocked(_) => "blocked",
        StopReason::RobotsBlocked => "robots_blocked",
    }
}

/// A stop reason in the words summaries use.
pub fn stop_reason_words(stop: &StopReason) -> String {
    match stop {
        StopReason::Completed => "completed".to_owned(),
        StopReason::PageLimit => "page limit reached".to_owned(),
        StopReason::TimeLimit => "time limit reached".to_owned(),
        StopReason::SizeLimit => {
            "stopped early: the site sent far more data per page than a normal \
                                  site; the pages crawled so far are kept"
                .to_owned()
        }
        StopReason::Unreachable(why) => format!("site unreachable: {why}"),
        StopReason::Blocked(why) => format!("crawler blocked: {why}"),
        StopReason::RobotsBlocked => "blocked by robots.txt".to_owned(),
    }
}

/// Built from a saved [`Audit`], so a freshly finished crawl and one reloaded from the
/// cache (after a restart) produce the same summary shape.
fn build_summary(id: &AuditId, audit: &Audit) -> AuditSummary {
    let ranked = rank_failing(audit.report.counts.iter().copied());
    let total = ranked.len();
    // A saved audit judged under a policy names its checks with the policy's thresholds.
    let thresholds = audit
        .policy
        .as_ref()
        .and_then(|p| p.get("policy"))
        .map_or(codoseo_checks::Thresholds::DEFAULT, |v| {
            codoseo_policy::SitePolicy::from_json_lenient(v.clone()).thresholds()
        });
    let failing_checks = ranked
        .iter()
        .take(MAX_FAILING_CHECKS)
        .map(|&(check, count)| {
            let d = def(check);
            let example_urls = audit
                .snapshot
                .pages
                .iter()
                .filter(|p| p.issues.contains(check))
                .take(3)
                .map(|p| p.url.clone())
                .collect();
            FailingCheck {
                check,
                title: codoseo_checks::title_for(check, &thresholds).into_owned(),
                severity: d.severity,
                count,
                example_urls,
            }
        })
        .collect();
    AuditSummary {
        audit_id: id.clone(),
        start_url: audit.start_url.clone(),
        health_score: audit.report.health_score,
        checks_passed: audit.report.checks_passed,
        checks_total: audit.report.checks_total,
        pages_crawled: audit.snapshot.pages.len() as u32,
        stop_reason: stop_reason_words(&audit.snapshot.stop),
        failing_checks,
        more_failing_checks: (total.saturating_sub(MAX_FAILING_CHECKS)) as u16,
        accessibility: Some(AccessibilitySummary::from_counts(
            &audit.report.counts,
            audit.snapshot.pages.len() as u32,
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use codoseo_testkit::SiteBuilder;

    fn backend() -> (LocalBackend, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let backend = LocalBackend::new(AuditCache::new(dir.path().to_owned()));
        (backend, dir)
    }

    /// Polls `get_audit` until the fixture crawl (a handful of localhost pages) finishes.
    async fn audit_fast(backend: &LocalBackend, url: Url) -> AuditId {
        let handle = backend.audit(url, 50).await.unwrap();
        // Up to 5 seconds: a crawl is polite even to localhost.
        for _ in 0..500 {
            let state = backend.get_audit(&handle.id).await.unwrap();
            match state.status {
                AuditStatus::Done => return handle.id,
                AuditStatus::Failed(why) => panic!("audit failed: {why}"),
                AuditStatus::Running => {
                    tokio::time::sleep(std::time::Duration::from_millis(10)).await
                }
            }
        }
        panic!("audit did not finish in time");
    }

    #[tokio::test]
    async fn audit_reaches_done_and_matches_the_cached_file() {
        let site = SiteBuilder::new()
            .html("/", "Home", &["/missing-title"])
            .page(
                "/missing-title",
                codoseo_testkit::Page::html("<html><body>no title here</body></html>"),
            )
            .start()
            .await;
        let (backend, _dir) = backend();
        let id = audit_fast(&backend, site.url("/")).await;

        let state = backend.get_audit(&id).await.unwrap();
        assert_eq!(state.status, AuditStatus::Done);
        let summary = state.summary.unwrap();
        assert_eq!(summary.pages_crawled, 2);
        assert!(
            summary
                .failing_checks
                .iter()
                .any(|f| f.check == CheckId::TitleMissing)
        );
    }

    /// `audit_site` saves the AI access section `codoseo crawl` saves: the same report and
    /// findings, under the default intent.
    #[tokio::test]
    async fn a_cached_audit_keeps_the_ai_access_section_the_cli_writes() {
        let site = SiteBuilder::new()
            .robots(
                200,
                "User-agent: *\nAllow: /\n\nUser-agent: OAI-SearchBot\nDisallow: /\n",
            )
            .html("/", "Home", &["/about"])
            .html("/about", "About", &[])
            .start()
            .await;
        let (backend, _dir) = backend();
        let id = audit_fast(&backend, site.url("/")).await;
        let audit = backend.cache.load(&id).unwrap();
        let section = audit.ai_access.expect("an ai_access section");
        assert_eq!(
            section["report"]["important"].as_array().map(Vec::len),
            Some(2)
        );
        let kinds: Vec<&str> = section["findings"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|f| f["kind"].as_str())
            .collect();
        // With the advisory ones the fixture raises: no Content-Signal, no Markdown version.
        assert_eq!(
            kinds,
            [
                "bots_blocked",
                "content_signals_missing",
                "markdown_unavailable"
            ],
            "{section}"
        );
        // The cached audit has the fix for each finding, as `codoseo crawl` writes it.
        let remedies = section["remedies"].as_array().expect("remedies");
        assert_eq!(remedies.len(), 3);
        assert_eq!(remedies[0]["kind"], "bots_blocked");
        assert!(
            remedies[0]["fix"]
                .as_str()
                .unwrap()
                .contains("OAI-SearchBot")
        );
    }

    /// The AI findings the audit saves are not checks: the same pages score the same with a
    /// robots.txt that shuts an AI bot out and with one that does not.
    #[tokio::test]
    async fn ai_findings_do_not_move_the_audit_health_score() {
        let build = |robots: &'static str| async move {
            SiteBuilder::new()
                .robots(200, robots)
                .html("/", "Home", &["/about"])
                .html("/about", "About", &[])
                .start()
                .await
        };
        let open = build("User-agent: *\nAllow: /\n").await;
        let blocked =
            build("User-agent: *\nAllow: /\n\nUser-agent: OAI-SearchBot\nDisallow: /\n").await;
        let (backend, _dir) = backend();
        let mut scores = Vec::new();
        let mut finding_counts = Vec::new();
        for site in [&open, &blocked] {
            let id = audit_fast(&backend, site.url("/")).await;
            scores.push(
                backend
                    .get_audit(&id)
                    .await
                    .unwrap()
                    .summary
                    .unwrap()
                    .health_score,
            );
            let section = backend.cache.load(&id).unwrap().ai_access.unwrap();
            // Leaving out the advisory findings both sites raise (Content Signals, Markdown).
            finding_counts.push(
                section["findings"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .filter(|f| {
                        !matches!(
                            f["kind"].as_str(),
                            Some("content_signals_missing" | "markdown_unavailable")
                        )
                    })
                    .count(),
            );
        }
        assert_eq!(
            finding_counts,
            [0, 1],
            "only the blocked site has an AI finding"
        );
        assert_eq!(scores[0], scores[1]);
    }

    /// A `Done` audit must stop being served from the in-memory map once it's cached:
    /// otherwise `progress` never gets cleared (it would still hold the last `Running`
    /// value forever) and the map leaks one entry per audit for the life of the process.
    #[tokio::test]
    async fn a_done_audit_is_evicted_from_memory_and_served_only_from_the_cache() {
        let site = SiteBuilder::new().html("/", "Home", &[]).start().await;
        let (backend, dir) = backend();
        let id = audit_fast(&backend, site.url("/")).await;

        let state = backend.get_audit(&id).await.unwrap();
        assert_eq!(
            state.progress, None,
            "a Done audit must not report stale progress"
        );

        // If the entry were still held in memory, deleting its cache file would have no
        // effect on get_audit; since it's evicted, deleting the file must make it 404.
        std::fs::remove_file(dir.path().join(format!("{}.json", id.0))).unwrap();
        let err = backend.get_audit(&id).await.unwrap_err();
        assert!(matches!(err, BackendError::AuditNotFound(_)));
    }

    #[tokio::test]
    async fn issue_urls_paginate_without_gaps_or_repeats() {
        let links: Vec<String> = (0..6).map(|i| format!("/no-title-{i}")).collect();
        let link_refs: Vec<&str> = links.iter().map(String::as_str).collect();
        let mut builder = SiteBuilder::new().html("/", "Home", &link_refs);
        for i in 0..6 {
            builder = builder.page(
                &format!("/no-title-{i}"),
                codoseo_testkit::Page::html("<html><body>no title</body></html>"),
            );
        }
        let site = builder.start().await;
        let (backend, _dir) = backend();
        let id = audit_fast(&backend, site.url("/")).await;

        let page1 = backend
            .issue_urls(&id, CheckId::TitleMissing, 4, 0)
            .await
            .unwrap();
        let page2 = backend
            .issue_urls(&id, CheckId::TitleMissing, 4, 4)
            .await
            .unwrap();
        assert_eq!(page1.len(), 4);
        assert_eq!(page2.len(), 2);
        let all: HashSet<_> = page1
            .iter()
            .chain(page2.iter())
            .map(|r| r.url.clone())
            .collect();
        assert_eq!(all.len(), 6, "no gaps or repeats across the two pages");
    }

    #[tokio::test]
    async fn page_errors_for_a_url_not_in_the_snapshot() {
        let site = SiteBuilder::new().html("/", "Home", &[]).start().await;
        let (backend, _dir) = backend();
        let id = audit_fast(&backend, site.url("/")).await;

        let err = backend
            .page(&id, &site.url("/not-crawled"))
            .await
            .unwrap_err();
        assert!(matches!(err, BackendError::PageNotFound(_)));
    }

    #[tokio::test]
    async fn check_page_matches_the_cli_check_commands_fields() {
        let site = SiteBuilder::new().html("/", "Hello", &[]).start().await;
        let (backend, _dir) = backend();
        let page = backend.check_page(site.url("/")).await.unwrap();
        assert_eq!(page.fields.title.as_deref(), Some("Hello"));
        assert_eq!(page.status, 200);
    }

    #[tokio::test]
    async fn check_robots_reports_disallow() {
        let site = SiteBuilder::new()
            .robots(200, "User-agent: *\nDisallow: /private\n")
            .start()
            .await;
        let (backend, _dir) = backend();
        let report = backend
            .check_robots(site.url("/"), Some("/private/page".to_owned()))
            .await
            .unwrap();
        assert!(!report.allowed);
    }

    #[tokio::test]
    async fn check_ai_access_reports_bots_declared_and_engines() {
        let site = SiteBuilder::new()
            .robots(
                200,
                "User-agent: GPTBot\nDisallow: /\n\nUser-agent: *\nAllow: /\nContent-Signal: ai-train=no\n",
            )
            .page(
                "/",
                codoseo_testkit::Page::html(
                    "<html><head><title>Home</title><meta name=\"robots\" content=\"noindex\"></head><body>hello</body></html>",
                ),
            )
            .start()
            .await;
        let (backend, _dir) = backend();
        let report = backend.check_ai_access(site.url("/")).await.unwrap();
        let gpt = report.bots.iter().find(|b| b.token == "GPTBot").unwrap();
        assert!(!gpt.allowed);
        assert_eq!(gpt.line, Some(2));
        let search = report
            .bots
            .iter()
            .find(|b| b.token == "OAI-SearchBot")
            .unwrap();
        assert!(search.allowed);
        assert_eq!(report.declared.content_signals.len(), 1);
        assert_eq!(report.page_status, Some(200));
        assert!(
            report
                .engines
                .iter()
                .any(|e| e.effect == codoseo_geo::eligibility::Effect::Excluded)
        );
        assert!(report.summary.contains("GPTBot"), "{}", report.summary);
    }

    #[tokio::test]
    async fn check_ai_access_reports_what_the_html_as_served_holds() {
        let shell = r#"<html><head><title>App</title></head><body><div id="root"></div><noscript>You need to enable JavaScript to run this app.</noscript><script src="/a.js"></script></body></html>"#;
        let site = SiteBuilder::new()
            .robots(200, "User-agent: *\nAllow: /\n")
            .page("/", codoseo_testkit::Page::html(shell))
            .page(
                "/real",
                codoseo_testkit::Page::html(&codoseo_testkit::html_page("Real page", &[])),
            )
            .start()
            .await;
        let (backend, _dir) = backend();
        let report = backend.check_ai_access(site.url("/")).await.unwrap();
        let content = report.content.clone().expect("content for an HTML page");
        assert_eq!(content.verdict, codoseo_geo::content::ContentVerdict::Shell);
        assert!(content.mount_empty && content.noscript_js);
        assert!(
            report.summary.contains("HTML as served"),
            "{}",
            report.summary
        );
        let json = serde_json::to_value(&report).unwrap();
        assert_eq!(json["content"]["verdict"], "shell");

        let real = backend.check_ai_access(site.url("/real")).await.unwrap();
        let content = real.content.expect("content");
        assert_ne!(content.verdict, codoseo_geo::content::ContentVerdict::Shell);
        assert!(!real.summary.contains("app shell"), "{}", real.summary);
    }

    #[tokio::test]
    async fn check_llms_txt_reads_the_file_and_says_when_there_is_none() {
        let file = "# Example\n\n> A site about examples.\n\n## Docs\n\n- [Start](/start): begin here\n- [Gone](/gone)\n";
        let site = SiteBuilder::new()
            .robots(200, "User-agent: *\nAllow: /\n")
            .html("/start", "Start page title for tests", &[])
            .page(
                "/llms.txt",
                codoseo_testkit::Page::html(file).header("content-type", "text/plain"),
            )
            .start()
            .await;
        let (backend, _dir) = backend();
        let report = backend.check_llms_txt(site.url("/anything")).await.unwrap();
        assert!(report.informational);
        assert!(report.url.ends_with("/llms.txt"));
        assert_eq!(report.report.state, codoseo_geo::llms::LlmsState::Available);
        assert!(report.report.adopted);
        assert_eq!(report.report.link_summary.checked, 2);
        assert_eq!(report.report.link_summary.failing, 1);
        assert!(
            report.summary.contains("Links: 2 checked, 1 failing"),
            "{}",
            report.summary
        );

        let none = SiteBuilder::new()
            .robots(200, "User-agent: *\nAllow: /\n")
            .start()
            .await;
        let report = backend.check_llms_txt(none.url("/")).await.unwrap();
        assert_eq!(report.report.state, codoseo_geo::llms::LlmsState::Absent);
        assert!(!report.report.adopted);
        assert!(
            report.summary.contains("nothing to fix"),
            "{}",
            report.summary
        );
    }

    #[tokio::test]
    async fn check_llms_txt_keeps_to_robots_txt() {
        let site = SiteBuilder::new()
            .robots(200, "User-agent: *\nDisallow: /llms.txt\n")
            .page("/llms.txt", codoseo_testkit::Page::html("# Example"))
            .start()
            .await;
        let (backend, _dir) = backend();
        let err = backend.check_llms_txt(site.url("/")).await.unwrap_err();
        assert!(err.to_string().contains("robots.txt"), "{err}");
        assert_eq!(site.path_hits("/llms.txt"), 0);
    }

    #[test]
    fn probe_summary_says_when_the_baseline_has_nothing_to_compare() {
        use codoseo_geo::probe::{ProbeFetch, ProbeResult, ProbedUrl};
        let inconclusive = Verdict::Inconclusive {
            reason: InconclusiveReason::BaselineFailed,
        };
        let report = ProbeReport {
            version: 1,
            synthetic: true,
            from: "hello@codoseo.com".to_owned(),
            bots: vec!["OAI-SearchBot".to_owned()],
            skipped_bots: Vec::new(),
            urls: vec![ProbedUrl {
                url: 0,
                baseline: ProbeFetch {
                    status: Some(503),
                    ..ProbeFetch::default()
                },
                results: vec![ProbeResult {
                    token: "OAI-SearchBot".to_owned(),
                    fetch: None,
                    verdict: inconclusive,
                }],
            }],
            stop: None,
            requests: 1,
        };
        let text = probe_summary("https://example.com/", &report);
        assert!(
            text.starts_with("Synthetic check: CodoSEObot itself got HTTP 503"),
            "{text}"
        );
    }

    #[tokio::test]
    async fn check_redirects_follows_hops() {
        let site = SiteBuilder::new()
            .page("/old", codoseo_testkit::Page::redirect(301, "/new"))
            .html("/new", "New", &[])
            .start()
            .await;
        let (backend, _dir) = backend();
        let report = backend.check_redirects(site.url("/old")).await.unwrap();
        assert_eq!(report.hops.len(), 1);
        assert_eq!(report.final_status, Some(200));
    }

    #[tokio::test]
    async fn compare_diffs_two_saved_audits() {
        let site = SiteBuilder::new().html("/", "Before", &[]).start().await;
        let (backend, _dir) = backend();
        let before = audit_fast(&backend, site.url("/")).await;
        let after = audit_fast(&backend, site.url("/")).await;

        let changes = backend.compare(&before, &after).await.unwrap();
        assert!(changes.is_empty(), "same page crawled twice has no changes");
    }
}
