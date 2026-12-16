# Contributing to CodoSEO

Thanks for helping improve CodoSEO. Issues and pull requests are welcome.

## Before your first pull request: sign the CLA

CodoSEO is dual-licensed under the [AGPL-3.0](LICENSE) and the [CodoSEO Commercial Licence](COMMERCIAL-LICENSE.md). So that we can include your work in both, we ask every contributor to agree to our [Contributor Licence Agreement](CLA.md) once.

- **You keep the copyright in your code.** The CLA gives CodoSEO a licence to use it; it doesn't transfer ownership.
- **Your work may be included in commercial licences.** CodoSEO sells commercial licences, and contributions are not paid. Every AGPL-3.0 release of CodoSEO stays available under the AGPL-3.0.
- **It takes one comment.** When you open your first pull request, a bot asks you to sign. Reply on the pull request with:

  ```
  I have read the CLA Document and I hereby sign the CLA
  ```

- **You sign only once.** It covers all your contributions.

We can't merge a pull request until its author has signed.

## Reporting bugs and requesting features

Use the issue templates on GitHub. For a bug, include the CodoSEO version, the command or page you used, and what you expected to happen.

For security issues, follow [SECURITY.md](SECURITY.md) instead of opening a public issue.

## Making a change

1. Fork the repository and create a branch from `main`.
2. Keep each pull request focused on one change.
3. Run `cargo fmt --check`, `cargo clippy --workspace -- -D warnings` and the full test suite with `cargo test` before you open the pull request. The tests need a Postgres database set in `TEST_DATABASE_URL`.
4. Describe what you changed and why in the pull request.

## Questions

Email [contact@codoseo.com](mailto:contact@codoseo.com).

Copyright © 2026 CodoSEO. CodoSEO is built by the team behind SafrowLabs and RankOrg.
