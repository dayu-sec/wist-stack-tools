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
    /// 实际读到的文件。
    pub paths: Vec<PathBuf>,
    pub entries: BTreeMap<String, String>,
    /// `WIST_STACKCHECK_VALUES` 指定了、但**没读到**的路径。
    ///
    /// 单独记下来，否则「路径写错」会退化成「没找到现场值文件」—— 键名校验
    /// 整组静默跳过，而这条判据存在的全部意义就是不让这种事静默。
    pub unreadable: Option<String>,
}

impl SiteValues {
    /// 按约定顺序发现现场值文件；设了 `WIST_STACKCHECK_VALUES` 时**只看它**。
    pub fn load(stack: &Stack) -> Self {
        let mut paths: Vec<PathBuf> = Vec::new();
        let mut unreadable = None;
        if let Ok(explicit) = std::env::var(VALUES_ENV) {
            let explicit = explicit.trim();
            if !explicit.is_empty() {
                let path = PathBuf::from(explicit);
                if path.is_dir() {
                    let found = glob_dir(&path);
                    if found.is_empty() {
                        unreadable = Some(format!("{explicit}（目录里没有 */sys_value.yml）"));
                    }
                    paths.extend(found);
                } else {
                    paths.push(path);
                }
            }
        }
        if paths.is_empty() && unreadable.is_none() {
            paths.extend(glob_dir(&stack.at("values")));
            if let Some(parent) = stack.root.parent() {
                paths.extend(glob_dir(&parent.join("values")));
            }
        }
        let mut entries = BTreeMap::new();
        let mut used = Vec::new();
        for path in paths {
            match fs::read_to_string(&path) {
                Ok(text) => {
                    entries.extend(parse_sys_value(&text));
                    used.push(path);
                }
                Err(err) => {
                    if unreadable.is_none() {
                        unreadable = Some(format!("{}（{err}）", path.display()));
                    }
                }
            }
        }
        Self {
            paths: used,
            entries,
            unreadable,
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
///
/// **缩进行不算键**：契约就是这个文件只有顶层 `KEY: value`。之前对每行都 `trim()`，
/// 结果把 `merged_vars.yml` 那种 `- name: X` + 缩进 `value: Y` 的尾巴
/// 当成一个叫 `value` 的键（然后报 `values.unknown`）—— 缩进不是键名、是别人的子项。
pub fn parse_sys_value(text: &str) -> BTreeMap<String, String> {
    // 编辑器/脚本写出来的文件可能带 BOM：不过滤的话第一行会变成一个带 \u{feff}
    // 的「键」，然后被字符集校验默默丢掉 —— 第一个键就静静消失了。
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut out = BTreeMap::new();
    for line in text.lines() {
        if line.starts_with(char::is_whitespace) {
            continue;
        }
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
    out.push(exposure(&schema, vars, &site));
    out
}

fn source(site: &SiteValues) -> Finding {
    if let Some(unreadable) = &site.unreadable {
        return Finding::fail(
            "values.source",
            "指定的现场值文件读不到",
            unreadable.clone(),
        )
        .with_hint(format!(
            "`{VALUES_ENV}` 是**覆盖**不是追加；路径写错时键名校验会整组失效，所以直接报错"
        ));
    }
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
        // 指定了但读不到：键名根本没法校验，不能报“跳过”了事（见 values.source）。
        if site.unreadable.is_some() {
            return Finding::warn(CODE, "现场值文件读不到，跳过键名校验", "见 values.source");
        }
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

/// 暴露面：反代面绑到全部网卡 ⇒ 管理面 API 公网可达。
///
/// 「哪个变量是对外反代的绑定」是**栈的数据**（`schema.public_surface`），不在引擎里。
fn exposure(schema: &Schema, vars: &Vars, site: &SiteValues) -> Finding {
    const CODE: &str = "exposure.public_surface";
    let Some(surface) = schema.public_surface.as_ref() else {
        return Finding::ok(
            CODE,
            "契约没有声明对外反代面，跳过",
            "见 schema.yml 的 `public_surface`",
        );
    };
    let Some(bind) = effective(vars, site, &surface.bind) else {
        return Finding::ok(CODE, format!("{} 未设置", surface.label()), "");
    };
    if bind == "0.0.0.0" || bind == "::" || bind == "[::]" {
        return Finding::warn(
            CODE,
            format!("{} 绑全部网卡：管理面 API 对公网可达", surface.label()),
            format!(
                "{}={bind} —— 反代把 /api 转到管理面（仍要 Bearer，但攻击面变大）",
                surface.bind
            ),
        )
        .with_hint(format!(
            "只给内网/白名单来源时把 {} 改成内网网卡，或在反代上加 allow/deny",
            surface.bind
        ));
    }
    Finding::ok(CODE, format!("{} 绑定 {bind}", surface.label()), "")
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
    if let Some(surface) = &schema.public_surface {
        check(&surface.bind, "public_surface");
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
///
/// `net::port_unique` / `net::dns_faces` 也用这一个：同一份体检里不能一半看现场值、
/// 一半看上一轮 `.env` —— 否则「改完 values 还没 localize」时两条判据会得出互相矛盾的结论。
pub(crate) fn effective<'a>(vars: &'a Vars, site: &'a SiteValues, key: &str) -> Option<&'a str> {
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
                None => out.push(format!("缺 {path}（先跑 wist-cred 的接入命令）")),
                Some(CredRoles::Listed(have))
                    if have.iter().any(|role| require.cred_role_any.contains(role)) => {}
                Some(CredRoles::Listed(have)) => out.push(format!(
                    "{path} 的 roles 需含 {}（现在是 {}）",
                    require.cred_role_any.join(" / "),
                    if have.is_empty() {
                        "空".to_string()
                    } else {
                        have.join(",")
                    }
                )),
                Some(CredRoles::MissingKey) => {
                    // 文件里没有 `roles` 键：运行期会用验证方的默认角色。
                    // 默认值只由栈声明（契约不能替服务猜）；没声明就如实报“判不了”。
                    let defaults = &schema.cred_role_defaults;
                    if defaults
                        .iter()
                        .any(|role| require.cred_role_any.contains(role))
                    {
                        // 运行期默认角色满足要求。
                    } else if defaults.is_empty() {
                        out.push(format!(
                            "{path} 没写 roles，{SCHEMA} 也没配 `cred_role_defaults` —— \
                             无法判断运行期默认角色"
                        ));
                    } else {
                        out.push(format!(
                            "{path} 没写 roles（运行期默认 {}），需含 {}",
                            defaults.join(","),
                            require.cred_role_any.join(" / ")
                        ));
                    }
                }
            }
        }
    }

    out
}

/// `cred.toml` 里的 roles 事实。
///
/// 必须区分「没有 `roles` 键」与「显式写了空数组」：前者运行期会用默认角色，
/// 后者是真实配置（一个角色都不认），不能被默认值悄悄救回来。
#[derive(Debug, PartialEq, Eq)]
enum CredRoles {
    MissingKey,
    Listed(Vec<String>),
}

/// 从 `cred.toml` 读本机可验角色（机器写的事实；只读 `roles` 一行）。
fn cred_roles(stack: &Stack, path: &str) -> Option<CredRoles> {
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
        // TOML 允许行尾注释：`roles = ["admin"]  # 说明`。不去掉它，最后一个角色
        // 会变成 `admin"]  # 说明` —— 于是 `cred_role_any` 永远判不成立。
        let value = value.split('#').next().unwrap_or("");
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
        return Some(CredRoles::Listed(roles));
    }
    // 文件在、但没有 `roles` 键（接入脚本可能只留了注释，或还没上报角色）：
    // 交给调用方按 `cred_role_defaults` 回落，而不是在这里当成“空角色”。
    Some(CredRoles::MissingKey)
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
cred_role_defaults: [admin, api]
public_surface: { bind: WEB_BIND_IP, label: Web }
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

    // ── 机制自检的边界 ────────────────────────────────────────────────

    #[test]
    fn schema_refs_flags_a_derive_source_missing_from_the_vars_table() {
        // `domains` 的 `derive.from` 也是一个被引用的变量：改名后忘了改它，
        // 派生就会静默失效（域名变空，然后什么都不报）。
        let root = tmp("derive-ref");
        fs::write(
            root.join(SCHEMA),
            "version: 1\ndomains:\n  - { var: API_DOMAIN, derive: { from: WEB_DOMAIN, pattern: 'api.{}' } }\n",
        )
        .expect("write schema");
        fs::write(
            root.join("sys/merged_vars.yml"),
            "- name: API_DOMAIN\n  value: ''\n",
        )
        .expect("write");
        let stack = Stack::new(&root);
        let findings = group(&stack, &vars_of(&[]));
        let refs = find(&findings, "values.schema_refs");
        assert_eq!(refs.status, crate::Status::Fail, "{refs:#?}");
        assert!(refs.detail.contains("WEB_DOMAIN"), "{}", refs.detail);
        assert!(refs.detail.contains("domains.derive"), "{}", refs.detail);
    }

    #[test]
    fn cred_role_requirement_without_cred_toml_says_so() {
        // 契约写了 `cred_role_any` 却没写 `cred_toml` —— 规则根本没法判，
        // 必须报出来（否则这条关系会永远“成立”）。
        let root = tmp("cred-no-toml");
        fs::write(
            root.join(SCHEMA),
            "version: 1\nrelations:\n  - id: need-role\n    when: { var: CENTER_OPEN_ADDR }\n    require:\n      cred_role_any: [api]\n",
        )
        .expect("write schema");
        fs::write(root.join("sys/merged_vars.yml"), VARS).expect("write");
        let stack = Stack::new(&root);
        let findings = group(&stack, &vars_of(&[("CENTER_OPEN_ADDR", "0.0.0.0:3104")]));
        let relation = find(&findings, "values.implies");
        assert_eq!(relation.status, crate::Status::Fail, "{relation:#?}");
        assert!(relation.detail.contains("cred_toml"), "{}", relation.detail);
    }

    #[test]
    fn cred_roles_reads_a_quoted_list() {
        let root = tmp("cred-roles");
        fs::create_dir_all(root.join("identity/center/cred")).expect("mkdir");
        fs::write(
            root.join("identity/center/cred/cred.toml"),
            "[client]\nroles = [\"admin\", 'api']  # 注释里的内容不算\nother = 1\n",
        )
        .expect("write");
        let stack = Stack::new(&root);
        let roles = cred_roles(&stack, "identity/center/cred/cred.toml").expect("读得到");
        assert_eq!(
            roles,
            CredRoles::Listed(vec!["admin".to_string(), "api".to_string()])
        );
        assert_eq!(cred_roles(&stack, "identity/center/cred/nope.toml"), None);
    }

    #[test]
    fn cred_roles_without_the_key_is_missing_not_empty() {
        // 文件在、但还没有 `roles` 行（接入命令跑了一半，只留了注释）：
        // 这是「没有键」而不是「显式空数组」—— 运行期会用服务自己的默认角色。
        let root = tmp("cred-empty");
        fs::create_dir_all(root.join("identity/center/cred")).expect("mkdir");
        fs::write(
            root.join("identity/center/cred/cred.toml"),
            "# roles = [\"admin\"]\n[client]\nissuer = \"x\"\n",
        )
        .expect("write");
        let stack = Stack::new(&root);
        assert_eq!(
            cred_roles(&stack, "identity/center/cred/cred.toml"),
            Some(CredRoles::MissingKey)
        );
    }

    #[test]
    fn cred_roles_fall_back_to_the_declared_runtime_defaults() {
        // 现场真实形态：cred.toml 里 roles 还是注释（签发后没重跑接入），
        // 但 center 运行期的默认 known_roles 是 admin + api —— 不能把这种现场判成失败。
        let root = tmp("cred-default-roles");
        fs::write(root.join("sys/merged_vars.yml"), VARS).expect("write");
        fs::create_dir_all(root.join("identity/center/cred")).expect("mkdir");
        fs::write(
            root.join("identity/center/cred/cred.toml"),
            "# roles = [\"admin\", \"read\"]\n[verify]\naudience = \"wist-center\"\n",
        )
        .expect("write");
        let stack = Stack::new(&root);
        let vars = vars_of(&[
            ("CENTER_OPEN_ADDR", "0.0.0.0:3104"),
            ("CREDENTIALS_ENABLED", "true"),
            ("CENTER_OPEN_DOMAIN", "api.example.com"),
        ]);
        let findings = group(&stack, &vars);
        let relation = find(&findings, "values.implies");
        assert_eq!(relation.status, crate::Status::Ok, "{relation:#?}");
    }

    #[test]
    fn explicit_empty_roles_do_not_fall_back() {
        // `roles = []` 是显式配置（一个都不认），不能被默认值悄悄救回来。
        let root = tmp("cred-explicit-empty");
        fs::write(root.join("sys/merged_vars.yml"), VARS).expect("write");
        fs::create_dir_all(root.join("identity/center/cred")).expect("mkdir");
        fs::write(
            root.join("identity/center/cred/cred.toml"),
            "roles = []\n[verify]\naudience = \"wist-center\"\n",
        )
        .expect("write");
        let stack = Stack::new(&root);
        let vars = vars_of(&[
            ("CENTER_OPEN_ADDR", "0.0.0.0:3104"),
            ("CREDENTIALS_ENABLED", "true"),
            ("CENTER_OPEN_DOMAIN", "api.example.com"),
        ]);
        let findings = group(&stack, &vars);
        let relation = find(&findings, "values.implies");
        assert_eq!(relation.status, crate::Status::Fail, "{relation:#?}");
        assert!(relation.detail.contains("空"), "{}", relation.detail);
    }

    #[test]
    fn missing_roles_without_declared_defaults_is_reported() {
        let root = tmp("cred-no-defaults");
        fs::write(
            root.join(SCHEMA),
            "version: 1\nrelations:\n  - id: need-role\n    when: { var: CENTER_OPEN_ADDR }\n    require:\n      cred_role_any: [api]\ncred_toml: identity/center/cred/cred.toml\n",
        )
        .expect("write schema");
        fs::write(root.join("sys/merged_vars.yml"), VARS).expect("write");
        fs::create_dir_all(root.join("identity/center/cred")).expect("mkdir");
        fs::write(
            root.join("identity/center/cred/cred.toml"),
            "# roles = [\"admin\"]\n",
        )
        .expect("write");
        let stack = Stack::new(&root);
        let findings = group(&stack, &vars_of(&[("CENTER_OPEN_ADDR", "0.0.0.0:3104")]));
        let relation = find(&findings, "values.implies");
        assert_eq!(relation.status, crate::Status::Fail, "{relation:#?}");
        assert!(
            relation.detail.contains("cred_role_defaults"),
            "{}",
            relation.detail
        );
    }

    // ── 模板引用 / 现场值解析 ────────────────────────────────────────

    #[test]
    fn template_refs_reads_defaults_and_underscores() {
        let refs = template_refs("a\nlisten = ${APP_PORT:-3100}\nb = ${X_Y_Z}\nc = ${A}${B}\n");
        assert_eq!(refs, ["APP_PORT", "X_Y_Z", "A", "B"]);
    }

    #[test]
    fn template_refs_ignores_comment_lines_and_non_names() {
        // 注释行里的 `${VAR}` 是说明文字；小写不是这儿的变量名。
        // `${A-B}` 是 compose 的「A 为空时用 B」写法 —— 引用的仍然是 `A`。
        let refs = template_refs(
            "# 示例：${IN_COMMENT}\n  # 缩进注释也算\nok = ${lower_case} ${A-B} ${REAL}\n",
        );
        assert_eq!(refs, ["A", "REAL"], "{refs:?}");
    }

    #[test]
    fn parse_sys_value_skips_list_items_and_unquotes_values() {
        let parsed = parse_sys_value(
            "# WEB_DOMAIN: center.example.com\nWEB_DOMAIN: 'wgc.test'\nPORT: \"3100\"\n- name: x\n  value: 1\nNOT_A_KEY: a:b\n",
        );
        assert_eq!(
            parsed.get("WEB_DOMAIN").map(String::as_str),
            Some("wgc.test")
        );
        assert_eq!(parsed.get("PORT").map(String::as_str), Some("3100"));
        assert_eq!(parsed.get("NOT_A_KEY").map(String::as_str), Some("a:b"));
        assert!(!parsed.contains_key("name"), "列表项不算键：{parsed:?}");
        // 缩进行是列表项的子项，不是这个文件的键（否则 `value` 会被当成未知键报错）。
        assert!(!parsed.contains_key("value"), "{parsed:?}");
    }

    #[test]
    fn parse_sys_value_strips_a_bom() {
        let parsed = parse_sys_value("\u{feff}WEB_DOMAIN: wgc.test\n");
        assert_eq!(
            parsed.get("WEB_DOMAIN").map(String::as_str),
            Some("wgc.test"),
            "BOM 不能让第一个键消失：{parsed:?}"
        );
    }

    #[test]
    fn site_value_wins_over_env_for_required_items() {
        // 现场值文件优先：改了 values 但还没 localize，也要按新值判（否则“改完还是报旧错”）。
        let root = tmp("site-first");
        fs::write(root.join("sys/merged_vars.yml"), VARS).expect("write");
        fs::write(
            root.join("values/t/sys_value.yml"),
            "WEB_WGC_DOMAIN: wgc.dev.wist.lab\n",
        )
        .expect("write");
        let stack = Stack::new(&root);
        let findings = group(
            &stack,
            &vars_of(&[("WEB_WGC_DOMAIN", "center.example.com")]),
        );
        let required = find(&findings, "values.site_required");
        assert_eq!(required.status, crate::Status::Ok, "{required:#?}");
    }

    fn empty_schema() -> Schema {
        serde_yaml::from_str("version: 1").expect("最小契约")
    }

    #[test]
    fn public_surface_is_skipped_when_the_contract_does_not_declare_one() {
        // “哪个变量是对外反代的绑定”是栈的数据：没声明就不判，不能猜一个 WEB_BIND_IP。
        let root = tmp("no-surface");
        fs::write(
            root.join(SCHEMA),
            "version: 1\nsite_required:\n  WEB_WGC_DOMAIN: [center.example.com]\n",
        )
        .expect("write schema");
        fs::write(root.join("sys/merged_vars.yml"), VARS).expect("write");
        let stack = Stack::new(&root);
        let findings = group(&stack, &vars_of(&[("WEB_BIND_IP", "0.0.0.0")]));
        let exposure = find(&findings, "exposure.public_surface");
        assert_eq!(exposure.status, crate::Status::Ok, "{exposure:#?}");
        assert!(exposure.title.contains("没有声明"), "{exposure:#?}");
    }

    #[test]
    fn unreadable_explicit_values_file_fails_instead_of_silently_skipping() {
        // `WIST_STACKCHECK_VALUES` 写错路径时，键名校验整组失效 —— 不能只报 WARN。
        let site = SiteValues {
            paths: Vec::new(),
            entries: BTreeMap::new(),
            unreadable: Some("/nonexistent/sys_value.yml（No such file）".to_string()),
        };

        let source = source(&site);
        assert_eq!(source.status, crate::Status::Fail, "{source:#?}");
        assert!(source.detail.contains(VALUES_ENV) || source.detail.contains("nonexistent"));

        // 同一现场下不能再说“跳过键名校验”（那是“没配”的语义）。
        let unknown = unknown(&empty_schema(), &site, None);
        assert_eq!(unknown.status, crate::Status::Warn, "{unknown:#?}");
        assert!(unknown.title.contains("读不到"), "{unknown:#?}");
    }

    #[test]
    fn missing_values_directory_is_still_just_a_notice() {
        // 真的没配 values（不是路径写错）：保持 WARN，不要误报成错误。
        let site = SiteValues {
            paths: Vec::new(),
            entries: BTreeMap::new(),
            unreadable: None,
        };
        assert_eq!(source(&site).status, crate::Status::Warn);
        assert_eq!(
            unknown(&empty_schema(), &site, None).status,
            crate::Status::Ok
        );
    }
}
