# Anonymous usage data

A self-hosted CodoSEO sends a small, anonymous message to codoseo.com once a day. It tells us how many installs there are, and which versions and platforms to keep supporting. It is on by default, and you can [turn it off](#turn-it-off) at any time. Everything works the same without it.

Only the web app sends it (`codoseo web` and `codoseo all`). The command-line tool, the local MCP server, the GitHub Action and the npm package never do.

## What is sent

This is all of it:

```json
{
  "schema": 1,
  "install_id": "5f0c3a52-8a0e-4a6c-9f5e-0d1f6f1f2b7a",
  "version": "0.1.0",
  "os": "linux",
  "arch": "x86_64",
  "sites": "2-5",
  "users": "1",
  "crawls_30d": "21-100"
}
```

| Field | Meaning |
|---|---|
| `schema` | The version of this format. |
| `install_id` | A random ID the install makes for itself, so that two messages from one install count once. It is not derived from anything about you or your server. |
| `version` | The CodoSEO version. |
| `os` | The operating system CodoSEO was built for. |
| `arch` | The processor type. |
| `sites` | How many sites are set up, as a range. |
| `users` | How many accounts there are, as a range. |
| `crawls_30d` | How many crawls finished in the last 30 days, as a range. |

The ranges are `0`, `1`, `2-5`, `6-20`, `21-100`, `101-1000` and `1001+`. The exact numbers never leave your server.

The owner can see the message with their own install's values under **Account**, "See exactly what is sent".

## What is never sent

- Your install's address, or the domains and URLs you crawl
- Email addresses, names, or anything else about the people using it
- Crawl results, settings, logs or errors

codoseo.com refuses a message with any other field in it. It does not save the IP address a message came from. It keeps only the latest message from each install, and deletes it a year after the install goes quiet.

## When it is sent

The first message goes out a day after CodoSEO first starts with this feature, so you have time to turn it off and a quick trial is never counted. After that it is one `POST` to `https://codoseo.com/telemetry` a day. If your server can't reach it, nothing happens: there is no retry until the next day, and nothing is queued. While it is on, CodoSEO says so in its log each time it starts.

## Turn it off

Any one of these is enough:

- **In the app:** the owner turns off "Share anonymous usage data" under **Account**. It takes effect at once.
- **With CodoSEO's own variable:** set `CODOSEO_TELEMETRY=off`.
- **With the cross-tool variable:** set `DO_NOT_TRACK=1`.

With Docker Compose, put the variable in `.env` and run `docker compose up -d`. If your `compose.yml` is older than this feature, it doesn't pass the variable on yet: add `CODOSEO_TELEMETRY: ${CODOSEO_TELEMETRY:-}` under the `codoseo` service's `environment`, or use the switch in the app.

## The code

The message is `Ping` in [`crates/store/src/telemetry.rs`](../crates/store/src/telemetry.rs). It is sent by [`crates/app/src/scheduler.rs`](../crates/app/src/scheduler.rs) and received by [`crates/web/src/routes/telemetry.rs`](../crates/web/src/routes/telemetry.rs).
