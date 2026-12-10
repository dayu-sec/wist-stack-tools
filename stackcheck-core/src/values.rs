//! 现场变量（`values/<系统名>/sys_value.yml`）的**键名与关系**判据。
//!
//! 判据数据在 [`crate::schema`]（`sys/setting/schema.yml`，每个栈一份）；本模块只负责**执行**。
//!
//! 三类判据：
//! 1. **键名**：拼错 / 旧名 / 已删变量 → 现场会「静默失效」（gops 不认识就忽略）；
//! 2. **必改项**：域名类变量还是仓库示例值（`center.example.com`）；
//! 3. **关系**：schema 的 `relations`（固定谓词，不做表达式求值）。
//!
//! 现场值文件从哪来（设了 [`VALUES_ENV`] 就**只看它**，否则按下面顺序合并）：
//!   * `<栈根>/values/*/sys_value.yml`
//!   * `<栈根>/../values/*/sys_value.yml`（ops 项目布局：`<prj>/values/<sys>/`）

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use crate::checks::{self, Vars};
use crate::schema::{self, Cond, Require, SCHEMA, Schema};
use crate::{Finding, Stack};

/// 覆盖现场值文件的路径（文件本身，或包含 `sys_value.yml` 的目录）。
/// **覆盖，不是追加**：设了它就**只看它**（单点排查 / CI 验反例时不想被真实现场值干扰）。
pub const VALUES_ENV: &str = "WIST_STACKCHECK_VALUES";

/// 密钥变量的前缀（`orion-sec` 归一化后的 `SEC_*`）。
const SECRET_PREFIX: &str = "SEC_";

// ── 现场值文件 ────────────────────────────────────────────────────────────

/// 现场值文件：只有**运维显式设置**的键（注释掉的不算）。
#[derive(Debug, Default, Clone)]
pub struct SiteValues {
    pub paths: Vec<PathBuf>,
    pub entries: BTreeMap<String, String>,
}

impl SiteValues {
    /// 按约定顺序发现现场值文件；设了 `WIST_STACKCHECK_VALUES` 时**只看它**。
    pub fn load(stack: &Stack) -> Self {
        let mut paths: Vec<PathBuf> = Vec::new();
        if let Ok(explicit) = std::env::var(VALUES_ENV) {
            let explicit = explicit.trim();
            if !explicit.is_empty() {
                let path = PathBuf::from(explicit);
                if path.is_dir() {
                    paths.extend(glob_dir(&path));
                } else {
                    paths.push(path);
                }
            }
        }
        if paths.is_empty() {
            paths.extend(glob_dir(&stack.at("values")));
            if let Some(parent) = stack.root.parent() {
                paths.extend(glob_dir(&parent.join("values")));
            }
        }
        let mut entries = BTreeMap::new();
        let mut used = Vec::new();
        for path in paths {
            if let Ok(text) = fs::read_to_string(&path) {
                entries.extend(parse_sys_value(&text));
                used.push(path);
            }
        }
        Self {
            paths: used,
            entries,
        }
    }
}

/// `<dir>/*/sys_value.yml`。
fn glob_dir(dir: &Path) -> Vec<PathBuf> {
    let Ok(read) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out: Vec<PathBuf> = read
        .flatten()
        .map(|entry| entry.path().join("sys_value.yml"))
        .filter(|path| path.is_file())
        .collect();
    out.sort();
    out
}

/// 解析 `KEY: value` 行（YAML 的**扁平子集**，与 gops 的 values 文件同形）。
///
/// 只认「行首就是键」的形式：`# KEY: ...`（注释掉的模板项）不算设置 —— 这正是
/// `values/sys_value.yml` 的约定，也是「没改」与「改成空」的区别所在。
pub fn parse_sys_value(text: &str) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with('-') {
            continue;
        }
        let Some((key, value)) = trimmed.split_once(':') else {
            continue;
        };
        let key = key.trim();
        if key.is_empty() || !key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
            continue;
        }
        out.insert(key.to_string(), unquote(value.trim()).to_string());
    }
    out
}

fn unquote(value: &str) -> &str {
    let bytes = value.as_bytes();
    if bytes.len() >= 2
        && (bytes[0] == b'"' || bytes[0] == b'\'')
        && bytes[bytes.len() - 1] == bytes[0]
    {
        &value[1..value.len() - 1]
    } else {
        value
    }
}

// ── 判据 ──────────────────────────────────────────────────────────────────

/// `values` 组：契约 + 各条判据，每个 code 一次。
pub fn group(stack: &Stack, vars: &Vars) -> Vec<Finding> {
    let site = SiteValues::load(stack);
    let mut out = vec![source(&site)];

    let schema = match schema::load(stack) {
        Ok(schema) => schema,
        Err(err) => {
            // 契约读不出来就别再跑其余判据：它们全靠这张表，报一串噪音没有意义。
            out.push(
                Finding::fail("values.schema", "变量契约读不出来", err)
                    .with_hint(format!("检查 `{SCHEMA}`（版本、拼写、YAML 缩进）")),
            );
            return out;
        }
    };
    out.push(Finding::ok(
        "values.schema",
        format!(
            "变量契约 v{}：{} 个必改项 / {} 个关系",
            schema.version,
            schema.site_required.len(),
            schema.relations.len()
        ),
        SCHEMA.to_string(),
    ));

    let merged = checks::merged_vars(stack);
    out.push(unknown(&schema, &site, merged.as_ref().ok()));
    out.push(match merged.as_ref() {
        Ok(map) => schema_refs(&schema, map),
        Err(err) => Finding::warn(
            "values.schema_refs",
            "读不到 sys/merged_vars.yml，跳过",
            err,
        ),
    });
    out.push(match merged.as_ref() {
        Ok(map) => undeclared(stack, &schema, map),
        Err(err) => Finding::warn("values.undeclared", "读不到 sys/merged_vars.yml，跳过", err),
    });
    out.push(site_required(&schema, vars, &site));
    out.push(relations(stack, &schema, vars, &site));
    out.push(default_secrets(&schema, vars, &site));
    out.push(exposure(vars, &site));
    out
}

fn source(site: &SiteValues) -> Finding {
    if site.paths.is_empty() {
        return Finding::warn(
            "values.source",
            "没找到现场值文件，跳过键名校验",
            format!("判据仍按生效值（.env / merged_vars）执行；想校验键名请设 {VALUES_ENV}"),
        );
    }
    let names: Vec<String> = site
        .paths
        .iter()
        .map(|path| path.display().to_string())
        .collect();
    Finding::ok(
        "values.source",
        format!("现场值：{} 个键", site.entries.len()),
        names.join("，"),
    )
}

/// 现场值里出现**仓库不认识的键**：拼错 / 旧名 / 已删变量。
fn unknown(
    schema: &Schema,
    site: &SiteValues,
    merged: Option<&BTreeMap<String, String>>,
) -> Finding {
    const CODE: &str = "values.unknown";
    if site.paths.is_empty() {
        return Finding::ok(CODE, "现场值文件不在，跳过", "见 values.source");
    }
    let Some(known) = merged else {
        return Finding::warn(
            CODE,
            "读不到 sys/merged_vars.yml，跳过键名校验",
            "见 config.vars",
        );
    };
    let mut details: Vec<String> = Vec::new();
    for key in site.entries.keys() {
        if known.contains_key(key) {
            continue;
        }
        match schema.retired.get(key) {
            Some(entry) => match &entry.renamed_to {
                Some(replacement) => {
                    details.push(format!("{key}（{} 起改名 → {replacement}）", entry.since))
                }
                None => details.push(format!("{key}（{} 起已删除，写了不生效）", entry.since)),
            },
            None => details.push(format!("{key}（未知键：拼错了？或不在本版本变量表里）")),
        }
    }
    if details.is_empty() {
        return Finding::ok(
            CODE,
            format!("{} 个键都在变量表里", site.entries.len()),
            site.paths
                .iter()
                .map(|path| path.display().to_string())
                .collect::<Vec<_>>()
                .join("，"),
        );
    }
    Finding::fail(
        CODE,
        format!("现场值里有 {} 个键不会生效", details.len()),
        details.join("\n        "),
    )
    .with_hint("gops 对不认识的键静默忽略 —— 改完重跑 `gops sys resolve`")
}

/// 必改项仍是仓库示例值 / 为空。
fn site_required(schema: &Schema, vars: &Vars, site: &SiteValues) -> Finding {
    const CODE: &str = "values.site_required";
    let mut details = Vec::new();
    for (key, examples) in &schema.site_required {
        match effective(vars, site, key) {
            None => details.push(format!("{key} 为空（现场必须填）")),
            Some(value) if examples.iter().any(|example| example == value) => {
                details.push(format!("{key} = {value}（仓库示例值，现场必须改）"))
            }
            Some(_) => {}
        }
    }
    if details.is_empty() {
        return Finding::ok(
            CODE,
            format!("{} 个必改项都已按现场设置", schema.site_required.len()),
            "",
        );
    }
    Finding::fail(
        CODE,
        format!("{} 个必改项还没改", details.len()),
        details.join("\n        "),
    )
    .with_hint("在 `values/<系统名>/sys_value.yml` 里覆盖后重跑 `gops sys localize`")
}

/// 跨变量关系：逐条过 schema 的 `relations`，全部违反汇总成一条 FAIL。
fn relations(stack: &Stack, schema: &Schema, vars: &Vars, site: &SiteValues) -> Finding {
    const CODE: &str = "values.implies";
    let mut details: Vec<String> = Vec::new();
    for relation in &schema.relations {
        if !cond_matches(&relation.when, vars, site) {
            continue;
        }
        if let Some(unless) = &relation.unless
            && cond_matches(unless, vars, site)
        {
            continue;
        }
        let broken = require_violations(stack, schema, &relation.require, vars, site);
        if broken.is_empty() {
            continue;
        }
        let message = if relation.message.is_empty() {
            String::new()
        } else {
            format!("（{}）", relation.message)
        };
        for item in broken {
            details.push(format!("[{}] {item}{message}", relation.id));
        }
    }
    if details.is_empty() {
        return Finding::ok(
            CODE,
            format!("{} 条变量关系成立", schema.relations.len()),
            "",
        );
    }
    Finding::fail(
        CODE,
        format!("{} 条变量关系不成立", details.len()),
        details.join("\n        "),
    )
    .with_hint("这些都是「配了也起不来 / 起来了也没人连得上」的组合，先补齐再 localize")
}

/// 仓库示例口令（WARN）：能用，但上线前该换。
fn default_secrets(schema: &Schema, vars: &Vars, site: &SiteValues) -> Finding {
    const CODE: &str = "values.default_secret";
    let mut details = Vec::new();
    for (key, examples) in &schema.default_secret {
        if let Some(value) = effective(vars, site, key)
            && examples.iter().any(|example| example == value)
        {
            details.push(format!("{key} 用的是示例值 `{value}`"));
        }
    }
    if details.is_empty() {
        return Finding::ok(CODE, "没有使用示例口令", "");
    }
    Finding::warn(
        CODE,
        format!("{} 个口令仍是示例值", details.len()),
        details.join("\n        "),
    )
    .with_hint("在 `.wist/sec-value.yml` / values 里换成现场口令")
}

/// 暴露面：web 反代了 `/api` → 管理面 API 公网可达。
fn exposure(vars: &Vars, site: &SiteValues) -> Finding {
    const CODE: &str = "exposure.public_surface";
    let Some(bind) = effective(vars, site, "WEB_BIND_IP") else {
        return Finding::ok(CODE, "web 未绑全部网卡", "");
    };
    if bind == "0.0.0.0" || bind == "::" || bind == "[::]" {
        return Finding::warn(
            CODE,
            "Web 绑全部网卡：管理面 API 对公网可达",
            format!(
                "WEB_BIND_IP={bind} —— nginx 把 /api 反代到管理面（仍要 Bearer，但攻击面变大）"
            ),
        )
        .with_hint("只给内网/白名单来源时把 WEB_BIND_IP 改成内网网卡，或在 nginx 上加 allow/deny");
    }
    Finding::ok(CODE, format!("Web 绑定 {bind}"), "")
}

// ── 机制自检 ──────────────────────────────────────────────────────────────

/// `values.schema_refs`：契约里提到的变量必须真的存在（否则规则在查一个不存在的键）。
fn schema_refs(schema: &Schema, merged: &BTreeMap<String, String>) -> Finding {
    const CODE: &str = "values.schema_refs";
    let mut missing: Vec<String> = Vec::new();
    let mut check = |name: &str, where_: &str| {
        if !merged.contains_key(name) {
            missing.push(format!("{name}（{where_}）"));
        }
    };
    for key in schema.site_required.keys() {
        check(key, "site_required");
    }
    for key in schema.default_secret.keys() {
        check(key, "default_secret");
    }
    for face in &schema.faces {
        if let Some(bind) = &face.bind {
            check(bind, "faces");
        }
        check(&face.port, "faces");
    }
    for entry in &schema.domains {
        check(entry.var(), "domains");
        if let Some(derive) = entry.derive() {
            check(&derive.from, "domains.derive");
        }
    }
    for relation in &schema.relations {
        check(&relation.when.var, &relation.id);
        if let Some(unless) = &relation.unless {
            check(&unless.var, &relation.id);
        }
        for key in &relation.require.var_present {
            check(key, &relation.id);
        }
        for key in &relation.require.one_of_present {
            check(key, &relation.id);
        }
        for key in relation.require.var_equals.keys() {
            check(key, &relation.id);
        }
    }
    if missing.is_empty() {
        return Finding::ok(CODE, "契约引用的变量都在变量表里", "");
    }
    Finding::fail(
        CODE,
        format!("契约引用了 {} 个不存在的变量", missing.len()),
        missing.join("\n        "),
    )
    .with_hint(format!("变量被改名/删除后忘了改 `{SCHEMA}`"))
}

/// `values.undeclared`：模板 / compose 里 `${VAR}` 引用的变量必须在变量表里。
fn undeclared(stack: &Stack, schema: &Schema, merged: &BTreeMap<String, String>) -> Finding {
    const CODE: &str = "values.undeclared";

    let mut refs: Vec<(String, String)> = Vec::new();
    let mut files = vec![stack.at("sys/docker-compose.yml")];
    collect_tpl(&stack.at("sys/configs"), &mut files);
    for path in files {
        let Ok(text) = fs::read_to_string(&path) else {
            continue;
        };
        let label = path
            .strip_prefix(&stack.root)
            .unwrap_or(&path)
            .display()
            .to_string();
        for name in template_refs(&text) {
            refs.push((label.clone(), name));
        }
    }

    let mut missing: Vec<String> = Vec::new();
    for (file, name) in &refs {
        if name.starts_with(SECRET_PREFIX)
            || schema.not_stack_vars.iter().any(|known| known == name)
            || merged.contains_key(name)
        {
            continue;
        }
        let line = format!("{file} → ${{{name}}}");
        if !missing.contains(&line) {
            missing.push(line);
        }
    }

    if missing.is_empty() {
        return Finding::ok(
            CODE,
            format!("模板与 compose 引用的 {} 处变量都在变量表里", refs.len()),
            "",
        );
    }
    Finding::fail(
        CODE,
        format!("{} 处引用指向不存在的变量", missing.len()),
        missing.join("\n        "),
    )
    .with_hint(format!(
        "变量改名/删除后忘了改模板；真不是变量表的（现场态/密钥）请加进 `{SCHEMA}` 的 `not_stack_vars`"
    ))
}

/// `sys/configs/**/*.tpl`。
fn collect_tpl(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(read) = fs::read_dir(dir) else {
        return;
    };
    for entry in read.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_tpl(&path, out);
        } else if path.extension().is_some_and(|ext| ext == "tpl") {
            out.push(path);
        }
    }
}

/// 取文本里的 `${NAME}`（含 `${NAME:-默认}`）。
///
/// 注释行（`#` 开头）整行跳过：模板注释里大量写着 `${VAR}` 作为说明文字，
/// 扫进来只会制造误报 —— 而误报会让所有人学会忽略这条判据。
fn template_refs(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    for line in text.lines() {
        if line.trim_start().starts_with('#') {
            continue;
        }
        let bytes = line.as_bytes();
        let mut index = 0;
        while index + 1 < bytes.len() {
            if bytes[index] == b'$' && bytes[index + 1] == b'{' {
                let start = index + 2;
                let mut end = start;
                while end < bytes.len()
                    && (bytes[end].is_ascii_uppercase()
                        || bytes[end].is_ascii_digit()
                        || bytes[end] == b'_')
                {
                    end += 1;
                }
                if end > start {
                    out.push(line[start..end].to_string());
                }
                index = end;
                continue;
            }
            index += 1;
        }
    }
    out
}

// ── 工具 ──────────────────────────────────────────────────────────────────

/// 生效值：现场值文件优先（改了还没 localize 也查得出来），否则 `.env`/默认值。
fn effective<'a>(vars: &'a Vars, site: &'a SiteValues, key: &str) -> Option<&'a str> {
    site.entries
        .get(key)
        .map(String::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .or_else(|| vars.get(key))
}

fn cond_matches(cond: &Cond, vars: &Vars, site: &SiteValues) -> bool {
    match effective(vars, site, &cond.var) {
        None => false,
        Some(value) => match &cond.equals {
            None => true,
            Some(want) => value == want,
        },
    }
}

fn require_violations(
    stack: &Stack,
    schema: &Schema,
    require: &Require,
    vars: &Vars,
    site: &SiteValues,
) -> Vec<String> {
    let mut out = Vec::new();

    for key in &require.var_present {
        if effective(vars, site, key).is_none() {
            out.push(format!("{key} 为空"));
        }
    }

    if !require.one_of_present.is_empty()
        && require
            .one_of_present
            .iter()
            .all(|key| effective(vars, site, key).is_none())
    {
        out.push(format!(
            "{} 至少填一个",
            require.one_of_present.join(" 或 ")
        ));
    }

    for (key, want) in &require.var_equals {
        match effective(vars, site, key) {
            Some(value) if value == want => {}
            other => out.push(format!(
                "{key} 应为 {want:?}（现在是 {}）",
                other.unwrap_or("空")
            )),
        }
    }

    for relative in &require.files {
        if !stack.at(relative).is_file() {
            out.push(format!("缺 {relative}"));
        }
    }

    if !require.cred_role_any.is_empty() {
        let path = schema.cred_toml.as_deref().unwrap_or("");
        if path.is_empty() {
            out.push(format!(
                "契约要求 cred 角色，但没配 `cred_toml`（{SCHEMA}）"
            ));
        } else {
            match cred_roles(stack, path) {
                Some(have) if have.iter().any(|role| require.cred_role_any.contains(role)) => {}
                Some(have) => out.push(format!(
                    "{path} 的 roles 需含 {}（现在是 {}）",
                    require.cred_role_any.join(" / "),
                    if have.is_empty() {
                        "空".to_string()
                    } else {
                        have.join(",")
                    }
                )),
                None => out.push(format!("缺 {path}（先跑 wist-cred 的接入命令）")),
            }
        }
    }

    out
}

/// 从 `cred.toml` 读本机可验角色（机器写的事实；只读 `roles` 一行）。
fn cred_roles(stack: &Stack, path: &str) -> Option<Vec<String>> {
    let text = fs::read_to_string(stack.at(path)).ok()?;
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('#') {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        if key.trim() != "roles" {
            continue;
        }
        let mut roles = Vec::new();
        for part in value
            .trim()
            .trim_start_matches('[')
            .trim_end_matches(']')
            .split(',')
        {
            let role = unquote(part.trim());
            if !role.is_empty() {
                roles.push(role.to_string());
            }
        }
        return Some(roles);
    }
    Some(Vec::new())
}

#[cfg(test)]
mod tests {
    use super::*;

    const SCHEMA_FIXTURE: &str = r#"
version: 1
site_required:
  WEB_WGC_DOMAIN: [center.example.com]
default_secret:
  PG_SUPERUSER_PASSWORD: [demo]
retired:
  PG_PORT: { since: "0.4.0", renamed_to: PG_HOST_PORT }
  WEB_WGS_DOMAIN: { since: "0.13.0" }
relations:
  - id: open-face-needs-cred
    when: { var: CENTER_OPEN_ADDR }
    require:
      var_equals: { CREDENTIALS_ENABLED: "true" }
      one_of_present: [CENTER_OPEN_DOMAIN, CENTER_OPEN_PUBLIC_URL]
      cred_role_any: [api, investigation:run]
cred_toml: identity/center/cred/cred.toml
"#;

    fn tmp(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("wist-core-values-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("sys/setting")).expect("mkdir");
        fs::create_dir_all(dir.join("values/t")).expect("mkdir");
        fs::write(dir.join(SCHEMA), SCHEMA_FIXTURE).expect("write schema");
        dir
    }

    const VARS: &str = "\
system:
- name: WEB_WGC_DOMAIN
  value: ''
- name: PG_HOST_PORT
  value: '5432'
- name: PG_SUPERUSER_PASSWORD
  value: ''
- name: CENTER_OPEN_ADDR
  value: ''
- name: CENTER_OPEN_DOMAIN
  value: ''
- name: CENTER_OPEN_PUBLIC_URL
  value: ''
- name: CREDENTIALS_ENABLED
  value: 'false'
- name: WEB_BIND_IP
  value: '127.0.0.1'
";

    fn vars_of(pairs: &[(&str, &str)]) -> Vars {
        let mut map = BTreeMap::new();
        for (key, value) in pairs {
            map.insert((*key).to_string(), (*value).to_string());
        }
        Vars {
            map,
            source: "test",
            error: None,
        }
    }

    fn find<'a>(findings: &'a [Finding], code: &str) -> &'a Finding {
        findings
            .iter()
            .find(|finding| finding.code == code)
            .unwrap_or_else(|| panic!("缺 {code}"))
    }

    #[test]
    fn unknown_keys_fail_and_hint_at_the_replacement() {
        let root = tmp("unknown");
        fs::write(root.join("sys/merged_vars.yml"), VARS).expect("write");
        fs::write(
            root.join("values/t/sys_value.yml"),
            "WEB_WGS_DOMAIN: x\nPG_PORT: 5432\nWBE_TYPO: y\n",
        )
        .expect("write");
        let stack = Stack::new(&root);
        let findings = group(&stack, &vars_of(&[]));

        let unknown = find(&findings, "values.unknown");
        assert_eq!(unknown.status, crate::Status::Fail);
        assert!(unknown.detail.contains("PG_PORT"), "{}", unknown.detail);
        assert!(
            unknown.detail.contains("PG_HOST_PORT"),
            "{}",
            unknown.detail
        );
        assert!(unknown.detail.contains("已删除"), "{}", unknown.detail);
        assert!(unknown.detail.contains("WBE_TYPO"), "{}", unknown.detail);
    }

    #[test]
    fn open_face_without_domain_or_cred_is_reported() {
        let root = tmp("open");
        fs::write(root.join("sys/merged_vars.yml"), VARS).expect("write");
        fs::create_dir_all(root.join("values/t")).expect("mkdir");
        let stack = Stack::new(&root);
        let vars = vars_of(&[("CENTER_OPEN_ADDR", "0.0.0.0:3104")]);
        let findings = group(&stack, &vars);

        let relation = find(&findings, "values.implies");
        assert_eq!(relation.status, crate::Status::Fail);
        assert!(
            relation.detail.contains("CENTER_OPEN_DOMAIN"),
            "{}",
            relation.detail
        );
        assert!(
            relation.detail.contains("CREDENTIALS_ENABLED"),
            "{}",
            relation.detail
        );
        assert!(relation.detail.contains("cred.toml"), "{}", relation.detail);
        assert!(
            relation.detail.contains("open-face-needs-cred"),
            "{}",
            relation.detail
        );
    }

    #[test]
    fn example_secret_and_public_bind_are_warnings_only() {
        let root = tmp("warn");
        fs::write(root.join("sys/merged_vars.yml"), VARS).expect("write");
        let stack = Stack::new(&root);
        let vars = vars_of(&[
            ("WEB_BIND_IP", "0.0.0.0"),
            ("PG_SUPERUSER_PASSWORD", "demo"),
        ]);
        let findings = group(&stack, &vars);
        for code in ["values.default_secret", "exposure.public_surface"] {
            assert_eq!(find(&findings, code).status, crate::Status::Warn, "{code}");
        }
    }

    #[test]
    fn site_required_catches_repo_example_domains() {
        let root = tmp("required");
        fs::write(root.join("sys/merged_vars.yml"), VARS).expect("write");
        let stack = Stack::new(&root);
        let vars = vars_of(&[("WEB_WGC_DOMAIN", "center.example.com")]);
        let findings = group(&stack, &vars);

        let required = find(&findings, "values.site_required");
        assert_eq!(required.status, crate::Status::Fail);
        assert!(
            required.detail.contains("WEB_WGC_DOMAIN"),
            "{}",
            required.detail
        );
    }

    #[test]
    fn missing_schema_is_reported_and_stops_the_rest() {
        let root = tmp("noschema");
        fs::remove_file(root.join(SCHEMA)).expect("rm schema");
        let stack = Stack::new(&root);
        let findings = group(&stack, &vars_of(&[]));

        let schema = find(&findings, "values.schema");
        assert_eq!(schema.status, crate::Status::Fail);
        assert_eq!(findings.len(), 2, "只该有 source + schema 两条");
    }

    #[test]
    fn schema_typos_are_rejected_not_silently_ignored() {
        let root = tmp("bad-schema");
        fs::write(root.join(SCHEMA), "version: 1\nsite_requiredd:\n  A: [x]\n").expect("write");
        let stack = Stack::new(&root);
        let findings = group(&stack, &vars_of(&[]));
        let schema = find(&findings, "values.schema");
        assert_eq!(schema.status, crate::Status::Fail);
        assert!(schema.detail.contains("unknown field"), "{}", schema.detail);
    }

    #[test]
    fn commented_out_template_entries_are_not_settings() {
        let parsed = parse_sys_value(
            "# WEB_WGC_DOMAIN: center.example.com\nWEB_HOST_PORT: 1443\n  # PG_PORT: 5432\n",
        );
        assert_eq!(
            parsed.get("WEB_HOST_PORT").map(String::as_str),
            Some("1443")
        );
        assert!(!parsed.contains_key("WEB_WGC_DOMAIN"));
        assert!(!parsed.contains_key("PG_PORT"));
    }

    #[test]
    fn undeclared_template_refs_are_reported() {
        let root = tmp("undeclared");
        fs::write(root.join("sys/merged_vars.yml"), VARS).expect("write");
        fs::create_dir_all(root.join("sys/configs/x")).expect("mkdir");
        fs::write(
            root.join("sys/docker-compose.yml"),
            "services:\n  a:\n    image: \"${NOPE_VAR}\"\n    # ${IN_COMMENT}\n",
        )
        .expect("write");
        let stack = Stack::new(&root);
        let findings = group(&stack, &vars_of(&[]));

        let undeclared = find(&findings, "values.undeclared");
        assert_eq!(undeclared.status, crate::Status::Fail);
        assert!(
            undeclared.detail.contains("NOPE_VAR"),
            "{}",
            undeclared.detail
        );
        assert!(
            !undeclared.detail.contains("IN_COMMENT"),
            "{}",
            undeclared.detail
        );
    }

    #[test]
    fn every_finding_code_appears_once() {
        let root = tmp("once");
        fs::write(root.join("sys/merged_vars.yml"), VARS).expect("write");
        fs::write(root.join("values/t/sys_value.yml"), "NOPE: 1\n").expect("write");
        let stack = Stack::new(&root);
        let vars = vars_of(&[
            ("WEB_BIND_IP", "0.0.0.0"),
            ("PG_SUPERUSER_PASSWORD", "demo"),
        ]);
        let findings = group(&stack, &vars);
        let mut codes: Vec<&str> = findings.iter().map(|f| f.code.as_str()).collect();
        let total = codes.len();
        codes.sort_unstable();
        codes.dedup();
        assert_eq!(codes.len(), total, "重复 code：{codes:?}");
    }
}
