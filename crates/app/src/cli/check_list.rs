//! `codoseo check-list`: fetch exactly the URLs a file lists (list mode), follow each one's
//! redirects, and say where it ends up. For checking a migration: list the old addresses and see
//! that each one redirects to a live page.
//!
//! The file has one address per line (anything after a space or tab is ignored), or is a `.csv`
//! whose first column holds them; `-` reads stdin. Paths (`/old-page`) need `--base`. No link on
//! any page is followed. robots.txt is obeyed unless `--ignore-robots`; any host may be listed
//! (the operator owns the tool).

use std::io::{Read, Write};
use std::path::PathBuf;
use std::time::Duration;

use clap::{Args, ValueEnum};
use codoseo_checks::Thresholds;
use codoseo_core::crawl::{AddressPolicy, CLI_USER_AGENT, CrawlConfig, CrawlLimits, Politeness};
use codoseo_core::crawl_settings::CrawlSettings;
use codoseo_core::list_check::{CSV_COLUMNS, ListResult, ListSummary, indexability_words};
use codoseo_crawler::list::{
    InputKind, ListHooks, ListRules, ParsedList, RobotsMode, check_list, parse_list,
};
use serde::Serialize;
use url::Url;

use super::output::{clean, write_json};
use super::{CliError, EXIT_OK, Outcome, open_output};

/// The largest file read.
const MAX_FILE_BYTES: u64 = 32 * 1024 * 1024;
const MIN_RPS: u32 = 1;
const MAX_RPS: u32 = 50;

/// `--format` for `check-list`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum ListFormat {
    Table,
    Json,
    Csv,
}

#[derive(Debug, Args)]
pub struct CheckListArgs {
    /// A file with one address per line, or a .csv whose first column holds them; - reads stdin
    file: PathBuf,
    /// The site that paths such as /old-page belong to: https://example.com
    #[arg(long, value_name = "URL")]
    base: Option<Url>,
    /// Read the file as CSV (first column) whatever its name; a .csv file always is
    #[arg(long)]
    csv: bool,
    /// Most addresses to check (up to 50000)
    #[arg(long, default_value_t = 10_000, value_parser = clap::value_parser!(u32).range(1..=50_000))]
    max_urls: u32,
    /// Longest run, in seconds
    #[arg(long, default_value_t = 600, value_parser = clap::value_parser!(u64).range(1..))]
    max_time: u64,
    /// Requests per second (1 to 50)
    #[arg(long, default_value_t = 5)]
    rps: u32,
    /// Fetch addresses robots.txt disallows
    #[arg(long)]
    ignore_robots: bool,
    #[arg(long, value_enum, default_value_t = ListFormat::Table)]
    format: ListFormat,
    /// Write the report to this file instead of stdout
    #[arg(short, long)]
    output: Option<PathBuf>,
}

#[derive(Serialize)]
struct Rejected<'a> {
    line: usize,
    text: &'a str,
    reason: &'static str,
}

#[derive(Serialize)]
struct Report<'a> {
    summary: &'a ListSummary,
    line: String,
    rejected: Vec<Rejected<'a>>,
    results: &'a [ListResult],
    /// Why the run stopped before the end of the list, if it did.
    stopped: Option<&'a str>,
}

pub async fn run(args: CheckListArgs) -> Outcome {
    if !(MIN_RPS..=MAX_RPS).contains(&args.rps) {
        return Err(CliError::msg(format!(
            "--rps must be between {MIN_RPS} and {MAX_RPS}"
        )));
    }
    let text = read_input(&args.file)?;
    let is_csv = args.csv
        || args
            .file
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("csv"));
    let rules = ListRules {
        base: args.base.clone(),
        scope: None,
        max_urls: args.max_urls as usize,
    };
    let kind = if is_csv {
        InputKind::Csv
    } else {
        InputKind::Lines
    };
    let parsed = parse_list(&text, kind, &rules);
    report_rejected(&parsed);
    if parsed.urls.is_empty() {
        return Err(CliError::msg("no address to check in the file"));
    }

    let start = args.base.clone().unwrap_or_else(|| origin(&parsed.urls[0]));
    let cfg = CrawlConfig {
        start_url: start,
        limits: CrawlLimits {
            max_pages: u32::try_from(parsed.urls.len()).unwrap_or(u32::MAX),
            max_duration: Duration::from_secs(args.max_time),
            ..CrawlLimits::default()
        },
        politeness: Politeness {
            requests_per_sec: args.rps as f32,
            ..Politeness::default()
        },
        address_policy: AddressPolicy::AllowPrivate,
        user_agent: CLI_USER_AGENT.to_owned(),
        site_signals: false,
        extra_seeds: Vec::new(),
        settings: CrawlSettings::default(),
        access: Default::default(),
    };
    let robots = if args.ignore_robots {
        RobotsMode::IgnoreEverywhere
    } else {
        RobotsMode::AsTheSite
    };
    let judge = crate::list_check::judge(Thresholds::DEFAULT);
    let hooks = ListHooks {
        judge: &judge,
        on_progress: &|_, _| {},
        cancel: None,
        budget: None,
    };
    let run = check_list(&cfg, &parsed.urls, robots, hooks).await?;
    let stopped = run.stopped.clone();
    let results = crate::list_check::results(run);
    let summary = ListSummary::of(&results);

    let mut w = open_output(args.output.as_ref())?;
    match args.format {
        ListFormat::Table => write_table(&mut w, &summary, &results, stopped.as_deref())?,
        ListFormat::Json => write_json(
            &mut w,
            &Report {
                summary: &summary,
                line: summary.line(),
                rejected: parsed
                    .rejected
                    .iter()
                    .map(|r| Rejected {
                        line: r.line,
                        text: &r.text,
                        reason: r.why.reason(),
                    })
                    .collect(),
                results: &results,
                stopped: stopped.as_deref(),
            },
        )?,
        ListFormat::Csv => write_csv(&mut w, &results)?,
    }
    w.flush()?;
    Ok(EXIT_OK)
}

fn read_input(path: &PathBuf) -> Result<String, CliError> {
    let mut bytes = Vec::new();
    if path.as_os_str() == "-" {
        std::io::stdin()
            .lock()
            .take(MAX_FILE_BYTES + 1)
            .read_to_end(&mut bytes)?;
    } else {
        let file = std::fs::File::open(path)
            .map_err(|e| CliError::msg(format!("cannot read {}: {e}", path.display())))?;
        file.take(MAX_FILE_BYTES + 1).read_to_end(&mut bytes)?;
    }
    if bytes.len() as u64 > MAX_FILE_BYTES {
        return Err(CliError::msg(format!(
            "{} is over {} MB",
            path.display(),
            MAX_FILE_BYTES / 1024 / 1024
        )));
    }
    String::from_utf8(bytes)
        .map_err(|_| CliError::msg(format!("{} is not UTF-8 text", path.display())))
}

/// Lines not taken go to stderr, so a piped report stays clean.
fn report_rejected(parsed: &ParsedList) {
    let mut err = std::io::stderr().lock();
    for r in &parsed.rejected {
        let _ = writeln!(
            err,
            "line {}: {} ({})",
            r.line,
            clean(&r.text),
            r.why.reason()
        );
    }
    if parsed.rejected_more > 0 {
        let _ = writeln!(err, "...and {} more lines not taken", parsed.rejected_more);
    }
}

/// Scheme, host and port of `url`.
fn origin(url: &Url) -> Url {
    let mut o = url.clone();
    o.set_path("/");
    o.set_query(None);
    o
}

fn write_table(
    w: &mut impl Write,
    summary: &ListSummary,
    results: &[ListResult],
    stopped: Option<&str>,
) -> std::io::Result<()> {
    let width = results
        .iter()
        .map(|r| r.verdict_label().len())
        .max()
        .unwrap_or(0);
    for r in results {
        let status = r
            .final_status
            .map(|s| s.to_string())
            .unwrap_or_else(|| "-".to_owned());
        writeln!(
            w,
            "{status:>3}  {:<width$}  {}",
            r.verdict_label(),
            clean(&r.url)
        )?;
        for h in &r.hops {
            writeln!(w, "       {} {}", h.status, clean(&h.url))?;
        }
        if let (false, Some(final_url), Some(s)) = (r.hops.is_empty(), &r.final_url, r.final_status)
        {
            writeln!(w, "       {s} {}", clean(final_url))?;
        }
        let mut notes = Vec::new();
        if let Some(i) = r
            .indexability
            .filter(|_| r.verdict.lands_live() && !r.indexable())
        {
            notes.push(indexability_words(i).to_owned());
        }
        if let Some(issues) = r.issues.as_ref().filter(|i| !i.is_empty()) {
            let s = if issues.len() == 1 { "" } else { "s" };
            notes.push(format!("{} issue{s}: {}", issues.len(), issues.join(", ")));
        }
        if let Some(note) = &r.note {
            notes.push(clean(note));
        }
        if !notes.is_empty() {
            writeln!(w, "       {}", notes.join("; "))?;
        }
    }
    writeln!(w)?;
    writeln!(w, "{}", summary.line())?;
    if let Some(stopped) = stopped {
        writeln!(w, "Stopped early: {stopped}")?;
    }
    Ok(())
}

/// A text cell: control characters dropped, and a leading `'` when a spreadsheet would read it
/// as a formula.
fn cell(text: &str) -> String {
    let text = clean(text);
    if text.starts_with(['=', '+', '-', '@', '\t', '\r']) {
        format!("'{text}")
    } else {
        text
    }
}

fn write_csv(w: &mut impl Write, results: &[ListResult]) -> Result<(), CliError> {
    let mut out = csv::Writer::from_writer(&mut *w);
    out.write_record(CSV_COLUMNS)?;
    for r in results {
        out.write_record(r.csv_cells().iter().map(|c| cell(c)))?;
    }
    out.flush()?;
    Ok(())
}
