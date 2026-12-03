use crate::{
    config::{json, text},
    launch::cli_executable,
    storage::{Snapshot, CODEX_AUTH, CODEX_CONFIG, CODEX_ENV},
    Agent, Roots,
};
use anyhow::{bail, Context, Result};
use serde::Deserialize;
use serde_json::Value;
use std::{io, path::Path, process::Command};

pub const STALE: &str = "检测到 Codex app-server daemon 正在运行，仍在使用旧凭据或配置。";
pub const INTERRUPTION: &str = "重启会中断 daemon 上正在运行的轮次。";

#[derive(Debug, PartialEq, Eq)]
pub enum RestartOutcome {
    Restarted,
    NotRunning,
}

impl RestartOutcome {
    pub fn message(&self) -> &'static str {
        match self {
            Self::Restarted => "Codex app-server daemon 已重启。",
            Self::NotRunning => "Codex app-server daemon 未运行，无需重启。",
        }
    }
}

pub(crate) fn inputs_changed(before: &Snapshot, after: &Snapshot) -> Result<bool> {
    let config = |bytes| -> Result<Value> { Ok(toml_edit::de::from_str(text(bytes)?)?) };
    // Only the managed proxy block can be written by the Codex save transaction.
    Ok(before[CODEX_ENV] != after[CODEX_ENV]
        || (before[CODEX_AUTH] != after[CODEX_AUTH]
            && json(&before[CODEX_AUTH], "auth.json")? != json(&after[CODEX_AUTH], "auth.json")?)
        || (before[CODEX_CONFIG] != after[CODEX_CONFIG]
            && config(&before[CODEX_CONFIG])? != config(&after[CODEX_CONFIG])?))
}

#[derive(Deserialize)]
struct Lifecycle {
    status: String,
    backend: Option<String>,
}

// An absent control socket also lets isolated saves and ordinary installations skip Codex.
// Probe any existing socket with the official command to exclude stale files and unmanaged servers.
fn lifecycle(home: &Path, action: &str) -> Result<Option<Lifecycle>> {
    let mut command = Command::new(cli_executable(Agent::Codex));
    command
        .args(["app-server", "daemon", action])
        .env("CODEX_HOME", home);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x08000000); // CREATE_NO_WINDOW
    }
    let output = command
        .output()
        .context("无法执行 Codex CLI，请检查是否已安装并加入 PATH")?;
    if output.status.success() {
        return Ok(Some(
            serde_json::from_slice(&output.stdout).context("无法识别 Codex daemon 的状态响应")?,
        ));
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    // The official probe reports a missing or refused control socket as a command error.
    if action == "version"
        && stderr.contains("failed to connect to ")
        && [2, 61, 111, 10061]
            .iter()
            .any(|code| stderr.contains(&format!("(os error {code})")))
    {
        return Ok(None);
    }
    bail!(
        "codex app-server daemon {action} 执行失败（{}），请在终端运行该命令检查详情",
        output.status
    )
}

fn running(
    home: &Path,
    execute: &impl Fn(&Path, &str) -> Result<Option<Lifecycle>>,
) -> Result<bool> {
    match home
        .join("app-server-control/app-server-control.sock")
        .symlink_metadata()
    {
        Ok(_) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e).context("无法检查 Codex daemon 控制套接字"),
    }
    let Some(info) = execute(home, "version")? else {
        return Ok(false);
    };
    match info.status.as_str() {
        "running" => Ok(info.backend.is_some_and(|backend| !backend.is_empty())),
        "stopped" | "notRunning" => Ok(false),
        _ => bail!("Codex daemon 返回未知运行状态"),
    }
}

pub(crate) fn restart_recommended(roots: &Roots, changed: bool) -> bool {
    recommend_with(&roots.codex, changed, &lifecycle)
}

fn recommend_with(
    home: &Path,
    changed: bool,
    execute: &impl Fn(&Path, &str) -> Result<Option<Lifecycle>>,
) -> bool {
    changed && running(home, execute).unwrap_or(false)
}

pub fn restart(roots: &Roots) -> Result<RestartOutcome> {
    restart_with(&roots.codex, &lifecycle)
}

fn restart_with(
    home: &Path,
    execute: &impl Fn(&Path, &str) -> Result<Option<Lifecycle>>,
) -> Result<RestartOutcome> {
    if !running(home, execute)? {
        return Ok(RestartOutcome::NotRunning);
    }
    if execute(home, "restart")?.is_some_and(|result| result.status == "restarted") {
        Ok(RestartOutcome::Restarted)
    } else {
        bail!("Codex CLI 未确认 daemon 重启成功")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{cell::RefCell, fs};

    #[test]
    fn probes_only_changed_saves_and_restarts_only_a_running_managed_daemon() {
        let root = tempfile::tempdir().unwrap();
        let home = root.path();
        let calls = RefCell::new(Vec::new());
        let mock = |path: &Path, action: &str| {
            assert_eq!(path, home);
            calls.borrow_mut().push(action.to_owned());
            Ok(Some(Lifecycle {
                status: if action == "version" {
                    "running"
                } else {
                    "restarted"
                }
                .into(),
                backend: Some("pid".into()),
            }))
        };

        assert_eq!(
            restart_with(home, &mock).unwrap(),
            RestartOutcome::NotRunning
        );
        let socket = home.join("app-server-control/app-server-control.sock");
        fs::create_dir(socket.parent().unwrap()).unwrap();
        fs::write(socket, "").unwrap();
        assert!(!recommend_with(home, false, &mock));
        assert!(calls.borrow().is_empty());
        assert!(recommend_with(home, true, &mock));
        assert_eq!(
            restart_with(home, &mock).unwrap(),
            RestartOutcome::Restarted
        );
        assert_eq!(*calls.borrow(), ["version", "version", "restart"]);

        let unmanaged = |_: &Path, action: &str| {
            assert_eq!(action, "version");
            Ok(Some(Lifecycle {
                status: "running".into(),
                backend: None,
            }))
        };
        let absent = |_: &Path, action: &str| {
            assert_eq!(action, "version");
            Ok(None)
        };
        for inactive in [&unmanaged as &dyn Fn(&Path, &str) -> _, &absent] {
            assert!(!recommend_with(home, true, &inactive));
            assert_eq!(
                restart_with(home, &inactive).unwrap(),
                RestartOutcome::NotRunning
            );
        }
        let failed = |_: &Path, action: &str| {
            assert_eq!(action, "version");
            bail!("probe failed")
        };
        assert!(!recommend_with(home, true, &failed));
        assert!(restart_with(home, &failed).is_err());
    }

    #[test]
    fn only_changes_to_active_inputs_require_a_probe() {
        use crate::storage::{LIBRARY, TARGETS};
        let mut before = vec![None; TARGETS];
        before[CODEX_AUTH] = Some(br#"{"auth_mode":"apikey","OPENAI_API_KEY":"example"}"#.to_vec());
        before[CODEX_CONFIG] =
            Some(b"model_provider='custom'\n[model_providers.custom]\nname='example'\n".to_vec());
        let mut after = before.clone();
        after[LIBRARY] = Some(b"example changed library".to_vec());
        after[CODEX_AUTH] =
            Some(br#"{ "OPENAI_API_KEY": "example", "auth_mode": "apikey" }"#.to_vec());
        after[CODEX_CONFIG] = Some(b"# example\nmodel_provider = \"custom\"\n[model_providers.custom]\nname = \"example\"\n".to_vec());
        assert!(!inputs_changed(&before, &after).unwrap());
        let stable = after;
        for (index, replacement) in [
            (
                CODEX_AUTH,
                br#"{"auth_mode":"apikey","OPENAI_API_KEY":"example-new"}"#.as_slice(),
            ),
            (CODEX_CONFIG, b"model_provider='openai'".as_slice()),
            (
                CODEX_ENV,
                b"# ACS PROXY\nHTTPS_PROXY=http://proxy.example.test:8080".as_slice(),
            ),
        ] {
            let mut changed = stable.clone();
            changed[index] = Some(replacement.to_vec());
            assert!(inputs_changed(&before, &changed).unwrap());
        }
    }
}
