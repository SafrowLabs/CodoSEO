//! `codoseo crawl`: crawl, check, report.

use std::io::{IsTerminal, Write};
use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use clap::Args;
use codoseo_core::access::{
    Access, BasicAuth, Credentials, CustomHeader, Secret, user_agent_problem,
};
use codoseo_core::audit::{AUDIT_FORMAT_VERSION, Audit};
use codoseo_core::crawl::{AddressPolicy, CLI_USER_AGENT, CrawlConfig, CrawlLimits, Politeness};
use codoseo_core::crawl_settings::{CrawlSettings, QueryParams};
use codoseo_core::output::CrawlOutput;
use codoseo_core::output::{Progress, StopReason};
use codoseo_core::pattern::PathPattern;
use codoseo_core::snapshot::Snapshot;
use codoseo_crawler::crawl::crawl;
use codoseo_crawler::preflight::AUTH_REJECTED_MSG;
use codoseo_crawler::probe::{ProbeConfig, probe_from_env, run_probes};
use codoseo_geo::probe::plan_probes;
use codoseo_geo::report::{AccessReport, build_report, important_urls};
use codoseo_geo::robots::RobotsTxt;
use codoseo_policy::SitePolicy;
use url::Url;

use super::gate::{Gate, judge, parse_gate, summary_lines};
use super::output::write_crawl;
use super::{CliError, CrawlFormat, EXIT_FAIL_ON, EXIT_OK, EXIT_RUNTIME, Outcome, open_output};
const MIN_RPS: u32 = 1;
const MAX_RPS: u32 = 50;
/// Pages `--probes` checks, and its budget and request cap: the self-hosted defaults.
const PROBE_URLS: usize = 5;
const PROBE_BUDGET: Duration = Duration::from_secs(180);
const PROBE_MAX_REQUESTS: u16 = 160;

#[derive(Debug, Args)]
pub struct CrawlArgs {
    /// The address to start from
    url: Url,
    /// Most pages to crawl
    #[arg(long, default_value_t = 500, value_parser = clap::value_parser!(u32).range(1..))]
    max_pages: u32,
    /// Longest crawl, in seconds
    #[arg(long, default_value_t = 600, value_parser = clap::value_parser!(u64).range(1..))]
    max_time: u64,
    /// Requests per second (1 to 50)
    #[arg(long, default_value_t = 5)]
    rps: u32,
    /// Never fetch URLs whose path matches this pattern; `*` matches anything, / included
    /// (repeatable or comma-separated): --exclude '/search,/cart/*'
    #[arg(long, value_name = "PATTERN", value_delimiter = ',')]
    exclude: Vec<String>,
    /// Only fetch URLs whose path matches one of these patterns (repeatable or comma-separated);
    /// the start address is always fetched: --include '/blog/*'
    #[arg(long, value_name = "PATTERN", value_delimiter = ',')]
    include: Vec<String>,
    /// Follow links at most N clicks from the start page (1 to 100); pages listed in the sitemap
    /// are still fetched
    #[arg(long, value_name = "N")]
    max_depth: Option<u16>,
    /// Drop this query parameter from every URL, so pages that differ only by it are one page
    /// (repeatable or comma-separated; utm_* matches every utm_ parameter)
    #[arg(
        long,
        value_name = "NAME",
        value_delimiter = ',',
        conflicts_with = "strip_all_params"
    )]
    strip_param: Vec<String>,
    /// Drop every query string from URLs
    #[arg(long)]
    strip_all_params: bool,
    /// Also crawl the hosts below the start host: blog.example.com when starting from
    /// example.com or www.example.com (each host's robots.txt is read first)
    #[arg(long)]
    subdomains: bool,
    #[arg(long, value_enum, default_value_t = CrawlFormat::Table)]
    format: CrawlFormat,
    /// Write the report to this file instead of stdout
    #[arg(short, long)]
    output: Option<PathBuf>,
    /// Exit with 1 when one of these fails (comma-separated or repeated): critical or warning (SEO
    /// checks at that severity or worse); geo (robots.txt failing, wanted bots blocked, nosnippet
    /// or noarchive, empty app shells); geo:critical|warning|notice; or an AI access finding kind
    /// such as bots_blocked or answers_restricted:nosnippet
    #[arg(long, value_delimiter = ',', value_parser = parse_gate)]
    fail_on: Vec<Gate>,
    /// A saved audit (`--format json`) from an earlier run: --fail-on then counts only what is
    /// new or worse since it, and SARIF marks each result's baselineState
    #[arg(long, value_name = "AUDIT.json")]
    baseline: Option<PathBuf>,
    /// Also write the report to FILE, in the format its extension names (.json, .sarif, .md,
    /// .csv, .txt); repeatable
    #[arg(long, value_name = "FILE")]
    save: Vec<PathBuf>,
    /// After the crawl, fetch up to 5 important pages as each AI search and user-triggered bot
    /// and compare with CodoSEObot (a synthetic check; off by default)
    #[arg(long)]
    probes: bool,
    /// Judge AI access under this site policy file's AI rules (default: ./codoseo.toml when
    /// there is one); the audit JSON keeps the file's hash and the policy report
    #[arg(long, value_name = "FILE", conflicts_with = "no_policy")]
    policy: Option<PathBuf>,
    /// Ignore ./codoseo.toml: judge AI access under the default intent
    #[arg(long)]
    no_policy: bool,
    /// HTTP basic auth for a site behind a password, as USER:PASS; sent only to the start host
    /// (and its www. twin, and subdomains with --subdomains), never to other sites. Read from
    /// CODOSEO_BASIC_AUTH when not given, to keep it out of your shell history
    #[arg(long, value_name = "USER:PASS")]
    basic_auth: Option<String>,
    /// A request header for the site, as 'Name: value' (repeatable, up to 5), such as a preview
    /// bypass token; sent only where --basic-auth is
    #[arg(long = "header", value_name = "NAME: VALUE")]
    headers: Vec<String>,
    /// Fetch the pages robots.txt disallows (a staging site that blocks every robot); robots.txt
    /// is still read, and the report still lists what it would block
    #[arg(long)]
    ignore_robots: bool,
    /// The user agent on the site's own hosts (other sites still see CodoSEObot)
    #[arg(long, value_name = "STRING")]
    user_agent: Option<String>,
}

impl CrawlArgs {
    /// The crawl settings the flags ask for, checked as the web form checks them.
    fn settings(&self) -> Result<CrawlSettings, String> {
        let patterns = |list: &[String]| -> Vec<PathPattern> {
            list.iter()
                .map(|p| p.trim())
                .filter(|p| !p.is_empty())
                .map(|p| PathPattern(p.to_owned()))
                .collect()
        };
        let query_params = if self.strip_all_params {
            QueryParams::StripAll
        } else if self.strip_param.is_empty() {
            QueryParams::Keep
        } else {
            QueryParams::Strip(
                self.strip_param
                    .iter()
                    .map(|n| n.trim().to_owned())
                    .filter(|n| !n.is_empty())
                    .collect(),
            )
        };
        let settings = CrawlSettings {
            exclude: patterns(&self.exclude),
            include: patterns(&self.include),
            max_depth: self.max_depth,
            query_params,
            subdomains: self.subdomains,
            // --rps sets the pace on the command line, up to 50.
            requests_per_sec: None,
        };
        settings.validate().map_err(|errors| {
            errors
                .iter()
                .map(|e| format!("--{}: {}", flag_of(e.field), e.message))
                .collect::<Vec<_>>()
                .join("\n")
        })?;
        Ok(settings)
    }

    /// The access settings the flags ask for (`--basic-auth`, else `CODOSEO_BASIC_AUTH`).
    fn access(&self) -> Result<Access, String> {
        self.access_with(std::env::var("CODOSEO_BASIC_AUTH").ok())
    }

    fn access_with(&self, env_auth: Option<String>) -> Result<Access, String> {
        let basic_auth = match self
            .basic_auth
            .clone()
            .or(env_auth.filter(|v| !v.is_empty()))
        {
            None => None,
            Some(pair) => {
                let (user, pass) = pair.split_once(':').ok_or(
                    "--basic-auth: write it as USER:PASS (CODOSEO_BASIC_AUTH takes the same form)",
                )?;
                Some(BasicAuth {
                    username: user.to_owned(),
                    password: Secret::new(pass),
                })
            }
        };
        let mut headers = Vec::new();
        for h in &self.headers {
            let (name, value) = h
                .split_once(':')
                .ok_or_else(|| "--header: write it as 'Name: value'".to_owned())?;
            headers.push(CustomHeader {
                name: name.trim().to_owned(),
                value: Secret::new(value.trim()),
            });
        }
        let credentials = Credentials {
            basic_auth,
            headers,
        };
        credentials.validate().map_err(|errors| {
            errors
                .iter()
                .map(|e| {
                    let flag = if e.field == "basic_auth" {
                        "basic-auth"
                    } else {
                        "header"
                    };
                    format!("--{flag}: {}", e.message)
                })
                .collect::<Vec<_>>()
                .join("\n")
        })?;
        if let Some(why) = self.user_agent.as_deref().and_then(user_agent_problem) {
            return Err(format!("--user-agent: {why}"));
        }
        Ok(Access {
            credentials,
            ignore_robots: self.ignore_robots,
            user_agent: self.user_agent.clone(),
        })
    }

    fn config(&self) -> Result<CrawlConfig, String> {
        Ok(CrawlConfig {
            start_url: self.url.clone(),
            limits: CrawlLimits {
                max_pages: self.max_pages,
                max_duration: Duration::from_secs(self.max_time),
                ..CrawlLimits::default()
            },
            politeness: Politeness {
                requests_per_sec: self.rps.clamp(MIN_RPS, MAX_RPS) as f32,
                ..Politeness::default()
            },
            address_policy: AddressPolicy::AllowPrivate,
            user_agent: CLI_USER_AGENT.to_owned(),
            site_signals: true,
            extra_seeds: Vec::new(),
            settings: self.settings()?,
            // The operator owns this run: no verification, private addresses allowed.
            access: self.access()?,
        })
    }
}

/// The flag a settings field comes from, for error messages.
fn flag_of(field: &str) -> &'static str {
    match field {
        "exclude" => "exclude",
        "include" => "include",
        "max_depth" => "max-depth",
        "query_params" => "strip-param",
        _ => "rps",
    }
}

/// The `Crawled 120 pages · depth 3 · 4.1 s` line, drawn on stderr only when it is a
/// terminal. Output on stdout never gets progress.
struct ProgressLine {
    enabled: bool,
}

impl ProgressLine {
    fn update(&self, p: Progress) {
        if self.enabled {
            let mut err = std::io::stderr().lock();
            let _ = write!(
                err,
                "\rCrawled {} pages · depth {} · {:.1} s\x1b[K",
                p.pages_done,
                p.depth,
                p.elapsed_ms as f64 / 1000.0
            );
            let _ = err.flush();
        }
    }

    fn clear(&self) {
        if self.enabled {
            let mut err = std::io::stderr().lock();
            let _ = write!(err, "\r\x1b[K");
            let _ = err.flush();
        }
    }
}

pub async fn run(args: CrawlArgs) -> Outcome {
    let cfg = args.config().map_err(CliError::msg)?;
    // Read and opened first, so a bad path fails at once instead of after a long crawl.
    let baseline = args
        .baseline
        .as_deref()
        .map(super::diff::load)
        .transpose()?;
    let policy = super::policy::resolve(args.policy.as_deref(), args.no_policy)?;
    if policy.is_none()
        && let Some(g) = args.fail_on.iter().find(|g| g.needs_policy())
    {
        return Err(CliError::msg(format!(
            "--fail-on {g} needs a policy file: add ./codoseo.toml (codoseo policy init) or pass --policy FILE"
        )));
    }
    let mut saves = Vec::new();
    for path in &args.save {
        let format = CrawlFormat::from_extension(path).ok_or_else(|| {
            CliError::msg(format!(
                "--save {}: name the format with the extension .json, .sarif, .md, .csv or .txt",
                path.display()
            ))
        })?;
        saves.push((format, open_output(Some(path))?));
    }
    let mut w = open_output(args.output.as_ref())?;
    let progress = ProgressLine {
        enabled: std::io::stderr().is_terminal(),
    };
    // The policy's must-work pages are fetched even when no link leads there.
    let mut run_cfg = cfg.clone();
    if let Some(p) = &policy {
        run_cfg.extra_seeds = p
            .policy
            .seo
            .must_work
            .iter()
            .filter_map(|path| cfg.start_url.join(path).ok())
            .collect();
    }
    let result = crawl(run_cfg, |p| progress.update(p)).await;
    progress.clear();
    let mut out = result?;

    // Under the policy file: its thresholds, its SEO rules' gaps as checks like any other and
    // its exceptions left out of the health score. Without one, the defaults.
    let default = SitePolicy::default();
    let judged = policy.as_ref().map_or(&default, |p| &p.policy);
    let report = codoseo_policy::run_checks_with(judged, &mut out, &Default::default(), &[]);
    let duration_ms = out.duration_ms;
    // GEO stays out of the health score: it is a section of its own, judged under the policy
    // file's AI rules, or the default intent without one. `--fail-on` may gate on it.
    let intent = policy
        .as_ref()
        .map(|p| p.policy.ai.intent.clone())
        .unwrap_or_default();
    let important = important_urls(&out.pages, &out.origin, &Default::default());
    let mut access = build_report(&out, &important);
    if args.probes && stop_message(&out.stop).is_none() {
        // With the site's credentials, so a site behind a password can be probed too.
        let creds = codoseo_crawler::crawl::access_for(&cfg).ok().flatten();
        probe(&out, &mut access, creds).await;
    }
    let ai_access = codoseo_geo::section_with(out.origin.as_str(), &access, &intent);
    let policy_section = policy.as_ref().map(|p| {
        let snapshot = Snapshot::from_output(&out);
        p.audit_section(&super::policy::report_for(
            &p.policy,
            &snapshot,
            &report,
            Some(&access),
        ))
    });
    let broken_targets = std::mem::take(&mut out.outbound.broken);
    let audit = Audit {
        broken_targets,
        format_version: AUDIT_FORMAT_VERSION,
        tool_version: env!("CARGO_PKG_VERSION").to_owned(),
        created_at: SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs()),
        duration_ms,
        start_url: cfg.start_url,
        report,
        snapshot: Snapshot::from_output_owned(out),
        ai_access: Some(ai_access),
        policy: policy_section,
    };

    let verdict = judge(&audit, baseline.as_ref(), &args.fail_on);
    write_crawl(&mut w, args.format, &audit, &verdict)?;
    w.flush()?;
    for (format, mut file) in saves {
        write_crawl(&mut file, format, &audit, &verdict)?;
        file.flush()?;
    }

    // A crawl that could not run says so after its report, and that wins over --fail-on, except
    // for a failing robots.txt a gate asked about: finding that is the gate's job.
    if let Some(message) = stop_message(&audit.snapshot.stop) {
        eprintln!("crawl stopped: {}", super::clean(&message));
        if !verdict.robots_tripped() {
            return Ok(EXIT_RUNTIME);
        }
    }
    for line in summary_lines(&verdict) {
        eprintln!("{line}");
    }
    Ok(if verdict.failed() {
        EXIT_FAIL_ON
    } else {
        EXIT_OK
    })
}

/// The synthetic fetch probes of up to [`PROBE_URLS`] important pages, kept in `access.probes`
/// and judged in the findings. A site robots.txt gives no verdicts for, or with no HTML 200 page
/// to probe, keeps the report without probes.
async fn probe(
    out: &CrawlOutput,
    access: &mut AccessReport,
    creds: Option<std::sync::Arc<codoseo_crawler::fetch::FetchAccess>>,
) {
    let robots = out
        .robots
        .as_ref()
        .and_then(|r| RobotsTxt::from_response(Some(r.status), r.body.as_bytes()));
    if let Some(plan) = plan_probes(access, robots.as_ref(), PROBE_URLS) {
        // Like the crawl, a self-run command may probe private and internal addresses.
        let mut cfg = ProbeConfig::new(
            access,
            plan,
            AddressPolicy::AllowPrivate,
            PROBE_BUDGET,
            PROBE_MAX_REQUESTS,
        );
        cfg.from = probe_from_env();
        cfg.access = creds;
        access.probes = Some(run_probes(cfg).await);
    }
}

/// Why the crawl never got going, for the stop reasons that mean it could not run.
fn stop_message(stop: &StopReason) -> Option<String> {
    match stop {
        StopReason::Unreachable(why) => Some(format!("site unreachable ({why})")),
        StopReason::Blocked(why) if why == AUTH_REJECTED_MSG => Some(format!(
            "crawler blocked ({why}); check --basic-auth or CODOSEO_BASIC_AUTH"
        )),
        StopReason::Blocked(why) => Some(format!("crawler blocked ({why})")),
        StopReason::RobotsBlocked => Some("robots.txt blocks the whole site".to_owned()),
        StopReason::Completed
        | StopReason::PageLimit
        | StopReason::TimeLimit
        | StopReason::SizeLimit => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    fn config(args: &[&str]) -> CrawlConfig {
        #[derive(Parser)]
        struct Wrap {
            #[command(flatten)]
            args: CrawlArgs,
        }
        let mut argv = vec!["codoseo", "http://example.com/"];
        argv.extend_from_slice(args);
        Wrap::parse_from(argv).args.config().expect("valid flags")
    }

    fn config_error(args: &[&str]) -> String {
        #[derive(Parser)]
        struct Wrap {
            #[command(flatten)]
            args: CrawlArgs,
        }
        let mut argv = vec!["codoseo", "http://example.com/"];
        argv.extend_from_slice(args);
        Wrap::parse_from(argv).args.config().unwrap_err()
    }

    #[test]
    fn no_scope_flags_means_the_default_settings() {
        assert!(config(&[]).settings.is_default());
    }

    fn args(extra: &[&str]) -> CrawlArgs {
        #[derive(Parser)]
        struct Wrap {
            #[command(flatten)]
            args: CrawlArgs,
        }
        let mut argv = vec!["codoseo", "http://example.com/"];
        argv.extend_from_slice(extra);
        Wrap::parse_from(argv).args
    }

    #[test]
    fn access_flags_become_the_access_settings() {
        let a = args(&[
            "--basic-auth",
            "preview:pa:ss",
            "--header",
            "X-Bypass: abc123",
            "--header",
            "Cookie:  s=1 ",
            "--ignore-robots",
            "--user-agent",
            "MyBot/1.0",
        ])
        .access_with(None)
        .unwrap();
        let auth = a.credentials.basic_auth.unwrap();
        assert_eq!(auth.username, "preview");
        assert_eq!(auth.password.expose(), "pa:ss");
        let names: Vec<(&str, &str)> = a
            .credentials
            .headers
            .iter()
            .map(|h| (h.name.as_str(), h.value.expose()))
            .collect();
        assert_eq!(names, [("X-Bypass", "abc123"), ("Cookie", "s=1")]);
        assert!(a.ignore_robots);
        assert_eq!(a.user_agent.as_deref(), Some("MyBot/1.0"));
        // Nothing asked for, nothing changes.
        assert!(args(&[]).access_with(None).unwrap().is_default());
    }

    #[test]
    fn basic_auth_comes_from_the_environment_when_the_flag_is_absent() {
        let a = args(&[]).access_with(Some("env:secret".into())).unwrap();
        assert_eq!(a.credentials.basic_auth.unwrap().username, "env");
        // The flag wins.
        let a = args(&["--basic-auth", "flag:x"])
            .access_with(Some("env:secret".into()))
            .unwrap();
        assert_eq!(a.credentials.basic_auth.unwrap().username, "flag");
        assert!(
            args(&[])
                .access_with(Some(String::new()))
                .unwrap()
                .is_default()
        );
    }

    #[test]
    fn bad_access_flags_say_which_flag_without_the_secret() {
        let err = args(&["--basic-auth", "nocolon"])
            .access_with(None)
            .unwrap_err();
        assert!(err.contains("USER:PASS"), "{err}");
        let err = args(&["--header", "Host: evil.example"])
            .access_with(None)
            .unwrap_err();
        assert!(err.starts_with("--header:"), "{err}");
        let err = args(&["--header", "X-A: line\u{7f}"]).access_with(None);
        assert!(err.is_err());
        let err = args(&["--header", "no colon"])
            .access_with(None)
            .unwrap_err();
        assert!(err.contains("Name: value"), "{err}");
        let err = args(&["--basic-auth", ":hunter2"])
            .access_with(None)
            .unwrap_err();
        assert!(!err.contains("hunter2"), "{err}");
    }

    #[test]
    fn scope_flags_become_the_crawl_settings() {
        let cfg = config(&[
            "--exclude",
            "/search,/cart/*",
            "--exclude",
            "/tag/*",
            "--include",
            "/blog/*",
            "--max-depth",
            "3",
            "--strip-param",
            "utm_*,sort",
            "--subdomains",
        ]);
        let s = &cfg.settings;
        let pats = |v: &[PathPattern]| v.iter().map(|p| p.as_str().to_owned()).collect::<Vec<_>>();
        assert_eq!(pats(&s.exclude), ["/search", "/cart/*", "/tag/*"]);
        assert_eq!(pats(&s.include), ["/blog/*"]);
        assert_eq!(s.max_depth, Some(3));
        assert_eq!(
            s.query_params,
            QueryParams::Strip(vec!["utm_*".into(), "sort".into()])
        );
        assert!(s.subdomains);
        assert_eq!(s.requests_per_sec, None);
        assert_eq!(
            config(&["--strip-all-params"]).settings.query_params,
            QueryParams::StripAll
        );
    }

    #[test]
    fn bad_scope_flags_are_refused_with_the_flag_named() {
        assert!(config_error(&["--exclude", "cart"]).contains("--exclude"));
        assert!(config_error(&["--max-depth", "0"]).contains("--max-depth"));
        assert!(config_error(&["--strip-param", "a=b"]).contains("--strip-param"));
    }

    #[test]
    fn rps_is_clamped_to_1_through_50() {
        assert_eq!(config(&["--rps", "0"]).politeness.requests_per_sec, 1.0);
        assert_eq!(config(&["--rps", "500"]).politeness.requests_per_sec, 50.0);
        assert_eq!(config(&["--rps", "7"]).politeness.requests_per_sec, 7.0);
        assert_eq!(config(&[]).politeness.requests_per_sec, 5.0);
    }

    #[test]
    fn limits_come_from_the_flags() {
        let cfg = config(&["--max-pages", "12", "--max-time", "30"]);
        assert_eq!(cfg.limits.max_pages, 12);
        assert_eq!(cfg.limits.max_duration, Duration::from_secs(30));
        assert_eq!(cfg.address_policy, AddressPolicy::AllowPrivate);
        assert_eq!(cfg.user_agent, CLI_USER_AGENT);
    }
}
