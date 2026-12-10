//! 端口与域名的一致性判据（`port.unique` / `dns.face`）。
//!
//! 「哪个变量是哪个面的绑定、哪个是域名」由 [`crate::schema`] 的数据决定，
//! 所以同一份逻辑能给 center / gateway / ingest 各用一份 schema。
//!
//! - `port.unique`：**静态**判据，默认就跑。两个面抢同一个宿主端口在 compose 里不会报错，
//!   只会有一个面起不来或悄悄被覆盖；绑定到**不同网卡**的同端口是合法的，必须分开看。
//! - `dns.face`：**要网络**，由调用方决定何时跑（`gx run diagnose` 单独一轮）。
//!   判据只有一条：**能不能解析**。解析到哪个 IP 对不对，栈内部判不了 ——
//!   现场可能是 NAT / 负载均衡 / 多网卡，那种「看起来不对其实对」的告警会让人学会忽略它。

use std::collections::BTreeMap;
use std::net::ToSocketAddrs;

use crate::checks::Vars;
use crate::schema::{self, Schema};
use crate::values::{SiteValues, effective};
use crate::{Finding, Stack};

/// `port.unique`：同一个宿主端口被多个面占用（且绑定会撞）。
///
/// 取值用与 `values.*` 同一个**生效值**（现场值文件优先，其次 `.env`/默认值）：
/// 改完 `values` 还没 localize 时，不能一半判据看新值、一半看旧值。
pub fn port_unique(stack: &Stack, vars: &Vars) -> Finding {
    const CODE: &str = "port.unique";
    let schema = match schema::load(stack) {
        Ok(schema) => schema,
        Err(err) => return Finding::warn(CODE, "变量契约读不到，跳过", err),
    };
    let site = SiteValues::load(stack);

    let mut by_port: BTreeMap<String, Vec<(String, String)>> = BTreeMap::new();
    for face in &schema.faces {
        let Some(port) = effective(vars, &site, &face.port) else {
            continue;
        };
        // 绑定缺省按「全部网卡」算：compose 里 `${空}:port:port` 本来就起不来，
        // 这种配置在别处会被拦；这里取保守值，避免漏报端口冲突。
        let bind = face
            .bind
            .as_deref()
            .and_then(|var| effective(vars, &site, var))
            .unwrap_or("0.0.0.0")
            .to_string();
        by_port
            .entry(port.to_string())
            .or_default()
            .push((face.label.clone(), bind));
    }

    let mut conflicts = Vec::new();
    for (port, users) in &by_port {
        if users.len() < 2 {
            continue;
        }
        for (index, (label_a, bind_a)) in users.iter().enumerate() {
            for (label_b, bind_b) in users.iter().skip(index + 1) {
                if bind_a == bind_b || is_any_addr(bind_a) || is_any_addr(bind_b) {
                    conflicts.push(format!(
                        "{port}：{label_a}（{bind_a}）与 {label_b}（{bind_b}）会撞"
                    ));
                }
            }
        }
    }

    if conflicts.is_empty() {
        return Finding::ok(CODE, format!("{} 个宿主端口，没有冲突", by_port.len()), "");
    }
    Finding::fail(
        CODE,
        format!("{} 组宿主端口冲突", conflicts.len()),
        conflicts.join("\n        "),
    )
    .with_hint("给不同面分配不同 `*_HOST_PORT`（或不同 `*_BIND_IP`）")
}

fn is_any_addr(bind: &str) -> bool {
    matches!(bind, "0.0.0.0" | "::" | "[::]")
}

/// `dns.face`：对外域名能不能解析（解析结果列出来供人对照）。
///
/// 取值与 `values.*` 同口径（现场值优先），见 [`port_unique`]。
pub fn dns_faces(stack: &Stack, vars: &Vars) -> Finding {
    const CODE: &str = "dns.face";
    let schema: Schema = match schema::load(stack) {
        Ok(schema) => schema,
        Err(err) => return Finding::warn(CODE, "变量契约读不到，跳过", err),
    };
    let site = SiteValues::load(stack);

    let mut lines: Vec<String> = Vec::new();
    let mut unresolved: Vec<String> = Vec::new();
    for entry in &schema.domains {
        let var = entry.var();
        let Some(domain) = effective(vars, &site, var) else {
            continue;
        };
        // 只认「主机名」：值里带 scheme / 端口 / 路径的，说明它被当 URL 用了，跳过。
        if domain.contains("://") || domain.contains('/') || domain.contains(':') {
            continue;
        }
        match (domain, 0u16).to_socket_addrs() {
            Ok(addrs) => {
                let mut ips: Vec<String> = addrs.map(|addr| addr.ip().to_string()).collect();
                ips.sort_unstable();
                ips.dedup();
                if ips.is_empty() {
                    unresolved.push(format!("{domain}（{var}）"));
                } else {
                    lines.push(format!("{domain} → {}", ips.join(", ")));
                }
            }
            Err(_) => unresolved.push(format!("{domain}（{var}）")),
        }
    }

    if !unresolved.is_empty() {
        let mut detail = format!(
            "{} 个对外域名解析不到（对端一定连不上）：{}",
            unresolved.len(),
            unresolved.join("，")
        );
        if !lines.is_empty() {
            detail.push_str("\n        其余：");
            detail.push_str(&lines.join("；"));
        }
        return Finding::warn(CODE, "对外域名有解析不到的", detail).with_hint(
            "DNS / `/etc/hosts` 没配？容器内的名字还要能被**对端**解析（cred、第三方、网关）",
        );
    }

    if lines.is_empty() {
        return Finding::ok(CODE, "没有配置对外域名", "");
    }
    Finding::ok(
        CODE,
        format!("{} 个对外域名都能解析", lines.len()),
        lines.join("\n        "),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const SCHEMA: &str = r#"
version: 1
faces:
  - { label: 网关面, bind: CENTER_API_BIND_IP, port: CENTER_API_HOST_PORT }
  - { label: Web, bind: WEB_BIND_IP, port: WEB_HOST_PORT }
domains: [WEB_WGC_DOMAIN]
"#;

    fn stack_with(name: &str) -> Stack {
        let dir = std::env::temp_dir().join(format!("wist-core-net-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("sys/setting")).expect("mkdir");
        std::fs::write(dir.join(schema::SCHEMA), SCHEMA).expect("write");
        Stack::new(&dir)
    }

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

    #[test]
    fn same_port_on_different_interfaces_is_fine() {
        let stack = stack_with("interfaces");
        let vars = vars_of(&[
            ("CENTER_API_BIND_IP", "10.0.0.1"),
            ("CENTER_API_HOST_PORT", "443"),
            ("WEB_BIND_IP", "10.0.0.2"),
            ("WEB_HOST_PORT", "443"),
        ]);
        assert_eq!(port_unique(&stack, &vars).status, crate::Status::Ok);
    }

    #[test]
    fn same_port_with_one_wildcard_bind_conflicts() {
        let stack = stack_with("wildcard");
        let vars = vars_of(&[
            ("CENTER_API_BIND_IP", "10.0.0.1"),
            ("CENTER_API_HOST_PORT", "443"),
            ("WEB_BIND_IP", "0.0.0.0"),
            ("WEB_HOST_PORT", "443"),
        ]);
        let finding = port_unique(&stack, &vars);
        assert_eq!(finding.status, crate::Status::Fail);
        assert!(finding.detail.contains("网关面"), "{}", finding.detail);
        assert!(finding.detail.contains("Web"), "{}", finding.detail);
    }

    #[test]
    fn dns_check_lists_what_it_resolved() {
        let stack = stack_with("dns");
        let vars = vars_of(&[("WEB_WGC_DOMAIN", "localhost")]);
        let finding = dns_faces(&stack, &vars);
        assert_eq!(finding.status, crate::Status::Ok);
        assert!(finding.detail.contains("localhost"), "{}", finding.detail);
    }

    #[test]
    fn dns_check_skips_urls_with_scheme_or_port() {
        let stack = stack_with("dns-url");
        let vars = vars_of(&[("WEB_WGC_DOMAIN", "https://x.test:8443")]);
        let finding = dns_faces(&stack, &vars);
        assert_eq!(finding.status, crate::Status::Ok);
        assert!(finding.detail.is_empty());
    }

    #[test]
    fn three_faces_on_one_port_conflict_pairwise() {
        let dir = std::env::temp_dir().join(format!("wist-core-net-three-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("sys/setting")).expect("mkdir");
        std::fs::write(
            dir.join(schema::SCHEMA),
            "version: 1\nfaces:\n  - { label: A, bind: A_BIND, port: A_PORT }\n  \
             - { label: B, bind: B_BIND, port: B_PORT }\n  \
             - { label: C, bind: C_BIND, port: C_PORT }\n",
        )
        .expect("write");
        let stack = Stack::new(&dir);
        let vars = vars_of(&[
            ("A_BIND", "10.0.0.1"),
            ("A_PORT", "443"),
            ("B_BIND", "10.0.0.1"),
            ("B_PORT", "443"),
            ("C_BIND", "0.0.0.0"),
            ("C_PORT", "443"),
        ]);
        let finding = port_unique(&stack, &vars);
        assert_eq!(finding.status, crate::Status::Fail);
        // 三个面两两都撞：3 组。
        assert!(finding.title.contains('3'), "{}", finding.title);
    }

    #[test]
    fn missing_bind_variable_counts_as_all_interfaces() {
        // 绑定变量没配（或不在变量表里）→ 按保守值 `0.0.0.0` 判，宁可多报不可漏报。
        let stack = stack_with("no-bind");
        let vars = vars_of(&[
            ("CENTER_API_HOST_PORT", "443"),
            ("WEB_BIND_IP", "10.0.0.2"),
            ("WEB_HOST_PORT", "443"),
        ]);
        let finding = port_unique(&stack, &vars);
        assert_eq!(finding.status, crate::Status::Fail, "{finding:#?}");
        assert!(finding.detail.contains("0.0.0.0"), "{}", finding.detail);
    }

    #[test]
    fn port_unique_prefers_the_site_values_over_the_env_snapshot() {
        // 改了 values 但还没 localize：`.env` 里还是旧端口。同一份体检里不能一半看新值、
        // 一半看旧值 —— 否则「把 Web 改成 443」这个冲突要等到下一次 localize 才看得到。
        let stack = stack_with("site-first");
        std::fs::create_dir_all(stack.root.join("values/t")).expect("mkdir");
        std::fs::write(
            stack.root.join("values/t/sys_value.yml"),
            "WEB_HOST_PORT: 443\n",
        )
        .expect("write");
        let vars = vars_of(&[
            ("CENTER_API_BIND_IP", "10.0.0.1"),
            ("CENTER_API_HOST_PORT", "443"),
            ("WEB_BIND_IP", "10.0.0.1"),
            ("WEB_HOST_PORT", "1443"),
        ]);
        let finding = port_unique(&stack, &vars);
        assert_eq!(finding.status, crate::Status::Fail, "{finding:#?}");
        assert!(finding.detail.contains("443"), "{}", finding.detail);
    }

    #[test]
    fn different_ports_never_conflict() {
        let stack = stack_with("distinct");
        let vars = vars_of(&[
            ("CENTER_API_BIND_IP", "0.0.0.0"),
            ("CENTER_API_HOST_PORT", "3100"),
            ("WEB_BIND_IP", "0.0.0.0"),
            ("WEB_HOST_PORT", "1443"),
        ]);
        let finding = port_unique(&stack, &vars);
        assert_eq!(finding.status, crate::Status::Ok, "{finding:#?}");
        assert!(finding.title.contains('2'), "{}", finding.title);
    }
}
