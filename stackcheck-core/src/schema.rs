//! 变量契约与判据数据（`sys/setting/schema.yml`）：**每个栈一份，全在数据里**。
//!
//! 设计：判据的**逻辑**在 [`crate::checks`] / [`crate::values`] / [`crate::net`]，
//! **数据**在这里 —— 路径、变量名、挂载对、渲染对、身份文件、TLS 面、域名清单。
//! 所以同一个引擎能给 center / gateway / ingest 各用一份 schema，而不必各抄一遍代码，
//! 也不必有 `profile.rs` 这种「Rust 里再写一遍路径」的中间层。
//!
//! 三条纪律（也写在文件头上）：
//! 1. 不写任何现场值（地址 / 口令 / 主机名）；
//! 2. 字段拼错**直接拒**（`deny_unknown_fields`）—— 一条规则静默失效 = 这组判据白做；
//! 3. 清单要短。

use std::collections::BTreeMap;
use std::fs;

use serde::Deserialize;

use crate::Stack;

/// 变量契约的位置（相对栈根，所有栈一致）。
pub const SCHEMA: &str = "sys/setting/schema.yml";

/// 占位值模式（渲染产物里出现这些 = 现场没填）。
pub const PLACEHOLDER_PATTERNS: &[&str] =
    &["example.com", "warpinsight.example", "CHANGEME", "changeme"];

fn yes() -> bool {
    true
}

// ── 面 / 域名 ────────────────────────────────────────────────────────────────

/// 契约里描述的一个「面」：宿主端口变量（+ 可选的绑定变量）。
///
/// `bind` 可以省（很多栈的绑定写死在 compose 里，没有对应变量）；
/// 省了就当「全部网卡」算，按最保守的方式判端口冲突。
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Face {
    pub label: String,
    #[serde(default)]
    pub bind: Option<String>,
    pub port: String,
}

/// 契约里声明的一个对外域名。
///
/// 两种写法都收（老栈不必改）：
///
/// ```yaml
/// domains: [WEB_DOMAIN, CENTER_API_DOMAIN]          # 只要变量名
/// domains:
///   - { label: 网关面, var: API_DOMAIN, derive: { from: WEB_DOMAIN, pattern: "api.{}" } }
///   - { label: 开放面, var: OPEN_DOMAIN, san: false }  # 可走 NAT，不要求进叶证书
/// ```
#[derive(Debug, Clone)]
pub enum DomainEntry {
    Var(String),
    Spec(Domain),
}

impl<'de> Deserialize<'de> for DomainEntry {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        use serde::de::Error as _;

        // 不用 `untagged` 派生：它的报错只有「did not match any variant」，
        // 对「键名拼错」毫无帮助 —— 而拼错静默吃掉规则正是这套契约要防的事。
        let value = serde_yaml::Value::deserialize(deserializer)?;
        match &value {
            serde_yaml::Value::String(var) => Ok(DomainEntry::Var(var.clone())),
            serde_yaml::Value::Mapping(_) => serde_yaml::from_value::<Domain>(value)
                .map(DomainEntry::Spec)
                .map_err(|err| D::Error::custom(format!("domains 条目：{err}"))),
            _ => Err(D::Error::custom(
                "domains 条目要么是变量名（字符串），要么是 { var, label?, derive?, san? } 形式的映射",
            )),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Domain {
    pub var: String,
    /// 人读的名字（输出里用）；缺省 = 变量名。
    #[serde(default)]
    pub label: Option<String>,
    /// 变量为空时的派生规则。
    #[serde(default)]
    pub derive: Option<Derive>,
    /// 必须出现在叶证书 SAN 里（默认 `true`）。
    /// 对外地址允许指向 NAT / 负载均衡的域名（如开放面）写 `false`。
    #[serde(default = "yes")]
    pub san: bool,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Derive {
    pub from: String,
    /// `{}` 会替换成 `from` 的值。
    pub pattern: String,
}

impl DomainEntry {
    pub fn var(&self) -> &str {
        match self {
            DomainEntry::Var(var) => var,
            DomainEntry::Spec(spec) => &spec.var,
        }
    }

    pub fn label(&self) -> &str {
        match self {
            DomainEntry::Var(var) => var,
            DomainEntry::Spec(spec) => spec.label.as_deref().unwrap_or(&spec.var),
        }
    }

    pub fn derive(&self) -> Option<&Derive> {
        match self {
            DomainEntry::Var(_) => None,
            DomainEntry::Spec(spec) => spec.derive.as_ref(),
        }
    }

    /// 是否必须由叶证书 SAN 覆盖（默认 `true`）。
    pub fn san(&self) -> bool {
        match self {
            DomainEntry::Var(_) => true,
            DomainEntry::Spec(spec) => spec.san,
        }
    }
}

/// `exposure.public_surface` 的输入：哪一对变量代表「对外反代」。
///
/// 之前这个判定把 `WEB_BIND_IP` 硬编码在引擎里 —— 把栈的数据写进公共引擎，
/// 换个栈（变量叫 `WEB_BIND` / 没有 web 面）就悄悄不成立。
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PublicSurface {
    /// 绑定地址变量（`0.0.0.0` / `::` = 全部网卡）。
    pub bind: String,
    /// 输出里用的人读名；缺省 = 变量名。
    #[serde(default)]
    pub label: Option<String>,
}

impl PublicSurface {
    pub fn label(&self) -> &str {
        self.label.as_deref().unwrap_or(&self.bind)
    }
}

// ── 栈结构：渲染对 / 占位值 / 密钥 / 身份 / 挂载 / public_url / TLS ──────────

/// 渲染产物 ↔ 值文件（或模板）。产物 mtime 早于来源 = 改了值没重渲。
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RenderPair {
    pub code: String,
    pub rendered: String,
    pub source: String,
}

/// 文件缺失时的处理方式。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Missing {
    /// 未生成（例如尚未 localize）：不报。
    #[default]
    Skip,
    /// 该有但没有：WARN。
    Warn,
    /// 缺了就会坏：FAIL。
    Fail,
}

/// 不该对其他用户开放的文件（含口令 / token）。
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SecretFile {
    pub path: String,
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub missing: Missing,
    /// 命中（缺文件 / world 位）时是否阻断部署。安全类问题通常阻断；配置文件仅提示。
    #[serde(default = "yes")]
    pub blocking: bool,
}

impl SecretFile {
    pub fn label(&self) -> &str {
        if self.label.is_empty() {
            &self.path
        } else {
            &self.label
        }
    }
}

/// 站点身份材料。
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IdentityFile {
    pub path: String,
    #[serde(default)]
    pub label: String,
    /// 缺失是否阻断部署：叶证书/私钥/信任根会直接坏；CA 私钥与 CA-G 只影响以后的操作。
    #[serde(default = "yes")]
    pub blocking: bool,
}

impl IdentityFile {
    pub fn label(&self) -> &str {
        if self.label.is_empty() {
            &self.path
        } else {
            &self.label
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MountKind {
    File,
    Dir,
    /// 宿主 socket（由 docker 守护进程创建）：落点不存在是正常的，不判存在性。
    Socket,
}

/// compose bind 挂载 ↔ 变量 ↔ 实际落点。
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MountSpec {
    /// compose 里**字面**出现的源（含 `${VAR}`），例如 `${CENTER_CONFIG_DIR}/wist-center.toml`。
    pub source: String,
    /// 容器内目标路径。
    pub target: String,
    /// localize 实际写入 / 创建的宿主路径（相对栈根）。
    pub expected_host: String,
    #[serde(default = "default_mount_kind")]
    pub kind: MountKind,
}

fn default_mount_kind() -> MountKind {
    MountKind::Dir
}

/// 现场态 `public_url`：声明（只写 `${VAR}`）、值（`.env`）、主配置（不得重复定义）。
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PublicUrlSpec {
    pub main_config: String,
    pub declaration: String,
    pub env: String,
    pub env_var: String,
    pub port_var: String,
    #[serde(default)]
    pub default_port: Option<String>,
    /// 期望 URL 用的域名变量（通常是网关面域名）。
    pub host_var: String,
}

/// 数据库建表脚本（`db-schema` 每次 start 都读它）。
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Database {
    pub initdb: String,
}

/// TLS 面：叶证书在哪、从哪个配置键读。
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Tls {
    /// 固定路径（相对栈根）。与 `cert_from` 二选一。
    #[serde(default)]
    pub cert: Option<String>,
    /// 从渲染出来的配置里读证书路径（现场改过配置也跟得上）。
    #[serde(default)]
    pub cert_from: Option<CertFrom>,
    /// 相对路径的候选模板（`{}` = 配置里的原值，`{rest}` = 去掉开头 `identity/`）。
    #[serde(default)]
    pub search: Vec<String>,
    /// 重签提示（各栈签发脚本不同）。
    #[serde(default)]
    pub hint: Option<String>,
}

impl Tls {
    /// 证书是固定的还是从配置读的（两者都没写 = 这条判据不跑）。
    pub fn configured(&self) -> bool {
        self.cert.is_some() || self.cert_from.is_some()
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CertFrom {
    /// 相对栈根的配置文件。
    pub file: String,
    /// 段名（`None` = 文档根也试）。
    #[serde(default)]
    pub section: Option<String>,
    pub key: String,
}

/// 前置条件：需要哪些命令 / 要不要探 docker。
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Prereq {
    /// 必须能在 PATH 找到的命令（空 = 不判）。
    #[serde(default)]
    pub commands: Vec<String>,
    /// 任选其一即可的分组，例如 `[[sha256sum, shasum]]`（每组至少存在一样）。
    #[serde(default)]
    pub any_of: Vec<Vec<String>>,
    /// 要不要判 compose 的 bind 挂载与容器 gid 是否对得上（`gops sys perms` 那一套）。
    #[serde(default)]
    pub container_gid: bool,
}

// ── 契约本体 ────────────────────────────────────────────────────────────────

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Schema {
    pub version: u32,

    // ── 栈结构（原 `Profile` 的字段，现在全是数据）─────────────────────────
    /// 包名 / compose 项目名回落值。
    #[serde(default)]
    pub project_fallback: Option<String>,
    /// 渲染产物 ↔ 值文件。
    #[serde(default)]
    pub render_pairs: Vec<RenderPair>,
    /// 渲染产物里不该出现占位值的文件。
    #[serde(default)]
    pub placeholder_files: Vec<String>,
    /// 占位值模式；空 = 用 [`PLACEHOLDER_PATTERNS`]。
    #[serde(default)]
    pub placeholder_patterns: Vec<String>,
    /// 含凭据、不该对其他用户开放的文件。
    #[serde(default)]
    pub secret_files: Vec<SecretFile>,
    /// 私钥扫描的根目录（按内容识别）。
    #[serde(default)]
    pub private_key_roots: Vec<String>,
    /// 站点身份材料（证书 / 私钥 / CA）。
    #[serde(default)]
    pub identity_files: Vec<IdentityFile>,
    /// compose bind 挂载 ↔ 变量 ↔ 落点。
    #[serde(default)]
    pub mounts: Vec<MountSpec>,
    /// 数据库建表脚本。
    #[serde(default)]
    pub database: Option<Database>,
    /// 现场态 `public_url`。
    #[serde(default)]
    pub public_url: Option<PublicUrlSpec>,
    /// TLS 面。
    #[serde(default)]
    pub tls: Option<Tls>,
    /// 前置条件。
    #[serde(default)]
    pub prereq: Prereq,

    // ── 变量契约 ────────────────────────────────────────────────────────
    #[serde(default)]
    pub site_required: BTreeMap<String, Vec<String>>,
    #[serde(default)]
    pub default_secret: BTreeMap<String, Vec<String>>,
    #[serde(default)]
    pub retired: BTreeMap<String, Retired>,
    #[serde(default)]
    pub relations: Vec<Relation>,
    /// 宿主端口冲突判据用的「面」清单。
    #[serde(default)]
    pub faces: Vec<Face>,
    /// 对外域名（解析不到 = 对端连不上）。
    ///
    /// **域名清单只在这里写一份** —— 端口冲突看 `faces`，SAN 覆盖与占位值看这里，
    /// 别在 Rust 常量里再抄一遍（两份必然分叉）。
    #[serde(default)]
    pub domains: Vec<DomainEntry>,
    /// cred 接入材料（`cred_role_any` 谓词读它）；没有 cred 的栈不写。
    #[serde(default)]
    pub cred_toml: Option<String>,
    /// `cred.toml` **没写 `roles` 键**时，验证方运行期的默认角色。
    ///
    /// 运行期默认值是各服务自己定的（center 0.41+ = `admin` + `api`），共享引擎猜不出来；
    /// 所以由栈在契约里声明。不写 = 文件里没有 `roles` 就按失败报（不默默放行）。
    /// 显式写 `roles = []` **不**走这个回落 —— 那是“一个角色都不认”的真实配置。
    #[serde(default)]
    pub cred_role_defaults: Vec<String>,
    /// 反向代理面：`bind` 绑全部网卡 ⇒ 管理面 API 被反代到公网（`exposure.public_surface`）。
    /// 没写就不判（没有这个概念的行为）。
    #[serde(default)]
    pub public_surface: Option<PublicSurface>,
    /// 模板里可以引用、但**不在**变量表里的键（现场态 / 密钥类），显式豁免。
    #[serde(default)]
    pub not_stack_vars: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Retired {
    pub since: String,
    #[serde(default)]
    pub renamed_to: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Relation {
    pub id: String,
    #[serde(default)]
    pub message: String,
    pub when: Cond,
    #[serde(default)]
    pub unless: Option<Cond>,
    pub require: Require,
}

/// 触发条件：`var` 非空；给了 `equals` 就要求等于该值。
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Cond {
    pub var: String,
    #[serde(default)]
    pub equals: Option<String>,
}

/// 固定谓词集合 —— 刻意不做表达式求值（多了就变成第二门配置语言）。
/// 列出的谓词**全部**要成立；不写的不管。
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Require {
    /// 每个都必须非空。
    #[serde(default)]
    pub var_present: Vec<String>,
    /// 至少一个非空。
    #[serde(default)]
    pub one_of_present: Vec<String>,
    /// 每个都等于给定值。
    #[serde(default)]
    pub var_equals: BTreeMap<String, String>,
    /// 每个相对栈根的路径都必须存在。
    #[serde(default)]
    pub files: Vec<String>,
    /// `cred_toml` 的 roles 至少含其一（旧名常与主名并列）。
    #[serde(default)]
    pub cred_role_any: Vec<String>,
}

impl Schema {
    /// 必须进叶证书 SAN 的域名。
    pub fn san_domains(&self) -> impl Iterator<Item = &DomainEntry> {
        self.domains.iter().filter(|entry| entry.san())
    }

    /// 占位值模式（没有就回落到内置那几条）。
    pub fn placeholders(&self) -> Vec<&str> {
        if self.placeholder_patterns.is_empty() {
            PLACEHOLDER_PATTERNS.to_vec()
        } else {
            self.placeholder_patterns
                .iter()
                .map(String::as_str)
                .collect()
        }
    }
}

pub fn load(stack: &Stack) -> Result<Schema, String> {
    let path = stack.at(SCHEMA);
    let text =
        fs::read_to_string(&path).map_err(|err| format!("读不到 {}：{err}", path.display()))?;
    let schema: Schema =
        serde_yaml::from_str(&text).map_err(|err| format!("{} 解析失败：{err}", path.display()))?;
    if schema.version != 1 {
        return Err(format!(
            "{} 的 version={} 不认识（本版本只认 1）",
            path.display(),
            schema.version
        ));
    }
    Ok(schema)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(yaml: &str) -> Schema {
        serde_yaml::from_str(yaml).expect("schema 应当能解析")
    }

    #[test]
    fn domains_accept_both_plain_and_structured_forms() {
        let schema = parse("version: 1\ndomains: [WEB_DOMAIN, CENTER_API_DOMAIN]\nfaces: []\n");
        assert_eq!(schema.domains.len(), 2);
        assert_eq!(schema.domains[0].var(), "WEB_DOMAIN");
        assert!(schema.domains[0].san());
        assert!(schema.domains[0].derive().is_none());

        let schema = parse(
            "\
version: 1
faces: []
domains:
  - { label: 网关面, var: API_DOMAIN, derive: { from: WEB_DOMAIN, pattern: 'api.{}' } }
  - { label: 开放面, var: OPEN_DOMAIN, san: false }
  - GIT_PROXY_DOMAIN
",
        );
        assert_eq!(schema.domains[0].label(), "网关面");
        let derive = schema.domains[0].derive().expect("derive 应当解析出来");
        assert_eq!(derive.from, "WEB_DOMAIN");
        assert_eq!(derive.pattern, "api.{}");
        assert!(!schema.domains[1].san());
        assert_eq!(schema.domains[2].var(), "GIT_PROXY_DOMAIN");

        let san: Vec<&str> = schema.san_domains().map(|entry| entry.var()).collect();
        assert_eq!(san, ["API_DOMAIN", "GIT_PROXY_DOMAIN"]);
    }

    #[test]
    fn typo_in_domain_spec_is_rejected_not_ignored() {
        // `sannd` 拼错必须报错：静默当成默认 `san: true` 等于规则被吃掉。
        let err = serde_yaml::from_str::<Schema>(
            "version: 1\nfaces: []\ndomains:\n  - { var: A_DOMAIN, sannd: false }\n",
        )
        .expect_err("拼错的字段必须拒");
        assert!(err.to_string().contains("sannd") || err.to_string().contains("unknown"));
    }

    #[test]
    fn domain_spec_without_var_names_the_missing_field() {
        // `domains` 条目最常错的两种就是：少写 `var`、把 `var` 写成字符串以外的形式。
        let err =
            serde_yaml::from_str::<Schema>("version: 1\nfaces: []\ndomains:\n  - { san: false }\n")
                .expect_err("缺 var 必须拒");
        assert!(err.to_string().contains("var"), "{err}");

        let err = serde_yaml::from_str::<Schema>("version: 1\nfaces: []\ndomains:\n  - 42\n")
            .expect_err("既不是字符串也不是映射的条目必须拒");
        assert!(err.to_string().contains("domains 条目"), "{err}");
    }

    #[test]
    fn san_domains_is_empty_without_a_domain_list() {
        let schema = parse("version: 1\nfaces: []\n");
        assert!(schema.domains.is_empty());
        assert_eq!(schema.san_domains().count(), 0);
    }

    #[test]
    fn load_rejects_an_unknown_schema_version() {
        let dir = std::env::temp_dir().join(format!("wist-core-schema-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("sys/setting")).expect("mkdir");
        std::fs::write(dir.join(SCHEMA), "version: 2\nfaces: []\n").expect("write");
        let err = load(&Stack::new(&dir)).expect_err("不认识的 version 必须拒");
        assert!(err.contains("version=2"), "{err}");

        // 缺文件 / YAML 坏了也不能“静默当成空契约”。
        let missing = Stack::new(std::env::temp_dir().join("wist-core-schema-none"));
        assert!(load(&missing).is_err());
    }

    // ── 栈结构（原 `Profile`） ────────────────────────────────────────

    #[test]
    fn stack_structure_sections_parse() {
        let schema = parse(
            "\
version: 1
project_fallback: demo-stack
render_pairs:
  - { code: render.freshness.web, rendered: configs/web/nginx.conf, source: configs/web/nginx.value.json }
placeholder_files: [configs/web/nginx.conf]
secret_files:
  - { path: .wist/sec-value.yml, label: 栈根密钥 }
private_key_roots: [identity]
identity_files:
  - { path: identity/ca.pem, blocking: false }
mounts:
  - { source: '${WEB_CONF}', target: /etc/nginx/nginx.conf, expected_host: configs/web/nginx.conf, kind: file }
database: { initdb: sys/db/initdb/01_schema.sql }
public_url:
  main_config: configs/center/wist-center.toml
  declaration: identity/center/wist-center-pub.toml
  env: identity/center/.env
  env_var: CENTER_PUBLIC_URL
  port_var: CENTER_API_HOST_PORT
  host_var: API_WGC_DOMAIN
tls: { cert: identity/center/server.crt, hint: 跑一次 localize }
prereq: { commands: [bash, openssl], any_of: [[sha256sum, shasum]] }
",
        );
        assert_eq!(schema.project_fallback.as_deref(), Some("demo-stack"));
        assert_eq!(schema.render_pairs.len(), 1);
        assert_eq!(schema.render_pairs[0].code, "render.freshness.web");
        // `missing` / `blocking` 有缺省：写法可以很短。
        assert_eq!(schema.secret_files[0].missing, Missing::Skip);
        assert!(schema.secret_files[0].blocking);
        assert!(!schema.identity_files[0].blocking);
        assert_eq!(schema.mounts[0].kind, MountKind::File);
        assert_eq!(
            schema.database.as_ref().map(|db| db.initdb.as_str()),
            Some("sys/db/initdb/01_schema.sql")
        );
        assert!(schema.tls.as_ref().is_some_and(Tls::configured));
        assert_eq!(schema.prereq.commands, ["bash", "openssl"]);
        assert!(schema.prereq.any_of.iter().any(|group| group.len() == 2));
        assert!(!schema.prereq.container_gid, "没写就是关");
    }

    #[test]
    fn unknown_stack_structure_keys_are_rejected() {
        // 「路径写错」在 YAML 里表现为拼错字段名 —— 静默忽略等于那条规则不存在。
        let err = serde_yaml::from_str::<Schema>("version: 1\nrender_pair: []\n")
            .expect_err("拼错必须拒");
        assert!(err.to_string().contains("render_pair"), "{err}");
    }

    #[test]
    fn missing_with_an_unknown_word_is_rejected() {
        let err = serde_yaml::from_str::<Schema>(
            "version: 1\nsecret_files:\n  - { path: a, missing: failure }\n",
        )
        .expect_err("missing 只认 skip/warn/fail");
        assert!(err.to_string().contains("failure"), "{err}");
    }
}
