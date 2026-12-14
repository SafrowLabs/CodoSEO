//! Argument definitions and dispatch.

mod all;
mod bot_key;
mod bots;
mod check;
mod check_list;
mod crawl;
mod diff;
mod gate;
mod healthcheck;
mod llms;
mod mcp;
mod migrate;
mod output;
mod policy;
mod probe;
mod redirects;
mod render_gateway;
mod robots;
mod web;
mod worker;

use std::fs::File;
use std::io::{self, BufWriter, Write};
use std::path::PathBuf;

use clap::{Parser, Subcommand, ValueEnum};
use codoseo_core::check::Severity;

/// What a command did: its exit code, or the reason it could not run.
pub use output::clean;

pub type Outcome = Result<u8, CliError>;

pub const EXIT_OK: u8 = 0;
/// A `--fail-on` threshold was reached.
pub const EXIT_FAIL_ON: u8 = 1;

#[derive(Debug, thiserror::Error)]
pub enum CliError {
    #[error("{0}")]
    Message(String),
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error(transparent)]
    Csv(#[from] csv::Error),
    #[error(transparent)]
    Crawl(#[from] codoseo_crawler::crawl::CrawlError),
    #[error(transparent)]
    Fetch(#[from] codoseo_crawler::fetch::FetchError),
}

impl CliError {
    pub fn msg(text: impl Into<String>) -> CliError {
        CliError::Message(text.into())
    }

    /// The reader of our output went away (`codoseo ... | head`): not worth an error.
    pub fn is_broken_pipe(&self) -> bool {
        let broken = |kind: io::ErrorKind| kind == io::ErrorKind::BrokenPipe;
        match self {
            CliError::Io(e) => broken(e.kind()),
            CliError::Json(e) => e.io_error_kind().is_some_and(broken),
            CliError::Csv(e) => matches!(e.kind(), csv::ErrorKind::Io(e) if broken(e.kind())),
            _ => false,
        }
    }
}

#[derive(Debug, Parser)]
#[command(
    name = "codoseo",
    version,
    about = "A fast, polite SEO crawler and site auditor",
    arg_required_else_help = true
)]
pub struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Crawl a site, run the checks and print a report
    Crawl(Box<crawl::CrawlArgs>),
    /// Inspect one page: its fields, redirect chain and page issues
    Check(check::CheckArgs),
    /// Show a site's robots.txt, whether CodoSEObot may fetch a path and what it says to AI bots
    Robots(robots::RobotsArgs),
    /// List the AI crawlers, fetchers and control tokens CodoSEO knows
    Bots(bots::BotsArgs),
    /// Check a Web Bot Auth signing key before setting it (CODOSEO_BOT_SIGNING_KEY)
    #[command(name = "bot-key")]
    BotKey(bot_key::BotKeyArgs),
    /// Fetch one page as each AI search and user-triggered bot and compare with CodoSEObot (synthetic)
    Probe(probe::ProbeArgs),
    /// Fetch a site's /llms.txt and check its format and links (informational, not scored)
    #[command(name = "llms-txt")]
    LlmsTxt(llms::LlmsArgs),
    /// Follow a URL's redirects and show each hop
    Redirects(redirects::RedirectsArgs),
    /// Check a list of URLs (one per line, or a .csv's first column): where each one redirects
    /// and whether it lands on a live page, without following links (list mode)
    #[command(name = "check-list")]
    CheckList(check_list::CheckListArgs),
    /// Compare two saved audits (`crawl --format json`)
    Diff(diff::DiffArgs),
    /// The site policy file (codoseo.toml): init, validate, export, import
    Policy(policy::PolicyArgs),
    /// Run the local MCP server over stdio
    Mcp(mcp::McpArgs),
    /// Apply every pending Postgres migration from DATABASE_URL
    Migrate(migrate::MigrateArgs),
    /// Claim and run crawls from the Postgres queue until SIGTERM
    Worker(worker::WorkerArgs),
    /// Serve the web app (CODOSEO_MODE, DATABASE_URL, BASE_URL, ...)
    Web(web::WebArgs),
    /// Self-hosting in one process: migrate, then run the web app and a worker together
    All(all::AllArgs),
    /// Probe the web app's /readyz and exit 0 if healthy (for container HEALTHCHECKs)
    Healthcheck(healthcheck::HealthcheckArgs),
    /// The rendered sample's gateway: the browser's filtering proxy and the CDP relay
    /// (CODOSEO_RENDER_TOKEN, CODOSEO_RENDER_CHROME, ...)
    #[command(name = "render-gateway", hide = true)]
    RenderGateway(render_gateway::RenderGatewayArgs),
}

pub async fn run(cli: Cli) -> Outcome {
    // Who this process is on the wire. The server roles keep CodoSEObot from the hosted service
    // and their own name from a self-hosted copy ([`web::install_bot_auth`]); every command run
    // on someone's own machine is the command line tool, never CodoSEObot.
    if !matches!(
        cli.command,
        Command::Worker(_) | Command::Web(_) | Command::All(_) | Command::RenderGateway(_)
    ) {
        codoseo_crawler::fetch::set_process_user_agent(codoseo_core::crawl::CLI_USER_AGENT);
    }
    match cli.command {
        Command::Crawl(args) => crawl::run(*args).await,
        Command::Check(args) => check::run(args).await,
        Command::Robots(args) => robots::run(args).await,
        Command::Bots(args) => bots::run(args),
        Command::BotKey(args) => bot_key::run(args),
        Command::Probe(args) => probe::run(args).await,
        Command::LlmsTxt(args) => llms::run(args).await,
        Command::Redirects(args) => redirects::run(args).await,
        Command::CheckList(args) => check_list::run(args).await,
        Command::Diff(args) => diff::run(args),
        Command::Policy(args) => policy::run(args).await,
        Command::Mcp(args) => mcp::run(args).await,
        // The server roles log through `tracing`; the commands above print only their results.
        Command::Migrate(args) => {
            let _telemetry = crate::telemetry::init_logging();
            migrate::run(args).await
        }
        Command::Worker(args) => {
            let _telemetry = crate::telemetry::init_logging();
            worker::run(args).await
        }
        Command::Web(args) => {
            let _telemetry = crate::telemetry::init_logging();
            web::run(args).await
        }
        Command::All(args) => {
            let _telemetry = crate::telemetry::init_logging();
            all::run(args).await
        }
        Command::Healthcheck(args) => healthcheck::run(args).await,
        Command::RenderGateway(args) => {
            let _telemetry = crate::telemetry::init_logging();
            render_gateway::run(args).await
        }
    }
}

/// `--format` for `crawl`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum CrawlFormat {
    Table,
    Json,
    Md,
    Csv,
    /// SARIF 2.1.0, for GitHub code scanning.
    Sarif,
    /// GitHub Actions annotations (`::error ...`) and a short summary.
    Github,
}

impl CrawlFormat {
    /// The format a `--save` file's extension names.
    pub fn from_extension(path: &std::path::Path) -> Option<CrawlFormat> {
        let ext = path.extension()?.to_str()?.to_ascii_lowercase();
        Some(match ext.as_str() {
            "json" => CrawlFormat::Json,
            "sarif" => CrawlFormat::Sarif,
            "md" | "markdown" => CrawlFormat::Md,
            "csv" => CrawlFormat::Csv,
            "txt" => CrawlFormat::Table,
            _ => return None,
        })
    }
}

/// `--format` for `diff`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum DiffFormat {
    Table,
    Json,
    Md,
}

/// `--format` for the single-URL commands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum PlainFormat {
    Table,
    Json,
}

/// `diff --fail-on`: a change at this severity or worse ends the command with exit code 1.
/// (`crawl --fail-on` takes more; see `gate`.)
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum FailOn {
    Critical,
    Warning,
}

impl FailOn {
    /// `Severity` orders most severe first, so "this bad or worse" is `<=`.
    pub fn reached_by(self, severity: Severity) -> bool {
        let threshold = match self {
            FailOn::Critical => Severity::Critical,
            FailOn::Warning => Severity::Warning,
        };
        severity <= threshold
    }
}

/// Exit code for a command that could not do its job.
pub const EXIT_RUNTIME: u8 = 2;

/// Opens `-o FILE` or stdout for a rendered report.
pub fn open_output(path: Option<&PathBuf>) -> Result<Box<dyn Write>, CliError> {
    Ok(match path {
        Some(p) => {
            Box::new(BufWriter::new(File::create(p).map_err(|e| {
                CliError::msg(format!("cannot write {}: {e}", p.display()))
            })?))
        }
        None => Box::new(BufWriter::new(io::stdout().lock())),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A writer whose reader has gone away.
    struct ClosedPipe;

    impl Write for ClosedPipe {
        fn write(&mut self, _: &[u8]) -> io::Result<usize> {
            Err(io::ErrorKind::BrokenPipe.into())
        }
        fn flush(&mut self) -> io::Result<()> {
            Err(io::ErrorKind::BrokenPipe.into())
        }
    }

    #[test]
    fn broken_pipe_is_recognised_through_every_writer() {
        let io_err = CliError::from(ClosedPipe.write_all(b"x").unwrap_err());
        assert!(io_err.is_broken_pipe());
        let json_err = CliError::from(serde_json::to_writer(ClosedPipe, &[1, 2]).unwrap_err());
        assert!(json_err.is_broken_pipe());
        let mut csv = csv::Writer::from_writer(ClosedPipe);
        csv.write_record(["a", "b"]).unwrap();
        let csv_err = CliError::from(csv.flush().map_err(csv::Error::from).unwrap_err());
        assert!(csv_err.is_broken_pipe());

        assert!(!CliError::msg("nope").is_broken_pipe());
        let other = CliError::from(io::Error::from(io::ErrorKind::PermissionDenied));
        assert!(!other.is_broken_pipe());
    }
}
