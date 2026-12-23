//! Web configuration, read from the environment (spec section 11).

use std::net::SocketAddr;
use std::sync::Arc;

use codoseo_core::plan::Plan;
use codoseo_crawler::botauth::{self, BotAuth};
use url::Url;

/// `CODOSEO_MODE`: self-hosted (the default) or the codoseo.com cloud.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    SelfHost,
    Cloud,
}

/// GitHub OAuth app credentials, plus the endpoints so tests can point them at a fake.
#[derive(Clone)]
pub struct GithubConfig {
    pub client_id: String,
    pub client_secret: String,
    pub authorize_url: Url,
    pub token_url: Url,
    pub api_url: Url,
}

impl std::fmt::Debug for GithubConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GithubConfig")
            .field("client_id", &self.client_id)
            .field("client_secret", &"<redacted>")
            .field("authorize_url", &self.authorize_url.as_str())
            .field("token_url", &self.token_url.as_str())
            .field("api_url", &self.api_url.as_str())
            .finish()
    }
}

/// Google OAuth client credentials, plus the endpoints so tests can point them at a fake.
#[derive(Clone)]
pub struct GoogleConfig {
    pub client_id: String,
    pub client_secret: String,
    pub authorize_url: Url,
    pub token_url: Url,
    pub userinfo_url: Url,
}

impl std::fmt::Debug for GoogleConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GoogleConfig")
            .field("client_id", &self.client_id)
            .field("client_secret", &"<redacted>")
            .field("authorize_url", &self.authorize_url.as_str())
            .field("token_url", &self.token_url.as_str())
            .field("userinfo_url", &self.userinfo_url.as_str())
            .finish()
    }
}

/// Cloudflare Turnstile keys, plus the verify endpoint so tests can point it at a fake.
#[derive(Clone)]
pub struct TurnstileConfig {
    pub site_key: String,
    pub secret: String,
    pub verify_url: Url,
}

/// Where SES feedback comes from: the one SNS topic whose messages `/hooks/ses` accepts, and
/// (for tests) where SNS lives instead of `sns.<region>.amazonaws.com`.
#[derive(Debug, Clone)]
pub struct SesFeedbackConfig {
    pub topic_arn: String,
    pub sns_base_url: Option<Url>,
}

impl std::fmt::Debug for TurnstileConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TurnstileConfig")
            .field("site_key", &self.site_key)
            .field("secret", &"<redacted>")
            .field("verify_url", &self.verify_url.as_str())
            .finish()
    }
}

/// Umami analytics on the public pages (cloud only): the tracker script and the website it
/// reports to. Neither is a secret; both show up in the page source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UmamiConfig {
    /// `UMAMI_SCRIPT_URL`, for example `https://analytics.example.com/script.js`.
    pub script_url: Url,
    /// `UMAMI_WEBSITE_ID`: the website's id in Umami.
    pub website_id: String,
}

/// Dodo Payments billing (cloud only). All four keys are needed; with any missing, billing is
/// off: the billing pages say so and checkout is disabled.
#[derive(Clone)]
pub struct DodoConfig {
    /// Bearer token for the Dodo API (`DODO_API_KEY`).
    pub api_key: String,
    /// `whsec_<base64 key>` the webhooks are signed with (`DODO_WEBHOOK_SECRET`).
    pub webhook_secret: String,
    /// The product that sells Lite, $9 a month (`DODO_PRODUCT_LITE`).
    pub product_lite: String,
    /// The product that sells Pro, $19 a month (`DODO_PRODUCT_PRO`).
    pub product_pro: String,
    /// `https://test.dodopayments.com` or `https://live.dodopayments.com` (`DODO_ENV`), or
    /// `DODO_API_URL` when set (tests point it at a fake).
    pub api_url: Url,
}

/// Written by hand so a stray `{:?}` of the config can't put the API key or the webhook
/// secret in a log.
impl std::fmt::Debug for DodoConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DodoConfig")
            .field("api_key", &"<redacted>")
            .field("webhook_secret", &"<redacted>")
            .field("product_lite", &self.product_lite)
            .field("product_pro", &self.product_pro)
            .field("api_url", &self.api_url.as_str())
            .finish()
    }
}

impl DodoConfig {
    /// The plan a Dodo product sells, or `None` for a product that isn't ours.
    pub fn plan_for_product(&self, product_id: &str) -> Option<Plan> {
        if product_id == self.product_lite {
            Some(Plan::Lite)
        } else if product_id == self.product_pro {
            Some(Plan::Pro)
        } else {
            None
        }
    }

    /// The Dodo product that sells `plan`.
    pub fn product_for(&self, plan: Plan) -> Option<&str> {
        match plan {
            Plan::Lite => Some(&self.product_lite),
            Plan::Pro => Some(&self.product_pro),
            Plan::Free | Plan::SelfHosted => None,
        }
    }
}

/// The hosted service's `Signature-Agent`: the one signing identity Cloudflare verified.
pub const CODOSEO_AGENT_ORIGIN: &str = "https://codoseo.com";

/// CodoSEObot's entry in Cloudflare Radar's verified bots directory.
pub const CLOUDFLARE_RADAR_BOT_URL: &str = "https://radar.cloudflare.com/bots/directory/codoseobot";

#[derive(Clone)]
pub struct Config {
    pub mode: Mode,
    /// The public address of the app; used for magic links, OAuth callbacks and the `Origin`
    /// check on every POST.
    pub base_url: Url,
    pub bind: SocketAddr,
    /// Keys the channel-target encryption (`codoseo_notify::ChannelKey`).
    pub secret_key: String,
    pub smtp_url: Option<String>,
    /// The sender of every email (`MAIL_FROM`).
    pub mail_from: String,
    pub github: Option<GithubConfig>,
    pub google: Option<GoogleConfig>,
    /// The fixed address cloud crawls come from, listed on the bot page (`CODOSEO_BOT_IP`).
    pub bot_ip: Option<String>,
    /// The crawler's own name on this deployment (`CRAWLER_USER_AGENT`), in place of CodoSEObot
    /// or the self-hosted name; never one that claims to be CodoSEObot, and never signed.
    pub crawler_user_agent: Option<String>,
    /// Turnstile on the audit form: `TURNSTILE_SITE_KEY` and `TURNSTILE_SECRET`. Cloud only.
    pub turnstile: Option<TurnstileConfig>,
    /// Umami on the public pages: `UMAMI_SCRIPT_URL` and `UMAMI_WEBSITE_ID`. Cloud only.
    pub umami: Option<UmamiConfig>,
    /// Amazon SES bounce and complaint feedback through SNS (`SES_SNS_TOPIC_ARN`).
    pub ses_feedback: Option<SesFeedbackConfig>,
    /// The request header carrying the visitor's address behind the cloud's proxy
    /// (`CLIENT_IP_HEADER`, default `CF-Connecting-IP`). Read in cloud mode only.
    pub client_ip_header: String,
    /// Who may open `/admin` in the cloud: canonical emails from `ADMIN_EMAILS`.
    pub admin_emails: Vec<String>,
    /// The landing page's "Listed on" directory badges (`LANDING_BADGES`); none when unset.
    pub landing_badges: Vec<crate::badges::Badge>,
    /// Where RankOrg links go (`RANKORG_URL`).
    pub rankorg_url: Url,
    /// Billing through Dodo Payments; `None` in self-hosted mode or when keys are missing.
    pub billing: Option<DodoConfig>,
    /// The no-key MCP tier (cloud only; self-hosted refuses it).
    pub mcp: McpAnonConfig,
    /// `CODOSEO_PROBE_URLS`, as the worker reads it: the pages probed per crawl on the
    /// `self_hosted` plan, at most [`MAX_PROBE_URLS`]; `None` when unset or not a whole number.
    /// The web role reads it to show the probe switch and say when the checks are off.
    pub probe_urls: Option<u8>,
    /// The rendered JavaScript sample is on (`CODOSEO_RENDER_CDP_URL` is set, as the worker
    /// reads it). Off, the audit shows nothing of it and reads none of its tables.
    pub render: bool,
    /// Page speed (Google PageSpeed Insights) is on: `CODOSEO_PSI_KEY` is set, as the worker
    /// reads it (`codoseo all --psi-key` turns it on too). Off, nothing of it shows: no audit
    /// section, no trend series, no alert kinds, and the API and MCP say it is off.
    pub psi: bool,
    /// Web Bot Auth: the keys in `CODOSEO_BOT_SIGNING_KEY` that sign CodoSEObot's requests and
    /// are published at `/.well-known/http-message-signatures-directory`. `None` (unset, or a
    /// value that can't be used) signs nothing and the directory answers 404.
    pub bot_auth: Option<Arc<BotAuth>>,
    /// Why `CODOSEO_BOT_SIGNING_KEY` is set but signing is off: a malformed key, or a
    /// `BASE_URL` keys can't be published under. Never holds any of the value. The process
    /// still starts (a bad secret must not take the site down); the server roles log this as
    /// an error, and `codoseo bot-key check` fails on the same input.
    pub bot_auth_error: Option<String>,
    /// The variable that turns this install's anonymous usage data off, if one does:
    /// [`TELEMETRY_VAR`] or [`DO_NOT_TRACK_VAR`]. The hosted service never sends any.
    pub telemetry_off_by: Option<&'static str>,
}

/// `off` stops a self-hosted install's daily anonymous usage data (docs/telemetry.md).
pub const TELEMETRY_VAR: &str = "CODOSEO_TELEMETRY";
/// The cross-tool opt-out (<https://consoledonottrack.com>); it wins over [`TELEMETRY_VAR`].
pub const DO_NOT_TRACK_VAR: &str = "DO_NOT_TRACK";

/// The most pages `CODOSEO_PROBE_URLS` may ask for (the worker clamps to it too).
pub const MAX_PROBE_URLS: u8 = 10;

/// The `User-Agent`s of the hosted connectors that call from shared servers.
pub const DEFAULT_SHARED_CLIENTS: &str = "claude-user,chatgpt,openai-mcp";

/// The no-key MCP tier's limits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpAnonConfig {
    /// Fresh audits agents may start in any 24 hours, over all of them (`MCP_ANON_DAILY_AUDITS`,
    /// default 200). Cached and joined audits don't count.
    pub daily_audits: i64,
    /// Start-monitoring emails the tool may send in any 24 hours (`MCP_ANON_DAILY_EMAILS`,
    /// default 200).
    pub daily_emails: i64,
    /// Lowercase fragments of the `User-Agent` of clients that connect from shared servers
    /// (`MCP_SHARED_CLIENTS`, comma separated, matched case-insensitively). Per-IP limits don't
    /// apply to them, since everyone behind the connector shares an address.
    pub shared_clients: Vec<String>,
}

impl McpAnonConfig {
    /// Whether a request with this `User-Agent` comes from a shared connector.
    pub fn is_shared_client(&self, user_agent: Option<&str>) -> bool {
        let Some(ua) = user_agent else { return false };
        let ua = ua.to_ascii_lowercase();
        self.shared_clients.iter().any(|name| ua.contains(name))
    }
}

/// Written by hand so a stray `{:?}` of the config can't put `SECRET_KEY` or the SMTP password
/// in a log.
impl std::fmt::Debug for Config {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Config")
            .field("mode", &self.mode)
            .field("base_url", &self.base_url.as_str())
            .field("bind", &self.bind)
            .field("secret_key", &"<redacted>")
            .field("smtp_url", &self.smtp_url.as_deref().map(redact_url))
            .field("mail_from", &self.mail_from)
            .field("github", &self.github)
            .field("google", &self.google)
            .field("bot_ip", &self.bot_ip)
            .field("crawler_user_agent", &self.crawler_user_agent)
            .field("turnstile", &self.turnstile)
            .field("ses_feedback", &self.ses_feedback)
            .field("umami", &self.umami)
            .field("client_ip_header", &self.client_ip_header)
            .field("admin_emails", &self.admin_emails)
            .field("landing_badges", &self.landing_badges.len())
            .field("rankorg_url", &self.rankorg_url.as_str())
            .field("billing", &self.billing)
            .field("mcp", &self.mcp)
            .field("probe_urls", &self.probe_urls)
            .field("render", &self.render)
            .field("psi", &self.psi)
            .field("bot_auth", &self.bot_auth)
            .field("bot_auth_error", &self.bot_auth_error)
            .field("telemetry_off_by", &self.telemetry_off_by)
            .finish()
    }
}

/// `url` with its password hidden; text that isn't a URL is hidden whole.
fn redact_url(url: &str) -> String {
    match Url::parse(url) {
        Ok(mut u) => {
            if u.password().is_some() {
                let _ = u.set_password(Some("REDACTED"));
            }
            u.to_string()
        }
        Err(_) => "<redacted>".to_owned(),
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("{0} is not set")]
    Missing(&'static str),
    #[error("{name} is invalid: {reason}")]
    Invalid { name: &'static str, reason: String },
}

/// Which variable turns usage data off. `DO_NOT_TRACK` counts as set unless it says no;
/// `CODOSEO_TELEMETRY` leaves it on only when it says yes, so a misspelt "off" is still off.
fn telemetry_off_by(get: &impl Fn(&str) -> Option<String>) -> Option<&'static str> {
    let says = |name: &str, words: [&str; 4]| {
        get(name).map(|v| words.iter().any(|w| v.trim().eq_ignore_ascii_case(w)))
    };
    if says(DO_NOT_TRACK_VAR, ["0", "false", "no", "off"]) == Some(false) {
        Some(DO_NOT_TRACK_VAR)
    } else if says(TELEMETRY_VAR, ["1", "true", "yes", "on"]) == Some(false) {
        Some(TELEMETRY_VAR)
    } else {
        None
    }
}

const DEFAULT_BIND: &str = "0.0.0.0:8080";
/// The default `MAIL_FROM`; shared with the worker, which sends the alert and digest mail.
pub const DEFAULT_MAIL_FROM: &str = "CodoSEO <hello@codoseo.com>";

impl Config {
    pub fn from_env() -> Result<Config, ConfigError> {
        Config::from_lookup(|k| std::env::var(k).ok())
    }

    /// Reads configuration through `lookup`, so tests can pass a map instead of the process
    /// environment.
    pub fn from_lookup(lookup: impl Fn(&str) -> Option<String>) -> Result<Config, ConfigError> {
        let get = |k: &str| lookup(k).filter(|v| !v.trim().is_empty());

        let mode = match get("CODOSEO_MODE").as_deref() {
            None | Some("selfhost") | Some("self-host") | Some("self_hosted") => Mode::SelfHost,
            Some("cloud") => Mode::Cloud,
            Some(other) => {
                return Err(ConfigError::Invalid {
                    name: "CODOSEO_MODE",
                    reason: format!("expected selfhost or cloud, got {other:?}"),
                });
            }
        };

        let bind_text = get("CODOSEO_BIND").unwrap_or_else(|| DEFAULT_BIND.to_owned());
        let bind: SocketAddr = bind_text.parse().map_err(|e| ConfigError::Invalid {
            name: "CODOSEO_BIND",
            reason: format!("{e}"),
        })?;

        let base_url = match get("BASE_URL") {
            Some(v) => Url::parse(&v).map_err(|e| ConfigError::Invalid {
                name: "BASE_URL",
                reason: e.to_string(),
            })?,
            None if mode == Mode::Cloud => return Err(ConfigError::Missing("BASE_URL")),
            None => Url::parse(&format!("http://localhost:{}", bind.port()))
                .expect("localhost url is valid"),
        };

        let secret_key = match get("SECRET_KEY") {
            Some(v) => v,
            None if mode == Mode::Cloud => return Err(ConfigError::Missing("SECRET_KEY")),
            None => "codoseo-selfhost-dev-key".to_owned(),
        };

        // The cloud's login mail, alert mail and digests all go through this; without it they
        // would only be logged and nobody would ever get one.
        let smtp_url = get("SMTP_URL");
        if mode == Mode::Cloud && smtp_url.is_none() {
            return Err(ConfigError::Missing("SMTP_URL"));
        }

        let github = match (get("GITHUB_CLIENT_ID"), get("GITHUB_CLIENT_SECRET")) {
            (Some(client_id), Some(client_secret)) => Some(GithubConfig {
                client_id,
                client_secret,
                authorize_url: Url::parse("https://github.com/login/oauth/authorize")
                    .expect("static url"),
                token_url: Url::parse("https://github.com/login/oauth/access_token")
                    .expect("static url"),
                api_url: Url::parse("https://api.github.com/").expect("static url"),
            }),
            _ => None,
        };

        let google = match (get("GOOGLE_CLIENT_ID"), get("GOOGLE_CLIENT_SECRET")) {
            (Some(client_id), Some(client_secret)) => Some(GoogleConfig {
                client_id,
                client_secret,
                authorize_url: Url::parse("https://accounts.google.com/o/oauth2/v2/auth")
                    .expect("static url"),
                token_url: Url::parse("https://oauth2.googleapis.com/token").expect("static url"),
                userinfo_url: Url::parse("https://openidconnect.googleapis.com/v1/userinfo")
                    .expect("static url"),
            }),
            _ => None,
        };

        let turnstile = match (get("TURNSTILE_SITE_KEY"), get("TURNSTILE_SECRET")) {
            (Some(site_key), Some(secret)) if mode == Mode::Cloud => {
                let verify = get("TURNSTILE_VERIFY_URL").unwrap_or_else(|| {
                    "https://challenges.cloudflare.com/turnstile/v0/siteverify".to_owned()
                });
                Some(TurnstileConfig {
                    site_key,
                    secret,
                    verify_url: Url::parse(&verify).map_err(|e| ConfigError::Invalid {
                        name: "TURNSTILE_VERIFY_URL",
                        reason: e.to_string(),
                    })?,
                })
            }
            _ => None,
        };

        let umami = umami_from(&get, mode)?;
        let ses_feedback = ses_feedback_from(&get)?;

        let admin_emails = get("ADMIN_EMAILS")
            .unwrap_or_default()
            .split(',')
            .map(str::trim)
            .filter(|e| !e.is_empty())
            .map(crate::auth::email::canonical)
            .collect();
        // Refused rather than ignored: falling back would send CodoSEObot's name from a copy that
        // asked not to.
        let crawler_user_agent = match get(codoseo_core::crawl::CRAWLER_USER_AGENT_VAR) {
            None => None,
            Some(ua) => {
                let ua = ua.trim().to_owned();
                if let Some(reason) = codoseo_core::crawl::own_user_agent_problem(&ua) {
                    return Err(ConfigError::Invalid {
                        name: codoseo_core::crawl::CRAWLER_USER_AGENT_VAR,
                        reason,
                    });
                }
                Some(ua)
            }
        };
        let landing_badges = crate::badges::parse_list(&get("LANDING_BADGES").unwrap_or_default())
            .map_err(|reason| ConfigError::Invalid {
                name: "LANDING_BADGES",
                reason,
            })?;
        let rankorg_url =
            Url::parse(&get("RANKORG_URL").unwrap_or_else(|| "https://rankorg.com".to_owned()))
                .map_err(|e| ConfigError::Invalid {
                    name: "RANKORG_URL",
                    reason: e.to_string(),
                })?;

        let billing = dodo_from(&get, mode)?;
        let mcp = McpAnonConfig {
            daily_audits: count_from(&get, "MCP_ANON_DAILY_AUDITS", 200)?,
            daily_emails: count_from(&get, "MCP_ANON_DAILY_EMAILS", 200)?,
            shared_clients: get("MCP_SHARED_CLIENTS")
                .unwrap_or_else(|| DEFAULT_SHARED_CLIENTS.to_owned())
                .split(',')
                .map(|name| name.trim().to_ascii_lowercase())
                .filter(|name| !name.is_empty())
                .collect(),
        };

        // Read through the raw lookup: a PEM key spans lines, and only its own parser decides
        // what blank means.
        let (bot_auth, bot_auth_error) =
            bot_auth_from(lookup(botauth::ENV_VAR).as_deref(), &base_url, mode);

        Ok(Config {
            mode,
            base_url,
            bind,
            secret_key,
            smtp_url,
            mail_from: get("MAIL_FROM").unwrap_or_else(|| DEFAULT_MAIL_FROM.to_owned()),
            github,
            google,
            bot_ip: get("CODOSEO_BOT_IP"),
            crawler_user_agent,
            turnstile,
            umami,
            ses_feedback,
            client_ip_header: get("CLIENT_IP_HEADER")
                .unwrap_or_else(|| "CF-Connecting-IP".to_owned()),
            admin_emails,
            landing_badges,
            rankorg_url,
            billing,
            mcp,
            probe_urls: get("CODOSEO_PROBE_URLS")
                .and_then(|v| v.trim().parse::<u32>().ok())
                .map(|n| n.min(u32::from(MAX_PROBE_URLS)) as u8),
            render: get("CODOSEO_RENDER_CDP_URL").is_some_and(|v| !v.trim().is_empty()),
            psi: get("CODOSEO_PSI_KEY").is_some_and(|v| !v.trim().is_empty()),
            bot_auth,
            bot_auth_error,
            telemetry_off_by: telemetry_off_by(&get),
        })
    }

    /// The pages a crawl on `plan` probes: the plan's own number, or `CODOSEO_PROBE_URLS` on the
    /// `self_hosted` plan. 0 means the fetch checks are off on this install. Always 0 in the
    /// cloud: the hosted service never sends another bot's user agent.
    pub fn probe_urls_for(&self, plan: Plan) -> u8 {
        if self.mode == Mode::Cloud {
            return 0;
        }
        match (plan, self.probe_urls) {
            (Plan::SelfHosted, Some(n)) => n,
            _ => codoseo_core::plan::PlanLimits::for_plan(plan).probe_urls,
        }
    }

    /// Cookies get `Secure` whenever the app is served over https.
    pub fn secure_cookies(&self) -> bool {
        self.base_url.scheme() == "https"
    }

    /// The origin every POST must come from (`scheme://host[:port]`).
    pub fn origin(&self) -> String {
        self.base_url.origin().ascii_serialization()
    }

    /// Whether this deployment's crawler is the CodoSEObot that Cloudflare lists as a verified
    /// bot ([`CLOUDFLARE_RADAR_BOT_URL`]): requests signed with `Signature-Agent:
    /// "https://codoseo.com"` under CodoSEObot's own name. False for every other install (a
    /// self-hosted copy, a licensee's own name, a test server), so none of them claims it.
    pub fn cloudflare_verified_bot(&self) -> bool {
        self.crawler_user_agent.is_none()
            && self
                .bot_auth
                .as_deref()
                .is_some_and(|a| a.agent_origin() == CODOSEO_AGENT_ORIGIN)
    }

    /// Points the app at `base_url` (the `--bind` address when `BASE_URL` is unset), rebuilding
    /// the Web Bot Auth keys from `CODOSEO_BOT_SIGNING_KEY` so their directory URL follows.
    pub fn rebase(&mut self, base_url: Url, lookup: impl Fn(&str) -> Option<String>) {
        (self.bot_auth, self.bot_auth_error) =
            bot_auth_from(lookup(botauth::ENV_VAR).as_deref(), &base_url, self.mode);
        self.base_url = base_url;
    }

    /// A config for tests and local tools: self-hosted, `http://localhost:8080`.
    pub fn for_tests() -> Config {
        Config::from_lookup(|_| None).expect("defaults are valid")
    }
}

/// The Web Bot Auth keys in `value` (`CODOSEO_BOT_SIGNING_KEY`), published under `base_url`,
/// or why there are none. Unset or blank is off, with no error. In the cloud the address must
/// be public https; self-hosted, a localhost address is accepted for a local trial. A value that
/// can't be used turns signing off with the reason, rather than stopping the process.
fn bot_auth_from(
    value: Option<&str>,
    base_url: &Url,
    mode: Mode,
) -> (Option<Arc<BotAuth>>, Option<String>) {
    match BotAuth::from_env_value(value, base_url, mode != Mode::Cloud) {
        Ok(auth) => (auth.map(Arc::new), None),
        Err(e) => (None, Some(e.to_string())),
    }
}

/// A whole number of at least 0 from `name`, or `default` when it isn't set.
fn count_from(
    get: &impl Fn(&str) -> Option<String>,
    name: &'static str,
    default: i64,
) -> Result<i64, ConfigError> {
    let Some(raw) = get(name) else {
        return Ok(default);
    };
    raw.trim()
        .parse::<i64>()
        .ok()
        .filter(|n| *n >= 0)
        .ok_or_else(|| ConfigError::Invalid {
            name,
            reason: format!("expected a whole number of 0 or more, got {raw:?}"),
        })
}

/// Umami needs both values. With only one set the tracker would load without reporting
/// anywhere (or not load at all), so it stays off and startup says why.
fn ses_feedback_from(
    get: &impl Fn(&str) -> Option<String>,
) -> Result<Option<SesFeedbackConfig>, ConfigError> {
    let Some(topic_arn) = get("SES_SNS_TOPIC_ARN").map(|v| v.trim().to_owned()) else {
        return Ok(None);
    };
    // arn:aws:sns:<region>:<account>:<name>, or arn:aws-cn / arn:aws-us-gov.
    let shape = topic_arn.starts_with("arn:aws") && topic_arn.split(':').nth(2) == Some("sns");
    if !shape || topic_arn.split(':').count() != 6 {
        return Err(ConfigError::Invalid {
            name: "SES_SNS_TOPIC_ARN",
            reason: format!("expected an SNS topic ARN, got {topic_arn:?}"),
        });
    }
    let sns_base_url = get("SNS_BASE_URL")
        .map(|v| {
            Url::parse(v.trim()).map_err(|e| ConfigError::Invalid {
                name: "SNS_BASE_URL",
                reason: e.to_string(),
            })
        })
        .transpose()?;
    Ok(Some(SesFeedbackConfig {
        topic_arn,
        sns_base_url,
    }))
}

fn umami_from(
    get: &impl Fn(&str) -> Option<String>,
    mode: Mode,
) -> Result<Option<UmamiConfig>, ConfigError> {
    if mode != Mode::Cloud {
        return Ok(None);
    }
    let get = |k: &str| get(k).map(|v| v.trim().to_owned());
    match (get("UMAMI_SCRIPT_URL"), get("UMAMI_WEBSITE_ID")) {
        (Some(script), Some(website_id)) => {
            let script_url = Url::parse(&script).map_err(|e| ConfigError::Invalid {
                name: "UMAMI_SCRIPT_URL",
                reason: e.to_string(),
            })?;
            if !matches!(script_url.scheme(), "https" | "http") {
                return Err(ConfigError::Invalid {
                    name: "UMAMI_SCRIPT_URL",
                    reason: format!("expected an http(s) URL, got {script:?}"),
                });
            }
            Ok(Some(UmamiConfig {
                script_url,
                website_id,
            }))
        }
        (None, None) => Ok(None),
        (script, _) => {
            let missing = if script.is_none() {
                "UMAMI_SCRIPT_URL"
            } else {
                "UMAMI_WEBSITE_ID"
            };
            tracing::warn!(missing, "Umami analytics is off: set both UMAMI_* values");
            Ok(None)
        }
    }
}

const DODO_KEYS: [&str; 4] = [
    "DODO_API_KEY",
    "DODO_WEBHOOK_SECRET",
    "DODO_PRODUCT_LITE",
    "DODO_PRODUCT_PRO",
];

/// Read before the cloud plans became Lite and Pro, when `DODO_PRODUCT_PRO` sold the $9 plan and
/// this one the $19 plan. A server that still sets it has most likely not moved its products
/// over, so it gets a warning; with `DODO_PRODUCT_LITE` unset billing also stays off.
const DODO_RETIRED_KEY: &str = "DODO_PRODUCT_AGENCY";

/// The Dodo keys that are missing when some, but not all, of the four are set: a half-filled
/// config silently turns billing off, which is worth a startup warning.
fn dodo_missing_keys(get: &impl Fn(&str) -> Option<String>) -> Option<Vec<&'static str>> {
    let missing: Vec<&'static str> = DODO_KEYS.into_iter().filter(|k| get(k).is_none()).collect();
    (!missing.is_empty() && missing.len() < DODO_KEYS.len()).then_some(missing)
}

/// Dodo's API carries the bearer key, so it is https only; a local address is allowed for
/// tests and local fakes.
fn dodo_url_allowed(url: &Url) -> bool {
    url.scheme() == "https"
        || (url.scheme() == "http"
            && matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]")))
}

fn dodo_from(
    get: &impl Fn(&str) -> Option<String>,
    mode: Mode,
) -> Result<Option<DodoConfig>, ConfigError> {
    if mode != Mode::Cloud {
        return Ok(None);
    }
    if get(DODO_RETIRED_KEY).is_some() {
        tracing::warn!(
            "DODO_PRODUCT_AGENCY is no longer read: set DODO_PRODUCT_LITE ($9) and \
             DODO_PRODUCT_PRO ($19)"
        );
    }
    if let Some(missing) = dodo_missing_keys(get) {
        tracing::warn!(
            missing = %missing.join(", "),
            "Dodo billing is off: some of the four DODO_* keys are set but not all"
        );
    }
    // Values pasted from a dashboard often carry a trailing newline or space.
    let get = |k: &str| get(k).map(|v| v.trim().to_owned());
    let (Some(api_key), Some(webhook_secret), Some(product_lite), Some(product_pro)) = (
        get("DODO_API_KEY"),
        get("DODO_WEBHOOK_SECRET"),
        get("DODO_PRODUCT_LITE"),
        get("DODO_PRODUCT_PRO"),
    ) else {
        return Ok(None);
    };
    // One product for both plans would sell Pro at the Lite price (or the reverse): a sign the
    // products weren't moved over, so billing stays off rather than guess.
    if product_lite == product_pro {
        tracing::warn!(
            "Dodo billing is off: DODO_PRODUCT_LITE and DODO_PRODUCT_PRO name the same product"
        );
        return Ok(None);
    }
    let invalid = |name, reason: &str| ConfigError::Invalid {
        name,
        reason: reason.to_owned(),
    };
    // The same check the webhook verifier makes, so a bad key fails at startup, not on the
    // first delivery.
    crate::billing::dodo::key(&webhook_secret).map_err(|_| {
        invalid(
            "DODO_WEBHOOK_SECRET",
            "expected the whsec_ secret from Dodo (base64, at least 16 bytes)",
        )
    })?;
    let api_url = match get("DODO_API_URL") {
        Some(v) => v,
        None => match get("DODO_ENV").as_deref() {
            None | Some("test") => "https://test.dodopayments.com".to_owned(),
            Some("live") => "https://live.dodopayments.com".to_owned(),
            Some(other) => {
                return Err(ConfigError::Invalid {
                    name: "DODO_ENV",
                    reason: format!("expected test or live, got {other:?}"),
                });
            }
        },
    };
    let api_url = Url::parse(&api_url).map_err(|e| ConfigError::Invalid {
        name: "DODO_API_URL",
        reason: e.to_string(),
    })?;
    if !dodo_url_allowed(&api_url) {
        return Err(invalid(
            "DODO_API_URL",
            "must be https (http only for localhost or 127.0.0.1)",
        ));
    }
    Ok(Some(DodoConfig {
        api_key,
        webhook_secret,
        product_lite,
        product_pro,
        api_url,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    const CLOUD: [(&str, &str); 4] = [
        ("CODOSEO_MODE", "cloud"),
        ("BASE_URL", "https://codoseo.com"),
        ("SECRET_KEY", "k"),
        ("SMTP_URL", "smtp://127.0.0.1:2525"),
    ];
    const DODO: [(&str, &str); 4] = [
        ("DODO_API_KEY", "key_1"),
        ("DODO_WEBHOOK_SECRET", "whsec_c2VjcmV0LTAxMjM0NTY3ODlhYg=="),
        ("DODO_PRODUCT_LITE", "pdt_lite"),
        ("DODO_PRODUCT_PRO", "pdt_pro"),
    ];

    fn cloud_with(extra: &[(&str, &str)]) -> Result<Config, ConfigError> {
        let all: Vec<_> = CLOUD.iter().chain(extra.iter()).copied().collect();
        cfg(&all)
    }

    fn cfg(pairs: &[(&str, &str)]) -> Result<Config, ConfigError> {
        let map: HashMap<String, String> = pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        Config::from_lookup(|k| map.get(k).cloned())
    }

    #[test]
    fn probe_urls_are_read_like_the_worker_reads_them() {
        let urls = |v: &str| cfg(&[("CODOSEO_PROBE_URLS", v)]).unwrap().probe_urls;
        assert_eq!(urls("0"), Some(0));
        assert_eq!(urls(" 3 "), Some(3));
        assert_eq!(urls("50"), Some(10));
        assert_eq!(urls("many"), None);
        assert_eq!(urls(""), None);
        let off = cfg(&[("CODOSEO_PROBE_URLS", "0")]).unwrap();
        assert_eq!(off.probe_urls_for(Plan::SelfHosted), 0);
        assert_eq!(
            off.probe_urls_for(Plan::Lite),
            3,
            "cloud plans keep their caps"
        );
        assert_eq!(cfg(&[]).unwrap().probe_urls_for(Plan::SelfHosted), 5);
        // The hosted service never probes, whatever the plan.
        let cloud = cfg(&CLOUD).unwrap();
        for plan in [Plan::Free, Plan::Lite, Plan::Pro] {
            assert_eq!(cloud.probe_urls_for(plan), 0, "{plan:?}");
        }
    }

    #[test]
    fn crawler_user_agent_names_the_deployment_but_never_codoseobot() {
        let own = "Mozilla/5.0 (compatible; ExampleBot/1.0; +https://example.com/bot)";
        assert_eq!(cfg(&[]).unwrap().crawler_user_agent, None);
        assert_eq!(
            cfg(&[("CRAWLER_USER_AGENT", &format!(" {own} "))])
                .unwrap()
                .crawler_user_agent
                .as_deref(),
            Some(own)
        );
        assert_eq!(
            cloud_with(&[("CRAWLER_USER_AGENT", own)])
                .unwrap()
                .crawler_user_agent
                .as_deref(),
            Some(own),
            "a licensee's cloud deployment names itself too"
        );
        assert!(matches!(
            cloud_with(&[("CRAWLER_USER_AGENT", codoseo_core::crawl::USER_AGENT)]),
            Err(ConfigError::Invalid {
                name: "CRAWLER_USER_AGENT",
                ..
            })
        ));
    }

    #[test]
    fn self_hosted_defaults() {
        let c = cfg(&[]).unwrap();
        assert_eq!(c.mode, Mode::SelfHost);
        assert_eq!(c.base_url.as_str(), "http://localhost:8080/");
        assert!(!c.secure_cookies());
        assert!(c.github.is_none());
    }

    #[test]
    fn cloud_requires_base_url_and_secret() {
        assert!(matches!(
            cfg(&[("CODOSEO_MODE", "cloud")]),
            Err(ConfigError::Missing("BASE_URL"))
        ));
        assert!(matches!(
            cfg(&[
                ("CODOSEO_MODE", "cloud"),
                ("BASE_URL", "https://codoseo.com")
            ]),
            Err(ConfigError::Missing("SECRET_KEY"))
        ));
        let c = cloud_with(&[]).unwrap();
        assert!(c.secure_cookies());
        assert_eq!(c.origin(), "https://codoseo.com");
    }

    #[test]
    fn cloud_requires_smtp_but_self_hosted_may_log_mail() {
        let no_smtp = [
            ("CODOSEO_MODE", "cloud"),
            ("BASE_URL", "https://codoseo.com"),
            ("SECRET_KEY", "k"),
        ];
        assert!(matches!(
            cfg(&no_smtp),
            Err(ConfigError::Missing("SMTP_URL"))
        ));
        let blank: Vec<_> = no_smtp
            .iter()
            .chain([("SMTP_URL", "  ")].iter())
            .copied()
            .collect();
        assert!(matches!(cfg(&blank), Err(ConfigError::Missing("SMTP_URL"))));
        assert!(cfg(&[]).unwrap().smtp_url.is_none());
    }

    #[test]
    fn debug_hides_the_secret_key_and_the_smtp_password() {
        let c = cloud_with(&[
            ("SECRET_KEY", "hunter2-the-key"),
            ("SMTP_URL", "smtps://mailer:p4ssw0rd-x@mail.example.com:465"),
            ("GITHUB_CLIENT_ID", "gh-id"),
            ("GITHUB_CLIENT_SECRET", "gh-secret-value"),
            ("GOOGLE_CLIENT_ID", "g-id"),
            ("GOOGLE_CLIENT_SECRET", "g-secret-value"),
        ])
        .unwrap();
        let shown = format!("{c:?}");
        for secret in [
            "hunter2-the-key",
            "p4ssw0rd-x",
            "gh-secret-value",
            "g-secret-value",
        ] {
            assert!(!shown.contains(secret), "{secret} leaked: {shown}");
        }
        assert!(shown.contains("mail.example.com"), "{shown}");
        assert!(shown.contains("mailer"), "{shown}");
        // A value that isn't a URL is hidden whole.
        let odd = cloud_with(&[("SMTP_URL", "not a url p4ssw0rd-y")]).unwrap();
        assert!(!format!("{odd:?}").contains("p4ssw0rd-y"));
    }

    #[test]
    fn the_no_key_tier_has_defaults_and_reads_its_limits() {
        let d = cfg(&[]).unwrap().mcp;
        assert_eq!((d.daily_audits, d.daily_emails), (200, 200));
        assert_eq!(d.shared_clients, ["claude-user", "chatgpt", "openai-mcp"]);

        let c = cfg(&[
            ("MCP_ANON_DAILY_AUDITS", " 50 "),
            ("MCP_ANON_DAILY_EMAILS", "0"),
            ("MCP_SHARED_CLIENTS", " Claude-User , ,Cursor "),
        ])
        .unwrap()
        .mcp;
        assert_eq!((c.daily_audits, c.daily_emails), (50, 0));
        assert_eq!(c.shared_clients, ["claude-user", "cursor"]);

        for bad in ["many", "-1", "1.5"] {
            assert!(cfg(&[("MCP_ANON_DAILY_AUDITS", bad)]).is_err(), "{bad}");
            assert!(cfg(&[("MCP_ANON_DAILY_EMAILS", bad)]).is_err(), "{bad}");
        }
        // A blank value is "not set".
        assert_eq!(
            cfg(&[("MCP_ANON_DAILY_AUDITS", " ")])
                .unwrap()
                .mcp
                .daily_audits,
            200
        );
    }

    #[test]
    fn shared_clients_are_matched_by_user_agent_fragment_ignoring_case() {
        let mcp = cfg(&[]).unwrap().mcp;
        assert!(mcp.is_shared_client(Some("Claude-User/1.0 (+https://anthropic.com)")));
        assert!(mcp.is_shared_client(Some("Mozilla/5.0 ChatGPT-User/1.0")));
        assert!(mcp.is_shared_client(Some("openai-mcp/1.2")));
        assert!(!mcp.is_shared_client(Some("claude-code/2.0 (cli)")));
        assert!(!mcp.is_shared_client(Some("node")));
        assert!(!mcp.is_shared_client(None));
        let none = cfg(&[("MCP_SHARED_CLIENTS", ",")]).unwrap().mcp;
        assert!(!none.is_shared_client(Some("claude-user")));
    }

    #[test]
    fn telemetry_is_on_unless_a_variable_turns_it_off() {
        let off_by = |env: &[(&str, &str)]| cfg(env).unwrap().telemetry_off_by;
        for on in ["", " ", "on", "1", "TRUE", " yes "] {
            assert_eq!(off_by(&[(TELEMETRY_VAR, on)]), None, "{on:?}");
        }
        // A value nobody listed was meant to turn it off.
        for off in ["off", "OFF", "0", "false", "no", "disabled"] {
            assert_eq!(
                off_by(&[(TELEMETRY_VAR, off)]),
                Some(TELEMETRY_VAR),
                "{off:?}"
            );
        }
        for on in ["", "0", "false"] {
            assert_eq!(off_by(&[(DO_NOT_TRACK_VAR, on)]), None, "{on:?}");
        }
        for off in ["1", "true", "yes"] {
            assert_eq!(
                off_by(&[(DO_NOT_TRACK_VAR, off), (TELEMETRY_VAR, "on")]),
                Some(DO_NOT_TRACK_VAR),
                "{off:?}"
            );
        }
    }

    #[test]
    fn unknown_mode_is_rejected() {
        assert!(cfg(&[("CODOSEO_MODE", "nope")]).is_err());
    }

    #[test]
    fn umami_needs_both_values_and_the_cloud() {
        let keys = [
            ("UMAMI_SCRIPT_URL", " https://stats.example.com/script.js "),
            ("UMAMI_WEBSITE_ID", "b9cc7518-902b-4283-adf6-e621a5a3bdf7"),
        ];
        let both: Vec<_> = CLOUD.iter().chain(keys.iter()).copied().collect();
        let u = cfg(&both).unwrap().umami.expect("configured");
        assert_eq!(u.script_url.as_str(), "https://stats.example.com/script.js");
        assert_eq!(u.website_id, "b9cc7518-902b-4283-adf6-e621a5a3bdf7");
        let one: Vec<_> = CLOUD.iter().chain(keys[1..].iter()).copied().collect();
        assert!(cfg(&one).unwrap().umami.is_none());
        // Self-hosted pages load nothing from outside, so never the tracker.
        assert!(cfg(&keys).unwrap().umami.is_none());
        for bad in ["not a url", "javascript:alert(1)"] {
            let bad = [("UMAMI_SCRIPT_URL", bad), keys[1]];
            let env: Vec<_> = CLOUD.iter().chain(bad.iter()).copied().collect();
            assert!(cfg(&env).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn ses_feedback_needs_a_topic_arn_of_the_right_shape() {
        assert!(cfg(&[]).unwrap().ses_feedback.is_none());
        let c = cfg(&[(
            "SES_SNS_TOPIC_ARN",
            " arn:aws:sns:eu-north-1:123456789012:codoseo-ses ",
        )])
        .unwrap();
        let f = c.ses_feedback.expect("configured");
        assert_eq!(
            f.topic_arn,
            "arn:aws:sns:eu-north-1:123456789012:codoseo-ses"
        );
        assert!(f.sns_base_url.is_none());
        let with_base = cfg(&[
            ("SES_SNS_TOPIC_ARN", "arn:aws:sns:eu-north-1:1:t"),
            ("SNS_BASE_URL", "http://127.0.0.1:9/"),
        ])
        .unwrap();
        assert_eq!(
            with_base
                .ses_feedback
                .unwrap()
                .sns_base_url
                .unwrap()
                .as_str(),
            "http://127.0.0.1:9/"
        );
        for bad in [
            "topic",
            "arn:aws:sqs:eu-north-1:1:q",
            "arn:aws:sns:eu-north-1:1",
        ] {
            assert!(cfg(&[("SES_SNS_TOPIC_ARN", bad)]).is_err(), "{bad}");
        }
        assert!(
            cfg(&[
                ("SES_SNS_TOPIC_ARN", "arn:aws:sns:eu-north-1:1:t"),
                ("SNS_BASE_URL", "not a url"),
            ])
            .is_err()
        );
    }

    #[test]
    fn turnstile_needs_both_keys_and_the_cloud() {
        let keys = [("TURNSTILE_SITE_KEY", "a"), ("TURNSTILE_SECRET", "b")];
        let cloud = CLOUD;
        let both: Vec<_> = cloud.iter().chain(keys.iter()).copied().collect();
        let t = cfg(&both).unwrap().turnstile.expect("configured");
        assert_eq!(t.site_key, "a");
        assert!(t.verify_url.as_str().contains("challenges.cloudflare.com"));
        let one: Vec<_> = cloud.iter().chain(keys[..1].iter()).copied().collect();
        assert!(cfg(&one).unwrap().turnstile.is_none());
        // Self-hosted never shows Turnstile, even with keys set.
        assert!(cfg(&keys).unwrap().turnstile.is_none());
    }

    #[test]
    fn admins_are_matched_on_canonical_emails() {
        let c = cfg(&[("ADMIN_EMAILS", " Boss@Example.com , o.ther+x@gmail.com ,, ")]).unwrap();
        assert_eq!(c.admin_emails, ["boss@example.com", "other@gmail.com"]);
        assert!(cfg(&[]).unwrap().admin_emails.is_empty());
    }

    #[test]
    fn rankorg_has_a_default_and_rejects_nonsense() {
        assert_eq!(
            cfg(&[]).unwrap().rankorg_url.as_str(),
            "https://rankorg.com/"
        );
        assert!(cfg(&[("RANKORG_URL", "not a url")]).is_err());
    }

    #[test]
    fn the_client_ip_header_has_a_default() {
        assert_eq!(cfg(&[]).unwrap().client_ip_header, "CF-Connecting-IP");
        assert_eq!(
            cfg(&[("CLIENT_IP_HEADER", "X-Real-IP")])
                .unwrap()
                .client_ip_header,
            "X-Real-IP"
        );
    }

    #[test]
    fn mail_from_has_a_default() {
        assert_eq!(cfg(&[]).unwrap().mail_from, "CodoSEO <hello@codoseo.com>");
        assert_eq!(
            cfg(&[("MAIL_FROM", "Me <me@example.com>")])
                .unwrap()
                .mail_from,
            "Me <me@example.com>"
        );
    }

    #[test]
    fn google_needs_both_keys() {
        assert!(cfg(&[("GOOGLE_CLIENT_ID", "a")]).unwrap().google.is_none());
        assert!(
            cfg(&[("GOOGLE_CLIENT_ID", "a"), ("GOOGLE_CLIENT_SECRET", "b")])
                .unwrap()
                .google
                .is_some()
        );
    }

    #[test]
    fn github_needs_both_keys() {
        assert!(cfg(&[("GITHUB_CLIENT_ID", "a")]).unwrap().github.is_none());
        assert!(
            cfg(&[("GITHUB_CLIENT_ID", "a"), ("GITHUB_CLIENT_SECRET", "b")])
                .unwrap()
                .github
                .is_some()
        );
    }

    #[test]
    fn billing_needs_all_four_keys_and_the_cloud() {
        let d = cloud_with(&DODO).unwrap().billing.expect("configured");
        assert_eq!(d.api_key, "key_1");
        assert_eq!(d.plan_for_product("pdt_lite"), Some(Plan::Lite));
        assert_eq!(d.plan_for_product("pdt_pro"), Some(Plan::Pro));
        assert_eq!(d.plan_for_product("pdt_other"), None);
        assert_eq!(d.product_for(Plan::Lite), Some("pdt_lite"));
        assert_eq!(d.product_for(Plan::Free), None);
        for skip in 0..DODO.len() {
            let some: Vec<_> = DODO
                .iter()
                .enumerate()
                .filter(|(i, _)| *i != skip)
                .map(|(_, kv)| *kv)
                .collect();
            assert!(
                cloud_with(&some).unwrap().billing.is_none(),
                "without {skip}"
            );
        }
        // Self-hosted never bills, even with every key set.
        assert!(cfg(&DODO).unwrap().billing.is_none());
    }

    #[test]
    fn dodo_values_are_trimmed() {
        let spaced = [
            ("DODO_API_KEY", " key_1 \n"),
            (
                "DODO_WEBHOOK_SECRET",
                " whsec_c2VjcmV0LTAxMjM0NTY3ODlhYg== ",
            ),
            ("DODO_PRODUCT_LITE", " pdt_lite "),
            ("DODO_PRODUCT_PRO", "\tpdt_pro"),
        ];
        let d = cloud_with(&spaced).unwrap().billing.expect("configured");
        assert_eq!(d.api_key, "key_1");
        assert_eq!(d.product_lite, "pdt_lite");
        assert_eq!(d.product_pro, "pdt_pro");
        assert_eq!(d.webhook_secret, "whsec_c2VjcmV0LTAxMjM0NTY3ODlhYg==");
    }

    #[test]
    fn a_partly_set_dodo_config_names_the_missing_keys() {
        let get = |pairs: &'static [(&'static str, &'static str)]| {
            move |k: &str| {
                pairs
                    .iter()
                    .find(|(n, _)| *n == k)
                    .map(|(_, v)| (*v).to_owned())
            }
        };
        assert_eq!(
            dodo_missing_keys(&get(&[("DODO_API_KEY", "k"), ("DODO_PRODUCT_LITE", "p")])),
            Some(vec!["DODO_WEBHOOK_SECRET", "DODO_PRODUCT_PRO"])
        );
        // None set, or all set: nothing to warn about.
        assert_eq!(dodo_missing_keys(&get(&[])), None);
        assert_eq!(
            dodo_missing_keys(&get(&[
                ("DODO_API_KEY", "k"),
                ("DODO_WEBHOOK_SECRET", "s"),
                ("DODO_PRODUCT_LITE", "l"),
                ("DODO_PRODUCT_PRO", "p"),
            ])),
            None
        );
    }

    #[test]
    fn a_config_from_before_lite_keeps_billing_off() {
        // The keys as the cloud set them when Pro was $9 and Agency $19: the old Pro product
        // must not be sold as the new $19 Pro.
        let stale = [
            ("DODO_API_KEY", "key_1"),
            ("DODO_WEBHOOK_SECRET", "whsec_c2VjcmV0LTAxMjM0NTY3ODlhYg=="),
            ("DODO_PRODUCT_PRO", "pdt_old_pro_9"),
            ("DODO_PRODUCT_AGENCY", "pdt_old_agency_19"),
        ];
        assert!(cloud_with(&stale).unwrap().billing.is_none());
        let get = |k: &str| {
            stale
                .iter()
                .find(|(n, _)| *n == k)
                .map(|(_, v)| (*v).to_owned())
        };
        assert_eq!(dodo_missing_keys(&get), Some(vec!["DODO_PRODUCT_LITE"]));
        assert!(get(DODO_RETIRED_KEY).is_some(), "warned about");

        // Half moved over: Lite set to the old $9 product, Pro still holding it too.
        let half: Vec<_> = stale
            .iter()
            .copied()
            .chain([("DODO_PRODUCT_LITE", "pdt_old_pro_9")])
            .collect();
        assert!(cloud_with(&half).unwrap().billing.is_none());

        // Moved over, with the retired key left behind: billing on, the products as named.
        let moved = [
            ("DODO_API_KEY", "key_1"),
            ("DODO_WEBHOOK_SECRET", "whsec_c2VjcmV0LTAxMjM0NTY3ODlhYg=="),
            ("DODO_PRODUCT_LITE", "pdt_old_pro_9"),
            ("DODO_PRODUCT_PRO", "pdt_old_agency_19"),
            ("DODO_PRODUCT_AGENCY", "pdt_old_agency_19"),
        ];
        let d = cloud_with(&moved).unwrap().billing.expect("configured");
        assert_eq!(d.plan_for_product("pdt_old_pro_9"), Some(Plan::Lite));
        assert_eq!(d.plan_for_product("pdt_old_agency_19"), Some(Plan::Pro));
    }

    #[test]
    fn the_dodo_api_url_must_be_https_unless_it_is_local() {
        let url = |u: &str| {
            let all: Vec<_> = DODO
                .iter()
                .chain([("DODO_API_URL", u)].iter())
                .copied()
                .collect();
            cloud_with(&all)
        };
        assert!(url("https://dodo.example.com").is_ok());
        assert!(url("http://127.0.0.1:9/").is_ok());
        assert!(url("http://localhost:9/").is_ok());
        assert!(url("http://test.dodopayments.com").is_err());
        assert!(url("http://10.0.0.5/").is_err());
        assert!(url("ftp://127.0.0.1/").is_err());
    }

    #[test]
    fn dodo_runs_against_test_mode_unless_told_otherwise() {
        let url = |extra: &[(&str, &str)]| {
            let all: Vec<_> = DODO.iter().chain(extra.iter()).copied().collect();
            cloud_with(&all)
                .unwrap()
                .billing
                .unwrap()
                .api_url
                .to_string()
        };
        assert_eq!(url(&[]), "https://test.dodopayments.com/");
        assert_eq!(
            url(&[("DODO_ENV", "live")]),
            "https://live.dodopayments.com/"
        );
        assert_eq!(
            url(&[
                ("DODO_ENV", "live"),
                ("DODO_API_URL", "http://127.0.0.1:9/")
            ]),
            "http://127.0.0.1:9/"
        );
        let bad: Vec<_> = DODO
            .iter()
            .chain([("DODO_ENV", "prod")].iter())
            .copied()
            .collect();
        assert!(cloud_with(&bad).is_err());
    }

    #[test]
    fn the_webhook_secret_must_be_a_whsec_key() {
        let mut keys = DODO.to_vec();
        keys[1] = ("DODO_WEBHOOK_SECRET", "not-a-secret");
        assert!(cloud_with(&keys).is_err());
        keys[1] = ("DODO_WEBHOOK_SECRET", "whsec_%%%");
        assert!(cloud_with(&keys).is_err());
        // An empty or tiny key would sign (and verify) anything cheaply.
        for short in ["whsec_", "whsec_YQ==", "whsec_c2VjcmV0LTAxMjM0NQ=="] {
            keys[1] = ("DODO_WEBHOOK_SECRET", short);
            assert!(cloud_with(&keys).is_err(), "{short}");
        }
        keys[1] = ("DODO_WEBHOOK_SECRET", "whsec_MDEyMzQ1Njc4OWFiY2RlZg==");
        assert!(cloud_with(&keys).unwrap().billing.is_some());
    }
}
