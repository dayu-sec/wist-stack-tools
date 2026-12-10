//! 栈级检查（center-stack）。每组只回答一个问题，输出 `Finding`（Flow Result v1 的 `checks[]`）。
//!
//! 判据全部来自**栈自己生成的东西**：`sys/merged_vars.yml` / `.env`（变量）、`configs/*`
//! （渲染产物）、`sys/docker-compose.yml`（挂载）、`identity/center/`（站点身份）、`.wist/`（密钥）。
//!
//! 每个 `code` 在一次运行里**只出现一次**（gops 对重复 code 会整份拒收结果文件）。

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::schema::{self, Missing, MountKind, Schema};
use crate::{Finding, Stack};

// ── 变量：生效值，不是默认值 ───────────────────────────────────────────────

/// 生效变量。`error` 有值时所有依赖变量的检查都返回空 —— 由 `config.vars` 一条报出，
/// 不让同一件事刷出十几条 FAIL。
pub struct Vars {
    pub map: BTreeMap<String, String>,
    /// `.env` 或 `sys/merged_vars.yml（默认值）`。
    pub source: &'static str,
    pub error: Option<String>,
}

impl Vars {
    pub fn load(stack: &Stack) -> Self {
        match effective_vars(stack) {
            Ok((map, source)) => Self {
                map,
                source,
                error: None,
            },
            Err(err) => Self {
                map: BTreeMap::new(),
                source: "不可用",
                error: Some(err),
            },
        }
    }

    pub fn ok(&self) -> bool {
        self.error.is_none()
    }

    pub fn get(&self, key: &str) -> Option<&str> {
        self.map
            .get(key)
            .map(String::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
    }
}

/// 读 `sys/merged_vars.yml` 的 `- name: / value:` 对。
///
/// 用行扫描而不是引入 YAML 依赖：该文件由 gops 生成、形状固定（`- name: X` 紧接
/// `  value: Y`）。读不到时返回 `Err` —— 让检查报 FAIL，而不是静默当成「没配」。
pub fn merged_vars(stack: &Stack) -> Result<BTreeMap<String, String>, String> {
    let path = stack.at("sys/merged_vars.yml");
    let text =
        fs::read_to_string(&path).map_err(|err| format!("读不到 {}：{err}", path.display()))?;
    let mut out = BTreeMap::new();
    let mut name: Option<String> = None;
    for line in text.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("- name:") {
            name = Some(unquote(rest.trim()).to_string());
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("value:")
            && let Some(current) = name.take()
        {
            out.insert(current, unquote(rest.trim()).to_string());
        }
    }
    // 文件在但一条也没解出来 = 形状变了（改名 / 截断 / 换成别的 YAML 风格）。
    // 不能静默返回空表：下面的检查会回落到缺省值，于是「什么都没配」看起来像「配对了」。
    if out.is_empty() {
        return Err(format!(
            "{} 里没有任何 `- name:` / `value:` 条目（格式不认识）",
            path.display()
        ));
    }
    Ok(out)
}

/// 读**生效值**：`gops sys localize` 把合并后的值写在栈根 `.env`。
///
/// 拿 `sys/merged_vars.yml`（INITIAL / 默认值）去判会错：现场把 `CENTER_CONFIG_DIR` 覆盖成
/// 别的路径（完全合法的现场选择）时，路径自洽会永远对不上，而这类项一旦误判就变成
/// 「升级被闸门拦住」。
pub fn effective_vars(stack: &Stack) -> Result<(BTreeMap<String, String>, &'static str), String> {
    let env = stack.at(".env");
    match fs::read_to_string(&env) {
        Ok(text) => {
            let mut out = BTreeMap::new();
            for line in text.lines() {
                let line = line.trim();
                if line.is_empty() || line.starts_with('#') {
                    continue;
                }
                if let Some((key, value)) = line.split_once('=') {
                    out.insert(key.trim().to_string(), unquote(value.trim()).to_string());
                }
            }
            // 文件在但一条也没解出来：不能当「不存在」去回落默认值 ——
            // 现场覆盖全丢时，拿默认值判会得出一份假绿。
            if out.is_empty() {
                return Err(format!(
                    "{} 里没有任何 KEY=VALUE 条目（空文件或格式不认识）",
                    env.display()
                ));
            }
            return Ok((out, ".env"));
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        // `.env` 存在但读不了（权限 / 是个目录）：**不能**静默回落默认值 ——
        // 那正是「检查器读默认值、现场用生效值」导致误判/漏判的那条老路。
        Err(err) => return Err(format!("读不到 {}：{err}", env.display())),
    }
    // 还没 localize 过（首次部署）：只能拿默认值，并在 detail 里写明来源。
    Ok((merged_vars(stack)?, "sys/merged_vars.yml（默认值）"))
}

pub fn unquote(value: &str) -> &str {
    let bytes = value.as_bytes();
    if bytes.len() >= 2
        && ((bytes[0] == b'\'' && bytes[bytes.len() - 1] == b'\'')
            || (bytes[0] == b'"' && bytes[bytes.len() - 1] == b'"'))
    {
        &value[1..value.len() - 1]
    } else {
        value
    }
}

pub fn env_var(path: &Path, key: &str) -> Option<String> {
    let text = fs::read_to_string(path).ok()?;
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some((name, value)) = line.split_once('=')
            && name.trim() == key
        {
            return Some(unquote(value.trim()).to_string());
        }
    }
    None
}

// ── 通用工具 ────────────────────────────────────────────────────────────────

/// 在 TOML 文档里定位某个键，返回它**所在段的路径**（文档根 = 空串）。
pub fn locate_key(value: &toml::Value, key: &str, prefix: &str) -> Option<String> {
    match value {
        toml::Value::Table(table) => {
            if table.contains_key(key) {
                return Some(prefix.to_string());
            }
            for (name, child) in table {
                let child_prefix = if prefix.is_empty() {
                    name.clone()
                } else {
                    format!("{prefix}.{name}")
                };
                if let Some(hit) = locate_key(child, key, &child_prefix) {
                    return Some(hit);
                }
            }
            None
        }
        toml::Value::Array(items) => {
            for (index, child) in items.iter().enumerate() {
                if let Some(hit) = locate_key(child, key, &format!("{prefix}[{index}]")) {
                    return Some(hit);
                }
            }
            None
        }
        _ => None,
    }
}

pub fn modified(path: &Path) -> Option<SystemTime> {
    fs::metadata(path)
        .ok()
        .and_then(|meta| meta.modified().ok())
}

pub fn trim_slash(value: &str) -> &str {
    value.trim_end_matches('/')
}

/// 词法归一：去掉 `.` 分量并折叠 `..`。
///
/// 不能用 `canonicalize`：被检查的路径可能还不存在（现场首次部署），而且它会把符号链接
/// 解析成真身 —— 而这里要比的是「配置里写的那个路径」。
pub fn normalize(path: &Path) -> PathBuf {
    use std::path::Component;

    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// 展开 compose 里的 `${VAR}` / `${VAR:-default}`（只认这两种）。
pub fn expand(raw: &str, vars: &BTreeMap<String, String>) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(start) = rest.find("${") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        let Some(end) = after.find('}') else {
            out.push_str(&rest[start..]);
            return out;
        };
        let expr = &after[..end];
        // `${VAR:-default}` 与 `${VAR-default}` 都是 compose 的写法，区别只在
        // 「空值算不算已设置」。对栈级判据来说两者没差 —— 值空就用默认。
        let (name, default) = match expr.split_once(":-") {
            Some((name, default)) => (name, Some(default)),
            None => match expr.split_once('-') {
                Some((name, default)) => (name, Some(default)),
                None => (expr, None),
            },
        };
        match vars.get(name.trim()) {
            Some(value) if !value.trim().is_empty() => out.push_str(value),
            _ => out.push_str(default.unwrap_or("")),
        }
        rest = &after[end + 1..];
    }
    out.push_str(rest);
    out
}

pub fn resolve_host_path(stack: &Stack, raw: &str) -> PathBuf {
    let path = Path::new(raw);
    if path.is_absolute() {
        normalize(path)
    } else {
        normalize(&stack.root.join(path))
    }
}

pub fn display_rel(stack: &Stack, path: &Path) -> String {
    path.strip_prefix(&stack.root)
        .unwrap_or(path)
        .display()
        .to_string()
}

pub fn compose_file(stack: &Stack) -> Option<PathBuf> {
    // 与 gops 的 compose 发现同口径（`sys/docker-compose.yml` 优先，也认仓根旧布局）。
    const CANDIDATES: &[&str] = &[
        "sys/docker-compose.yml",
        "sys/docker-compose.yaml",
        "sys/compose.yml",
        "sys/compose.yaml",
        "docker-compose.yml",
        "docker-compose.yaml",
        "compose.yml",
        "compose.yaml",
    ];
    CANDIDATES
        .iter()
        .map(|name| stack.at(name))
        .find(|path| path.is_file())
}

pub fn is_placeholder(value: &str) -> bool {
    let lowered = value.trim().trim_end_matches('.').to_ascii_lowercase();
    // 按**域名边界**判，不用裸子串：`myexample.com` 不是占位值。
    lowered == "example.com"
        || lowered.ends_with(".example.com")
        || lowered == "warpinsight.example"
        || lowered.ends_with(".warpinsight.example")
        || lowered.contains("changeme")
}

pub fn domain_value(vars: &Vars, entry: &crate::schema::DomainEntry) -> Option<String> {
    if let Some(raw) = vars.get(entry.var()) {
        return Some(raw.to_string());
    }
    let derive = entry.derive()?;
    let from = vars.get(&derive.from)?;
    Some(derive.pattern.replace("{}", from))
}

// ── 1. 渲染产物新鲜度 ──────────────────────────────────────────────────────

/// 渲染产物（`gx.tpl` 的输出）必须不早于它的值文件 —— 否则就是「改了值没重渲」。
pub fn render_freshness(stack: &Stack, schema: &Schema) -> Vec<Finding> {
    let mut out = Vec::new();
    for pair in &schema.render_pairs {
        let rendered = stack.at(&pair.rendered);
        let source = stack.at(&pair.source);
        let (rendered_at, source_at) = (modified(&rendered), modified(&source));
        match (rendered_at, source_at) {
            // 两侧都在：正常判。
            (Some(rendered_at), Some(source_at)) => {
                if rendered_at < source_at {
                    out.push(
                        Finding::fail(
                            pair.code.clone(),
                            "渲染产物比它的值文件旧",
                            format!("{} 早于 {}", pair.rendered, pair.source),
                        )
                        .with_hint("跑一次 `gops sys localize`（改了值必须重渲才生效）"),
                    );
                } else {
                    out.push(Finding::ok(
                        pair.code.clone(),
                        "渲染产物不早于值文件",
                        pair.rendered.to_string(),
                    ));
                }
            }
            // 只有值文件：渲染没生成 → 该跑 localize（不能当成「这个组未部署」而静默跳过）。
            (None, Some(_)) => out.push(
                Finding::warn(
                    pair.code.clone(),
                    "值文件在，但渲染产物缺失",
                    pair.rendered.to_string(),
                )
                .with_hint("跑一次 `gops sys localize`"),
            ),
            // 只有渲染产物：来源（值文件 / 模板）不见了，判不了新旧，但也不能报绿。
            (Some(_), None) => out.push(
                Finding::warn(
                    pair.code.clone(),
                    "有渲染产物但找不到它的值文件/模板",
                    format!("{}；无法判定是否过期", pair.rendered),
                )
                .with_hint("确认包里没少文件；再跑一次 `gops sys localize`"),
            ),
            // 两侧都没有：这个组未部署，静默跳过。
            (None, None) => {}
        }
    }
    out
}

// ── 2. 占位符 ──────────────────────────────────────────────────────────────

/// 渲染产物里不该留占位值（`example.com` / `warpinsight.example` 之类）——
/// 否则脚本会拿它当真值去连，而且往往没人发现。
pub fn render_placeholders(stack: &Stack, schema: &Schema) -> Vec<Finding> {
    if schema.placeholder_files.is_empty() {
        return Vec::new(); // 契约没声明要扫哪些文件：不判，也不报绿
    }
    let patterns = schema.placeholders();
    let mut hits = Vec::new();
    let mut scanned = 0usize;
    for rel in &schema.placeholder_files {
        let Ok(text) = fs::read_to_string(stack.at(rel)) else {
            continue;
        };
        scanned += 1;
        for (index, line) in text.lines().enumerate() {
            let lowered = line.to_ascii_lowercase();
            for pattern in &patterns {
                if lowered.contains(&pattern.to_ascii_lowercase()) {
                    hits.push(format!("{rel}:{}: {pattern}", index + 1));
                }
            }
        }
    }

    if hits.is_empty() {
        // 一个文件都没扫到 = `--root` 指错了，或配置根本还没渲染。不能报绿：
        // 那会让「什么都没查」看起来像「都没问题」。
        if scanned == 0 {
            return vec![Finding::warn(
                "render.placeholder",
                "找不到任何渲染产物，跳过占位值检查",
                "configs/ 下没有可读的配置文件（--root 指对了吗？跑过 localize 吗？）",
            )];
        }
        return vec![Finding::ok(
            "render.placeholder",
            "渲染产物里没有占位值",
            format!("扫描 {scanned} 个文件"),
        )];
    }
    let shown = hits.iter().take(10).cloned().collect::<Vec<_>>().join("；");
    vec![
        Finding::fail(
            "render.placeholder",
            "渲染产物里还有占位值",
            format!("{} 处：{shown}", hits.len()),
        )
        .with_hint("把站点域名写进 values/ 后重渲；占位值会让客户端连到不存在的域名"),
    ]
}

// ── 3. 域名 ────────────────────────────────────────────────────────────────

/// 每个域名都必须由现场给出（或按 schema 的派生规则得到），不能停在默认占位值。
/// 域名不得停在占位值。
///
/// 清单来自 `sys/setting/schema.yml` 的 `domains`（与 `dns.face` / `tls.san_covers_domain`
/// 同一份数据）。**空值不在这里报**：「这个域名必须由现场给」是 `values.site_required`
/// 与 `relations` 的职责；这里只回答「已经填了，但填的是不是示例值」。
pub fn domain_configured(vars: &Vars, domains: &[crate::schema::DomainEntry]) -> Vec<Finding> {
    const CODE: &str = "domain.configured";
    if !vars.ok() || domains.is_empty() {
        return Vec::new();
    }

    let mut problems = Vec::new();
    let mut values = Vec::new();
    for entry in domains {
        let value = domain_value(vars, entry);
        if let Some(value) = value.as_deref()
            && is_placeholder(value)
        {
            problems.push(format!("{} 还是占位值 `{value}`", entry.label()));
        }
        values.push(format!("{}={}", entry.var(), value.unwrap_or_default()));
    }

    if problems.is_empty() {
        vec![Finding::ok(
            CODE,
            "站点域名都已配置",
            format!("{}（变量来源 {}）", values.join("，"), vars.source),
        )]
    } else {
        vec![
            Finding::fail(
                CODE,
                "站点域名还是默认值",
                format!("{}（变量来源 {}）", problems.join("；"), vars.source),
            )
            .with_hint(
                "在 ops-prj 的 values/<系统名>/sys_value.yml 里写站点域名，再 `gops sys localize`",
            ),
        ]
    }
}

// ── 4. 密钥文件权限 ────────────────────────────────────────────────────────

/// 栈根密钥与含凭据的渲染物不能被「其他用户」读到。权限位语义各家不同，这里只看 world 位。
#[cfg(not(unix))]
pub fn secret_perms(_stack: &Stack, _schema: &Schema) -> Vec<Finding> {
    vec![Finding::ok(
        "secret.file_mode",
        "非 unix 平台，跳过权限检查",
        "",
    )]
}

#[cfg(unix)]
pub fn secret_perms(stack: &Stack, schema: &Schema) -> Vec<Finding> {
    use std::os::unix::fs::PermissionsExt;

    let mut problems = Vec::new();
    if schema.secret_files.is_empty() {
        return Vec::new();
    }
    let mut warnings = Vec::new();
    let mut blocking = false;
    let mut checked = 0usize;

    for spec in &schema.secret_files {
        let path = stack.at(&spec.path);
        match fs::metadata(&path) {
            Ok(meta) => {
                checked += 1;
                let mode = meta.permissions().mode() & 0o777;
                if mode & 0o007 != 0 {
                    problems.push(format!(
                        "{}（{}）权限 {:o}：其他用户可读",
                        spec.path,
                        spec.label(),
                        mode
                    ));
                    blocking |= spec.blocking;
                } else if mode & 0o020 != 0 {
                    // 属组可写 = 同组任何人都能改写口令牌。不能一律阻断（有些现场靠 660
                    // 让容器属组写入），但必须提示。
                    warnings.push(format!("{} 权限 {:o}：属组可写", spec.path, mode));
                }
            }
            Err(_) => match spec.missing {
                Missing::Skip => {}
                Missing::Warn => warnings.push(format!("缺少 {}（{}）", spec.path, spec.label())),
                Missing::Fail => {
                    problems.push(format!("缺少 {}（{}）", spec.path, spec.label()));
                    blocking |= spec.blocking;
                }
            },
        }
    }

    let mut detail = problems.join("；");
    if !warnings.is_empty() {
        if !detail.is_empty() {
            detail.push_str("；另：");
        }
        detail.push_str(&warnings.join("；"));
    }

    if !problems.is_empty() {
        let mut finding = Finding::fail("secret.file_mode", "密钥 / 含凭据文件权限不合格", detail)
            .with_hint("栈根密钥与含口令的渲染物应为 600/640；world 位一律收回");
        if !blocking {
            finding = finding.non_blocking();
        }
        return vec![finding];
    }
    if !warnings.is_empty() {
        return vec![
            Finding::warn("secret.file_mode", "密钥 / 含凭据文件权限需注意", detail)
                .with_hint("若不需要属组写入，收到 640"),
        ];
    }
    vec![Finding::ok(
        "secret.file_mode",
        "密钥与凭据文件权限正常",
        format!("检查 {checked} 个文件"),
    )]
}

/// 私钥：扫 `identity/`，按**内容**识别（不靠文件名猜），world 可读一律 FAIL。
pub fn private_key_mode(stack: &Stack, schema: &Schema) -> Vec<Finding> {
    #[cfg(not(unix))]
    {
        let _ = (stack, schema);
        return vec![Finding::ok(
            "secret.private_key_mode",
            "非 unix 平台，跳过权限检查",
            "",
        )];
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        let mut files = Vec::new();
        for root in &schema.private_key_roots {
            walk_files(&stack.at(root), 5, &mut files);
        }
        if schema.private_key_roots.is_empty() {
            return Vec::new();
        }

        let mut leaked = Vec::new();
        let mut checked = 0usize;
        for path in files {
            let Ok(meta) = fs::metadata(&path) else {
                continue;
            };
            if meta.len() > 512 * 1024 {
                continue;
            }
            let Ok(text) = fs::read_to_string(&path) else {
                continue;
            };
            if !text.contains("PRIVATE KEY") {
                continue;
            }
            checked += 1;
            let mode = meta.permissions().mode() & 0o777;
            if mode & 0o007 != 0 {
                leaked.push(format!("{}（{:o}）", display_rel(stack, &path), mode));
            }
        }

        if !leaked.is_empty() {
            return vec![
                Finding::fail(
                    "secret.private_key_mode",
                    "私钥对其他用户可读",
                    leaked.join("；"),
                )
                .with_hint("私钥应为 600/640；world 位一律收回"),
            ];
        }
        if checked == 0 {
            // 没扫到 ≠ 没问题：`identity/` 可能还没生成，或私钥被挪走了。
            return vec![Finding::warn(
                "secret.private_key_mode",
                "没有扫到任何私钥文件",
                format!(
                    "扫描 {} 个根目录；站点身份尚未生成？",
                    schema.private_key_roots.join("、")
                ),
            )];
        }
        vec![Finding::ok(
            "secret.private_key_mode",
            "私钥文件不对其他用户开放",
            format!("检查 {checked} 个私钥文件"),
        )]
    }
}

pub fn walk_files(dir: &Path, depth: usize, out: &mut Vec<PathBuf>) {
    if depth == 0 {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            walk_files(&path, depth - 1, out);
        } else if path.is_file() {
            out.push(path);
        }
    }
}

// ── 5. 站点身份文件 ────────────────────────────────────────────────────────

/// 身份是「证书 + 私钥」一对：缺叶证书/私钥会直接坏；缺 CA 私钥或 CA-G 只影响以后的操作。
pub fn identity_files(stack: &Stack, schema: &Schema) -> Vec<Finding> {
    const CODE: &str = "identity.center_files";
    if schema.identity_files.is_empty() {
        return Vec::new();
    }
    let mut missing = Vec::new();
    let mut blocking = false;
    let mut checked = 0usize;

    for spec in &schema.identity_files {
        checked += 1;
        if stack.at(&spec.path).is_file() {
            continue;
        }
        missing.push(format!("{}（{}）", spec.path, spec.label()));
        blocking |= spec.blocking;
    }

    if missing.is_empty() {
        return vec![Finding::ok(
            CODE,
            "站点身份文件齐全",
            format!("检查 {checked} 项"),
        )];
    }
    let mut finding = Finding::fail(CODE, "站点身份文件缺失", missing.join("；")).with_hint(
        "跑一次 `gops sys localize`（init-center.sh 会补齐身份）；\
         CA 私钥与 CA-G 丢了要显式轮换，不能静默重生成",
    );
    if !blocking {
        finding = finding.non_blocking();
    }
    vec![finding]
}

// ── 6. compose 挂载 ────────────────────────────────────────────────────────

/// `compose` 里的挂载源 ↔ localize 实际落盘位置 ↔ 容器内 target 三者一致。
///
/// 判据是「用变量写出来的路径，拓展开之后就是 localize 写的那个目录」，
/// 所以单独覆盖 `*_CONFIG_DIR` 一类变量会在这里被抓住（localize 按固定路径渲染）。
///
/// （TLS 叶证书的 SAN 判据在上一节 `tls_certificate`：它是共享的，证书路径与
/// 需要覆盖的域名都是栈的现场事实。）
pub fn layout_mounts(stack: &Stack, vars: &Vars, schema: &Schema) -> Vec<Finding> {
    const CODE: &str = "layout.mounts";

    if schema.mounts.is_empty() {
        return Vec::new(); // 契约没声明挂载对：不判
    }

    let Some(compose_path) = compose_file(stack) else {
        return vec![
            Finding::fail(
                CODE,
                "找不到 compose 文件",
                "按 gops 的候选顺序（sys/docker-compose.yml 等）都没找到",
            )
            .with_hint("确认栈目录完整（`sys/docker-compose.yml` 随制品发布）"),
        ];
    };
    let compose = match fs::read_to_string(&compose_path) {
        Ok(text) => text,
        Err(err) => {
            return vec![Finding::fail(
                CODE,
                "读不到 compose 文件",
                format!("{}：{err}", compose_path.display()),
            )];
        }
    };
    if !vars.ok() {
        return Vec::new();
    }

    let mut problems = Vec::new();
    for spec in &schema.mounts {
        match compose_mount_target(&compose, &spec.source) {
            None => {
                problems.push(format!(
                    "compose 里找不到 `{}:{}` 的挂载",
                    spec.source, spec.target
                ));
                continue;
            }
            Some(found) if trim_slash(&found) != trim_slash(&spec.target) => {
                problems.push(format!(
                    "`{}` 挂到 `{found}`，配置期望 `{}`",
                    spec.source, spec.target
                ));
                continue;
            }
            Some(_) => {}
        }

        let expanded = expand(&spec.source, &vars.map);
        let actual = resolve_host_path(stack, &expanded);
        let expected = resolve_host_path(stack, &spec.expected_host);
        if actual != expected {
            problems.push(format!(
                "`{}` 展开为 `{}`，但 localize 写到 `{}`（变量被覆盖成别的路径？）",
                spec.source,
                display_rel(stack, &actual),
                spec.expected_host
            ));
        }

        let exists = match spec.kind {
            MountKind::File => expected.is_file(),
            MountKind::Dir => expected.is_dir(),
            // socket 由 docker 守护进程创建，落点不存在是正常的。
            MountKind::Socket => true,
        };
        if !exists {
            problems.push(format!(
                "`{}` 不存在（{}）",
                spec.expected_host,
                match spec.kind {
                    MountKind::File => "文件",
                    MountKind::Dir => "目录",
                    MountKind::Socket => "socket",
                }
            ));
        }
    }

    if problems.is_empty() {
        vec![Finding::ok(
            CODE,
            "compose 挂载与落点自洽",
            format!(
                "检查 {} 条挂载（变量来源 {}）",
                schema.mounts.len(),
                vars.source
            ),
        )]
    } else {
        vec![
            Finding::fail(CODE, "compose 挂载与落点不一致", problems.join("；")).with_hint(
                "别单独覆盖挂载源类变量（`*_CONFIG_DIR` / `*_ARTIFACT_DIR` / `*_INITDB_DIR` /\
                 `*_NGINX_CONF` …）：localize 按固定路径渲染；\
                 缺目录先跑 `gops sys localize`（Docker 会把缺失目录建成 root:root）",
            ),
        ]
    }
}

/// 从 compose 文本里取某个 `${VAR}` 源对应的容器 target。
/// 短语法（`- src:dst[:ro]`）与长语法（`source:` + `target:`）都认。
pub fn compose_mount_target(compose: &str, source_expr: &str) -> Option<String> {
    let lines: Vec<&str> = compose.lines().collect();

    // 短语法：`- ${PACKAGE_DIR}:/packages:ro`
    for line in &lines {
        let Some(rest) = line.trim().strip_prefix("- ") else {
            continue;
        };
        let rest = rest.trim_matches('"').trim_matches('\'');
        let Some((src, dst)) = rest.split_once(':') else {
            continue;
        };
        if src.trim() != source_expr {
            continue;
        }
        return Some(
            dst.split(':')
                .next()
                .unwrap_or(dst)
                .trim()
                .trim_matches('"')
                .trim_matches('\'')
                .to_string(),
        );
    }

    // 长语法：
    //   - type: bind
    //     source: ${PACKAGE_DIR}
    //     target: /packages
    // `target` 可能在本条目的 source 之前或之后；只在**同一条目**里找
    // （遇到下一条 `- ` 就停），否则会把上一个挂载的 target 配给下一个 source。
    for (index, line) in lines.iter().enumerate() {
        let Some((_, value)) = line.split_once("source:") else {
            continue;
        };
        let value = value
            .trim()
            .trim_matches('"')
            .trim_matches('\'')
            .trim_end_matches(',');
        if value != source_expr {
            continue;
        }
        for candidate in lines.iter().skip(index + 1) {
            if candidate.trim().starts_with("- ") {
                break;
            }
            if let Some((_, target)) = candidate.split_once("target:") {
                return Some(clean_mount_value(target));
            }
        }
        for candidate in lines[..index].iter().rev() {
            if candidate.trim().starts_with("- ") {
                // 本条目的起始行：它自己也可能带 target（`- target: /packages`）。
                if let Some((_, target)) = candidate.split_once("target:") {
                    return Some(clean_mount_value(target));
                }
                break;
            }
            if let Some((_, target)) = candidate.split_once("target:") {
                return Some(clean_mount_value(target));
            }
        }
    }
    None
}

pub fn clean_mount_value(value: &str) -> String {
    value
        .trim()
        .trim_matches('"')
        .trim_matches('\'')
        .trim_end_matches(',')
        .to_string()
}

// ── 7. TLS 叶证书 ──────────────────────────────────────────────────────

/// `tls.san_covers_domain`：叶证书在有效期内、且 SAN 覆盖契约里 `san: true` 的域名。
///
/// 以前 center / gateway 各写一份，而且**已经分叉**（gateway 那份只校 `WEB_DOMAIN`，
/// 连 Git Proxy 域名都不看）。现在“证书在哪、要覆盖哪些域名”全是 schema 数据，
/// 判定只有这一份。
///
/// 不能用子串匹配：`*.a.b` 只覆盖**一层**，`gw.example.com.evil.net` 也不算覆盖
/// `gw.example.com` —— 原来脚本里的 `grep -q "DNS:${domain}"` 两条都错。
pub fn tls_certificate(stack: &Stack, vars: &Vars, schema: &Schema) -> Vec<Finding> {
    const CODE: &str = "tls.san_covers_domain";
    let Some(spec) = schema.tls.as_ref() else {
        return Vec::new();
    };
    let hint = spec.hint.clone().unwrap_or_else(|| {
        "跑一次 `gops sys localize`（签发脚本发现 SAN 缺域名会重签）".to_string()
    });

    let candidates = match tls_candidates(stack, spec) {
        Ok(candidates) => candidates,
        Err(message) => {
            // 配置读不出来（文件缺 / 没有那个键）：WARN 而不是 FAIL ——
            // 这条只能回答「证书与 SAN」，配置本身坏了另有判据。
            return vec![Finding::warn(CODE, "读不到证书路径配置", message)];
        }
    };
    if candidates.is_empty() {
        // schema 写了 `tls:` 却既没 `cert` 也没 `cert_from`：契约自身矛盾，
        // 不能报成「叶证书不存在」（那会把作者的错误指向现场）。
        return vec![Finding::warn(
            CODE,
            "契约的 `tls` 段既没有 `cert` 也没有 `cert_from`",
            "见 sys/setting/schema.yml",
        )];
    }
    let Some(found) = candidates.iter().find(|path| path.is_file()) else {
        return vec![
            Finding::fail(
                CODE,
                "叶证书不存在",
                format!(
                    "{} 个候选位置都没找到：{}",
                    candidates.len(),
                    candidates
                        .iter()
                        .map(|path| display_rel(stack, path))
                        .collect::<Vec<_>>()
                        .join("，")
                ),
            )
            .with_hint(hint),
        ];
    };

    let leaf = match fs::read(found)
        .map_err(|err| err.to_string())
        .and_then(|bytes| crate::x509::parse_pem(&bytes))
    {
        Ok(leaf) => leaf,
        Err(err) => {
            return vec![Finding::fail(
                CODE,
                format!("叶证书读不了：{err}"),
                display_rel(stack, found),
            )];
        }
    };

    if !leaf.valid {
        return vec![
            Finding::fail(
                CODE,
                "叶证书不在有效期内",
                format!("notBefore={} notAfter={}", leaf.not_before, leaf.not_after),
            )
            .with_hint(hint),
        ];
    }

    if !vars.ok() {
        return vec![Finding::warn(
            CODE,
            "读不到变量，跳过 SAN 判定",
            "证书本身在有效期内（这一项只能判 expire）",
        )];
    }

    let mut covered: Vec<(&str, String)> = Vec::new();
    for entry in schema.san_domains() {
        if let Some(value) = domain_value(vars, entry)
            && !value.trim().is_empty()
        {
            covered.push((entry.label(), value));
        }
    }
    if covered.is_empty() {
        return vec![Finding::warn(
            CODE,
            "契约里没有需要校 SAN 的域名，跳过",
            "证书本身在有效期内（这一项只能判 expire）",
        )];
    }

    let uncovered: Vec<String> = covered
        .iter()
        .filter(|(_, domain)| !crate::x509::covers(&leaf, domain))
        .map(|(label, domain)| format!("{label}={domain}"))
        .collect();
    let summary = crate::x509::san_summary(&leaf);
    if uncovered.is_empty() {
        return vec![Finding::ok(
            CODE,
            "叶证书 SAN 覆盖站点域名",
            format!(
                "{} ∈ [{summary}]",
                covered
                    .iter()
                    .map(|(label, value)| format!("{label}={value}"))
                    .collect::<Vec<_>>()
                    .join("，")
            ),
        )];
    }
    vec![
        Finding::fail(
            CODE,
            "叶证书 SAN 不覆盖站点域名",
            format!("未覆盖：{}；证书 SAN=[{summary}]", uncovered.join("，")),
        )
        .with_hint(hint),
    ]
}

/// 叶证书可能的宿主位置。
fn tls_candidates(stack: &Stack, spec: &schema::Tls) -> Result<Vec<PathBuf>, String> {
    if let Some(cert) = &spec.cert {
        // 固定路径也允许写绝对路径（站点把证书放在挂载外面的情况）。
        return Ok(vec![if Path::new(cert).is_absolute() {
            PathBuf::from(cert)
        } else {
            stack.at(cert)
        }]);
    }
    let Some(from) = spec.cert_from.as_ref() else {
        return Ok(Vec::new());
    };
    let path = stack.at(&from.file);
    let text = fs::read_to_string(&path).map_err(|err| format!("读不到 {}：{err}", from.file))?;
    let doc = toml::from_str::<toml::Value>(&text)
        .map_err(|err| format!("{} 解析失败：{err}", from.file))?;
    let table = match from.section.as_deref() {
        Some(section) => doc.get(section),
        None => Some(&doc),
    };
    let raw = table
        .and_then(|table| table.get(&from.key))
        .and_then(|value| value.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    if raw.is_empty() {
        return Err(format!(
            "{} 里没有 {}.{}",
            from.file,
            from.section.as_deref().unwrap_or("<根>"),
            from.key
        ));
    }
    Ok(resolve_candidates(stack, &raw, &spec.search))
}

/// 配置里写的证书路径 → 宿主上的候选位置。
///
/// 模板里的两个占位符：`{}` = 原值，`{rest}` = 去掉开头 `identity/` 的原值
/// （容器内 `/config/identity/x` 挂的往往是宿主 `identity/<栈>/x`）。
fn resolve_candidates(stack: &Stack, raw: &str, search: &[String]) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    let push = |out: &mut Vec<PathBuf>, value: String| {
        let path = if Path::new(&value).is_absolute() {
            PathBuf::from(&value)
        } else {
            stack.at(&value)
        };
        if !path.as_os_str().is_empty() && !out.contains(&path) {
            out.push(path);
        }
    };

    // 模板里的 `{}` / `{rest}` 都被绑到**同一个基路径**上。
    let from_base = |out: &mut Vec<PathBuf>, base: &str| {
        for template in search {
            push(out, expand_template(template, base));
        }
    };

    push(&mut out, raw.to_string());
    if Path::new(raw).is_absolute() {
        // 容器内**绝对**路径（`/config/...`）：同一挂载映射回宿主。
        if let Some(after) = raw.strip_prefix("/config/") {
            from_base(&mut out, after);
        }
        return out;
    }
    from_base(&mut out, raw);
    out
}

fn expand_template(template: &str, base: &str) -> String {
    // `{rest}` = 去掉开头 `identity/` 的基路径（容器 `/config/identity/x` ↔ 宿主 `identity/<栈>/x`）。
    let rest = base.strip_prefix("identity/").unwrap_or(base);
    template.replace("{}", base).replace("{rest}", rest)
}

// ── 8. 现场态 public_url ──────────────────────────────────────────────────

/// `public_url` 是站点现场事实：声明只写 `${VAR}`，真值在旁边的 `.env`。
///
/// 两个必须查的矛盾：
/// 1. 主配置里**不能**再出现 `public_url`（两份配置叶子键重复会让组件拒启）；
/// 2. `.env` 里的值必须与当前域名 / 端口一致 —— 改了域名但 `.env` 不跟着改
///    （localize 永不覆盖现场值），客户端会继续连旧地址，且长期没人发现。
pub fn public_url(
    stack: &Stack,
    vars: &Vars,
    schema: &Schema,
    domains: &[crate::schema::DomainEntry],
) -> Vec<Finding> {
    const CODE: &str = "layout.public_url";
    let Some(spec) = schema.public_url.as_ref() else {
        return Vec::new();
    };
    let mut blocking_problems = Vec::new();
    let mut soft_problems = Vec::new();
    let mut warnings = Vec::new();

    // 1) 主配置不得重复定义 public_url。
    let main = stack.at(&spec.main_config);
    match fs::read_to_string(&main) {
        Ok(text) => match toml::from_str::<toml::Value>(&text) {
            Ok(doc) => {
                if let Some(section) = locate_key(&doc, "public_url", "") {
                    let where_ = if section.is_empty() {
                        "文档根".to_string()
                    } else {
                        format!("段 `{section}`")
                    };
                    blocking_problems.push(format!(
                        "主配置 {} 的{where_}里出现了 public_url；两份配置叶子键重复会让中心拒启",
                        spec.main_config
                    ));
                }
            }
            Err(err) => {
                blocking_problems.push(format!("主配置 {} 无法解析：{err}", spec.main_config))
            }
        },
        Err(_) => warnings.push(format!(
            "主配置 {} 尚未渲染（跳过重复键检查）",
            spec.main_config
        )),
    }

    // 2) 现场态声明必须在。
    let declaration = stack.at(&spec.declaration);
    if !declaration.is_file() {
        blocking_problems.push(format!(
            "缺少现场态声明 {}（组件读取的现场态配置）",
            spec.declaration
        ));
    } else if let Ok(text) = fs::read_to_string(&declaration)
        && let Ok(doc) = toml::from_str::<toml::Value>(&text)
    {
        let value = doc
            .get("server")
            .and_then(|server| server.get("public_url"))
            .and_then(|value| value.as_str());
        match value {
            None => {
                blocking_problems.push(format!("{} 里没有 `[server] public_url`", spec.declaration))
            }
            Some(raw) if !raw.contains(&format!("${{{}", spec.env_var)) => warnings.push(format!(
                "{} 的 public_url 不是 `${{{}}}` 引用（值被写死，改域名不会生效）",
                spec.declaration, spec.env_var
            )),
            Some(_) => {}
        }
    }

    // 3) `.env` 的生效值必须与当前域名 / 端口一致。
    if vars.ok() {
        match env_var(&stack.at(&spec.env), &spec.env_var) {
            None => warnings.push(format!(
                "{} 没有 {}；组件会回落到声明里的默认值（占位域名）",
                spec.env, spec.env_var
            )),
            Some(value) if value.trim().is_empty() => warnings.push(format!(
                "{} 的 {} 为空；组件会回落到声明里的默认值（占位域名）",
                spec.env, spec.env_var
            )),
            Some(value) => {
                if let Some(expected) = expected_public_url(vars, domains, spec)
                    && normalize_url(&value) != normalize_url(&expected)
                {
                    soft_problems.push(format!(
                        "{}={}，但按当前变量应为 {}（改域名后 .env 不会自动更新）",
                        spec.env_var, value, expected
                    ));
                }
            }
        }
    }

    if !blocking_problems.is_empty() {
        return vec![
            Finding::fail(
                CODE,
                "现场态 public_url 与主配置冲突",
                blocking_problems.join("；"),
            )
            .with_hint("主配置里不能出现 public_url（叶子键与现场态声明重复会拒启）"),
        ];
    }
    if !soft_problems.is_empty() {
        // 不阻断：跑着的栈还是好的，错的只是「以后生成的网关安装 URL」。
        return vec![
            Finding::fail(
                CODE,
                "现场态 public_url 与当前域名/端口不一致",
                soft_problems.join("；"),
            )
            .non_blocking()
            .with_hint(format!(
                "改 {} 的 {}（localize 永不覆盖现场值）；改域名后必须手动跟着改，\
                     否则客户端会连到旧地址",
                spec.env, spec.env_var
            )),
        ];
    }
    if !warnings.is_empty() {
        return vec![Finding::warn(
            CODE,
            "现场态 public_url 尚未定型",
            warnings.join("；"),
        )];
    }
    vec![Finding::ok(
        CODE,
        "现场态 public_url 与站点域名一致",
        format!("{}（变量来源 {}）", spec.declaration, vars.source),
    )]
}

pub fn expected_public_url(
    vars: &Vars,
    domains: &[crate::schema::DomainEntry],
    spec: &crate::schema::PublicUrlSpec,
) -> Option<String> {
    let host_spec = domains.iter().find(|entry| entry.var() == spec.host_var)?;
    let host = domain_value(vars, host_spec)?;
    if host.trim().is_empty() {
        return None;
    }
    let port = vars
        .get(&spec.port_var)
        .or(spec.default_port.as_deref())
        .unwrap_or("");
    if port.is_empty() {
        // 端口既没变量也没缺省：不算出一个少端口的 URL 去和现场态比（会变成假告警）。
        return None;
    }
    if port == "443" {
        Some(format!("https://{host}"))
    } else {
        Some(format!("https://{host}:{port}"))
    }
}

pub fn normalize_url(value: &str) -> String {
    value.trim().trim_end_matches('/').to_ascii_lowercase()
}

// ── 9. 数据库初始化脚本 ───────────────────────────────────────────────────

/// `db-schema` 每次 start 都会读 `01_schema.sql`；文件丢了不是「以后再说」，是本次启动就坏。
pub fn database_initdb(stack: &Stack, schema: &Schema) -> Vec<Finding> {
    const CODE: &str = "database.initdb";
    let Some(database) = schema.database.as_ref() else {
        return Vec::new();
    };
    let schema_file = database.initdb.as_str();
    let path = stack.at(schema_file);
    match fs::metadata(&path) {
        Ok(meta) if meta.is_file() && meta.len() > 0 => {
            vec![Finding::ok(CODE, "建表脚本就位", schema_file.to_string())]
        }
        Ok(_) => vec![
            Finding::fail(CODE, "建表脚本为空", schema_file.to_string())
                .with_hint(format!("从版本包恢复 {schema_file}")),
        ],
        Err(err) => vec![
            Finding::fail(CODE, "缺少建表脚本", format!("{}：{err}", path.display()))
                .with_hint(format!("每次 start 都会读它；从版本包恢复 {schema_file}")),
        ],
    }
}

// ── 10. 宿主端口 ──────────────────────────────────────────────────────────

/// 一个发布到宿主的端口。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PublishedPort {
    pub host_port: u16,
    pub protocol: String,
    pub bind_ip: Option<String>,
}

/// 取 compose 里**所有**同名块键（`ports:`）下缩进更深的行。
pub fn compose_blocks<'a>(compose: &'a str, key: &str) -> Vec<&'a str> {
    let mut out = Vec::new();
    let mut block_indent: Option<usize> = None;
    let header = format!("{key}:");
    for line in compose.lines() {
        let trimmed = line.trim();
        let indent = line.len() - line.trim_start().len();
        let is_header = trimmed == header || trimmed.starts_with(&header);
        match block_indent {
            Some(base) if indent > base => {
                if !trimmed.is_empty() && !trimmed.starts_with('#') {
                    out.push(line);
                }
            }
            Some(_) | None => {
                block_indent = is_header.then_some(indent);
            }
        }
    }
    out
}

pub fn compose_ports(compose: &str, vars: &BTreeMap<String, String>) -> Vec<PublishedPort> {
    let mut out = Vec::new();

    // 行内写法：`ports: ["127.0.0.1:3100:3100"]`。块写法不会命中这里（冒号后为空）。
    for line in compose.lines() {
        let trimmed = line.trim();
        let Some(rest) = trimmed.strip_prefix("ports:") else {
            continue;
        };
        let rest = rest.trim();
        if rest.is_empty() || rest.starts_with('{') {
            continue;
        }
        let list = rest.trim_start_matches('[').trim_end_matches(']');
        for item in list.split(',') {
            out.extend(parse_short_ports(item));
        }
    }

    let lines = compose_blocks(compose, "ports");
    let mut index = 0usize;
    while index < lines.len() {
        let line = lines[index].trim();
        index += 1;
        let Some(item) = line.strip_prefix("- ") else {
            continue; // 长语法的后续键，已在上一个条目里处理
        };
        // 长语法：`- target: 3000` 加后续 `published: 443` / `host_ip: 127.0.0.1` / `protocol: udp`
        if item.contains("target:") || item.contains("published:") {
            let mut published: Option<String> = None;
            let mut protocol = "tcp".to_string();
            let mut bind_ip = None;
            let mut scan = |text: &str| {
                if let Some((_, value)) = text.split_once("published:") {
                    let value = value.trim().trim_matches('"').trim_end_matches(',');
                    if !value.is_empty() {
                        published = Some(value.to_string());
                    }
                }
                if let Some((_, value)) = text.split_once("protocol:") {
                    protocol = value
                        .trim()
                        .trim_matches('"')
                        .trim_end_matches(',')
                        .to_string();
                }
                if let Some((_, value)) = text.split_once("host_ip:") {
                    let value = value.trim().trim_matches('"').trim_end_matches(',');
                    if !value.is_empty() {
                        bind_ip = Some(value.to_string());
                    }
                }
            };
            scan(item);
            while index < lines.len() && !lines[index].trim().starts_with("- ") {
                scan(lines[index]);
                index += 1;
            }
            if let Some(spec) = published {
                for host_port in ports_in_range(&spec) {
                    out.push(PublishedPort {
                        host_port,
                        protocol: protocol.clone(),
                        bind_ip: bind_ip.clone(),
                    });
                }
            }
            continue;
        }
        // 短语法：`"[ip:]host:container[/proto]"`
        let expanded = expand(item.trim().trim_matches('"'), vars);
        out.extend(parse_short_ports(&expanded));
    }
    out
}

/// 短语法 `"[ip:]host:container[/proto]"`，**端口区间会展开**（`8000-8010:8000-8010`）。
///
/// Docker 允许在 compose 里写区间（`docker ps` 也会把相邻端口折叠成 `3102-3103`）。
/// 以前区间写法会直接解析失败然后**静默丢弃** —— 于是 `port.available` 永远看不到它们。
pub fn parse_short_ports(raw: &str) -> Vec<PublishedPort> {
    let owned = raw.trim().trim_matches('"').trim_matches('\'');
    let (spec, protocol) = match owned.split_once('/') {
        Some((spec, protocol)) => (spec, protocol.to_string()),
        None => (owned, "tcp".to_string()),
    };

    let (bracket_ip, rest) = match spec.strip_prefix('[') {
        Some(after) => match after.split_once(']') {
            Some((ip, tail)) => match tail.strip_prefix(':') {
                Some(rest) => (Some(ip.to_string()), rest),
                None => return Vec::new(),
            },
            None => return Vec::new(),
        },
        None => (None, spec),
    };

    let parts: Vec<&str> = rest.split(':').collect();
    // 2 段时**第一段**才是宿主端口 —— 取错就会拿容器端口去查宿主，永远查不出冲突。
    let (host, bind_ip) = match (parts.as_slice(), bracket_ip) {
        ([host, _container], None) => (*host, None),
        ([ip, host, _container], None) => (*host, Some((*ip).to_string())),
        ([host, _container], Some(ip)) => (*host, Some(ip)),
        _ => return Vec::new(), // 只写了容器端口 / 形状不认识 = 不发布到宿主
    };

    ports_in_range(host)
        .into_iter()
        .map(|host_port| PublishedPort {
            host_port,
            protocol: protocol.clone(),
            bind_ip: bind_ip.clone(),
        })
        .collect()
}

/// 兼容旧调用：只取一个端口（区间取起点）。新代码用 [`parse_short_ports`]。
pub fn parse_short_port(raw: &str) -> Option<PublishedPort> {
    parse_short_ports(raw).into_iter().next()
}

/// `"3100"` 或 `"8000-8010"` → 端口列表。
///
/// 区间上界解析不了时至少返回起点（宁可只查一个，也不静默丢掉整个映射）；
/// 超过 [`MAX_RANGE`] 的区间不展开 —— 判据不该因为一个离谱数字把内存撑爆。
fn ports_in_range(spec: &str) -> Vec<u16> {
    const MAX_RANGE: u32 = 256;
    let spec = spec.trim();
    let (start, end) = match spec.split_once('-') {
        Some((start, end)) => (start.trim(), Some(end.trim())),
        None => (spec, None),
    };
    let Ok(start) = start.parse::<u16>() else {
        return Vec::new();
    };
    let Some(end) = end else {
        return vec![start];
    };
    let Ok(end) = end.parse::<u16>() else {
        return vec![start];
    };
    if end < start {
        return vec![start];
    }
    if u32::from(end) - u32::from(start) + 1 > MAX_RANGE {
        return vec![start];
    }
    (start..=end).collect()
}

pub fn compose_images(compose: &str, vars: &BTreeMap<String, String>) -> Vec<String> {
    let mut out = Vec::new();
    for line in compose.lines() {
        let trimmed = line.trim();
        let Some(value) = trimmed.strip_prefix("image:") else {
            continue;
        };
        let image = expand(value.trim().trim_matches('"').trim_matches('\''), vars);
        // 同一镜像常被多个一次性任务复用（db-init / db-schema 都用 postgres）：
        // 去重后再并行探，避免同一次体检对一个 registry 发多份请求。
        if !image.is_empty() && !out.contains(&image) {
            out.push(image);
        }
    }
    out
}

/// 解析 `docker ps --format '{{.Ports}}'` 的发布端口（`0.0.0.0:443->3000/tcp, …`）。
///
/// **必须同时按逗号和换行切**：`--format` 每个容器一行，行之间没有逗号；
/// 只按逗号切会把「上一行最后一个映射 + 下一行第一个映射」并成一块，
/// 而 `split_once("->")` 只取第一个 —— 下一行第一个发布的端口会被静默漏掉。
pub fn published_ports_from_ps(output: &str) -> std::collections::HashSet<u16> {
    let mut ours = std::collections::HashSet::new();
    for chunk in output.split([',', '\n']) {
        let Some((host_side, _)) = chunk.split_once("->") else {
            continue;
        };
        let Some((_, host_port)) = host_side.trim().rsplit_once(':') else {
            continue;
        };
        for port in expand_port_spec(host_port.trim()) {
            ours.insert(port);
        }
    }
    ours
}

/// `3102` → `[3102]`；`3102-3103` → `[3102, 3103]`。
///
/// Docker 会把**相邻端口折叠成区间**展示（`127.0.0.1:3102-3103->3102-3103/tcp`，
/// 典型于 `3102`、`3103` 连号的栈）。只认单端口会让本栈自己的端口漏进"别人占用"，
/// 于是 `port.available` 在升级时（栈正在跑）每次误报 —— 2026-11-05 现场即此。
///
/// 宽度上限 1024：区间只是 docker 的展示形式，正常不会很长；给个上限防止异常输入
/// （`1-65535`）把集合撑爆。
fn expand_port_spec(spec: &str) -> Vec<u16> {
    let (start, end) = match spec.split_once('-') {
        Some((first, last)) => (first.trim(), last.trim()),
        None => (spec, spec),
    };
    let (Ok(start), Ok(end)) = (start.parse::<u16>(), end.parse::<u16>()) else {
        return Vec::new();
    };
    if end < start || end - start >= 1024 {
        return Vec::new();
    }
    (start..=end).collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PortState {
    Free,
    InUse,
    Unknown,
}

pub fn port_state(bind_ip: Option<&str>, port: u16) -> PortState {
    let try_bind = |addr: &str| -> PortState {
        match std::net::TcpListener::bind((addr, port)) {
            Ok(_) => PortState::Free,
            Err(err) if err.kind() == std::io::ErrorKind::AddrInUse => PortState::InUse,
            Err(_) => PortState::Unknown,
        }
    };

    // 先按 compose 里写的 bind IP 试：中心多数端口只绑 127.0.0.1。
    // 绑不上（IP 不在本机 / 权限）时回落到通配，别把「地址不可用」误报成「端口被占」。
    if let Some(ip) = bind_ip.filter(|ip| !ip.is_empty() && *ip != "0.0.0.0") {
        match try_bind(ip) {
            PortState::Free => return PortState::Free,
            PortState::InUse => return PortState::InUse,
            PortState::Unknown => {}
        }
    }
    try_bind("0.0.0.0")
}

/// compose 的**项目名**（容器标签 `com.docker.compose.project` 的值）。
///
/// 不用 `project.working_dir`：栈目录搬过位置后，仍在跑的容器带的是**旧路径**标签，
/// 按路径过滤会漏掉自己。项目名跨路径稳定。
pub fn compose_project_name(stack: &Stack, compose: &str, schema: &Schema) -> String {
    let fallback = stack
        .root
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_else(|| schema.project_fallback.as_deref().unwrap_or("stack"));
    project_name_from(compose, fallback)
}

/// 从栈根自己找 compose、自己算项目名（`stamp.*` 用）。
///
/// **不要按 `project.working_dir` 过滤容器**：栈目录搬过位置后，仍在跑的容器带的
/// 是**旧路径**标签，按路径过滤会“找不到容器”，于是一条本该报「配置变了没重启」
/// 的判据会静默变成绿色。项目名跨路径稳定。
pub fn stack_project_name(stack: &Stack) -> String {
    let compose = compose_file(stack)
        .and_then(|path| fs::read_to_string(path).ok())
        .unwrap_or_default();
    let fallback = stack
        .root
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("stack");
    project_name_from(&compose, fallback)
}

fn project_name_from(compose: &str, fallback: &str) -> String {
    if let Ok(value) = std::env::var("COMPOSE_PROJECT_NAME")
        && !value.trim().is_empty()
    {
        return value.trim().to_string();
    }
    for line in compose.lines() {
        // 只认**顶格**的 `name:`（项目名）。缩进的是 volumes/networks 里的名字。
        if line.starts_with(' ') || line.starts_with('\t') {
            continue;
        }
        let Some(value) = line.strip_prefix("name:") else {
            continue;
        };
        let value = value.trim().trim_matches('"').trim_matches('\'');
        if !value.is_empty() {
            return value.to_string();
        }
        break;
    }
    fallback.to_string()
}

pub fn our_published_ports(
    stack: &Stack,
    compose: &str,
    schema: &Schema,
) -> Option<std::collections::HashSet<u16>> {
    let filter = format!(
        "label=com.docker.compose.project={}",
        compose_project_name(stack, compose, schema)
    );
    let (ok, stdout, _) = run_with_timeout(
        "docker",
        &["ps", "--filter", &filter, "--format", "{{.Ports}}"],
        10,
    )?;
    ok.then(|| published_ports_from_ps(&stdout))
}

/// 发布到宿主的端口是否真的空着。
///
/// 必须排除**本栈自己**占着的端口：升级的 `localize` 阶段容器正在跑，
/// 不排除就会每次误报。
pub fn ports_available(stack: &Stack, vars: &Vars, schema: &Schema) -> Vec<Finding> {
    const CODE: &str = "port.available";
    if !vars.ok() {
        return Vec::new();
    }
    let Some(compose_path) = compose_file(stack) else {
        return Vec::new(); // 缺 compose 已由 layout.mounts 报
    };
    let Ok(compose) = fs::read_to_string(&compose_path) else {
        return vec![Finding::warn(CODE, "读不到 compose，跳过端口检查", "")];
    };
    let ours = our_published_ports(stack, &compose, schema);
    ports_available_with(stack, vars, schema, &compose, ours.as_ref())
}

/// 可注入「本栈已发布的端口」的版本：测试里不需要真的起 docker。
pub fn ports_available_with(
    stack: &Stack,
    vars: &Vars,
    schema: &Schema,
    compose: &str,
    ours: Option<&std::collections::HashSet<u16>>,
) -> Vec<Finding> {
    const CODE: &str = "port.available";
    let _ = (stack, schema);
    if !vars.ok() {
        return Vec::new();
    }
    let ports = compose_ports(compose, &vars.map);
    if ports.is_empty() {
        return vec![Finding::ok(CODE, "没有发布到宿主的端口", "")];
    }
    let Some(ours) = ours else {
        return vec![
            Finding::warn(
                CODE,
                "无法确认端口归属，跳过占用检查",
                "docker 不可用（没装或守护进程没起）",
            )
            .with_hint("栈跑着时端口本就被自己占着；手工确认用 `docker ps` / `lsof -i`"),
        ];
    };

    let mut conflicts = Vec::new();
    let mut unknown = Vec::new();
    let mut skipped = 0usize;
    for port in &ports {
        if port.protocol != "tcp" || ours.contains(&port.host_port) {
            skipped += 1;
            continue;
        }
        match port_state(port.bind_ip.as_deref(), port.host_port) {
            PortState::InUse => conflicts.push(port.host_port),
            PortState::Unknown => unknown.push(port.host_port),
            PortState::Free => {}
        }
    }
    conflicts.sort_unstable();
    conflicts.dedup();

    if !conflicts.is_empty() {
        return vec![
            Finding::fail(
                CODE,
                "宿主端口已被别的进程占用",
                format!(
                    "占用中：{}",
                    conflicts
                        .iter()
                        .map(u16::to_string)
                        .collect::<Vec<_>>()
                        .join("、")
                ),
            )
            .with_hint("`compose up` 会失败（port is already allocated）；腾端口或改 *_PORT"),
        ];
    }
    if !unknown.is_empty() {
        unknown.sort_unstable();
        unknown.dedup();
        return vec![
            Finding::warn(
                CODE,
                "部分端口无法判定（bind IP 不在本机或无权限）",
                format!(
                    "无法判定：{}",
                    unknown
                        .iter()
                        .map(u16::to_string)
                        .collect::<Vec<_>>()
                        .join("、")
                ),
            )
            .with_hint("确认 *_BIND_IP 是本机网卡地址；`compose up` 前用 `lsof -i` 核对"),
        ];
    }
    let checked = ports.len() - skipped;
    if checked == 0 {
        return vec![Finding::ok(
            CODE,
            "端口都由本栈自己占着，跳过占用检查",
            format!("{} 个发布端口（栈在运行）", ports.len()),
        )];
    }
    vec![Finding::ok(
        CODE,
        "宿主端口都空着",
        format!(
            "已检查 {checked}/{}（{} 个由本栈占着 / udp）",
            ports.len(),
            skipped
        ),
    )]
}

/// 跑外部命令，**超时就 kill**。返回 `(成功, stdout, stderr)`；起不来（没装）返回 `None`。
///
/// stdout/stderr 由**单独线程边跑边读**：输出超过管道缓冲区（~64KB）时，子进程会阻塞在
/// 写而不是退出 —— 那种情况下轮询一直看到「还没结束」，最后把自己的超时当成对方的超时，
/// 报出一条假的「超时」。
pub fn run_with_timeout(program: &str, args: &[&str], secs: u64) -> Option<(bool, String, String)> {
    use std::io::Read;
    use std::process::{Command, Stdio};

    let mut child = Command::new(program)
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .ok()?;

    let mut stdout = child.stdout.take()?;
    let mut stderr = child.stderr.take()?;
    let stdout_reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stdout.read_to_end(&mut buf);
        buf
    });
    let stderr_reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stderr.read_to_end(&mut buf);
        buf
    });

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(secs);
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let out = stdout_reader.join().unwrap_or_default();
                let err = stderr_reader.join().unwrap_or_default();
                return Some((
                    status.success(),
                    String::from_utf8_lossy(&out).to_string(),
                    String::from_utf8_lossy(&err).to_string(),
                ));
            }
            Ok(None) if std::time::Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                return Some((false, String::new(), format!("超时（{secs}s）")));
            }
            Ok(None) => std::thread::sleep(std::time::Duration::from_millis(50)),
            Err(err) => return Some((false, String::new(), err.to_string())),
        }
    }
}

// ── 11. 前置条件：localize 要用的命令 ──────────────────────────────────

/// 守护进程（launchd / systemd / gwlinkd 派生）能保证的最低 `PATH`。
pub const DAEMON_PATH: &str = "/usr/bin:/bin:/usr/sbin:/sbin";

/// `prereq.toolchain`：localize 要用的命令是否两套 `PATH` 都找得到。
///
/// 看两份 `PATH`（结论不同）：
/// 1. **当前进程的**（= 这次 flow 实际会用的）：缺了就**阻断**，后面必然失败；
/// 2. **守护进程的最低 `PATH`**：交互式能过、这里过不了 → WARN 不阻断，
///    因为「本机能跑、交给 gwlinkd 定时跑就炸」不该拦住开发机。
///
/// 加它的直接原因（2026-10-23 升级事故）：`init-gateway.sh` 在 `openssl x509 -ext` 上
/// 静默退 1 —— 交互式 shell 的 PATH 里有 Homebrew 的 OpenSSL（支持 `-ext`），
/// 而升级流程由 gwlinkd 派生，解析到的是 macOS 自带的 LibreSSL（**不支持**）。
pub fn prereq_toolchain(schema: &Schema) -> Vec<Finding> {
    const CODE: &str = "prereq.toolchain";
    if schema.prereq.commands.is_empty() && schema.prereq.any_of.is_empty() {
        return Vec::new(); // 契约没声明前置：不判（中心栈本机不跑这些脚本）
    }

    let inherited = std::env::var_os("PATH");
    let missing_current = missing_commands(schema, inherited.as_deref());
    let missing_daemon = missing_commands(schema, Some(std::ffi::OsStr::new(DAEMON_PATH)));
    vec![toolchain_finding(
        schema,
        CODE,
        &missing_current,
        &missing_daemon,
        inherited.is_some(),
    )]
}

/// 在给定 `PATH` 里找可执行文件（不 spawn 子进程，便于单测）。
pub fn which(command: &str, path: Option<&std::ffi::OsStr>) -> Option<PathBuf> {
    #[cfg(not(unix))]
    {
        let _ = (command, path);
        return None;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        let path = path?;
        for dir in std::env::split_paths(path) {
            if dir.as_os_str().is_empty() {
                continue;
            }
            let candidate = dir.join(command);
            let Ok(meta) = fs::metadata(&candidate) else {
                continue;
            };
            if meta.is_file() && meta.permissions().mode() & 0o111 != 0 {
                return Some(candidate);
            }
        }
        None
    }
}

/// 某份 `PATH` 下缺哪些必需命令（`any_of` 分组：每组至少有一样即可）。
fn missing_commands(schema: &Schema, path: Option<&std::ffi::OsStr>) -> Vec<String> {
    let mut missing: Vec<String> = schema
        .prereq
        .commands
        .iter()
        .filter(|command| which(command, path).is_none())
        .cloned()
        .collect();
    for group in &schema.prereq.any_of {
        if !group.is_empty() && group.iter().all(|name| which(name, path).is_none()) {
            missing.push(group.join("|"));
        }
    }
    missing
}

/// 把两组「缺什么」折成一条 `Finding`（纯函数，单测直接喂结果）。
fn toolchain_finding(
    schema: &Schema,
    code: &str,
    missing_current: &[String],
    missing_daemon: &[String],
    has_inherited_path: bool,
) -> Finding {
    let wanted = declared_commands(schema).join("、");

    // 当前 PATH 就缺 = 这次 flow 必然失败（不是「可能」）。
    if has_inherited_path && !missing_current.is_empty() {
        return Finding::fail(
            code,
            "localize 需要的命令在这台机器上不可用",
            format!("当前 PATH 缺：{}", missing_current.join("、")),
        )
        .with_hint("装好并放进 PATH；升级流程由守护进程派生，**不会**读你的交互式 shell 配置");
    }
    // 交互式能过、守护进程的 PATH 过不了 = 现在能跑，哪天交给守护进程就炸。
    if !missing_daemon.is_empty() {
        return Finding::warn(
            code,
            "交互式能跑，但守护进程的 PATH 下缺命令",
            format!(
                "当前 PATH 齐全；缺的是守护进程的 PATH（{DAEMON_PATH}）：{}",
                missing_daemon.join("、")
            ),
        )
        .with_hint("把这些命令放到 /usr/bin，或固定进守护进程的 PATH");
    }
    Finding::ok(
        code,
        "localize 需要的命令齐备",
        format!("{wanted}（当前 PATH 与守护进程的 PATH 都验过）"),
    )
}

fn declared_commands(schema: &Schema) -> Vec<String> {
    let mut out = schema.prereq.commands.clone();
    for group in &schema.prereq.any_of {
        out.push(group.join("|"));
    }
    out
}

/// 网络类错误（整个站点离线时会全部命中）—— 收敛成一条提示，不按镜像刷屏。
pub fn looks_like_network_error(message: &str) -> bool {
    let lowered = message.to_ascii_lowercase();
    [
        "no such host",
        "timeout",
        "超时",
        "connection refused",
        "temporary failure in name resolution",
        "network is unreachable",
        "i/o timeout",
        "tls handshake timeout",
        "context deadline exceeded",
    ]
    .iter()
    .any(|needle| lowered.contains(needle))
}
// ── 12. 镜像可达 ──────────────────────────────────────────────────────────

pub fn image_reachable(stack: &Stack, vars: &Vars, schema: &Schema, offline: bool) -> Vec<Finding> {
    const CODE: &str = "image.reachable";
    let _ = schema;
    if offline {
        return vec![Finding::ok(CODE, "跳过镜像可达检查（--offline）", "")];
    }
    if !vars.ok() {
        return Vec::new();
    }
    let Some(compose_path) = compose_file(stack) else {
        return Vec::new();
    };
    let Ok(compose) = fs::read_to_string(&compose_path) else {
        return Vec::new();
    };
    let images = compose_images(&compose, &vars.map);
    if images.is_empty() {
        return vec![Finding::ok(CODE, "compose 里没有镜像", "")];
    }

    image_reachable_with(&images, &|image| {
        // 本地已有 → 不需要网络（`pull` 也会直接跳过）；这一步 55ms，远端 manifest 可能 34s。
        if let Some((true, _, _)) = run_with_timeout("docker", &["image", "inspect", image], 5) {
            return Ok(());
        }
        let Some((ok, _, stderr)) = run_with_timeout("docker", &["manifest", "inspect", image], 6)
        else {
            return Err("docker 不可用".to_string());
        };
        if ok {
            Ok(())
        } else {
            Err(stderr
                .trim()
                .lines()
                .next()
                .unwrap_or("未知错误")
                .to_string())
        }
    })
}

pub fn image_reachable_with(
    images: &[String],
    probe: &(dyn Fn(&str) -> Result<(), String> + Sync),
) -> Vec<Finding> {
    const CODE: &str = "image.reachable";
    let mut broken = Vec::new();
    let mut offline = 0usize;
    // 并行探测：串行时一个慢 registry 会把体检拖成几十秒（实测单个 34s）。
    let results: Vec<Result<(), String>> = std::thread::scope(|scope| {
        let handles: Vec<_> = images
            .iter()
            .map(|image| scope.spawn(move || probe(image)))
            .collect();
        handles
            .into_iter()
            .map(|handle| {
                handle
                    .join()
                    .unwrap_or_else(|_| Err("探测线程崩溃".to_string()))
            })
            .collect()
    });
    for (image, result) in images.iter().zip(results) {
        match result {
            Ok(()) => {}
            Err(err) if looks_like_network_error(&err) => offline += 1,
            Err(err) => broken.push(format!("{image}（{err}）")),
        }
    }

    if !broken.is_empty() {
        let shown = broken
            .iter()
            .take(5)
            .cloned()
            .collect::<Vec<_>>()
            .join("；");
        return vec![
            Finding::warn(
                CODE,
                "镜像在源上取不到",
                format!("{} 个：{shown}", broken.len()),
            )
            .non_blocking()
            .with_hint(
                "确认 tag 与镜像源前缀（*_REGISTRY / *_IMAGE_TAG）；`compose pull` 会失败在这里",
            ),
        ];
    }
    if offline == images.len() {
        return vec![
            Finding::warn(
                CODE,
                "镜像源不可达（离线？）",
                format!("{offline} 个镜像全部拿不到 manifest"),
            )
            .with_hint("离线站点用 `--offline` 跳过本项，免得每次体检都报"),
        ];
    }
    vec![Finding::ok(
        CODE,
        "镜像在源上都能取到",
        format!("{} 个", images.len()),
    )]
}

// ── 13. 容器 gid（`gops sys perms` 的现场前提） ──────────────────────────

/// 挂载源路径的宿主落点（**不做词法归一** —— 这里要的是「配置里写的那个路径现在的形态」）。
fn resolve(stack: &Stack, raw: &str) -> PathBuf {
    let path = Path::new(raw);
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        stack.at(raw)
    }
}

/// `prereq.container_gid`：部署账号是否已在 compose 里**有 bind 挂载的非 root 服务**的 gid 组里。
///
/// 为什么算前置：`gops sys perms --apply` 以部署账号身份只做 `chmod`/`chgrp`，而内核判定
/// `chgrp` 用的是「进程凭据里有没有这个 gid」（按**数字**比对，与 `/etc/group` 里有没有名字无关）。
/// 缺这一步时 localize 最后一步会整片 `Operation not permitted`（`0 项待修 / N 项失败`），
/// 而修复要 root（`usermod -aG`）、gops 明确不提权 —— 所以只能在这里一次性拦下。
///
/// 判据只看**有 bind 挂载**的服务：只用 named volume 的服务不需要宿主属组对齐。
pub fn prereq_container_gid(stack: &Stack) -> Vec<Finding> {
    const CODE: &str = "prereq.container_gid";

    if !cfg!(target_os = "linux") {
        return vec![Finding::ok(
            CODE,
            "非 Linux，跳过容器组检查",
            "`gops sys perms` 只在 Linux 生效（macOS 上 bind 挂载不参与对齐）",
        )];
    }
    let Some(compose_path) = compose_file(stack) else {
        return Vec::new(); // 缺 compose 已由 layout.mounts 判
    };
    let Ok(compose) = fs::read_to_string(&compose_path) else {
        return vec![Finding::warn(
            CODE,
            "读不到 compose，跳过容器组检查",
            compose_path.display().to_string(),
        )];
    };
    let (required, unnamed) = compose_container_gids(&compose);
    if required.is_empty() && unnamed.is_empty() {
        return vec![Finding::ok(CODE, "没有需要宿主属组对齐的非 root 服务", "")];
    }
    let Some(identity) = process_identity() else {
        return vec![
            Finding::warn(
                CODE,
                "读不到进程身份，跳过容器组检查",
                "/proc/self/status 不可读",
            )
            .with_hint("手工确认：`id -G` 输出里应包含 compose 里服务 `user:` 的 gid"),
        ];
    };
    container_gid_findings(CODE, &required, &unnamed, &identity)
}

/// 纯函数：给定「需要哪些 gid」与「当前进程的组」，产出判据（单测直接喂结果）。
pub fn container_gid_findings(
    code: &str,
    required: &BTreeMap<u32, Vec<String>>,
    unnamed: &[String],
    identity: &ProcessIdentity,
) -> Vec<Finding> {
    let mut out = Vec::new();

    // root 能 chgrp 到任意 gid，不存在「成员缺失」。
    if identity.uid == 0 {
        out.push(Finding::ok(
            code,
            "以 root 运行，跳过容器组检查",
            "root 可 chgrp 到任意 gid（但 gops 的常规姿态是部署账号零 sudo）",
        ));
    } else {
        let missing: Vec<(u32, &Vec<String>)> = required
            .iter()
            .filter(|(gid, _)| !identity.groups.contains(gid))
            .map(|(gid, services)| (*gid, services))
            .collect();
        let groups = identity
            .groups
            .iter()
            .map(u32::to_string)
            .collect::<Vec<_>>()
            .join("、");
        if missing.is_empty() {
            let have = required
                .iter()
                .map(|(gid, services)| format!("{gid}（{}）", services.join("、")))
                .collect::<Vec<_>>()
                .join("；");
            out.push(Finding::ok(
                code,
                "部署账号已在容器 gid 组里",
                format!("{have}；当前进程的组：{groups}"),
            ));
        } else {
            let detail = missing
                .iter()
                .map(|(gid, services)| format!("{gid}（{}）", services.join("、")))
                .collect::<Vec<_>>()
                .join("；");
            let gids = missing
                .iter()
                .map(|(gid, _)| gid.to_string())
                .collect::<Vec<_>>()
                .join(",");
            out.push(
                Finding::fail(
                    code,
                    "部署账号不在容器 gid 组里，`gops sys perms --apply` 会整片失败",
                    format!("缺：{detail}；当前进程的组：{groups}"),
                )
                .with_hint(format!(
                    "管理员执行 `sudo groupadd -g <gid> <组名>`（该 gid 尚无组时）与 \
                     `sudo usermod -aG {gids} <部署账号>`；**重新登录**（systemd 服务需重启单元）\
                     后才生效，然后再跑 `gops sys localize`"
                )),
            );
        }
    }

    // `user:` 是用户名时无法推导 gid：不阻断，但要说清楚为什么没法判。
    if !unnamed.is_empty() {
        out.push(
            Finding::warn(code, "有服务的 `user:` 推不出 gid", unnamed.join("；")).with_hint(
                "写成 `user: \"<uid>:<gid>\"`，或在 `sys-prj.yml: perms.services.<name>` \
                 声明 uid/gid（gops 会按它对齐）",
            ),
        );
    }
    out
}

/// 当前进程的身份（euid + 全部组）。直接读 `/proc/self/status`：
/// 不 spawn 子进程、也不受 `id` 的参数语义影响。
#[derive(Debug)]
pub struct ProcessIdentity {
    pub uid: u32,
    pub groups: Vec<u32>,
}

pub fn process_identity() -> Option<ProcessIdentity> {
    parse_process_identity(&fs::read_to_string("/proc/self/status").ok()?)
}

pub fn parse_process_identity(status: &str) -> Option<ProcessIdentity> {
    let mut uid = None;
    let mut egid = None;
    let mut groups = Vec::new();
    for line in status.lines() {
        if let Some(rest) = line.strip_prefix("Uid:") {
            uid = rest.split_whitespace().nth(1)?.parse().ok();
        } else if let Some(rest) = line.strip_prefix("Gid:") {
            egid = rest.split_whitespace().nth(1)?.parse().ok();
        } else if let Some(rest) = line.strip_prefix("Groups:") {
            groups = rest
                .split_whitespace()
                .filter_map(|g| g.parse().ok())
                .collect();
        }
    }
    let uid = uid?;
    // `Groups:` 只有补充组，主组要单独加（linux 的 getgroups 也不含 egid）。
    if let Some(gid) = egid {
        groups.push(gid);
    }
    groups.sort_unstable();
    groups.dedup();
    Some(ProcessIdentity { uid, groups })
}

/// 从 compose 文本里取「有 bind 挂载的非 root 服务」的 gid。
/// 返回（gid → 服务名，无法推导 gid 的服务描述）。
pub fn compose_container_gids(compose: &str) -> (BTreeMap<u32, Vec<String>>, Vec<String>) {
    let mut required: BTreeMap<u32, Vec<String>> = BTreeMap::new();
    let mut unnamed = Vec::new();

    for (service, body) in compose_services(compose) {
        if !body_has_bind(&body) {
            continue;
        }
        let Some(user) = body_user(&body) else {
            continue; // 没有 `user:` = root（Docker 语义），root 跳过
        };
        match parse_user_gid(&user) {
            Some(0) => {}
            Some(gid) => required.entry(gid).or_default().push(service),
            None => unnamed.push(format!("{service}（user: {user}）")),
        }
    }
    (required, unnamed)
}

/// 去掉行尾注释（`  # ...`）。compose 里给服务名 / `user:` 加注释很常见，
/// 不剥的话「服务名不以 `:` 结尾」会被当成不是服务 → 整块静默跳过。
pub fn strip_trailing_comment(line: &str) -> &str {
    match line.find(" #") {
        Some(index) => line[..index].trim_end(),
        None => line.trim_end(),
    }
}

/// 切出 `services:` 下每个服务名及其块内行。
pub fn compose_services<'a>(compose: &'a str) -> Vec<(String, Vec<&'a str>)> {
    let mut out: Vec<(String, Vec<&'a str>)> = Vec::new();
    let mut in_services = false;
    let mut services_indent = 0usize;
    let mut service_indent: Option<usize> = None;

    for line in compose.lines() {
        let trimmed = line.trim();
        let indent = line.len() - line.trim_start().len();
        if !in_services {
            if trimmed == "services:" {
                in_services = true;
                services_indent = indent;
            }
            continue;
        }
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if indent <= services_indent {
            break; // 离开 services 块
        }
        let named = strip_trailing_comment(trimmed);
        match service_indent {
            None => {
                if named.ends_with(':') {
                    service_indent = Some(indent);
                    out.push((
                        unquote_str(named.trim_end_matches(':')).to_string(),
                        Vec::new(),
                    ));
                }
            }
            Some(base) if indent == base => {
                if named.ends_with(':') {
                    out.push((
                        unquote_str(named.trim_end_matches(':')).to_string(),
                        Vec::new(),
                    ));
                }
            }
            Some(base) if indent > base => {
                if let Some(last) = out.last_mut() {
                    last.1.push(line);
                }
            }
            Some(_) => {}
        }
    }
    out
}

/// 服务块里的 `user:`（去引号；空值视为未声明）。
pub fn body_user(lines: &[&str]) -> Option<String> {
    lines.iter().find_map(|line| {
        let rest = line.trim().strip_prefix("user:")?;
        let value = strip_trailing_comment(rest)
            .trim()
            .trim_matches('"')
            .trim_matches('\'')
            .trim();
        (!value.is_empty()).then(|| value.to_string())
    })
}

/// `user: "<uid>:<gid>"` → `Some(gid)`；名字、只有 uid、值非法 → `None`。
pub fn parse_user_gid(user: &str) -> Option<u32> {
    let (uid, gid) = user.split_once(':')?;
    uid.trim().parse::<u32>().ok()?;
    gid.trim().parse::<u32>().ok()
}

/// 服务块里是否有 bind 挂载（命名卷不算：它不参与宿主属主对齐）。
pub fn body_has_bind(lines: &[&str]) -> bool {
    let mut in_volumes = false;
    let mut volumes_indent = 0usize;
    for line in lines {
        let trimmed = line.trim();
        let indent = line.len() - line.trim_start().len();
        if let Some(rest) = trimmed.strip_prefix("volumes:") {
            let rest = rest.trim();
            if rest.starts_with('[') {
                if inline_volumes_have_bind(rest) {
                    return true;
                }
                in_volumes = false;
            } else {
                in_volumes = true;
                volumes_indent = indent;
            }
            continue;
        }
        if !in_volumes {
            continue;
        }
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if indent <= volumes_indent {
            in_volumes = false;
            continue;
        }
        if volume_entry_is_bind(trimmed) {
            return true;
        }
    }
    false
}

pub fn inline_volumes_have_bind(rest: &str) -> bool {
    rest.trim_start_matches('[')
        .trim_end_matches(']')
        .split(',')
        .any(|entry| volume_entry_is_bind(entry.trim().trim_matches('"').trim_matches('\'')))
}

pub fn volume_entry_is_bind(entry: &str) -> bool {
    let entry = entry.trim().trim_start_matches('-').trim();
    // 长语法：`type: bind`
    if let Some(rest) = entry.strip_prefix("type:") {
        return unquote_str(rest) == "bind";
    }
    // 长语法的 `source:` 行（YAML 不要求字段顺序，`source` 可能排在 `type` 前）：
    // 看它**是不是个路径**就行 —— 命名卷是裸名字。
    if let Some(rest) = entry.strip_prefix("source:") {
        return path_like_source(unquote_str(rest));
    }
    let entry = unquote_str(entry);
    path_like_source(entry.split(':').next().unwrap_or_default())
}

/// bind 的 source 是路径（相对 / 绝对 / 家目录 / 以变量给出）；命名卷是裸名字。
fn path_like_source(source: &str) -> bool {
    let source = source.trim();
    source.starts_with('.')
        || source.starts_with('/')
        || source.starts_with('~')
        || source.contains('$')
}

// ── 7. compose 挂载源的类型 ────────────────────────────────

/// bind 给容器的**文件**（`*.pem` / `*.toml` / `*.conf`）在宿主上必须是文件。
///
/// docker 对**缺失**的 bind 源不报错：它建一个同名**目录**顶上。于是
/// `identity/gwlinkd/control-center.pem` 在容器里变成目录 —— 把它当 `SSL_CERT_FILE` 用的
/// wparse 建 HTTP 客户端直接失败，容器无限重启（详见 `identity.trust_anchor` 记的那次事故）。
///
/// 判据只取一种形状：**源存在、是目录，而容器目标的末段长得像文件名**。不猜方向，
/// 也不报「文件挂到目录目标」：那种错位在 docker 里直接报错，不会静默。
pub fn bind_source_type(stack: &Stack) -> Vec<Finding> {
    const CODE: &str = "layout.bind_source_type";

    let Some(compose_path) = compose_file(stack) else {
        return vec![
            Finding::fail(
                CODE,
                "找不到 compose 文件",
                "按 gops 的候选顺序都没找到，无法校对挂载源类型",
            )
            .with_hint("确认栈目录完整（`sys/docker-compose.yml` 随制品发布）"),
        ];
    };
    let Ok(compose) = fs::read_to_string(&compose_path) else {
        return vec![Finding::warn(
            CODE,
            "读不到 compose 文件，跳过挂载源类型检查",
            compose_path.display().to_string(),
        )];
    };

    let mut wrong = Vec::new();
    let mut checked = 0usize;
    for (service, source, target) in compose_bind_mounts(&compose) {
        if !target_looks_like_file(&target) {
            continue;
        }
        // 变量源（`${PACKAGE_DIR}`）与家目录源不在这里判：它们的落点由別处的派生值保证。
        if source.contains('$') || source.starts_with('~') {
            continue;
        }
        let source_path = resolve(stack, source.trim());
        // 源**不存在**不归本条（gops 的 mount 检查会报），这里只抓「存在但类型错」。
        if !source_path.exists() {
            continue;
        }
        checked += 1;
        if source_path.is_dir() {
            wrong.push(format!("{service}: {source} → {target}（源是目录）"));
        }
    }

    if wrong.is_empty() {
        vec![Finding::ok(
            CODE,
            "文件类挂载源都是文件",
            format!("检查 {checked} 项（变量源与缺失源不在此判）"),
        )]
    } else {
        vec![
            Finding::fail(CODE, "有文件类挂载源在宿主上是个目录", wrong.join("；")).with_hint(
                "这是「源文件缺失 + 曾经 `up` 过」留下的空目录（docker 自己建的）：\
                 删掉它（`rmdir <路径>`，空目录才能删），再把真正的文件补回去",
            ),
        ]
    }
}

/// 容器目标末段是否长得像文件（含 `.`，且不是 `..`/隐藏目录名）。
pub fn target_looks_like_file(target: &str) -> bool {
    let name = target
        .trim_end_matches('/')
        .rsplit('/')
        .next()
        .unwrap_or("");
    name.contains('.') && name != "." && name != ".."
}

/// 从 compose 文本里取所有 bind 挂载的（服务、源、容器路径）。
///
/// 只认三种写法：短语法 `./a:/b[:ro]`、长语法 `type: bind` + `source`/`target`、
/// 以及内联数组。命名卷（`metrics_data:/storage`）跳过 —— 它们的「源」不是宿主路径。
pub fn compose_bind_mounts(compose: &str) -> Vec<(String, String, String)> {
    /// 长语法正在收集的一条。
    #[derive(Default)]
    struct Entry {
        kind: Option<String>,
        source: Option<String>,
        target: Option<String>,
    }

    /// 把一条长语法条目定型；不是 bind 或字段不齐就丢掉。
    fn push_entry(out: &mut Vec<(String, String, String)>, service: &str, entry: Option<Entry>) {
        let Some(entry) = entry else { return };
        if entry.kind.as_deref().is_some_and(|kind| kind != "bind") {
            return;
        }
        if let (Some(source), Some(target)) = (entry.source, entry.target) {
            out.push((service.to_string(), source, target));
        }
    }

    /// 把 `key: value` 写进正在收集的长语法条目（不认识的键忽略）。
    fn set_long(entry: &mut Entry, key: &str, value: &str) {
        let value = unquote_str(value).to_string();
        match key {
            "type" => entry.kind = Some(value),
            "source" => entry.source = Some(value),
            "target" => entry.target = Some(value),
            _ => {}
        }
    }

    let mut out = Vec::new();

    for (service, body) in compose_services(compose) {
        let mut in_volumes = false;
        let mut volumes_indent = 0usize;
        let mut current: Option<Entry> = None;

        for line in &body {
            let trimmed = line.trim();
            let indent = line.len() - line.trim_start().len();

            if let Some(rest) = trimmed.strip_prefix("volumes:") {
                let rest = rest.trim();
                if rest.starts_with('[') {
                    for (source, target) in short_mounts(rest) {
                        out.push((service.clone(), source, target));
                    }
                    in_volumes = false;
                } else {
                    in_volumes = true;
                    volumes_indent = indent;
                }
                continue;
            }
            if !in_volumes {
                continue;
            }
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            if indent <= volumes_indent {
                in_volumes = false;
                continue;
            }

            if let Some(rest) = trimmed.strip_prefix('-') {
                push_entry(&mut out, &service, current.take());
                let rest = rest.trim();
                // 长语法的首行可能不是 `type:`（YAML 不要求字段顺序）：
                // `- source: ./x` / `- target: /y` 也要当成条目开头，
                // 否则整条挂载会被当成短语法而**静默丢掉**。
                let (key, value) = match rest.split_once(':') {
                    Some((key, value)) => (key.trim(), value),
                    None => ("", ""),
                };
                if matches!(key, "type" | "source" | "target") {
                    let mut entry = Entry::default();
                    set_long(&mut entry, key, value);
                    current = Some(entry);
                } else if let Some((source, target)) = short_mount(rest) {
                    out.push((service.clone(), source, target));
                }
                continue;
            }

            if let Some(entry) = current.as_mut()
                && let Some((key, value)) = trimmed.split_once(':')
            {
                set_long(entry, key.trim(), value);
            }
        }

        push_entry(&mut out, &service, current.take());
    }

    out
}

/// 内联数组 `[\"./a:/b\", \"./c:/d:ro\"]` → 短语法对。
pub fn short_mounts(rest: &str) -> Vec<(String, String)> {
    rest.trim_start_matches('[')
        .trim_end_matches(']')
        .split(',')
        .filter_map(|entry| short_mount(entry.trim()))
        .collect()
}

/// `./a:/b[:ro]` → `(./a, /b)`；命名卷 / 非法条目 → `None`。
pub fn short_mount(entry: &str) -> Option<(String, String)> {
    let entry = unquote_str(entry.trim());
    // 长语法字段行不是挂载条目。
    if entry.contains("type:") || entry.starts_with("source:") || entry.starts_with("target:") {
        return None;
    }
    let mut parts = entry.split(':');
    let source = parts.next()?.trim();
    let target = parts.next()?.trim();
    if !volume_entry_is_bind(entry) || source.is_empty() || target.is_empty() {
        return None;
    }
    Some((source.to_string(), target.to_string()))
}

pub fn unquote_str(value: &str) -> &str {
    value.trim_matches('"').trim_matches('\'').trim()
}

// ── 测试 ────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    // ── 容器 gid / compose 解析（从 gateway 上提，现在 core 负责） ──────

    #[test]
    fn quoted_service_names_are_reported_without_quotes() {
        let compose =
            "\nservices:\n  \"center\":\n    user: \"999:999\"\n    volumes:\n      - ./x:/y\n";
        let (required, _) = compose_container_gids(compose);
        assert_eq!(
            required.get(&999).map(Vec::as_slice),
            Some(&["center".to_string()][..]),
            "服务名不该带引号：{required:?}"
        );
    }

    #[test]
    fn services_block_stops_at_the_next_top_level_key() {
        // `services:` 之后的顶层 `volumes:`（命名卷声明）不能被当成服务。
        let compose = "\nservices:\n  a:\n    user: \"999:999\"\n    volumes:\n      - ./x:/y\n\nvolumes:\n  metrics_data:\n    driver: local\n";
        let services = compose_services(compose);
        assert_eq!(services.len(), 1, "{services:?}");
        assert_eq!(services[0].0, "a");
    }

    #[test]
    fn body_has_bind_agrees_with_compose_bind_mounts() {
        // 两个消费者（`prereq.container_gid` 用前者、`layout.bind_source_type` 用后者）
        // 对同一份 compose 必须给出同一个“有没有 bind 挂载”的结论。
        let cases = [
            ("short", "      - ./x:/y\n"),
            ("inline", "      - \"./x:/y\"\n"),
            (
                "long-type-first",
                "      - type: bind\n        source: ./x\n        target: /y\n",
            ),
            (
                "long-source-first",
                "      - source: ./x\n        target: /y\n        type: bind\n",
            ),
            ("named-volume-only", "      - data:/y\n"),
        ];
        for (name, volumes) in cases {
            let compose =
                format!("services:\n  a:\n    user: \"999:999\"\n    volumes:\n{volumes}");
            let services = compose_services(&compose);
            let body = &services[0].1;
            let by_body = body_has_bind(body);
            let by_mounts = !compose_bind_mounts(&compose).is_empty();
            assert_eq!(by_body, by_mounts, "{name}：两个消费者结论不一致");
            // 只有命名卷时两边都应为假。
            if name == "named-volume-only" {
                assert!(!by_body, "{name}");
            }
        }
    }

    #[test]
    fn uid_only_user_is_underivable_but_still_named_in_the_detail() {
        // `user: "1000"` 是数字，但推不出 gid（docker 的语义是“镜像里该用户的主组”）：
        // 不能报成“非数字”，要把实际值带进 detail 供人判断。
        let compose = "\nservices:\n  a:\n    user: \"1000\"\n    volumes:\n      - ./x:/y\n";
        let (required, unnamed) = compose_container_gids(compose);
        assert!(required.is_empty(), "{required:?}");
        assert_eq!(unnamed.len(), 1, "{unnamed:?}");
        assert!(unnamed[0].contains("1000"), "{unnamed:?}");

        let warn = container_gid_findings("c", &required, &unnamed, &ident(1000, &[1000]));
        let finding = warn
            .iter()
            .find(|f| f.status == crate::Status::Warn)
            .expect("应当有一条 WARN");
        assert!(finding.title.contains("推不出"), "{finding:#?}");
        assert!(!finding.title.contains("非数字"), "{finding:#?}");
    }

    #[test]
    fn compose_service_names_survive_a_trailing_comment() {
        // `  center:   # 主服务` 以前不算服务名 → 整块的 bind 挂载与 user 都被静默跳过。
        let compose = "\nservices:\n  center:   # 主服务\n    user: \"999:999\"   # 容器里跑 999\n    volumes:\n      - ./state:/state\n";
        let (required, unnamed) = compose_container_gids(compose);
        assert_eq!(
            required.get(&999).map(Vec::as_slice),
            Some(&["center".to_string()][..]),
            "{required:?}"
        );
        assert!(
            unnamed.is_empty(),
            "行尾注释不该让 user 变成“非数字”：{unnamed:?}"
        );
        assert_eq!(compose_bind_mounts(compose).len(), 1);
    }

    fn ident(uid: u32, groups: &[u32]) -> ProcessIdentity {
        ProcessIdentity {
            uid,
            groups: groups.to_vec(),
        }
    }

    #[test]
    fn parse_process_identity_merges_the_primary_group() {
        let status =
            "Name:\tbash\nUid:\t1000\t1000\t1000\t1000\nGid:\t27\t27\t27\t27\nGroups:\t999 1001\n";
        let identity = parse_process_identity(status).expect("应当解析出来");
        assert_eq!(identity.uid, 1000);
        // `Groups:` 只有补充组：主组（egid）要补上，且排序去重。
        assert_eq!(identity.groups, vec![27, 999, 1001]);
    }

    #[test]
    fn parse_process_identity_without_a_uid_line_is_none() {
        assert!(parse_process_identity("Name:\tbash\nGid:\t27\t27\t27\t27\n").is_none());
        // 有 Uid 但字段不够：也不能瞎猜。
        assert!(parse_process_identity("Uid:\t1000\n").is_none());
    }

    #[test]
    fn compose_container_gids_only_counts_bind_services_with_a_numeric_user() {
        let compose = "\nservices:\n  a:\n    user: \"999:999\"\n    volumes:\n      - ./x:/y\n  b:\n    user: \"999:999\"\n    volumes:\n      - data:/storage\n  c:\n    volumes:\n      - ./x:/y\n  d:\n    user: node\n    volumes:\n      - ./x:/y\n";
        let (required, unnamed) = compose_container_gids(compose);
        // b 只有命名卷（不参与宿主属组对齐）；c 无 `user:` = root；d 的名字推不出 gid。
        assert_eq!(
            required.get(&999).map(Vec::as_slice),
            Some(&["a".to_string()][..])
        );
        assert_eq!(required.len(), 1);
        assert_eq!(unnamed.len(), 1);
        assert!(unnamed[0].contains('d'), "{unnamed:?}");
        assert!(unnamed[0].contains("node"), "{unnamed:?}");
    }

    #[test]
    fn container_gid_findings_block_only_when_a_group_is_missing() {
        let mut required = BTreeMap::new();
        required.insert(999u32, vec!["a".to_string()]);

        let ok = container_gid_findings("c", &required, &[], &ident(1000, &[999]));
        assert_eq!(ok[0].status, crate::Status::Ok, "{ok:#?}");

        let bad = container_gid_findings("c", &required, &[], &ident(1000, &[27]));
        assert_eq!(bad[0].status, crate::Status::Fail, "{bad:#?}");
        assert!(bad[0].blocking);
        assert!(bad[0].detail.contains("999"), "{bad:#?}");
        assert!(bad[0].hint.contains("usermod"), "{bad:#?}");

        // root 能 chgrp 到任意 gid：不判成员关系。
        let root = container_gid_findings("c", &required, &[], &ident(0, &[]));
        assert_eq!(root[0].status, crate::Status::Ok, "{root:#?}");
        assert!(root[0].title.contains("root"), "{root:#?}");

        // 推不出 gid 的服务：WARN，不阻断。
        let warn = container_gid_findings(
            "c",
            &required,
            &["d（user: node）".to_string()],
            &ident(1000, &[999]),
        );
        assert!(
            warn.iter()
                .any(|f| f.status == crate::Status::Warn && !f.blocking),
            "{warn:#?}"
        );
    }

    #[test]
    fn volume_entry_is_bind_recognizes_the_two_source_shapes() {
        assert!(volume_entry_is_bind("- ./configs:/data"));
        assert!(volume_entry_is_bind("${PACKAGE_DIR}:/packages"));
        assert!(volume_entry_is_bind("~/backup:/backup"));
        assert!(volume_entry_is_bind("- type: bind"));
        // 长语法的 `source:` 行（字段顺序不固定时可能出现在首行）。
        assert!(volume_entry_is_bind("- source: ./configs"));
        assert!(!volume_entry_is_bind("source: metrics_data"));
        assert!(!volume_entry_is_bind("metrics_data:/storage"));
        assert!(!volume_entry_is_bind("type: volume"));
    }

    #[test]
    fn compose_bind_mounts_reads_long_syntax_with_source_first() {
        // YAML 不要求字段顺序：`source` 排在 `type` 前面的写法以前会被整条丢掉。
        let compose = "\nservices:\n  a:\n    volumes:\n      - source: ./a\n        target: /data/a\n        type: bind\n        read_only: true\n";
        let mounts = compose_bind_mounts(compose);
        assert_eq!(
            mounts,
            vec![("a".to_string(), "./a".to_string(), "/data/a".to_string())]
        );
    }

    #[test]
    fn compose_bind_mounts_handles_short_and_inline_forms_and_skips_named_volumes() {
        let compose = "\nservices:\n  a:\n    volumes:\n      - ./a:/data/a:ro\n      - data:/storage\n  b:\n    volumes: [\"./c:/data/c\", \"data2:/x\"]\n";
        let mounts = compose_bind_mounts(compose);
        assert_eq!(mounts.len(), 2, "{mounts:?}");
        assert!(
            mounts
                .iter()
                .any(|(s, src, dst)| s == "a" && src == "./a" && dst == "/data/a"),
            "{mounts:?}"
        );
        assert!(
            mounts
                .iter()
                .any(|(s, src, dst)| s == "b" && src == "./c" && dst == "/data/c"),
            "{mounts:?}"
        );
    }

    #[test]
    fn bind_source_type_ignores_variable_and_missing_sources() {
        let dir = std::env::temp_dir().join(format!("wist-core-bind-skip-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("sys")).expect("mkdir");
        std::fs::write(
            dir.join("sys/docker-compose.yml"),
            "services:\n  a:\n    volumes:\n      - ${PACKAGE_DIR}:/data/x.pem\n      - ./missing/x.pem:/data/y.pem\n",
        )
        .expect("write");
        let finding = bind_source_type(&Stack::new(&dir));
        assert_eq!(finding[0].status, crate::Status::Ok, "{finding:#?}");
        assert!(
            finding[0].detail.contains('0'),
            "变量源与缺失源都不该计入：{finding:#?}"
        );
    }

    // ── 容器 gid / 挂载源类型（从 gateway 上提） ──────────────────────

    #[test]
    fn compose_services_splits_blocks_and_ignores_indented_keys() {
        let compose = "\nservices:\n  gwlinkd:\n    image: x\n    user: \"999:999\"\n    volumes:\n      - ./a:/b\n  web:\n    image: y\n";
        let services = compose_services(compose);
        assert_eq!(services.len(), 2);
        assert_eq!(services[0].0, "gwlinkd");
        assert!(
            services[0].1.iter().any(|line| line.contains("user:")),
            "{:?}",
            services[0].1
        );
        assert!(
            !services[0]
                .1
                .iter()
                .any(|line| line.trim_start().starts_with("web:")),
            "{:?}",
            services[0].1
        );
    }

    #[test]
    fn target_that_looks_like_a_file_is_recognized() {
        assert!(target_looks_like_file("/data/control-center.pem"));
        assert!(target_looks_like_file("/etc/nginx/nginx.conf"));
        assert!(!target_looks_like_file("/data/packages"));
        assert!(!target_looks_like_file("/data/packages/"));
        assert!(!target_looks_like_file("/data/.."));
    }

    #[test]
    fn bind_source_type_flags_a_directory_where_a_file_is_expected() {
        let dir = std::env::temp_dir().join(format!("wist-core-bind-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("sys")).expect("mkdir");
        std::fs::create_dir_all(dir.join("identity/gwlinkd/control-center.pem")).expect("mkdir");
        std::fs::write(
            dir.join("sys/docker-compose.yml"),
            "services:\n  gwlinkd:\n    volumes:\n      - ./identity/gwlinkd/control-center.pem:/data/control-center.pem\n",
        )
        .expect("write");
        let finding = bind_source_type(&Stack::new(&dir));
        assert_eq!(finding[0].status, crate::Status::Fail, "{finding:#?}");
        assert!(
            finding[0].detail.contains("control-center.pem"),
            "{finding:#?}"
        );
    }

    use super::*;

    /// 现场原样：docker 把 3102 / 3103 折叠成区间。
    #[test]
    fn published_ports_expand_collapsed_ranges() {
        let output = "127.0.0.1:3102-3103->3102-3103/tcp, 10.168.0.149:443->3100/tcp, \
                      127.0.0.1:18083->3101/tcp";
        let ours = published_ports_from_ps(output);

        assert!(ours.contains(&3102), "区间起点漏了：{ours:?}");
        assert!(ours.contains(&3103), "区间终点漏了：{ours:?}");
        assert!(ours.contains(&443) && ours.contains(&18083));
        assert_eq!(ours.len(), 4);
    }

    /// 多容器（多行）+ IPv6 + 未发布的 `80/tcp`。
    #[test]
    fn published_ports_handle_multiline_and_ipv6() {
        let output = "80/tcp, 0.0.0.0:8443->443/tcp\n\
                      127.0.0.1:55432->5432/tcp, [::1]:9000-9001->9000-9001/tcp";
        let ours = published_ports_from_ps(output);

        assert!(ours.contains(&8443), "宿主侧是 8443（容器内 443）");
        assert!(ours.contains(&55432));
        assert!(ours.contains(&9000) && ours.contains(&9001));
        assert!(!ours.contains(&80), "未发布到宿主的端口不算");
    }

    /// 非法 / 离谱区间不能把集合撑爆，也不能误当成自己的端口。
    #[test]
    fn published_ports_ignore_unparsable_and_oversized_ranges() {
        let output = "127.0.0.1:1-65535->1-65535/tcp, 127.0.0.1:x->y/tcp, 3100->1/tcp";
        assert!(published_ports_from_ps(output).is_empty());
    }

    #[test]
    fn run_with_timeout_kills_a_hanging_command() {
        // `stamp.*` 的 docker 调用靠它 —— 卡住的进程必须被收掉，不能把 diagnose 拖死。
        let Some((ok, _, stderr)) = run_with_timeout("sh", &["-c", "sleep 5"], 1) else {
            return; // 没有 sh（非 unix）就跳过
        };
        assert!(!ok);
        assert!(stderr.contains("超时"), "{stderr}");
    }

    #[test]
    fn run_with_timeout_handles_more_output_than_the_pipe_buffer() {
        // 管道缓冲区约 64KB：不边跑边读的话，子进程会阻塞在写而不是退出，
        // 轮询一直看到「没结束」→ 最后报一条**假超时**。
        let Some((ok, stdout, _)) = run_with_timeout("sh", &["-c", "yes x | head -c 200000"], 5)
        else {
            return; // 没有 sh（非 unix）就跳过
        };
        assert!(ok, "大输出不该被判成超时");
        assert_eq!(stdout.len(), 200_000);
    }

    // ── TLS 叶证书（共享实现） ────────────────────────────────────────

    const TEST_CERT: &str = include_str!("../tests/fixtures/test-server-cert.pem");

    fn tls_stack(name: &str, schema_yaml: &str) -> Stack {
        let dir = std::env::temp_dir().join(format!("wist-core-tls-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("sys/setting")).expect("mkdir");
        std::fs::write(
            dir.join(crate::schema::SCHEMA),
            format!("version: 1\n{schema_yaml}\n"),
        )
        .expect("write schema");
        Stack::new(&dir)
    }

    fn tls_schema(stack: &Stack) -> Schema {
        crate::schema::load(stack).expect("schema")
    }

    #[test]
    fn tls_without_cert_or_cert_from_is_a_contract_warning() {
        // 契约自相矛盾：不能报成「叶证书不存在」（那是把作者的错误指向现场）。
        let stack = tls_stack("no-source", "tls: { cert: null, cert_from: null }");
        let finding = tls_certificate(&stack, &vars_of(&[]), &tls_schema(&stack));
        assert_eq!(finding[0].status, crate::Status::Warn, "{finding:#?}");
        assert!(
            finding[0].title.contains("cert_from"),
            "{}",
            finding[0].title
        );
    }

    #[test]
    fn tls_cert_from_a_missing_config_key_is_a_warning() {
        let stack = tls_stack(
            "no-key",
            "tls: { cert_from: { file: configs/x.toml, section: server, key: tls_cert_file } }",
        );
        std::fs::create_dir_all(stack.at("configs")).expect("mkdir");
        std::fs::write(stack.at("configs/x.toml"), "[server]\nother = 1\n").expect("write");
        let finding = tls_certificate(&stack, &vars_of(&[]), &tls_schema(&stack));
        assert_eq!(finding[0].status, crate::Status::Warn, "{finding:#?}");
        assert!(
            finding[0].title.contains("读不到证书路径配置"),
            "{}",
            finding[0].title
        );
        assert!(finding[0].detail.contains("tls_cert_file"), "{finding:#?}");
    }

    #[test]
    fn tls_fixed_cert_reports_the_missing_path() {
        let stack = tls_stack("missing-cert", "tls: { cert: identity/center/server.crt }");
        let finding = tls_certificate(&stack, &vars_of(&[]), &tls_schema(&stack));
        assert_eq!(finding[0].status, crate::Status::Fail, "{finding:#?}");
        assert!(finding[0].blocking, "证书没了必须拦住部署");
        assert!(
            finding[0].detail.contains("identity/center/server.crt"),
            "{}",
            finding[0].detail
        );
    }

    #[test]
    fn tls_search_templates_map_config_paths_back_to_the_host() {
        // 容器内 `/config/identity/x` ↔ 宿主 `identity/<栈>/x`：靠 `{rest}` 模板。
        let stack = tls_stack(
            "config-path",
            "tls: { cert_from: { file: configs/x.toml, section: server, key: tls_cert_file }, search: ['{}', 'configs/gateway/{}', 'identity/gateway/{rest}'] }\ndomains: [WEB_DOMAIN]",
        );
        std::fs::create_dir_all(stack.at("configs")).expect("mkdir");
        std::fs::write(
            stack.at("configs/x.toml"),
            "[server]\ntls_cert_file = \"/config/identity/public/admin-tls.crt.pem\"\n",
        )
        .expect("write");
        std::fs::create_dir_all(stack.at("identity/gateway/public")).expect("mkdir");
        std::fs::write(
            stack.at("identity/gateway/public/admin-tls.crt.pem"),
            TEST_CERT,
        )
        .expect("write cert");

        let finding = tls_certificate(
            &stack,
            &vars_of(&[("WEB_DOMAIN", "center.test")]),
            &tls_schema(&stack),
        );
        assert_eq!(finding[0].status, crate::Status::Ok, "{finding:#?}");
    }

    #[test]
    fn tls_san_check_covers_every_san_domain_and_skips_the_rest() {
        let stack = tls_stack(
            "san",
            "tls: { cert: identity/server.crt }\ndomains:\n  - { label: Web, var: WEB_DOMAIN }\n  - { label: 开放面, var: OPEN_DOMAIN, san: false }\n  - { label: 网关面, var: API_DOMAIN, derive: { from: WEB_DOMAIN, pattern: 'api.{}' } }",
        );
        std::fs::create_dir_all(stack.at("identity")).expect("mkdir");
        std::fs::write(stack.at("identity/server.crt"), TEST_CERT).expect("write cert");
        let schema = tls_schema(&stack);

        // `api.center.test` 不在 SAN 里（证书只有 center.test / api.test / *.wild.test）。
        let fail = tls_certificate(
            &stack,
            &vars_of(&[
                ("WEB_DOMAIN", "center.test"),
                ("API_DOMAIN", "api.center.test"),
            ]),
            &schema,
        );
        assert_eq!(fail[0].status, crate::Status::Fail, "{fail:#?}");
        assert!(
            fail[0].detail.contains("网关面=api.center.test"),
            "{fail:#?}"
        );

        // 开放面标了 `san: false`：不在 SAN 里也不该报。
        let ok = tls_certificate(
            &stack,
            &vars_of(&[
                ("WEB_DOMAIN", "center.test"),
                ("API_DOMAIN", "api.test"),
                ("OPEN_DOMAIN", "nat.example.net"),
            ]),
            &schema,
        );
        assert_eq!(ok[0].status, crate::Status::Ok, "{ok:#?}");
    }

    #[test]
    fn expected_public_url_needs_a_port_instead_of_guessing_443() {
        let domains = [DomainEntry::Var("WEB_DOMAIN".into())];
        let mut spec = public_url_spec();
        spec.port_var = "NO_SUCH_PORT_VAR".into();
        spec.default_port = None;
        // 端口未知 → 不算（否则会拿一个缺端口的 URL 去和现场态比，变成假告警）。
        assert_eq!(
            expected_public_url(&vars_of(&[("WEB_DOMAIN", "web.test")]), &domains, &spec),
            None
        );
    }

    // ── 前置条件（toolchain） ──────────────────────────────────────────

    fn schema_with_prereq(yaml: &str) -> Schema {
        serde_yaml::from_str(&format!("version: 1\nprereq: {yaml}\n")).expect("prereq 解析")
    }

    #[test]
    fn toolchain_is_skipped_when_the_contract_declares_nothing() {
        // 中心栈本机不跑这些脚本，不声明前置 —— 不能凭空报一条「命令齐备」。
        assert!(prereq_toolchain(&Schema::default()).is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn toolchain_passes_for_commands_that_exist_and_fails_for_one_that_does_not() {
        let ok = prereq_toolchain(&schema_with_prereq("{ commands: [sh] }"));
        assert_eq!(ok[0].status, crate::Status::Ok, "{ok:#?}");

        let bad = prereq_toolchain(&schema_with_prereq(
            "{ commands: [wist-stackcheck-no-such-command] }",
        ));
        assert_eq!(bad[0].status, crate::Status::Fail, "{bad:#?}");
        assert!(bad[0].blocking);
        assert!(
            bad[0].detail.contains("no-such-command"),
            "{}",
            bad[0].detail
        );
    }

    #[cfg(unix)]
    #[test]
    fn any_of_group_only_needs_one_of_its_commands() {
        let finding = prereq_toolchain(&schema_with_prereq(
            "{ any_of: [[wist-stackcheck-nope, sh]] }",
        ));
        assert_eq!(finding[0].status, crate::Status::Ok, "{finding:#?}");
        assert!(finding[0].detail.contains("wist-stackcheck-nope|sh"));
    }

    #[cfg(unix)]
    #[test]
    fn missing_commands_reports_a_whole_any_of_group_as_one_item() {
        let dir = std::env::temp_dir().join(format!("wist-core-prereq-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("mkdir");
        let path = Some(dir.as_os_str());
        let schema = schema_with_prereq("{ commands: [openssl], any_of: [[sha256sum, shasum]] }");

        let missing = missing_commands(&schema, path);
        assert!(missing.contains(&"openssl".to_string()), "{missing:?}");
        assert!(
            missing.contains(&"sha256sum|shasum".to_string()),
            "{missing:?}"
        );

        // 有一条 sha256 工具就不再报那个合成项。
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let shasum = dir.join("shasum");
            std::fs::write(&shasum, "").expect("write");
            std::fs::set_permissions(&shasum, std::fs::Permissions::from_mode(0o755))
                .expect("chmod");
        }
        let missing = missing_commands(&schema, path);
        assert!(
            !missing.contains(&"sha256sum|shasum".to_string()),
            "{missing:?}"
        );
    }

    #[test]
    fn toolchain_blocks_on_the_current_path_but_only_warns_on_the_daemon_path() {
        let schema = schema_with_prereq("{ commands: [openssl] }");
        let missing = vec!["openssl".to_string()];

        // 当前 PATH 就缺 → 阻断（后面必然失败）。
        let blocked = toolchain_finding(&schema, "prereq.toolchain", &missing, &missing, true);
        assert_eq!(blocked.status, crate::Status::Fail);
        assert!(blocked.blocking);
        assert!(blocked.detail.contains("openssl"), "{}", blocked.detail);

        // 只在守护进程的 PATH 下缺 → 只 WARN（开发机不该被拦住）。
        let warned = toolchain_finding(&schema, "prereq.toolchain", &[], &missing, true);
        assert_eq!(warned.status, crate::Status::Warn);
        assert!(!warned.blocking);
        assert!(warned.detail.contains(DAEMON_PATH), "{}", warned.detail);

        // 两套 PATH 都齐全 → OK。
        let fine = toolchain_finding(&schema, "prereq.toolchain", &[], &[], true);
        assert_eq!(fine.status, crate::Status::Ok);
    }

    // ── compose 端口解析 ────────────────────────────────────────────────

    #[test]
    fn short_syntax_expands_a_port_range() {
        // 区间以前会解析失败然后**静默丢弃** —— `port.available` 永远看不到它们。
        let ports = parse_short_ports("127.0.0.1:8000-8002:8000-8002");
        let hosts: Vec<u16> = ports.iter().map(|port| port.host_port).collect();
        assert_eq!(hosts, [8000, 8001, 8002]);
        assert!(
            ports
                .iter()
                .all(|port| port.bind_ip.as_deref() == Some("127.0.0.1"))
        );
        assert!(ports.iter().all(|port| port.protocol == "tcp"));
    }

    #[test]
    fn short_syntax_range_keeps_the_protocol() {
        let ports = parse_short_ports("1514-1515:1514-1515/udp");
        assert_eq!(ports.len(), 2);
        assert!(ports.iter().all(|port| port.protocol == "udp"));
        assert!(ports.iter().all(|port| port.bind_ip.is_none()));
    }

    #[test]
    fn absurd_ranges_degrade_to_the_first_port() {
        // 不展开 65535 个端口（判据不该把内存撑爆），也不能丢掉整个映射。
        let ports = parse_short_ports("8000-65535:8000-65535");
        assert_eq!(ports.len(), 1);
        assert_eq!(ports[0].host_port, 8000);

        // 倒序 / 上界不是数字：至少报出起点。
        assert_eq!(
            parse_short_port("9000-8000:1").map(|p| p.host_port),
            Some(9000)
        );
        assert_eq!(
            parse_short_port("9000-x:1").map(|p| p.host_port),
            Some(9000)
        );
    }

    #[test]
    fn short_syntax_still_ignores_container_only_mappings() {
        // `"3100"` / `"[::1]:abc:1"` 这类不该被当成「发布到宿主」。
        assert!(parse_short_ports("3100").is_empty());
        assert!(parse_short_ports("127.0.0.1::3100").is_empty());
        assert!(parse_short_ports("[::1]3100:3100").is_empty());
    }

    #[test]
    fn compose_ports_expands_ranges_in_both_syntaxes() {
        let compose = "\
services:
  a:
    ports:
      - \"8000-8001:8000-8001\"
  b:
    ports:
      - target: 9000
        published: \"9100-9101\"
";
        let mut ports: Vec<u16> = compose_ports(compose, &BTreeMap::new())
            .iter()
            .map(|port| port.host_port)
            .collect();
        ports.sort_unstable();
        assert_eq!(ports, [8000, 8001, 9100, 9101]);
    }

    // ── compose 项目名（`stamp.*` 靠它找容器） ────────────────────────

    fn project_dir(name: &str) -> std::path::PathBuf {
        // 父目录唯一（并发隔离），**末段就是项目名**（compose 拿目录名当项目名）。
        let parent =
            std::env::temp_dir().join(format!("wist-core-project-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&parent);
        let dir = parent.join(name);
        std::fs::create_dir_all(dir.join("sys")).expect("mkdir");
        dir
    }

    #[test]
    fn project_name_prefers_the_compose_top_level_name() {
        if std::env::var("COMPOSE_PROJECT_NAME").is_ok() {
            return; // 调用方覆盖优先，那种情况不在本用例范围
        }
        let dir = project_dir("named");
        std::fs::write(
            dir.join("sys/docker-compose.yml"),
            "name: demo-stack\nservices:\n  a:\n    volumes:\n      - name: not-the-project\n",
        )
        .expect("write");
        assert_eq!(stack_project_name(&Stack::new(&dir)), "demo-stack");
    }

    #[test]
    fn project_name_falls_back_to_the_directory_name() {
        if std::env::var("COMPOSE_PROJECT_NAME").is_ok() {
            return;
        }
        let dir = project_dir("fallback-stack");
        std::fs::write(dir.join("sys/docker-compose.yml"), "services: {}\n").expect("write");
        // compose 自己也会拿目录名当项目名。
        assert_eq!(stack_project_name(&Stack::new(&dir)), "fallback-stack");
    }

    #[test]
    fn expand_supports_both_default_syntaxes() {
        let mut vars = BTreeMap::new();
        vars.insert("SET_VAR".to_string(), "value".to_string());

        // `${VAR:-d}` 与 `${VAR-d}` 都是 compose 的写法。
        assert_eq!(expand("${SET_VAR:-fallback}", &vars), "value");
        assert_eq!(expand("${SET_VAR-fallback}", &vars), "value");
        assert_eq!(expand("${MISSING_VAR:-fallback}", &vars), "fallback");
        assert_eq!(expand("${MISSING_VAR-fallback}", &vars), "fallback");
        assert_eq!(expand("${MISSING_VAR}", &vars), "");
        // 未闭合的 `${` 原样保留，不能把后面的内容吃掉。
        assert_eq!(expand("a${BROKEN", &vars), "a${BROKEN");
    }

    // ── 域名层（数据在 `sys/setting/schema.yml`，不在 Profile） ──────────────

    use crate::schema::PublicUrlSpec;
    use crate::schema::{Derive, Domain, DomainEntry};
    use std::collections::BTreeMap;

    fn vars_of(pairs: &[(&str, &str)]) -> Vars {
        let map = pairs
            .iter()
            .map(|(key, value)| ((*key).to_string(), (*value).to_string()))
            .collect::<BTreeMap<String, String>>();
        Vars {
            map,
            source: "test",
            error: None,
        }
    }

    fn derived_api() -> DomainEntry {
        DomainEntry::Spec(Domain {
            var: "API_DOMAIN".into(),
            label: Some("网关面".into()),
            derive: Some(Derive {
                from: "WEB_DOMAIN".into(),
                pattern: "api.{}".into(),
            }),
            san: true,
        })
    }

    #[test]
    fn domain_value_prefers_the_variable_over_the_derive() {
        let vars = vars_of(&[("API_DOMAIN", "api.explicit"), ("WEB_DOMAIN", "web.test")]);
        assert_eq!(
            domain_value(&vars, &derived_api()).as_deref(),
            Some("api.explicit")
        );
    }

    #[test]
    fn domain_value_derives_only_when_the_variable_is_empty() {
        // 空字符串 = 没填（`Vars::get` 会滤掉），此时才用派生。
        let vars = vars_of(&[("API_DOMAIN", ""), ("WEB_DOMAIN", "web.test")]);
        assert_eq!(
            domain_value(&vars, &derived_api()).as_deref(),
            Some("api.web.test")
        );

        // 派生源也空 → 真的没有值，不能凭空造一个 `api.`。
        let vars = vars_of(&[("API_DOMAIN", ""), ("WEB_DOMAIN", "")]);
        assert_eq!(domain_value(&vars, &derived_api()), None);
    }

    #[test]
    fn domain_configured_skips_empty_and_flags_placeholders_only() {
        let domains = [
            DomainEntry::Var("WEB_DOMAIN".into()),
            DomainEntry::Var("OPEN_DOMAIN".into()),
        ];

        // 空值不管（那是 `values.site_required` / `relations` 的职责）。
        let finding = domain_configured(&vars_of(&[("WEB_DOMAIN", "web.test")]), &domains);
        assert_eq!(finding[0].status, crate::Status::Ok, "{finding:#?}");

        // 占位值算错。
        let finding = domain_configured(&vars_of(&[("WEB_DOMAIN", "web.example.com")]), &domains);
        assert_eq!(finding[0].status, crate::Status::Fail, "{finding:#?}");
        assert!(
            finding[0].detail.contains("web.example.com"),
            "{finding:#?}"
        );
    }

    #[test]
    fn domain_configured_is_silent_without_domains() {
        assert!(domain_configured(&vars_of(&[("WEB_DOMAIN", "web.test")]), &[]).is_empty());
    }

    fn public_url_spec() -> PublicUrlSpec {
        PublicUrlSpec {
            main_config: "configs/center/wist-center.toml".into(),
            declaration: "identity/center/wist-center-pub.toml".into(),
            env: "identity/center/.env".into(),
            env_var: "CENTER_PUBLIC_URL".into(),
            port_var: "API_PORT".into(),
            default_port: Some("3100".into()),
            host_var: "WEB_DOMAIN".into(),
        }
    }

    #[test]
    fn expected_public_url_needs_the_host_domain() {
        let domains = [DomainEntry::Var("WEB_DOMAIN".into())];
        let vars = vars_of(&[("API_PORT", "3100")]);
        assert_eq!(
            expected_public_url(&vars, &domains, &public_url_spec()),
            None,
            "没有域名就算不出期望地址，不能凭空给一个 https://:3100"
        );
    }

    #[test]
    fn expected_public_url_omits_the_default_https_port() {
        let domains = [DomainEntry::Var("WEB_DOMAIN".into())];
        let spec = public_url_spec();
        let vars = vars_of(&[("WEB_DOMAIN", "web.test"), ("API_PORT", "443")]);
        assert_eq!(
            expected_public_url(&vars, &domains, &spec).as_deref(),
            Some("https://web.test")
        );

        // 端口变量没配 → 用 spec 的缺省端口。
        let vars = vars_of(&[("WEB_DOMAIN", "web.test")]);
        assert_eq!(
            expected_public_url(&vars, &domains, &spec).as_deref(),
            Some("https://web.test:3100")
        );
    }
}
