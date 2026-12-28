use std::{
    fs,
    path::Path,
    process::{Command, Output},
};
fn acs(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_acs"))
        .arg("--root")
        .arg(dir)
        .args(args)
        .output()
        .unwrap()
}
fn ok(dir: &Path, args: &[&str]) -> Vec<u8> {
    let output = acs(dir, args);
    assert!(
        output.status.success(),
        "acs {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    output.stdout
}
fn ids(dir: &Path, agent: &str, mode: &str) -> Vec<String> {
    let output = ok(dir, &["export"]);
    let view: serde_json::Value = serde_json::from_slice(&output).unwrap();
    view["draft"][agent]["library"][mode]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["id"].as_str().unwrap().to_owned())
        .collect()
}

#[test]
fn manages_both_clients_without_launching_and_requires_repair_confirmation() {
    let dir = tempfile::tempdir().unwrap();
    ok(
        dir.path(),
        &[
            "add",
            "codex",
            "custom",
            "example API",
            "--url",
            "https://api.example.com/v1",
            "--key",
            "example-key",
            "--model",
            "example-model",
        ],
    );
    let id = ids(dir.path(), "codex", "custom_providers")[0].clone();
    assert!(String::from_utf8_lossy(&ok(dir.path(), &["ls"])).contains("example API"));
    // ID 前缀定位到该配置并改名，不需要再写客户端和模式。
    ok(dir.path(), &["mv", &id[..8], "renamed example"]);
    assert!(String::from_utf8_lossy(&ok(dir.path(), &["ls"])).contains("renamed example"));
    // 同一个配置可以按名称再次定位。
    ok(
        dir.path(),
        &["edit", "renamed example", "--model", "example-other-model"],
    );
    let view: serde_json::Value = serde_json::from_slice(&ok(dir.path(), &["export"])).unwrap();
    assert_eq!(
        view["draft"]["codex"]["custom_fields"][&id]["model"],
        "example-other-model"
    );
    ok(
        dir.path(),
        &[
            "edit",
            "renamed example",
            "--proxy",
            "http://127.0.0.1:7890",
        ],
    );
    let view: serde_json::Value = serde_json::from_slice(&ok(dir.path(), &["export"])).unwrap();
    assert_eq!(
        view["draft"]["codex"]["custom_fields"][&id]["proxy_url"],
        "http://127.0.0.1:7890"
    );
    // 自定义 API 的代理不影响官方账号共用的代理。
    assert_eq!(
        String::from_utf8_lossy(&ok(dir.path(), &["proxy"])).trim(),
        ""
    );
    ok(dir.path(), &["edit", "renamed example", "--proxy", ""]);
    ok(dir.path(), &["use", "renamed example"]);
    // 客户端选择只影响 --agent 指定的那一个。
    ok(
        dir.path(),
        &[
            "add",
            "claude",
            "custom",
            "example Claude",
            "--url",
            "https://claude.example.com",
            "--key",
            "example-claude-key",
        ],
    );
    let launch = ok(dir.path(), &["run", "--dry-run"]);
    let plan: serde_json::Value = serde_json::from_slice(&launch).unwrap();
    assert_eq!(plan["args"], serde_json::json!([]));
    let desktop = ok(
        dir.path(),
        &[
            "run",
            "--desktop",
            "--executable",
            "example-client",
            "--dry-run",
        ],
    );
    let plan: serde_json::Value = serde_json::from_slice(&desktop).unwrap();
    assert!(plan["args"][0]
        .as_str()
        .unwrap()
        .starts_with("--host-resolver-rules="));
    let claude = ok(dir.path(), &["--agent", "claude", "run", "--dry-run"]);
    let plan: serde_json::Value = serde_json::from_slice(&claude).unwrap();
    assert_eq!(plan["remove_env"][0], "ANTHROPIC_API_KEY");
    let exported = ok(dir.path(), &["export"]);
    let export = dir.path().join("example-draft.json");
    fs::write(&export, &exported).unwrap();
    fs::write(dir.path().join("codex/.env"), "EXAMPLE=changed").unwrap();
    assert!(!acs(dir.path(), &["apply", export.to_str().unwrap()])
        .status
        .success());
    assert!(!acs(dir.path(), &["repair"]).status.success());
    assert!(!dir.path().join("codex/backups_state").exists());
    assert!(acs(dir.path(), &["repair", "--yes"]).status.success());
}

#[test]
fn ambiguous_and_unknown_targets_report_a_clear_error() {
    let dir = tempfile::tempdir().unwrap();
    for name in ["example one", "example two"] {
        ok(
            dir.path(),
            &[
                "add",
                "codex",
                "custom",
                name,
                "--url",
                "https://api.example.com/v1",
                "--key",
                "example-key",
                "--model",
                "example-model",
            ],
        );
    }
    let ambiguous = acs(dir.path(), &["use", "example"]);
    assert!(!ambiguous.status.success());
    let message = String::from_utf8_lossy(&ambiguous.stderr);
    assert!(message.contains("匹配到多项配置"), "{message}");
    let missing = acs(dir.path(), &["use", "example missing"]);
    assert!(!missing.status.success());
    assert!(String::from_utf8_lossy(&missing.stderr).contains("找不到配置"));
    // 官方账号的凭据由客户端登录维护，不接受直接编辑。
    ok(dir.path(), &["add", "codex", "official", "example account"]);
    let official = acs(dir.path(), &["edit", "example account", "--model", "x"]);
    assert!(!official.status.success());
    assert!(String::from_utf8_lossy(&official.stderr).contains("官方客户端登录维护"));
}

#[test]
fn identical_client_profiles_have_short_unique_ids_and_delete_only_the_requested_account() {
    let dir = tempfile::tempdir().unwrap();
    let mut all = std::collections::HashSet::new();
    for agent in ["codex", "claude"] {
        ok(dir.path(), &["add", agent, "official", "example account"]);
        ok(
            dir.path(),
            &[
                "add",
                agent,
                "custom",
                "example API",
                "--url",
                "https://api.example.com/v1",
                "--key",
                "example-key",
                "--model",
                "example-model",
            ],
        );
        for mode in ["official_accounts", "custom_providers"] {
            for id in ids(dir.path(), agent, mode) {
                assert_eq!(id.len(), 8);
                assert!(all.insert(id));
            }
        }
    }
    let codex_id = ids(dir.path(), "codex", "official_accounts")[0].clone();
    let claude_id = ids(dir.path(), "claude", "official_accounts")[0].clone();
    let ambiguous = acs(dir.path(), &["rm", "example account", "--yes"]);
    assert!(!ambiguous.status.success());
    let error = String::from_utf8_lossy(&ambiguous.stderr);
    assert!(
        error.contains(&codex_id) && error.contains(&claude_id),
        "{error}"
    );
    let codex_config = fs::read(dir.path().join("codex/config.toml")).unwrap();
    let codex_auth = fs::read(dir.path().join("codex/auth.json")).unwrap();
    ok(dir.path(), &["rm", &claude_id, "--yes"]);
    assert!(ids(dir.path(), "claude", "official_accounts").is_empty());
    assert_eq!(ids(dir.path(), "codex", "official_accounts"), [codex_id]);
    assert_eq!(
        fs::read(dir.path().join("codex/config.toml")).unwrap(),
        codex_config
    );
    assert_eq!(
        fs::read(dir.path().join("codex/auth.json")).unwrap(),
        codex_auth
    );
    assert_eq!(ids(dir.path(), "claude", "custom_providers").len(), 1);
}

#[test]
fn proxy_command_reads_and_writes_the_selected_client_only() {
    let dir = tempfile::tempdir().unwrap();
    ok(dir.path(), &["add", "codex", "official", "example account"]);
    assert_eq!(
        String::from_utf8_lossy(&ok(dir.path(), &["proxy"])).trim(),
        ""
    );
    ok(dir.path(), &["proxy", "http://127.0.0.1:7890"]);
    assert_eq!(
        String::from_utf8_lossy(&ok(dir.path(), &["proxy"])).trim(),
        "http://127.0.0.1:7890"
    );
    // 两个客户端各自保留独立代理偏好。
    assert_eq!(
        String::from_utf8_lossy(&ok(dir.path(), &["--agent", "claude", "proxy"])).trim(),
        ""
    );
    // 非法代理地址在保存前被拒绝，不落盘。
    assert!(!acs(dir.path(), &["proxy", "http://example.com/path"])
        .status
        .success());
}

#[test]
fn pipes_keep_listing_missing_arguments_are_usage_errors_and_invalid_login_never_writes() {
    use std::io::Write;
    use std::process::Stdio;
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(ok(dir.path(), &[]), ok(dir.path(), &["ls"]));
    for args in [
        &["add"][..],
        &["add", "codex"],
        &["use"],
        &["edit"],
        &["rm"],
    ] {
        assert_eq!(acs(dir.path(), args).status.code(), Some(2));
    }
    ok(dir.path(), &["add", "codex", "official", "example account"]);
    let store = acs_core::Store::new(acs_core::Roots::under(dir.path()));
    let before = store.snapshot().unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_acs"))
        .arg("--root")
        .arg(dir.path())
        .args(["login", "example account"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"http://localhost:1455/auth/callback?state=wrong&code=example-private-code\n")
        .unwrap();
    let result = child.wait_with_output().unwrap();
    assert!(!result.status.success());
    let stdout = String::from_utf8_lossy(&result.stdout);
    assert!(
        stdout.find("换令牌代理：").unwrap()
            < stdout
                .find("https://auth.openai.com/oauth/authorize?")
                .unwrap()
    );
    assert!(String::from_utf8_lossy(&result.stderr).contains("官方代理未设置"));
    assert!(String::from_utf8_lossy(&result.stderr).contains("state"));
    assert!(!String::from_utf8_lossy(&result.stderr).contains("example-private-code"));
    assert_eq!(store.snapshot().unwrap(), before);
    let logs = fs::read_to_string(dir.path().join("acs/logs/acs.log")).unwrap();
    assert!(!logs.contains("example-private-code"));
}

#[test]
fn invalid_edit_preserves_saved_files_and_copy_retains_source_fields() {
    let dir = tempfile::tempdir().unwrap();
    ok(
        dir.path(),
        &[
            "add",
            "codex",
            "custom",
            "example API",
            "--url",
            "https://api.example.com/v1",
            "--key",
            "example-key",
            "--model",
            "example-model",
        ],
    );
    let store = acs_core::Store::new(acs_core::Roots::under(dir.path()));
    let before = store.snapshot().unwrap();
    assert!(
        !acs(dir.path(), &["edit", "example API", "--url", "invalid"])
            .status
            .success()
    );
    assert_eq!(store.snapshot().unwrap(), before);
    ok(
        dir.path(),
        &[
            "add",
            "codex",
            "custom",
            "example copy",
            "--copy",
            "example API",
        ],
    );
    let s = acs_core::Session::open(store.clone()).unwrap();
    assert_eq!(s.original.codex.library.custom_providers.len(), 2);
    assert_eq!(
        s.original
            .codex
            .custom_fields
            .values()
            .map(|f| &f.base_url)
            .collect::<std::collections::HashSet<_>>()
            .len(),
        1
    );
    let before = store.snapshot().unwrap();
    assert!(!acs(
        dir.path(),
        &["edit", "example API", "--url", "bad-unselected-url"]
    )
    .status
    .success());
    assert_eq!(store.snapshot().unwrap(), before);
}
#[test]
fn environment_commands_are_isolated_and_missing_arguments_are_usage_errors() {
    let dir = tempfile::tempdir().unwrap();
    let repo = tempfile::tempdir().unwrap();
    let r = repo.path();
    fs::write(
        r.join("environment.yaml"),
        include_str!("../../core/tests/fixtures/environment/environment.yaml"),
    )
    .unwrap();
    fs::write(
        r.join("environment.lock"),
        include_str!("../../core/tests/fixtures/environment/environment.lock"),
    )
    .unwrap();
    fs::create_dir_all(r.join("instructions")).unwrap();
    fs::write(r.join("instructions/global.md"), "example").unwrap();
    fs::create_dir_all(r.join("skills/local/example-demo")).unwrap();
    fs::write(r.join("skills/local/example-demo/SKILL.md"), "example").unwrap();
    fs::create_dir_all(r.join("skills/vendor")).unwrap();
    fs::write(
        r.join("skills/vendor/.vendor-snapshot.yaml"),
        "version: 1\nsources: {}\nskills: {}\n",
    )
    .unwrap();
    // 错误的账号文件证明 env 不打开账号 Session。
    fs::create_dir_all(dir.path().join("codex")).unwrap();
    fs::write(dir.path().join("codex/auth.json"), "example invalid json").unwrap();
    ok(dir.path(), &["env", "source", "show"]);
    assert!(!dir.path().join("acs/environment.yaml").exists());
    ok(
        dir.path(),
        &["env", "validate", "--repo", r.to_str().unwrap()],
    );
    ok(
        dir.path(),
        &[
            "env",
            "source",
            "set",
            r.to_str().unwrap(),
            "--branch",
            "main",
        ],
    );
    ok(
        dir.path(),
        &[
            "env",
            "configure",
            "--profile",
            "default",
            "--agents",
            "codex,claude",
        ],
    );
    let saved = fs::read(dir.path().join("acs/environment.yaml")).unwrap();
    for args in [
        vec!["env"],
        vec!["env", "source"],
        vec!["env", "source", "set"],
        vec!["env", "configure"],
        vec!["env", "configure", "--profile"],
        vec!["env", "validate"],
        vec!["env", "configure", "--agents", "example-agent"],
    ] {
        assert_eq!(acs(dir.path(), &args).status.code(), Some(2), "{args:?}");
    }
    assert!(
        !acs(dir.path(), &["env", "configure", "--profile", "unknown"])
            .status
            .success()
    );
    assert_eq!(
        saved,
        fs::read(dir.path().join("acs/environment.yaml")).unwrap()
    );
    assert_eq!(
        fs::read_to_string(dir.path().join("codex/auth.json")).unwrap(),
        "example invalid json"
    );
    assert!(!dir.path().join("acs/profiles.json").exists());
    assert!(!dir.path().join(".agents").exists());
    // 没有 git/node/npm 时的既有 ls 和 env source show 仍正常。
    let clean = tempfile::tempdir().unwrap();
    for args in [vec!["ls"], vec!["env", "source", "show"]] {
        let out = Command::new(env!("CARGO_BIN_EXE_acs"))
            .arg("--root")
            .arg(clean.path())
            .args(args)
            .env("PATH", "")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
}
#[test]
fn environment_remote_source_fetch_preserves_saved_config_on_failure() {
    if Command::new("git").arg("--version").output().is_err() {
        return;
    }
    let d = tempfile::tempdir().unwrap();
    let local = tempfile::tempdir().unwrap();
    fs::write(
        local.path().join("example-gitconfig"),
        "[core]\nsymlinks = false\nautocrlf = true\n",
    )
    .unwrap();
    fs::write(
        d.path().join("environment.yaml"),
        include_str!("../../core/tests/fixtures/environment/environment.yaml"),
    )
    .unwrap();
    fs::write(
        d.path().join("environment.lock"),
        include_str!("../../core/tests/fixtures/environment/environment.lock"),
    )
    .unwrap();
    let git = |args: &[&str]| {
        let o = Command::new("git")
            .current_dir(d.path())
            .args(args)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", local.path().join("example-gitconfig"))
            .env("HOME", local.path())
            .output()
            .unwrap();
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
        o.stdout
    };
    git(&["init", "--initial-branch=main"]);
    git(&["add", "."]);
    fs::write(d.path().join("example-link-target"), "environment.yaml").unwrap();
    let blob = String::from_utf8(git(&["hash-object", "-w", "example-link-target"])).unwrap();
    git(&[
        "update-index",
        "--add",
        "--cacheinfo",
        &format!("120000,{},example-link.yaml", blob.trim()),
    ]);
    git(&[
        "-c",
        "user.name=Example",
        "-c",
        "user.email=example@example.com",
        "commit",
        "-m",
        "example fixture",
    ]);
    let path = d.path().to_string_lossy().replace('\\', "/");
    let url = if cfg!(windows) {
        format!("file:///{path}")
    } else {
        format!("file://{path}")
    };
    let run = |branch: &str| {
        Command::new(env!("CARGO_BIN_EXE_acs"))
            .arg("--root")
            .arg(local.path())
            .args(["env", "source", "set", &url, "--branch", branch])
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", local.path().join("example-gitconfig"))
            .env("HOME", local.path())
            .output()
            .unwrap()
    };
    assert!(run("main").status.success());
    let saved = fs::read(local.path().join("acs/environment.yaml")).unwrap();
    let checkout = fs::read_dir(local.path().join("acs/cache/environment"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    assert!(fs::symlink_metadata(checkout.join("example-link.yaml"))
        .unwrap()
        .file_type()
        .is_symlink());
    assert_eq!(
        fs::read_link(checkout.join("example-link.yaml")).unwrap(),
        std::path::PathBuf::from("environment.yaml")
    );
    assert!(!fs::read(checkout.join("environment.yaml"))
        .unwrap()
        .windows(2)
        .any(|p| p == b"\r\n"));
    fs::remove_dir_all(&checkout).unwrap();
    fs::create_dir(&checkout).unwrap();
    fs::write(checkout.join("example-partial-clone"), "example").unwrap();
    assert!(run("main").status.success());
    assert!(checkout.join(".git").exists());
    assert!(!checkout.join("example-partial-clone").exists());
    assert_eq!(
        fs::read(local.path().join("acs/environment.yaml")).unwrap(),
        saved
    );
    assert!(!run("example-missing").status.success());
    assert_eq!(
        fs::read(local.path().join("acs/environment.yaml")).unwrap(),
        saved
    );
}
#[test]
fn environment_cli_apply_status_and_agent_group_use_isolated_npm() {
    let dir = tempfile::tempdir().unwrap();
    let repo = tempfile::tempdir().unwrap();
    let r = repo.path();
    for (file, text) in [
        (
            "environment.yaml",
            include_str!("../../core/tests/fixtures/environment/environment.yaml"),
        ),
        (
            "environment.lock",
            include_str!("../../core/tests/fixtures/environment/environment.lock"),
        ),
        ("instructions/global.md", "example rules\n"),
        (
            "skills/local/example-demo/SKILL.md",
            "---\nname: example-demo\n---\nexample\n",
        ),
        (
            "skills/vendor/.vendor-snapshot.yaml",
            "version: 1\nsources: {}\nskills: {}\n",
        ),
    ] {
        let path = r.join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }
    let shim = dir.path().join("bin");
    fs::create_dir(&shim).unwrap();
    #[cfg(windows)] fs::write(shim.join("npm.cmd"),"@echo off\r\nif \"%1\"==\"root\" goto root\r\necho Unexpected global mutation 1>&2\r\nexit /b 91\r\n:root\r\necho %ACS_EXAMPLE_NPM_ROOT%\r\nexit /b 0\r\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let p = shim.join("npm");
        fs::write(&p,"#!/bin/sh\nif [ \"$1\" = root ]; then printf '%s\\n' \"$ACS_EXAMPLE_NPM_ROOT\"; else exit 91; fi\n").unwrap();
        fs::set_permissions(p, fs::Permissions::from_mode(0o755)).unwrap();
    }
    let npm = dir.path().join("npm");
    for (name, version) in [
        ("@openai/codex", "1.0.0"),
        ("@anthropic-ai/claude-code", "2.0.0"),
    ] {
        let path = npm.join(name).join("package.json");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, format!(r#"{{"version":"{version}"}}"#)).unwrap();
    }
    let path = std::env::join_paths(std::iter::once(shim).chain(std::env::split_paths(
        &std::env::var_os("PATH").unwrap_or_default(),
    )))
    .unwrap();
    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_acs"))
            .arg("--root")
            .arg(dir.path())
            .args(args)
            .env("PATH", &path)
            .env("ACS_EXAMPLE_NPM_ROOT", &npm)
            .output()
            .unwrap()
    };
    for args in [
        vec!["env", "source", "set", r.to_str().unwrap()],
        vec![
            "env",
            "configure",
            "--profile",
            "default",
            "--agents",
            "all",
        ],
        vec!["env", "diff"],
        vec!["agent", "status", "all"],
        vec!["agent", "install", "all"],
    ] {
        let out = run(&args);
        assert!(
            out.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(!out.stdout.starts_with(b"{"));
    }
    for args in [
        vec!["env", "apply"],
        vec!["agent", "uninstall", "codex"],
        vec!["--agent", "codex", "env", "source", "show"],
        vec!["--agent", "codex", "agent", "status"],
    ] {
        assert_eq!(run(&args).status.code(), Some(2), "{args:?}");
    }
    let out = run(&["env", "apply", "--yes"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        fs::read_to_string(dir.path().join(".gemini/GEMINI.md")).unwrap(),
        "example rules\n"
    );
    let config = dir.path().join("codex/config.toml");
    let before = fs::read(&config).unwrap();
    let modified = fs::metadata(&config).unwrap().modified().unwrap();
    let status = run(&["env", "status"]);
    assert!(status.status.success());
    assert!(String::from_utf8_lossy(&status.stdout).contains("无漂移"));
    assert!(run(&["env", "apply", "--yes"]).status.success());
    assert_eq!(fs::read(&config).unwrap(), before);
    assert_eq!(fs::metadata(config).unwrap().modified().unwrap(), modified);
}
#[test]
fn cli_version_and_update_usage_do_not_read_accounts_or_access_network() {
    let d = tempfile::tempdir().unwrap();
    let output = acs(d.path(), &["self", "version"]);
    assert!(output.status.success());
    assert!(String::from_utf8_lossy(&output.stdout).contains(env!("CARGO_PKG_VERSION")));
    assert!(!d.path().join("acs").exists());
    assert_eq!(acs(d.path(), &["self", "update"]).status.code(), Some(2));
    assert!(!d.path().join("acs").exists());
    let report = Command::new(env!("CARGO_BIN_EXE_acs"))
        .arg("--root")
        .arg(d.path())
        .arg("doctor")
        .env("PATH", "")
        .output()
        .unwrap();
    assert_eq!(report.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&report.stdout).contains("修复"));
}

#[test]
fn antigravity_cli_supports_proxy_listing_and_desktop_run_and_rejects_unsupported_actions() {
    let dir = tempfile::tempdir().unwrap();
    // 兼容现有无 antigravity 字段的 profiles.json。
    fs::create_dir_all(dir.path().join("acs")).unwrap();
    fs::write(
        dir.path().join("acs/profiles.json"),
        r#"{"codex":{},"claude":{}}"#,
    )
    .unwrap();
    assert_eq!(
        String::from_utf8_lossy(&ok(dir.path(), &["--agent", "antigravity", "proxy"])).trim(),
        ""
    );
    let ls_empty =
        String::from_utf8_lossy(&ok(dir.path(), &["ls", "--agent", "antigravity"])).into_owned();
    assert!(
        ls_empty.contains("Antigravity") && ls_empty.contains("直连"),
        "{ls_empty}"
    );
    let proxy_help = String::from_utf8_lossy(&ok(dir.path(), &["proxy", "--help"])).into_owned();
    assert!(proxy_help.contains("不影响 agy CLI"), "{proxy_help}");

    // 独立保存代理，不触碰 Codex/Claude 目标文件。
    ok(
        dir.path(),
        &["--agent", "antigravity", "proxy", "http://127.0.0.1:7890/"],
    );
    assert_eq!(
        String::from_utf8_lossy(&ok(dir.path(), &["--agent", "antigravity", "proxy"])).trim(),
        "http://127.0.0.1:7890"
    );
    assert!(!dir.path().join("codex/config.toml").exists());
    assert!(!dir.path().join("codex/.env").exists());
    assert!(!dir.path().join("claude/settings.json").exists());
    let ls_proxy =
        String::from_utf8_lossy(&ok(dir.path(), &["ls", "--agent", "antigravity"])).into_owned();
    assert!(ls_proxy.contains("http://127.0.0.1:7890"), "{ls_proxy}");

    // 非法代理拒绝并不破坏已保存配置。
    assert!(!acs(
        dir.path(),
        &["--agent", "antigravity", "proxy", "ftp://127.0.0.1:7890"]
    )
    .status
    .success());
    assert_eq!(
        String::from_utf8_lossy(&ok(dir.path(), &["--agent", "antigravity", "proxy"])).trim(),
        "http://127.0.0.1:7890"
    );

    // run --dry-run（带或不带 --desktop）均生成带 --proxy-server 与代理变量的桌面启动计划。
    for extra in [&[][..], &["--desktop"][..]] {
        let mut args = vec![
            "--agent",
            "antigravity",
            "run",
            "--executable",
            "example-ag",
            "--dry-run",
        ];
        args.extend_from_slice(extra);
        let plan: serde_json::Value = serde_json::from_slice(&ok(dir.path(), &args)).unwrap();
        assert_eq!(
            plan["args"],
            serde_json::json!(["--proxy-server=http://127.0.0.1:7890"])
        );
        let env = plan["env"].as_array().unwrap();
        assert!(env
            .iter()
            .any(|p| p == &serde_json::json!(["HTTP_PROXY", "http://127.0.0.1:7890"])));
        assert!(env
            .iter()
            .any(|p| p == &serde_json::json!(["HTTPS_PROXY", "http://127.0.0.1:7890"])));
        assert!(env
            .iter()
            .any(|p| p == &serde_json::json!(["NO_PROXY", "localhost,127.0.0.1,::1"])));
    }

    // 缺少可执行文件时给出明确错误。
    let missing = dir.path().join("missing-antigravity.exe");
    let missing_out = acs(
        dir.path(),
        &[
            "--agent",
            "antigravity",
            "run",
            "--executable",
            missing.to_str().unwrap(),
        ],
    );
    assert!(!missing_out.status.success());
    assert!(
        String::from_utf8_lossy(&missing_out.stderr).contains("未找到"),
        "{}",
        String::from_utf8_lossy(&missing_out.stderr)
    );

    // 清空代理后两者都不注入，且不借用 Codex / Claude 的代理。
    ok(dir.path(), &["add", "codex", "official", "example codex"]);
    ok(dir.path(), &["proxy", "http://127.0.0.1:8888"]);
    ok(dir.path(), &["--agent", "antigravity", "proxy", ""]);
    let empty_plan: serde_json::Value = serde_json::from_slice(&ok(
        dir.path(),
        &[
            "--agent",
            "antigravity",
            "run",
            "--executable",
            "example-ag",
            "--dry-run",
        ],
    ))
    .unwrap();
    assert_eq!(empty_plan["args"], serde_json::json!([]));
    assert_eq!(empty_plan["env"], serde_json::json!([]));

    // Antigravity 官方账号新增、归属、切换、改名、删除全流程（隔离目录，不碰真实凭据管理器）。
    let add_a = acs(
        dir.path(),
        &["add", "antigravity", "official", "ag工作账号"],
    );
    assert!(
        add_a.status.success(),
        "{}",
        String::from_utf8_lossy(&add_a.stderr)
    );
    assert!(
        String::from_utf8_lossy(&add_a.stderr).contains("agy"),
        "{}",
        String::from_utf8_lossy(&add_a.stderr)
    );
    let ag_cred_path = dir.path().join("antigravity/credential.json");
    assert!(!ag_cred_path.exists());
    let cred_a = serde_json::to_vec(&serde_json::json!({
        "token": {
            "access_token": "example-ag-access-a",
            "token_type": "Bearer",
            "refresh_token": "example-ag-refresh-a",
            "expiry": "2026-12-04T12:00:00Z",
            "expires_in": 3599
        },
        "auth_method": "consumer",
        "id_token_email": "work@example.com",
        "writer_id": "vnd_example"
    }))
    .unwrap();
    fs::create_dir_all(ag_cred_path.parent().unwrap()).unwrap();
    fs::write(&ag_cred_path, &cred_a).unwrap();
    let ls_a =
        String::from_utf8_lossy(&ok(dir.path(), &["ls", "--agent", "antigravity"])).into_owned();
    assert!(
        ls_a.contains("ag工作账号") && ls_a.contains("work@example.com"),
        "{ls_a}"
    );

    ok(
        dir.path(),
        &["add", "antigravity", "official", "ag个人账号"],
    );
    assert!(!ag_cred_path.exists());
    let cred_b = serde_json::to_vec(&serde_json::json!({
        "token": {
            "access_token": "example-ag-access-b",
            "token_type": "Bearer",
            "refresh_token": "example-ag-refresh-b",
            "expiry": "2026-12-04T12:00:00Z",
            "expires_in": 3599
        },
        "auth_method": "consumer",
        "id_token_email": "personal@example.com",
        "writer_id": "vnd_example"
    }))
    .unwrap();
    fs::write(&ag_cred_path, &cred_b).unwrap();
    ok(dir.path(), &["--agent", "antigravity", "use", "ag工作账号"]);
    assert_eq!(fs::read(&ag_cred_path).unwrap(), cred_a);
    ok(
        dir.path(),
        &["--agent", "antigravity", "mv", "ag个人账号", "ag备用账号"],
    );
    ok(
        dir.path(),
        &["--agent", "antigravity", "rm", "ag备用账号", "--yes"],
    );
    let ls_after_rm =
        String::from_utf8_lossy(&ok(dir.path(), &["ls", "--agent", "antigravity"])).into_owned();
    assert!(
        ls_after_rm.contains("ag工作账号") && !ls_after_rm.contains("ag备用账号"),
        "{ls_after_rm}"
    );

    // 不支持的命令明确报错，不得静默成功或落到 Codex / Claude。
    let codex_config = fs::read(dir.path().join("codex/config.toml")).unwrap();
    let bundle = dir.path().join("example-bundle.json");
    for args in [
        vec!["add", "antigravity", "custom", "example"],
        vec!["--agent", "antigravity", "edit", "ag工作账号"],
        vec!["--agent", "antigravity", "use", "example codex"],
        vec!["--agent", "antigravity", "mv", "example codex", "renamed"],
        vec!["--agent", "antigravity", "rm", "example codex", "--yes"],
        vec!["--agent", "antigravity", "login", "ag工作账号"],
        vec!["login", "ag工作账号"],
        vec!["--agent", "antigravity", "repair", "--yes"],
        vec![
            "--agent",
            "antigravity",
            "export-custom",
            bundle.to_str().unwrap(),
        ],
        vec![
            "--agent",
            "antigravity",
            "import-custom",
            bundle.to_str().unwrap(),
        ],
    ] {
        let out = acs(dir.path(), &args);
        assert!(!out.status.success(), "expected failure for {args:?}");
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(
            err.contains("Antigravity") || err.contains("Codex"),
            "{args:?}: {err}"
        );
    }
    assert_eq!(
        fs::read(dir.path().join("codex/config.toml")).unwrap(),
        codex_config
    );

    // npm 包管理与全局参数仍不能用于选择环境。
    for args in [
        vec!["agent", "status", "antigravity"],
        vec!["--agent", "antigravity", "env", "source", "show"],
    ] {
        assert_eq!(acs(dir.path(), &args).status.code(), Some(2), "{args:?}");
    }
}

#[test]
fn add_first_official_account_adopts_existing_claude_and_codex_login() {
    let dir = tempfile::tempdir().unwrap();
    let claude_dir = dir.path().join("claude");
    let codex_dir = dir.path().join("codex");
    fs::create_dir_all(&claude_dir).unwrap();
    fs::create_dir_all(&codex_dir).unwrap();

    let claude_creds = serde_json::json!({
        "claudeAiOauth": {
            "accessToken": "example-cli-claude-access",
            "refreshToken": "example-cli-claude-refresh"
        }
    });
    fs::write(
        claude_dir.join(".credentials.json"),
        serde_json::to_vec_pretty(&claude_creds).unwrap(),
    )
    .unwrap();
    fs::write(
        dir.path().join("claude.json"),
        serde_json::to_vec_pretty(&serde_json::json!({
            "oauthAccount": {
                "accountUuid": "00000000-0000-4000-8000-000000000009",
                "emailAddress": "claude-one@example.com",
                "displayName": "Example Claude"
            }
        }))
        .unwrap(),
    )
    .unwrap();

    // 合成 JWT payload: {"email":"codex-one@example.com","name":"Example Codex"}
    // base64url({"email":"codex-one@example.com","name":"Example Codex"})
    let codex_id_token =
        "eyJhbGciOiJub25lIn0.eyJlbWFpbCI6ImNvZGV4LW9uZUBleGFtcGxlLmNvbSIsIm5hbWUiOiJFeGFtcGxlIENvZGV4In0.sig";
    fs::write(
        codex_dir.join("auth.json"),
        serde_json::to_vec_pretty(&serde_json::json!({
            "auth_mode": "chatgpt",
            "tokens": {
                "access_token": "example-cli-codex-access",
                "refresh_token": "example-cli-codex-refresh",
                "account_id": "acct_example_cli_1",
                "id_token": codex_id_token
            }
        }))
        .unwrap(),
    )
    .unwrap();

    // Claude 首次新增官方账号：归属现有登录且不删除 .credentials.json。
    let out = acs(dir.path(), &["add", "claude", "official", "Claude主号"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("已将当前登录 claude-one@example.com 归属到该账号"),
        "{stderr}"
    );
    assert!(claude_dir.join(".credentials.json").exists());
    let ls_claude =
        String::from_utf8_lossy(&ok(dir.path(), &["ls", "--agent", "claude"])).into_owned();
    assert!(
        ls_claude.contains("Claude主号") && ls_claude.contains("claude-one@example.com"),
        "{ls_claude}"
    );

    // Claude 再次新增官方账号：清空活动凭据以待新登录。
    ok(dir.path(), &["add", "claude", "official", "Claude副号"]);
    assert!(!claude_dir.join(".credentials.json").exists());
    ok(dir.path(), &["--agent", "claude", "use", "Claude主号"]);
    assert!(claude_dir.join(".credentials.json").exists());

    // Codex 首次新增官方账号：归属现有登录且不删除 auth.json。
    let out = acs(dir.path(), &["add", "codex", "official", "Codex主号"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("已将当前登录 codex-one@example.com 归属到该账号"),
        "{stderr}"
    );
    assert!(codex_dir.join("auth.json").exists());
    let ls_codex =
        String::from_utf8_lossy(&ok(dir.path(), &["ls", "--agent", "codex"])).into_owned();
    assert!(
        ls_codex.contains("Codex主号") && ls_codex.contains("codex-one@example.com"),
        "{ls_codex}"
    );

    // Codex 再次新增官方账号：清空 auth.json 以待新登录，切回主号恢复，并自动解绑新产生会话的账号归属。
    let scoped_rollout = codex_dir.join("sessions/rollout-scoped.jsonl");
    fs::create_dir_all(scoped_rollout.parent().unwrap()).unwrap();
    fs::write(
        &scoped_rollout,
        "{\"type\":\"session_meta\",\"payload\":{\"account_scoped\":true,\"creator_user_id\":\"user-1\",\"creator_account_id\":\"acct_example_codex_1\",\"id\":\"t1\",\"model_provider\":\"openai\"}}\n",
    )
    .unwrap();
    ok(dir.path(), &["add", "codex", "official", "Codex副号"]);
    assert!(!codex_dir.join("auth.json").exists());
    let unbound = fs::read_to_string(&scoped_rollout).unwrap();
    assert!(!unbound.contains("account_scoped"), "{unbound}");
    assert!(!unbound.contains("creator_account_id"), "{unbound}");
    ok(dir.path(), &["--agent", "codex", "use", "Codex主号"]);
    assert!(codex_dir.join("auth.json").exists());
}
