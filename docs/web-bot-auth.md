# Signed crawler requests (Web Bot Auth)

A user agent is easy to copy. Web Bot Auth lets a site, or the CDN in front of it, check that a
request claiming to be CodoSEObot was really sent by the operator of a CodoSEO install. Each
request carries an Ed25519 signature made with RFC 9421 HTTP Message Signatures, and the public
keys are published on the app's own address. No IP address is involved, so it works from any
server and needs no fixed outgoing address.

The feature is off until `CODOSEO_BOT_SIGNING_KEY` is set. With it unset, requests are sent
exactly as before and the key directory answers 404.

It follows these specifications:

- [RFC 9421](https://www.rfc-editor.org/rfc/rfc9421), HTTP Message Signatures.
- [draft-meunier-web-bot-auth-architecture](https://datatracker.ietf.org/doc/draft-meunier-web-bot-auth-architecture/)
  and its working group successor
  [draft-ietf-webbotauth-httpsig-protocol](https://datatracker.ietf.org/doc/draft-ietf-webbotauth-httpsig-protocol/),
  for which components and parameters a bot signs.
- [draft-meunier-http-message-signatures-directory](https://datatracker.ietf.org/doc/draft-meunier-http-message-signatures-directory/),
  for the key directory.
- Cloudflare's [Web Bot Auth](https://developers.cloudflare.com/bots/reference/bot-verification/web-bot-auth/)
  documentation, for what its verified bots programme accepts today.

## The variable

| Variable | Roles | Value |
|---|---|---|
| `CODOSEO_BOT_SIGNING_KEY` | web, worker (and `all`) | One or more Ed25519 private keys in PKCS#8 form, comma separated, at most 4. Each is either the base64 of the DER bytes (one line, about 64 characters) or a PEM `PRIVATE KEY` block. |

- The **first** key signs every request. **Every** key is published in the directory and signs
  the directory response. That is what makes rotation possible (below).
- Set the same value on the web app and the worker: the worker signs the crawls (instant audits
  included), list checks and rechecks; the web app publishes the keys and signs the ownership
  checks it runs.
- `BASE_URL` must be the public https address of the web app, without a username or password.
  The directory lives at `BASE_URL` + `/.well-known/http-message-signatures-directory`, and each
  request names `BASE_URL`'s origin (`https://codoseo.example`) as its `Signature-Agent`;
  verifiers find the directory at that well-known path. Self-hosted, a localhost or loopback
  address (http included) is accepted for a local trial; in the cloud mode it is refused.
- Unset, empty or only whitespace means signing is off, on that container.
- A value that is not a valid key (a public key, a truncated paste, another key type, the same
  key twice, only commas), or a `BASE_URL` that breaks the rules above, does not stop the app:
  that container starts normally with signing **off**, logs one error line that says why (never
  the value), and the key directory answers 404. Check a key with `codoseo bot-key check` before
  setting it (below), and after deploying confirm signing is on from the startup log or the
  directory URL.
- The key is never logged and never stored in the database. Each web, worker or `all` container
  logs one line at startup:

  ```text
  Web Bot Auth: signing is on; key ids <keyid>[, <keyid>] (the first signs requests); key directory https://codoseo.example/.well-known/http-message-signatures-directory
  Web Bot Auth: signing is off (CODOSEO_BOT_SIGNING_KEY is not set); requests are not signed
  Web Bot Auth: signing is OFF because CODOSEO_BOT_SIGNING_KEY can't be used: <reason>. Requests are sent unsigned and the key directory answers 404; check the value with `codoseo bot-key check`
  ```

  The first two are info lines, the last an error line.
- The command line tool's crawling commands (`codoseo crawl`, `codoseo probe`, the local MCP
  server and so on) never sign, and send `CodoSEO-CLI/1.0`, never CodoSEObot. Only
  `codoseo bot-key check` reads the variable, to check it.
- A self-hosted server (`CODOSEO_MODE=self_hosted`) sends `CodoSEO-SelfHosted/1.0`, which is never
  signed: only the hosted service is CodoSEObot.

## Making a key

```sh
openssl genpkey -algorithm ed25519 -outform DER | base64 -w0; echo
```

On macOS, use `base64` without `-w0`. The output is the value of the variable. Keep it in your
secret store only: anyone holding it can sign as your bot.

Before setting it on a server, check it with the same parser the server uses, without starting
the app:

```sh
CODOSEO_BOT_SIGNING_KEY='…' codoseo bot-key check --base-url https://codoseo.example
# or, keeping it out of the shell history:
codoseo bot-key check --stdin --base-url https://codoseo.example < key.txt
```

It prints each key's id and public JWK (never the private key), which key signs, and the
directory URL. On a value the server could not use it fails (exit code 2) with the reason the
server would log, while the server itself would start with signing off. `--base-url`
(default: `BASE_URL`, when set) also checks the address as the cloud mode requires.

A PEM key works too, for example the `private-key.pem` from
`openssl genpkey -algorithm ed25519 -out private-key.pem`. Paste the whole block; a secret store
that writes newlines as `\n` is fine.

## What a signed request looks like

```text
User-Agent: Mozilla/5.0 (compatible; CodoSEObot/1.0; +https://codoseo.com/bot)
Signature-Agent: "https://codoseo.example"
Signature-Input: sig1=("@authority" "signature-agent");created=1767225600;keyid="poqkLGiymh_W0uP6PZFw-dvez3QJT5SolqXBCW38r0U";alg="ed25519";expires=1767225660;nonce="…";tag="web-bot-auth"
Signature: sig1=:…:
```

- `@authority` is the host (and port, if not the default) of the URL being requested. Every
  redirect hop is signed again for the host it goes to, with a fresh `created` and nonce.
- `keyid` is the key's JWK SHA-256 thumbprint (RFC 7638, RFC 8037 appendix A.3).
- `expires` is 60 seconds after `created`. Keep the server clock in sync (NTP): a clock that is
  off by more than that makes every signature look expired or not yet valid.
- `nonce` is 64 random bytes, base64.
- `Signature-Agent` is sent as a single quoted string. The working group draft now prefers a
  dictionary (`sig1="https://…"`) and lets verifiers accept the string form; Cloudflare's Web
  Bot Auth documentation says its verifier fails on the dictionary form. The form is set in one
  function (`signature_agent_field` in `crates/crawler/src/botauth.rs`).
- Plain http requests are signed too, so every request sent as CodoSEObot carries a signature.
  One sent in the clear could be copied on the way, but only for the minute it is valid and only
  for the host it names.

## Which requests are signed

Signed, when a key is set: every request sent with a CodoSEObot user agent, the desktop one or
the phone one a site's owner may pick, over https or plain http. That covers the crawl (pages,
robots.txt, sitemaps, link checks on other sites, `/llms.txt` and its links, the Markdown
request), list checks, AI access rechecks, the instant audit, ownership checks and the rendered
sample's raw fetch. Requests that carry a site owner's password or custom headers are signed as
well: the signature covers only the host and `Signature-Agent`, never the credentials.

Not signed, and never sent as CodoSEObot:

- **The headless browser's requests** while it renders a page (the page, scripts, styles,
  images): `CodoSEO-Render/1.0`.
- **The command line tool and the local MCP server**: `CodoSEO-CLI/1.0`.
- **A self-hosted server**: `CodoSEO-SelfHosted/1.0`. Its synthetic AI fetch checks (another bot's
  user agent, compared with a baseline in its own name) run only there; the hosted service never
  sends another bot's user agent.

One exception keeps the CodoSEObot name unsigned: a request that already carries a `Signature`,
`Signature-Input` or `Signature-Agent` header because a site's owner configured one as a custom
header for their own site is sent with theirs as is.

## The key directory

`GET /.well-known/http-message-signatures-directory` on the web app answers, with no sign-in and
no redirect:

```text
HTTP/1.1 200 OK
Content-Type: application/http-message-signatures-directory+json
Cache-Control: no-store, no-transform
Access-Control-Allow-Origin: *
Content-Digest: sha-256=:…:
Signature-Input: binding1=("@authority";req "content-digest");created=…;expires=…;keyid="…";tag="http-message-signatures-directory"
Signature: binding1=:…:

{"keys":[{"kty":"OKP","crv":"Ed25519","kid":"…","x":"…","use":"sig"}]}
```

- One signature per key (`binding1`, `binding2`, …), each over the host of `BASE_URL` and the
  `Content-Digest` of the body. The host is always `BASE_URL`'s, never the request's `Host`
  header, so the keys cannot be signed for another name by asking with a different `Host`.
- `no-store`: verifiers and caches never keep the directory, so a request is always checked
  against the keys published now, and a removed key stops verifying at once.
- The directory signatures are valid for 7 days.
- `kid` is the same thumbprint as `keyid`. Only public values are in the body.
- `no-transform` keeps proxies from compressing the body, which would no longer match its
  `Content-Digest`.
- With no key set it answers 404.

Behind Cloudflare or another proxy, make sure the path reaches the app unchanged: no redirect,
no challenge and no bot rule in front of it, since verifiers fetch it automatically.

## Rotating the key

The directory is never cached, but some verifiers (Cloudflare's verified bots programme among
them) register the keys they accept, so a new key needs to be published before it signs.

1. Make a new key. Set the variable to `CURRENT,NEW` and deploy. Both keys are published; the
   current one still signs.
2. If your bot is registered with a verifier that keeps its own list of keys, tell it about the
   new key and wait until it accepts it.
3. Set the variable to `NEW,CURRENT` and deploy. The new key signs; the old one stays published
   so requests signed just before the switch still verify.
4. A few minutes later (longer than the one minute a signature lives), set it to `NEW` alone and
   deploy. The old key is gone from the directory.

If a key leaks, skip the waiting: set the variable to a fresh key alone, deploy, and tell the
verifiers you are registered with.

## Testing it

The directory: fetch it and check it with Cloudflare's validator.

```sh
curl -si https://codoseo.example/.well-known/http-message-signatures-directory
cargo install http-signature-directory
http-signature-directory https://codoseo.example/.well-known/http-message-signatures-directory
```

A request: Cloudflare runs a test endpoint, `https://crawltest.com/cdn-cgi/web-bot-auth`. It
answers 400 to a request it cannot parse as Web Bot Auth, 401 to a correctly formed signature
with a key it does not know (or one that fails to verify), and 200 once the key is registered
and the signature verifies. Point a crawl or a list check at it, or send a request signed the
same way from any RFC 9421 library.

## Registering with Cloudflare's verified bots

In the Cloudflare dashboard, open the bot submission form (BotBase, **Submission form**), pick
**Request Signature** as the verification method, and give the directory URL under validation
instructions. User agent values are optional for a signed bot; CodoSEObot's are on the
[`/bot` page](https://codoseo.com/bot). Cloudflare's verified bot policy also asks that a bot
follows robots.txt and `Crawl-delay`, keeps a reasonable request rate, and does what its public
documentation says.

The hosted CodoSEObot (`Signature-Agent: "https://codoseo.com"`) is verified: it is listed in
[Cloudflare Radar's bots directory](https://radar.cloudflare.com/bots/directory/codoseobot).
The landing page and the `/bot` page show a "Verified bot on Cloudflare" badge linking there, but
only on a deployment whose signing origin is `https://codoseo.com` and that keeps CodoSEObot's
name (no `CRAWLER_USER_AGENT`). A self-hosted or licensed copy signs under its own origin, so it
never shows the badge; it needs its own registration.

## Behaviour change: the user agent (December 2026)

In the same release the default user agent changed from `CodoSEObot/0.1 (+https://codoseo.com/bot)`
to `Mozilla/5.0 (compatible; CodoSEObot/1.0; +https://codoseo.com/bot)`, and the presets now end
in `CodoSEObot/1.0 (+https://codoseo.com/bot)` instead of
`(compatible; CodoSEObot/0.1; +https://codoseo.com/bot)`. The product token `CodoSEObot` did not
change. What a site operator or customer may see:

- robots.txt groups and firewall rules that match on `CodoSEObot` are unaffected.
- A site that allow-listed the exact old string no longer matches, so its rules may now block
  crawls. The fix is to match `CodoSEObot`.
- A site whose rules treat a user agent starting with `Mozilla/5.0` differently from other
  agents (for example, blocking user agents that don't look like a browser) may now let
  CodoSEObot through where it was blocked, or the other way round. That includes the AI access
  check's CodoSEObot baseline, so on such a site the check's verdicts can change after the
  release: a page where the baseline used to be refused (nothing to compare) may now get a
  verdict.
