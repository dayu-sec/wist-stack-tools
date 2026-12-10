# Changelog

All notable changes to `wist-stackcheck-core` are documented here.
The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/)
and the project adheres to [Semantic Versioning](https://semver.org/).

## [0.2.0] - 2026-12-10

### Added

- **Variables contract (`sys/setting/schema.yml`) and its checks** — `values.*`: key names
  (typos / retired names with rename hints), `site_required` placeholders, `default_secret`,
  cross-variable `relations` (fixed predicates: `var_present` / `one_of_present` /
  `var_equals` / `files` / `cred_role_any`), plus contract self-checks (`values.schema_refs`,
  `values.undeclared`). Data lives per stack; logic lives here, so center / gateway / ingest
  each contribute one schema file instead of a copy of the code.
- **Deploy stamp checks** (`stamp.matches` / `stamp.applied`): disk vs `.run/deploy.json`,
  and "content changed after the containers started". The stamp file itself is written by the
  stack's `scripts/deploy-stamp.sh` (single source for the file list + digest).
- **Port / DNS checks**: `port.unique` (same host port on overlapping binds) and `dns.face`
  (outbound domains resolve; opt-in because it needs the network).

### Changed

- `Profile` is unchanged, but stacks now also ship `sys/setting/schema.yml`; `port.unique` /
  `dns.face` read their faces and domains from it.

### Removed

- **`Profile::domains` is gone** — the domain list lives in `sys/setting/schema.yml` only. Keeping
  a second copy in Rust had already diverged: a stack added its Git Proxy domain to the leaf
  certificate's SAN while the profile still listed two domains, so `tls.san_covers_domain` could
  not see it. Schema entries accept a plain variable name or `{ var, label?, derive?, san? }`;
  `derive` replaces the Rust-only `api.{web}` rule, and `san: false` marks a domain that may point
  at NAT / a different name (checked for DNS resolution only).
- `domain_configured` / `tls_certificate` / `public_url` / `expected_public_url` now take the
  schema domains instead of a `Profile`.

## [0.1.5] - 2026-11-05

### Fixed

- **`port.available` misreported the stack's own ports as occupied** when Docker collapsed
  adjacent published ports into a range: `docker ps` prints `127.0.0.1:3102-3103->3102-3103/tcp`
  for back-to-back host ports, and the parser only accepted single ports — so `3102` / `3103`
  never made it into "our ports" and every `gops prj upgrade` (which runs the gate while the
  stack is still up) failed on them. Ranges are now expanded (`a-b` → `a..=b`, width capped at
  1024 so an absurd `1-65535` can't blow up the set).

## [Unreleased]

## [0.1.4] - 2026-10-23

### Changed

- **Human-readable summary omits zero segments**: `23 项检查：20 ok / 3 warn（结论：warn）`
  instead of always printing `… / 0 warn / 0 fail`. The `0 fail` segment is highlighted red by
  log viewers / CI keyword coloring, which reads as if something failed. The total is still at
  the front, so nothing is lost.

## [0.1.3] - 2026-10-23

### Documentation

- Reworked the README for crates.io / docs.rs: badges, quick start, output
  contract, design principles and contributing guide.

## [0.1.2] - 2026-10-23

### Added

- First crates.io release of the shared engine extracted from
  `wist-gateway-stack` and `wist-center-stack`.
- Flow Result v1 (`Status` / `Finding` / `Stack` / `Options`).
- Profile-driven checks: rendering, placeholders, domains, secrets, identity,
  mounts, `public_url`, database schema, ports and images.
- CLI with `--root`, `--format`, `--result`, `--only`, `--gate`, `--offline`,
  result-file append/de-duplication and exit-code priority.
- Compose / path / TOML / x509 helpers.

## [0.1.0] - 2026-10-23

### Added

- Initial extraction of the shared engine.

[Unreleased]: https://github.com/dayu-sec/wist-stack-tools/compare/v0.1.3...HEAD
[0.1.3]: https://github.com/dayu-sec/wist-stack-tools/compare/v0.1.2...v0.1.3
[0.1.2]: https://github.com/dayu-sec/wist-stack-tools/releases/tag/v0.1.2
[0.1.0]: https://github.com/dayu-sec/wist-stack-tools/releases/tag/v0.1.0
