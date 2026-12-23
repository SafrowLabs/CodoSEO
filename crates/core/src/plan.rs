//! Plans and their limits. `None` means unlimited.

use std::time::Duration;

use serde::{Deserialize, Serialize};

/// The cloud plans (Free, Lite at $9 and Pro at $19 a month) and a self-hosted install. The slugs are the labels of the Postgres `plan` enum.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Plan {
    Free,
    Lite,
    Pro,
    SelfHosted,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Schedule {
    Weekly,
    Daily,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ManualAllowance {
    PerWeek(u32),
    PerDay(u32),
    Unlimited,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanLimits {
    pub max_sites: Option<u32>,
    pub max_pages: Option<u32>,
    pub max_duration: Option<Duration>,
    /// The most frequent schedule allowed; `None` means no scheduled crawls.
    pub fastest_schedule: Option<Schedule>,
    pub manual_crawls: ManualAllowance,
    pub history_days: Option<u32>,
    pub api_calls_per_day: Option<u32>,
    pub email_alerts_only: bool,
    /// Pages fetched as the AI search and user-fetch bots after each monitored crawl (the
    /// synthetic fetch probes); 0 means no probes.
    pub probe_urls: u8,
    /// Wall time for one probe run: a page is probed only when what is left covers it.
    pub probe_budget: Duration,
    /// Requests for one probe run, baseline, retries and confirmations included.
    pub probe_max_requests: u16,
    /// Links from the site's `llms.txt` that get a status check of their own per crawl.
    pub llms_link_checks: u16,
    /// Links to other sites, images, scripts and stylesheets that get a status check per crawl.
    pub outbound_checks: u32,
    /// Manual AI access rechecks an account may ask for in 24 hours (follow-ups the system
    /// queues don't count); `None` means unlimited.
    pub ai_rechecks_per_day: Option<u16>,
    /// Pages a site policy may list as must-work (`seo.must_work`); `None` means unlimited. The
    /// home page and starred pages are checked on top of them.
    pub max_must_work: Option<u16>,
    /// Key pages rendered in headless Chrome after each monitored crawl, to compare the HTML as
    /// served with the page once its JavaScript ran (a sample, not a rendered crawl); 0 means
    /// none. Only used when the install has a browser configured.
    #[serde(default)]
    pub render_pages: u8,
    /// Main pages tested with Google PageSpeed Insights after each monitored crawl (the home
    /// page first, see `codoseo_core::pagespeed::main_pages`); 0 means none. Only used when
    /// the install has a PageSpeed Insights key (`CODOSEO_PSI_KEY`).
    #[serde(default)]
    pub psi_pages: u8,
    /// Whether those pages are also tested on desktop (always on mobile).
    #[serde(default)]
    pub psi_desktop: bool,
    /// Pages on other sites whose links to a site are watched, per site (`codoseo_core::backlink`);
    /// 0 means the plan has no backlink monitoring.
    #[serde(default)]
    pub backlinks: u32,
}

const HOUR: u64 = 3600;

impl PlanLimits {
    pub fn for_plan(plan: Plan) -> PlanLimits {
        match plan {
            Plan::Free => PlanLimits {
                max_sites: Some(1),
                max_pages: Some(500),
                max_duration: Some(Duration::from_secs(600)),
                fastest_schedule: Some(Schedule::Weekly),
                manual_crawls: ManualAllowance::PerWeek(1),
                history_days: Some(30),
                api_calls_per_day: Some(100),
                email_alerts_only: true,
                probe_urls: 1,
                probe_budget: Duration::from_secs(45),
                probe_max_requests: 30,
                llms_link_checks: 5,
                outbound_checks: 300,
                ai_rechecks_per_day: Some(3),
                max_must_work: Some(5),
                render_pages: 0,
                psi_pages: 1,
                psi_desktop: false,
                backlinks: 0,
            },
            Plan::Lite => PlanLimits {
                max_sites: Some(5),
                max_pages: Some(5_000),
                max_duration: Some(Duration::from_secs(HOUR)),
                fastest_schedule: Some(Schedule::Daily),
                manual_crawls: ManualAllowance::PerDay(5),
                history_days: Some(365),
                api_calls_per_day: Some(1_000),
                email_alerts_only: false,
                probe_urls: 3,
                probe_budget: Duration::from_secs(90),
                probe_max_requests: 70,
                llms_link_checks: 20,
                outbound_checks: 2000,
                ai_rechecks_per_day: Some(20),
                max_must_work: Some(20),
                render_pages: 10,
                psi_pages: 5,
                psi_desktop: false,
                backlinks: 100,
            },
            Plan::Pro => PlanLimits {
                max_sites: Some(10),
                max_pages: Some(10_000),
                max_duration: Some(Duration::from_secs(2 * HOUR)),
                fastest_schedule: Some(Schedule::Daily),
                manual_crawls: ManualAllowance::Unlimited,
                history_days: Some(365),
                api_calls_per_day: Some(5_000),
                email_alerts_only: false,
                probe_urls: 5,
                probe_budget: Duration::from_secs(120),
                probe_max_requests: 120,
                llms_link_checks: 20,
                outbound_checks: 5000,
                ai_rechecks_per_day: Some(60),
                max_must_work: Some(50),
                render_pages: 20,
                psi_pages: 10,
                psi_desktop: true,
                backlinks: 500,
            },
            // No plan caps, but finite defaults so a calendar or faceted search
            // can't crawl forever. Self-hosters can raise them in config.
            Plan::SelfHosted => PlanLimits {
                max_sites: None,
                max_pages: Some(100_000),
                max_duration: Some(Duration::from_secs(24 * HOUR)),
                fastest_schedule: Some(Schedule::Daily),
                manual_crawls: ManualAllowance::Unlimited,
                history_days: Some(365),
                api_calls_per_day: None,
                email_alerts_only: false,
                // `CODOSEO_PROBE_URLS` can change it, up to 10 pages.
                probe_urls: 5,
                probe_budget: Duration::from_secs(180),
                probe_max_requests: 160,
                llms_link_checks: 20,
                outbound_checks: 5000,
                ai_rechecks_per_day: None,
                max_must_work: None,
                render_pages: 20,
                psi_pages: 10,
                psi_desktop: true,
                backlinks: 2_000,
            },
        }
    }

    /// The no-signup audit: one 100-page crawl, nothing else (no synthetic probes).
    pub fn quick_audit() -> PlanLimits {
        PlanLimits {
            max_sites: Some(0),
            max_pages: Some(100),
            max_duration: Some(Duration::from_secs(120)),
            fastest_schedule: None,
            manual_crawls: ManualAllowance::PerWeek(0),
            history_days: Some(7),
            api_calls_per_day: Some(0),
            email_alerts_only: true,
            // A no-signup audit never sends a request as an AI bot.
            probe_urls: 0,
            probe_budget: Duration::ZERO,
            probe_max_requests: 0,
            // A few of llms.txt's links, for its GEO check.
            llms_link_checks: 5,
            outbound_checks: 100,
            ai_rechecks_per_day: Some(0),
            // A no-signup audit is judged under the default policy, which lists none.
            max_must_work: Some(0),
            render_pages: 0,
            // A no-signup audit never spends the PageSpeed Insights quota.
            psi_pages: 0,
            psi_desktop: false,
            backlinks: 0,
        }
    }
}
