//! Codex 与 Claude Code 命令行的 npm 全局安装；只在 agent 子命令中探测或调用 npm。
use crate::{storage, Agent};
use anyhow::{bail, Context, Result};
use std::path::{Path, PathBuf};

/// 注入 npm 执行，测试只能替换执行器，不向正式程序添加测试入口。
pub trait Npm {
    fn run(&self, args: &[&str]) -> Result<String>;
}
pub struct SystemNpm;
impl Npm for SystemNpm {
    fn run(&self, args: &[&str]) -> Result<String> {
        let program = if cfg!(windows) { "npm.cmd" } else { "npm" };
        let output = std::process::Command::new(program)
            .args(args)
            .output()
            .context("运行 npm 失败，请确认已安装 Node.js")?;
        if !output.status.success() {
            bail!(
                "npm {} 执行失败：{}",
                args.first().unwrap_or(&""),
                String::from_utf8_lossy(&output.stderr).trim()
            );
        }
        Ok(String::from_utf8(output.stdout)?.trim().into())
    }
}

fn package(agent: Agent) -> &'static str {
    match agent {
        Agent::Codex => "@openai/codex",
        Agent::Claude => "@anthropic-ai/claude-code",
    }
}

/// 已安装版本；未安装时为 None。
pub fn installed(npm: &dyn Npm, agent: Agent) -> Result<Option<String>> {
    let root = npm.run(&["root", "-g"])?;
    if root.is_empty() {
        bail!("npm root -g 返回空目录");
    }
    let path = Path::new(&root).join(package(agent)).join("package.json");
    let Some(bytes) =
        storage::read(&path).with_context(|| format!("读取已安装包 {}", path.display()))?
    else {
        return Ok(None);
    };
    let metadata: serde_json::Value = serde_json::from_slice(&bytes)
        .with_context(|| format!("解析已安装包 {}", package(agent)))?;
    Ok(metadata["version"].as_str().map(str::to_owned))
}

/// npm 上的最新正式版本。
pub fn latest(npm: &dyn Npm, agent: Agent) -> Result<String> {
    let version = npm.run(&["view", package(agent), "version"])?;
    if version.is_empty() {
        bail!("npm 未返回 {} 版本", agent.label());
    }
    Ok(version)
}

/// 已装版本不低于最新版本；版本号无法解析时视为满足，避免误改用户安装。
pub fn up_to_date(installed: &str, latest: &str) -> bool {
    compare_versions(installed, latest).is_none_or(|o| !o.is_lt())
}

/// 安装或更新到最新版本，返回结果说明。
pub fn install(npm: &dyn Npm, agent: Agent) -> Result<String> {
    let latest = latest(npm, agent)?;
    match installed(npm, agent)? {
        Some(v) if up_to_date(&v, &latest) => Ok(format!("{} {v} 已是最新", agent.label())),
        current => {
            npm.run(&["install", "-g", &format!("{}@{latest}", package(agent))])?;
            Ok(match current {
                Some(v) => format!("{} 已从 {v} 更新到 {latest}", agent.label()),
                None => format!("{} 已安装 {latest}", agent.label()),
            })
        }
    }
}

/// 卸载命令行；purge 时同时删除客户端配置目录（含账号凭据）。
pub fn uninstall(npm: &dyn Npm, agent: Agent, purge: Option<&PathBuf>) -> Result<()> {
    npm.run(&["uninstall", "-g", package(agent)])?;
    if let Some(root) = purge {
        let meta = match std::fs::symlink_metadata(root) {
            Ok(meta) => meta,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e.into()),
        };
        if !meta.is_dir() {
            bail!("{} 是链接或普通文件，未删除", root.display());
        }
        std::fs::remove_dir_all(root).with_context(|| format!("删除 {}", root.display()))?;
    }
    Ok(())
}

/// 支持 v 前缀、预发布标识与构建元数据；无法解析时返回 None。
pub(crate) fn compare_versions(a: &str, b: &str) -> Option<std::cmp::Ordering> {
    fn parse(v: &str) -> Option<([i64; 3], Vec<&str>)> {
        let v = v
            .trim()
            .strip_prefix('v')
            .unwrap_or(v.trim())
            .split('+')
            .next()?;
        let (core, pre) = v
            .split_once('-')
            .map(|(a, b)| (a, b.split('.').collect::<Vec<_>>()))
            .unwrap_or((v, vec![]));
        let numbers = core
            .split('.')
            .map(|s| s.parse::<i64>().ok().filter(|n| *n >= 0))
            .collect::<Option<Vec<_>>>()?;
        if numbers.len() != 3 || pre.iter().any(|p| p.is_empty()) {
            return None;
        }
        Some((numbers.try_into().ok()?, pre))
    }
    let (ac, ap) = parse(a)?;
    let (bc, bp) = parse(b)?;
    let core = ac.cmp(&bc);
    if !core.is_eq() {
        return Some(core);
    }
    if ap.is_empty() || bp.is_empty() {
        return Some(ap.is_empty().cmp(&bp.is_empty()));
    }
    for (a, b) in ap.iter().zip(&bp) {
        let cmp = match (a.parse::<i64>(), b.parse::<i64>()) {
            (Ok(a), Ok(b)) => a.cmp(&b),
            (Ok(_), Err(_)) => std::cmp::Ordering::Less,
            (Err(_), Ok(_)) => std::cmp::Ordering::Greater,
            _ => a.cmp(b),
        };
        if !cmp.is_eq() {
            return Some(cmp);
        }
    }
    Some(ap.len().cmp(&bp.len()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{cell::RefCell, fs};
    struct Fake {
        root: PathBuf,
        latest: &'static str,
        calls: RefCell<Vec<String>>,
    }
    impl Npm for Fake {
        fn run(&self, args: &[&str]) -> Result<String> {
            self.calls.borrow_mut().push(args.join(" "));
            Ok(match args[0] {
                "root" => self.root.to_string_lossy().into_owned(),
                "view" => self.latest.into(),
                _ => String::new(),
            })
        }
    }
    fn fake(root: &Path, installed: Option<&str>, latest: &'static str) -> Fake {
        if let Some(v) = installed {
            let dir = root.join(package(Agent::Codex));
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join("package.json"), format!(r#"{{"version":"{v}"}}"#)).unwrap();
        }
        Fake {
            root: root.into(),
            latest,
            calls: RefCell::default(),
        }
    }
    #[test]
    fn install_updates_only_when_missing_or_older() {
        for (current, latest, changes) in [
            (None, "1.2.0", true),
            (Some("1.1.9"), "1.2.0", true),
            (Some("1.2.0"), "1.2.0", false),
            (Some("1.3.0-alpha.1"), "1.2.0", false),
            (Some("custom-build"), "1.2.0", false),
        ] {
            let d = tempfile::tempdir().unwrap();
            let npm = fake(d.path(), current, latest);
            install(&npm, Agent::Codex).unwrap();
            let ran = npm.calls.borrow().iter().any(|c| c.starts_with("install"));
            assert_eq!(ran, changes, "{current:?}");
            if changes {
                assert!(npm
                    .calls
                    .borrow()
                    .contains(&format!("install -g @openai/codex@{latest}")));
            }
        }
    }
    #[test]
    fn uninstall_keeps_config_unless_purged() {
        let d = tempfile::tempdir().unwrap();
        let config = d.path().join("codex");
        fs::create_dir_all(config.join("sessions")).unwrap();
        let npm = fake(d.path(), Some("1.0.0"), "1.0.0");
        uninstall(&npm, Agent::Codex, None).unwrap();
        assert!(config.is_dir());
        uninstall(&npm, Agent::Codex, Some(&config)).unwrap();
        assert!(!config.exists());
        uninstall(&npm, Agent::Codex, Some(&config)).unwrap();
    }
    #[test]
    fn versions_follow_semver_precedence() {
        for (a, b, ok) in [
            ("v1.10.0", "1.9.9", true),
            ("1.0.0-alpha.9", "1.0.0-alpha.10", false),
            ("1.0.0-beta", "1.0.0", false),
            ("1.0.0+build", "1.0.0", true),
        ] {
            assert_eq!(up_to_date(a, b), ok, "{a} {b}");
        }
    }
}
