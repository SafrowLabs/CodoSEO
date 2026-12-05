# Security policy

## Reporting a vulnerability

Please do not open a public issue for a security problem.

Report it privately through GitHub: open the repository's **Security** tab and choose
**Report a vulnerability**, or go straight to
https://github.com/SafrowLabs/CodoSEO/security/advisories/new. Only the maintainers see the
report.

If you can't use GitHub for this, write to contact@codoseo.com with "Security" in the subject.

Include what you can:

- what the problem is and what an attacker could do with it
- the steps to reproduce it, or a proof of concept
- whether it affects the hosted service at codoseo.com, a self-hosted install, or both
- the version or commit you tested

## What to expect

- We confirm we received your report within 3 working days.
- We tell you whether we can reproduce it and what we plan to do, and keep you informed until
  it is fixed.
- We credit you in the fix's notes if you want to be named.

Please give us a reasonable time to fix the problem before you publish details.

## Scope

In scope: the code in this repository, and the hosted service at codoseo.com.

Please do not:

- access, change or delete data that isn't yours
- run tests that degrade the service for others, such as load or denial-of-service tests
- use social engineering against the people who run the service

## Supported versions

Security fixes go into the `main` branch and the latest release. Self-hosted installs should
stay on the latest release.

## If your site was crawled

That is not a security report. See https://codoseo.com/bot for what CodoSEObot does and how
to slow it down or block it.
