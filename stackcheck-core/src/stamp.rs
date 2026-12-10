//! 部署指纹的**体检**判据（`stamp.matches` / `stamp.applied`）。
//!
//! 分工：
//! - `scripts/deploy-stamp.sh` 是**唯一的写入口与算法**（文件表 + sha256 + `.env` 排除规则）。
//!   这里不重新实现一遍摘要 —— 两边各写一份，迟早分叉，而「分叉的指纹」比没有指纹更坏：
//!   它会把「一致」误报成「不一致」，然后所有人学会忽略它。
//! - 本模块只回答两个问题：
//!   1. **磁盘跟指纹一致吗**（= localize 之后有没有人改过现场）→ 直接调那个脚本的 `check`；
//!   2. **容器跑的是这一版吗**（= 指纹写完之后有没有真的重启）→ 比对 `StartedAt` 与指纹 `at`。
//!
//! 闸门模式（`--gate`，即 localize 末尾）与 `flow diagnose` 的第二轮**刻意跳过本组**：
//! 前者那一刻刚重渲完、⑥ 才写指纹，指纹必然「过期」；后者由第一轮 `--only stamp` 报过。
//! `check-stack.sh --gate` / `flow diagnose` 会置 `WIST_STACKCHECK_SKIP_STAMP=1`。

use std::fs;
use std::process::Command;

use crate::{Finding, Stack};

const SCRIPT: &str = "scripts/deploy-stamp.sh";
const STAMP_FILE: &str = ".run/deploy.json";

/// 跳过 `stamp.*` 的开关。两个调用方会置它：
/// - `check-stack.sh --gate`（localize 末尾：刚重渲，指纹必然过期）；
/// - `flow diagnose` 的第二轮（第一轮已用 `--only stamp` 报过，不重复刷 code）。
pub const SKIP_ENV: &str = "WIST_STACKCHECK_SKIP_STAMP";

pub fn skipped() -> bool {
    std::env::var(SKIP_ENV)
        .map(|value| value == "1")
        .unwrap_or(false)
}

pub fn group(stack: &Stack) -> Vec<Finding> {
    vec![matches(stack), applied(stack)]
}

/// `stamp.matches`：磁盘与指纹是否一致。
fn matches(stack: &Stack) -> Finding {
    const CODE: &str = "stamp.matches";
    let script = stack.at(SCRIPT);
    if !script.is_file() {
        return Finding::warn(
            CODE,
            "没有部署指纹脚本，跳过",
            format!("缺 {SCRIPT}（本仓应始终带它）"),
        );
    }
    let output = Command::new("bash")
        .arg(&script)
        .arg("check")
        .env("WIST_DEPLOY_ROOT", &stack.root)
        .output();
    let output = match output {
        Ok(output) => output,
        Err(err) => {
            return Finding::warn(CODE, "执行不了指纹校验", err.to_string());
        }
    };
    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
    if output.status.success() {
        return Finding::ok(CODE, stdout.clone(), "localize 之后现场没有改动");
    }
    Finding::fail(
        CODE,
        "localize 之后现场被改过",
        if stderr.is_empty() { stdout } else { stderr },
    )
    .with_hint("要么撤销改动，要么重跑 `gops sys localize`（它会重渲并重写指纹）")
}

/// `stamp.applied`：**内容变过之后**，容器有没有重启。
///
/// 只看 `changed_at`（指纹里内容**真正变过**的时间点），不看 `at`：每次 localize 都会刷新 `at`，
/// 而重渲出来的内容可能一模一样 —— 拿 `at` 判会把无聊的重渲误报成「需要重启」。
/// 首次写指纹（没有 `changed_at`）不判：刚引入指纹的现场不该立刻挂一条无从消除的告警。
fn applied(stack: &Stack) -> Finding {
    const CODE: &str = "stamp.applied";

    let changed_at = match field(stack, "changed_at") {
        Some(value) => value,
        None if stamp_file_exists(stack) => {
            return Finding::ok(
                CODE,
                "内容自上次指纹以来没有变过",
                "只有内容真的变了，才需要重启",
            );
        }
        None => {
            return Finding::warn(
                CODE,
                "没有部署指纹，跳过",
                format!("缺 {STAMP_FILE}：这台机器还没跑过新版 localize"),
            );
        }
    };

    let ids = match docker(&[
        "ps",
        "-q",
        "--filter",
        &format!(
            "label=com.docker.compose.project.working_dir={}",
            stack.root.display()
        ),
    ]) {
        Ok(ids) => ids,
        Err(err) => {
            return Finding::warn(CODE, "docker 不可用，跳过", err);
        }
    };
    if ids.trim().is_empty() {
        return Finding::ok(CODE, "栈未运行，跳过", "");
    }

    let mut args: Vec<String> = vec!["inspect".into(), "--format".into()];
    args.push("{{.Name}}|{{.State.StartedAt}}".into());
    args.extend(ids.split_whitespace().map(str::to_string));
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let started = match docker(&refs) {
        Ok(text) => text,
        Err(err) => return Finding::warn(CODE, "读不到容器启动时间", err),
    };

    let mut stale: Vec<String> = Vec::new();
    for line in started.lines() {
        let Some((name, at_started)) = line.split_once('|') else {
            continue;
        };
        // 两边都是 UTC ISO-8601（`YYYY-MM-DDTHH:MM:SS…Z`）：取到秒的 19 位前缀，
        // 字符串序即时间序，不引入时间库。
        let (Some(stamp_at), Some(container_at)) =
            (iso_seconds(&changed_at), iso_seconds(at_started))
        else {
            continue;
        };
        if container_at < stamp_at {
            stale.push(format!(
                "{}（启动于 {container_at}，内容变于 {stamp_at}）",
                name.trim_start_matches('/')
            ));
        }
    }

    if stale.is_empty() {
        return Finding::ok(
            CODE,
            "容器都在内容变更之后启动",
            format!("变更于 {changed_at}"),
        );
    }
    Finding::warn(
        CODE,
        format!("{} 个容器跑的还是变更前的配置", stale.len()),
        stale.join("\n        "),
    )
    .with_hint(
        "改过配置就要重启：`gops run stop && gops run start`（只 `start` 不会重启未变更的容器）",
    )
}

fn stamp_file_exists(stack: &Stack) -> bool {
    stack.at(STAMP_FILE).is_file()
}

/// 从 `deploy.json` 取一个顶层字符串字段（机器写的固定形状，只认这一行）。
fn field(stack: &Stack, key: &str) -> Option<String> {
    let text = fs::read_to_string(stack.at(STAMP_FILE)).ok()?;
    let prefix = format!("\"{key}\":");
    for line in text.lines() {
        let trimmed = line.trim();
        let Some(rest) = trimmed.strip_prefix(&prefix) else {
            continue;
        };
        let value = rest.trim().trim_end_matches(',').trim();
        let value = value.trim_matches('"');
        if !value.is_empty() && value != "null" {
            return Some(value.to_string());
        }
    }
    None
}

fn iso_seconds(value: &str) -> Option<&str> {
    let head = value.get(..19)?;
    // 粗校验：`YYYY-MM-DDTHH:MM:SS`，避免把别的东西当时间比。
    let bytes = head.as_bytes();
    (bytes.len() == 19
        && bytes[4] == b'-'
        && bytes[7] == b'-'
        && (bytes[10] == b'T' || bytes[10] == b' ')
        && bytes[13] == b':'
        && bytes[16] == b':')
        .then_some(head)
}

fn docker(args: &[&str]) -> Result<String, String> {
    let output = Command::new("docker")
        .args(args)
        .output()
        .map_err(|err| format!("docker {}：{err}", args.first().copied().unwrap_or("")))?;
    if !output.status.success() {
        return Err(format!(
            "docker {} 失败：{}",
            args.first().copied().unwrap_or(""),
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout).to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn iso_prefix_is_compared_lexicographically() {
        assert_eq!(
            iso_seconds("2026-12-10T03:41:39.123456789Z"),
            Some("2026-12-10T03:41:39")
        );
        assert!(iso_seconds("2026-12-10T03:41:40.9Z") > iso_seconds("2026-12-10T03:41:39Z"));
        assert!(iso_seconds("2026-12-10T03:41:38.9Z") < iso_seconds("2026-12-10T03:41:39Z"));
        assert_eq!(iso_seconds("not-a-time"), None);
    }

    #[test]
    fn reads_fields_from_the_stamp_file() {
        let dir = std::env::temp_dir().join(format!("wist-stamp-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join(".run")).expect("mkdir");
        fs::write(
            dir.join(".run/deploy.json"),
            "{\n  \"schema\": 1,\n  \"stamp\": \"x\",\n  \"at\": \"2026-12-10T03:41:39Z\",\n  \"changed_at\": null,\n  \"files\": {}\n}\n",
        )
        .expect("write");
        let stack = Stack::new(&dir);
        assert_eq!(field(&stack, "at").as_deref(), Some("2026-12-10T03:41:39Z"));
        // `null` = 没有变更点（首次指纹），不是字符串 "null"。
        assert_eq!(field(&stack, "changed_at"), None);
    }

    #[test]
    fn missing_stamp_is_a_warning_not_a_failure() {
        let dir = std::env::temp_dir().join(format!("wist-stamp-missing-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("mkdir");
        let finding = applied(&Stack::new(&dir));
        assert_eq!(finding.status, crate::Status::Warn);
        assert!(!finding.blocking);
    }
}
