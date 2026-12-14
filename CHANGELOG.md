# Changelog

All notable changes to `wist-stackcheck-core` are documented here.
The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/)
and the project adheres to [Semantic Versioning](https://semver.org/).

## [0.3.3] - 2026-12-14

### 修复

- **`cred_role_any` 在 `cred.toml` 没写 `roles` 时按栈声明的默认角色回落**：
  以前只要文件里没有 `roles` 键（接入脚本只留了注释）就直接判失败，现场必须手改
  `cred.toml` 或再开一张接入券。新增可选的 `cred_role_defaults`（契约里声明），
  只在**没有键**时使用；显式 `roles = []` 仍然判失败（那是“一个角色都不认”的真实配置）。

## [0.3.2] - 2026-12-10

**compose 解析的四个“静默跳过”：长语法字段顺序、行尾注释、服务名引号、`user:` 语义。**

### Fixed

- **长语法字段顺序不固定时会丢掉整条挂载**。`compose_bind_mounts` 只在 `- type:` 开头时才
  开新条目，`- source: ./a` 开头的写法（YAML 完全合法）被整条忽略 —— 于是
  `layout.bind_source_type` 看不见它，`prereq.container_gid` 还会把该服务当成「没有 bind 挂载」
  而跳过 gid 检查。`source:` / `target:` / `type:` 任一开头都视为条目起始。
- **行尾注释使整块服务被跳过**。`  center:   # 主服务` 不以 `:` 结尾 → 不被识别为服务，
  它的 `user:` 与 `volumes:` 全都不判；`user: "999:999"  # 说明` 还会被归成 “非数字 user” 的
  假告警。新增 `strip_trailing_comment`，服务名与 `user:` 都会先剥注释。
- **带引号的服务名把引号带进输出**（`"center"`）；现在统一去引号。
- **`user: "1000"`（只有 uid）被报成 “非数字 `user:`”**。它确实是数字，只是 docker 语义下
  gid 取镜像里该用户的主组 —— 推不出来。标题改为「有服务的 `user:` 推不出 gid」，
  原值仍带在 detail 里。`user: "0:0"`（显式数字 root）仍按 root 跳过。

### Added

- **两个消费者的一致性测试**：`prereq.container_gid` 用 `body_has_bind`、
  `layout.bind_source_type` 用 `compose_bind_mounts`，两条独立路径必须对同一份 compose 给出
  同一个「有没有 bind 挂载」的结论（覆盖短语法 / 内联数组 / 长语法两种字段顺序 / 只有命名卷）。
- 13 个新测试（96 → 109）：`/proc/self/status` 解析（egid 并入、排序去重、缺 Uid 不瞎猜）、
  `compose_container_gids` 的三种跳过（命名卷 / root / 名字）、`container_gid_findings` 三态、
  `volume_entry_is_bind` 的路径形状、长语法 `source:` 前置回归、行尾注释回归、顶层 `volumes:`
  不当作服务、服务名去引号。

## [0.3.1] - 2026-12-10

**上提最后一批评据：容器 gid 与 bind 源类型。**

### Added

- **`prereq.container_gid`** — 部署账号是否已在 compose 里**有 bind 挂载的非 root 服务**的 gid
  组里。`gops sys perms --apply` 只做 `chmod`/`chgrp`，而内核按**数字** gid 判权限：
  缺组时 localize 最后一步会整片 `Operation not permitted`，而修复需要 root —— 所以只能
  在前置里一次抳下。一并搬过来的助手（`compose_services` / `compose_container_gids` /
  `parse_process_identity` / `body_user` / `parse_user_gid` / `body_has_bind` /
  `inline_volumes_have_bind` / `volume_entry_is_bind`）现在是 `pub`，其它栈可以直接用。
- **`layout.bind_source_type`** — bind 给容器的**文件**在宿主上必须是文件：docker 对缺失的
  bind 源不报错，而是建一个同名**目录**顶上，于是 `*.pem` 变成目录，把它当 `SSL_CERT_FILE`
  的服务直接崩（容器无限重启）。同批搬入 `compose_bind_mounts` / `short_mount(s)` /
  `target_looks_like_file` / `unquote_str`。

### Changed

- `ProcessIdentity` 的 `uid` / `groups` 改为 `pub`（调用方与测试需要断言）。

### Added（测试）

- 3 个：`compose_services` 的块切分、`target_looks_like_file` 的边界（目录 / 尾斜杠 /
  `..`）、以及 `bind_source_type` 把「源是目录、目标像文件」报成阻断。

## [0.3.0] - 2026-12-10

**`Profile` 没了：栈结构也是数据。**

### Changed

- **`Profile` / `profile.rs` removed.** Everything it carried (render pairs, placeholder files,
  secret files, identity files, private-key roots, mount specs, `public_url`, the db initdb
  script, the project-name fallback) is now declared in `sys/setting/schema.yml`, so a stack's
  crate holds no path constants at all. Check functions take `&Schema` instead of `&Profile`.
  Every section is optional and defaults to empty: a stack that declares nothing simply gets
  those checks skipped (they no longer report a green "checked 0 files").
- **`tls.san_covers_domain` unified.** center and gateway each had their own implementation and
  they had already diverged (gateway only checked `WEB_DOMAIN`, ignoring the Git Proxy name that
  `init-center.sh` puts in the *center's* certificate). One implementation now reads
  `tls: { cert | cert_from, search, hint }` and checks every domain marked `san: true`:
  - `cert` — fixed path relative to the stack root;
  - `cert_from` — read the path out of a rendered config (`file` / `section` / `key`);
  - `search` — candidate templates for a relative path, `{}` = as written, `{rest}` = with a
    leading `identity/` stripped (container `/config/identity/x` ↔ host `identity/<stack>/x`).
- **`prereq.toolchain` moved in and made data-driven**: `prereq.commands` (must exist) and
  `prereq.any_of` (each group needs at least one, e.g. `[[sha256sum, shasum]]`). The two-path
  verdict (current `PATH` blocks, daemon `PATH` only warns) is unchanged.

### Added

- 8 more tests (79 → 87): stack-structure sections parse with short forms and reject typos,
  `missing:` only accepts skip/warn/fail, the TLS check's candidate resolution (fixed path,
  config path, `/config/...` remap), and the toolchain verdicts (skip when undeclared, block on
  the current PATH, warn on the daemon PATH, `any_of` needs one).

## [0.2.1] - 2026-12-10

### Fixed

- **`parse_sys_value` treated indented lines as top-level keys.** Every line was `trim()`ed
  first, so pasting a `merged_vars.yml` shape (`- name: X` + indented `value: Y`) produced a
  phantom key named `value` — which then showed up as a `values.unknown` failure. The contract
  is a flat `KEY: value` subset, so indented lines are now skipped. A leading UTF-8 BOM is
  stripped too (otherwise the first key silently disappears).
- **`cred_roles` broke on a trailing TOML comment.** `roles = ["admin"]  # note` yielded
  `admin"]  # note` as the last role, so any `cred_role_any` relation could never be satisfied
  on a hand-edited `cred.toml`. Comments are stripped before parsing.
- **Port ranges were silently dropped** (`8000-8010:8000-8010`). `parse_short_port` required a
  single `u16`, so a range mapping parsed to `None` and `port.available` never saw those ports —
  in both the short syntax and the long `published: "9100-9101"` form. New `parse_short_ports`
  expands ranges (capped at 256 entries; absurd or reversed ranges degrade to their first port
  instead of vanishing). `parse_short_port` is kept as a thin wrapper.
- **`expand` ignored the `${VAR-default}` spelling.** Only `${VAR:-default}` was handled, so
  `${VAR-fallback}` was treated as a variable literally named `VAR-fallback` and expanded to an
  empty string — `layout.mounts` then reported a path mismatch. Both spellings now work, and an
  unterminated `${` is left as-is instead of swallowing the rest.
- **An unreadable `WIST_STACKCHECK_VALUES` degraded to "no values file".** The path was dropped
  when the read failed, so the whole key-name check silently skipped (WARN only) — exactly the
  silent failure this group exists to prevent. `values.source` is now a blocking FAIL, and
  `values.unknown` says it could not read the file instead of "none found".
- **`stamp.applied` missed containers after the stack directory moved.** It filtered by
  `com.docker.compose.project.working_dir`, but running containers keep the *old* path label, so
  the check found none and reported "stack not running" (green). It now filters by the compose
  project name (`checks::stack_project_name`), which is stable across moves.
- **`stamp.*` could hang forever on a stuck docker daemon.** Its `docker ps` / `docker inspect`
  calls had no timeout — a sleeping Docker Desktop blocked `gx run diagnose` indefinitely. They
  now go through `checks::run_with_timeout` (10s) like every other external command in the crate.
- **`run_with_timeout` could report a false timeout on large output.** It polled `try_wait`
  without draining the pipes, so a child writing more than the ~64KB pipe buffer blocked on
  `write` instead of exiting and got killed as “timed out”. stdout/stderr are now drained by
  dedicated threads while the child runs.

### Changed

- **`exposure.public_surface` no longer hard-codes `WEB_BIND_IP`.** Which variable is the
  externally-reverse-proxied binding is stack data, so it moved into the contract:
  `public_surface: { bind: WEB_BIND_IP, label: Web }`. A stack that does not declare one now
  reports “not declared, skipped” instead of silently looking up a variable it may not have.
- **`port.unique` / `dns.face` now read the same *effective* value as `values.*`** (site values
  first, then `.env` / defaults). Before, editing `values/` without running `localize` made half
  the checks judge the new value and half judge the stale `.env`.
- Documentation: `layout_mounts` carried a leftover doc comment describing the TLS/SAN check
  (which moved to the stacks), and its hint named center-specific variables from inside the
  shared engine. Both are now accurate and stack-agnostic.

### Added

- 43 more tests (36 → 79), closing the gaps found while reviewing the 0.2.0 surface:
  domain entries (derive vs. explicit value, `san: false`, missing `var`, non-string entry,
  `version: 2` rejection, empty list), `values.*` plumbing (`template_refs` defaults/comments/
  lowercase, `sys_value` quoting + list items + BOM, `cred_roles` quoting and comments,
  `schema_refs` catching a stale `derive.from`, site-value-over-`.env` precedence, unreadable
  override file), port parsing (range expansion, absurd ranges, container-only mappings, both
  syntaxes), site-values-first in `port.unique`, project-name discovery (compose `name:` vs.
  directory fallback), container staleness (`container_filter` uses the project label;
  `stale_containers` ignores rows it cannot parse, treats the same second as fresh, and stays
  quiet when the stamp itself is unparsable), `docker_bin` (missing program, timeout on a
  hanging child, stdout on success), `run_with_timeout` draining more output than the pipe
  buffer, `stamp.*` (top-level field only, ISO parsing on awkward input), `public_surface`
  (declared vs. absent), and `checks`' domain layer (`domain_value`, `domain_configured`,
  `expected_public_url`).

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
