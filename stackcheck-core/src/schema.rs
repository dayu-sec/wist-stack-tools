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
    #[serde(default)]
    pub domains: Vec<String>,
    /// cred 接入材料（`cred_role_any` 谓词读它）；没有 cred 的栈不写。
    #[serde(default)]
    pub cred_toml: Option<String>,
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
