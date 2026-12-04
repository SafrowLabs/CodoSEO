//! `codoseo bot-key check`: validates a Web Bot Auth signing key before it is set on a server.
//! Reads the value from `CODOSEO_BOT_SIGNING_KEY` (or standard input with `--stdin`), parses it
//! exactly as the web app and worker will at startup, and prints each key's id and public JWK.
//! The private key is never printed, and an error never repeats the value.

use std::io::{Read, Write};

use clap::{Args, Subcommand};
use codoseo_crawler::botauth::{self, BotAuth, parse_keys};

use super::{CliError, EXIT_OK, Outcome};

#[derive(Debug, Args)]
pub struct BotKeyArgs {
    #[command(subcommand)]
    command: BotKeyCommand,
}

#[derive(Debug, Subcommand)]
enum BotKeyCommand {
    /// Check a signing key (CODOSEO_BOT_SIGNING_KEY, or --stdin) and print its key id and public
    /// JWK, never the private key
    Check(CheckArgs),
}

#[derive(Debug, Args)]
struct CheckArgs {
    /// Read the key(s) from standard input instead of CODOSEO_BOT_SIGNING_KEY
    #[arg(long)]
    stdin: bool,
    /// Also check the public address the keys will be published under, as the cloud requires
    /// it (public https, no username or password); defaults to BASE_URL when that is set
    #[arg(long)]
    base_url: Option<url::Url>,
}

pub fn run(args: BotKeyArgs) -> Outcome {
    let BotKeyCommand::Check(args) = args.command;
    let value = if args.stdin {
        let mut s = String::new();
        std::io::stdin()
            .read_to_string(&mut s)
            .map_err(|e| CliError::msg(format!("cannot read standard input: {e}")))?;
        s
    } else {
        std::env::var(botauth::ENV_VAR).map_err(|_| {
            CliError::msg(format!(
                "{} is not set (or pass the key on standard input with --stdin)",
                botauth::ENV_VAR
            ))
        })?
    };
    let base = match args.base_url {
        Some(u) => Some(u),
        None => match std::env::var("BASE_URL") {
            Ok(v) if !v.trim().is_empty() => Some(
                url::Url::parse(v.trim())
                    .map_err(|e| CliError::msg(format!("BASE_URL is invalid: {e}")))?,
            ),
            _ => None,
        },
    };
    let mut w = std::io::stdout().lock();
    write_check(&mut w, &value, base.as_ref())?;
    w.flush()?;
    Ok(EXIT_OK)
}

/// Writes what `value` holds, or fails with the reason the server would give at startup.
fn write_check(w: &mut impl Write, value: &str, base: Option<&url::Url>) -> Result<(), CliError> {
    let invalid =
        |e: botauth::KeyError| CliError::msg(format!("{} is invalid: {e}", botauth::ENV_VAR));
    if value.trim().is_empty() {
        return Err(CliError::msg(format!(
            "the value is blank: a blank {} means signing is off",
            botauth::ENV_VAR
        )));
    }
    let keys = parse_keys(value).map_err(invalid)?;
    for (i, k) in keys.iter().enumerate() {
        let role = if i == 0 {
            "signs requests and the directory"
        } else {
            "published, signs the directory only"
        };
        writeln!(w, "key {}: {} ({role})", i + 1, k.keyid())?;
        writeln!(
            w,
            r#"  {{"kty":"OKP","crv":"Ed25519","kid":"{}","x":"{}","use":"sig"}}"#,
            k.keyid(),
            k.public_x()
        )?;
    }
    if let Some(base) = base {
        let auth = BotAuth::new(keys, base, false).map_err(invalid)?;
        writeln!(w, "directory: {}", auth.directory_url())?;
    }
    writeln!(w, "ok")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// test-key-ed25519 from RFC 9421 appendix B.1.4 (published, never for use).
    const RFC_KEY: &str = "MC4CAQAwBQYDK2VwBCIEIJ+DYvh6SEqVTm50DFtMDoQikTmiCqirVv9mWG9qfSnF";

    fn check(value: &str, base: Option<&str>) -> Result<String, String> {
        let base = base.map(|b| url::Url::parse(b).unwrap());
        let mut out = Vec::new();
        write_check(&mut out, value, base.as_ref()).map_err(|e| e.to_string())?;
        Ok(String::from_utf8(out).unwrap())
    }

    #[test]
    fn prints_the_key_id_and_public_jwk_only() {
        let out = check(RFC_KEY, Some("https://codoseo.example")).unwrap();
        assert!(
            out.contains("key 1: poqkLGiymh_W0uP6PZFw-dvez3QJT5SolqXBCW38r0U"),
            "{out}"
        );
        assert!(
            out.contains(r#""x":"JrQLj5P_89iXES9-vFgrIy29clF9CC_oPPsw3c5D0bs""#),
            "{out}"
        );
        assert!(out.contains(
            "directory: https://codoseo.example/.well-known/http-message-signatures-directory"
        ));
        assert!(!out.contains("MC4C") && !out.contains("\"d\""), "{out}");
    }

    #[test]
    fn a_bad_value_fails_without_echoing_it() {
        let secret = "c2VjcmV0LXZhbHVlLXRoYXQtaXMtbm90LWEta2V5";
        for (value, base) in [
            (secret, None),
            ("", None),
            ("  \n", None),
            (RFC_KEY, Some("http://codoseo.example")),
            (RFC_KEY, Some("http://localhost:8080")),
            (RFC_KEY, Some("https://user:pw@codoseo.example")),
        ] {
            let err = check(value, base).unwrap_err();
            assert!(!err.contains(secret) && !err.contains("MC4C"), "{err}");
        }
    }
}
