//! Outgoing messages: email, Slack, Discord and signed webhooks, plus the encryption that keeps
//! channel targets (webhook URLs and secrets) safe at rest.

pub mod crypto;
pub mod deliver;
pub mod digest;
pub mod discord;
pub mod email;
pub mod letter;
pub mod letters;
pub mod message;
pub mod slack;
pub mod webhook;

pub use crypto::{AccessKey, ChannelKey, CryptoError};
pub use deliver::{ChannelKind, ChannelTarget, DeliveryError, GuardedHttp, TargetError, deliver};
pub use email::{Email, MailError, Mailer};
pub use letter::{Button, Group, Icon, Letter, Line, Link, Mood, Row, Score, Section, Tone};
pub use message::{AlertItem, AlertKind, AlertMessage, EmailOptions};
