//! 变量契约（`sys/setting/schema.yml`）：**判据数据**，每个栈一份。
//!
//! 设计：判据的**逻辑**在 [`crate::values`] / [`crate::net`]，**数据**在这里 ——
//! 所以同一个引擎能给 center / gateway / ingest 各用一份 schema，而不必各抄一遍代码。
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

fn yes() -> bool {
    true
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

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Schema {
    pub version: u32,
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
    /// 别在 `StackProfile` 的 Rust 常量里再抄一遍（两份必然分叉）。
    #[serde(default)]
    pub domains: Vec<DomainEntry>,
    /// cred 接入材料（`cred_role_any` 谓词读它）；没有 cred 的栈不写。
    #[serde(default)]
    pub cred_toml: Option<String>,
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
}
