use crate::{
    config::{normalize_proxy, proxy_variables},
    Agent, Client, Mode, Roots,
};
use anyhow::{bail, Context, Result};
use serde::Serialize;
use std::{
    path::{Path, PathBuf},
    process::{Child, Command},
};

#[cfg(windows)]
mod windows;

pub const RESOLVER_RULES: &str = "MAP chatgpt.com 0.0.0.0, MAP *.chatgpt.com 0.0.0.0, MAP chat.openai.com 0.0.0.0, MAP *.openai.com 0.0.0.0, MAP *.oaistatic.com 0.0.0.0";
const CODEX_KEYS: [&str; 2] = ["OPENAI_API_KEY", "OPENAI_BASE_URL"];
const CLAUDE_KEYS: [&str; 3] = [
    "ANTHROPIC_API_KEY",
    "ANTHROPIC_AUTH_TOKEN",
    "ANTHROPIC_BASE_URL",
];

pub struct Settings {
    pub agent: Agent,
    pub mode: Mode,
    pub proxy: String,
    pub roots: Roots,
    /// 当前模式保存的模型名；Claude 桌面版据此判断能否启动。
    pub model: String,
}
/// Antigravity 桌面版启动设置；只携带独立代理配置，不含账号或自定义 API。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AntigravitySettings {
    pub proxy: String,
}
/// 统一的客户端启动设置；按客户端能力生成启动计划并执行启动。
pub enum Launch {
    Agent(Box<Settings>),
    Antigravity(AntigravitySettings),
}
impl Launch {
    pub fn client(&self) -> Client {
        match self {
            Launch::Agent(settings) => settings.agent.into(),
            Launch::Antigravity(_) => Client::Antigravity,
        }
    }
    pub fn plan(&self, executable: PathBuf, desktop: bool, args: Vec<String>) -> Result<Plan> {
        let caps = self.client().capabilities();
        if desktop && !caps.desktop_launch {
            bail!("{} 不支持桌面版启动", self.client().label());
        }
        if !desktop && !caps.cli_launch {
            bail!(
                "{} 仅支持桌面版启动，不支持 CLI 启动",
                self.client().label()
            );
        }
        match self {
            Launch::Agent(settings) => settings.plan(executable, desktop, args),
            Launch::Antigravity(settings) => settings.plan(executable, args),
        }
    }
    pub fn spawn_desktop(&self, plan: &Plan) -> Result<()> {
        match self {
            Launch::Agent(_) => plan.spawn_desktop(),
            Launch::Antigravity(_) => spawn_antigravity(plan),
        }
    }
    pub fn launch_desktop(&self) -> Result<()> {
        let executable = desktop_executable_for(self.client())?;
        let plan = self.plan(executable, true, Vec::new())?;
        self.spawn_desktop(&plan)
    }
}
#[derive(Debug, Serialize)]
pub struct Plan {
    pub executable: PathBuf,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
    pub remove_env: Vec<String>,
}
/// 将校验后的代理配置注入启动计划：桌面版同时传 `--proxy-server` 与代理环境变量；代理为空时不添加。
fn apply_proxy(plan: &mut Plan, proxy: &str, desktop: bool) -> Result<bool> {
    let proxy = normalize_proxy(proxy)?;
    if proxy.is_empty() {
        return Ok(false);
    }
    if desktop {
        plan.args.push(format!("--proxy-server={proxy}"));
    }
    plan.env.extend(
        proxy_variables(&proxy)
            .into_iter()
            .map(|(k, v)| (k.into(), v)),
    );
    Ok(true)
}
impl AntigravitySettings {
    pub fn plan(&self, executable: PathBuf, args: Vec<String>) -> Result<Plan> {
        let mut plan = Plan {
            executable,
            args,
            env: Vec::new(),
            remove_env: Vec::new(),
        };
        apply_proxy(&mut plan, &self.proxy, true)?;
        Ok(plan)
    }
}
impl Settings {
    pub fn plan(&self, executable: PathBuf, desktop: bool, args: Vec<String>) -> Result<Plan> {
        // 桌面版拒收非 Claude 名称的模型，会改用中转站列表里的其他模型；
        // 宁可不启动，也不让请求落到用户没选的模型上。Claude Code CLI 不受此限制。
        if desktop
            && self.agent == Agent::Claude
            && self.mode == Mode::Custom
            && !self.model.trim().is_empty()
            && !crate::claude::desktop_model(&self.model)
        {
            bail!(
                "模型 {} 不是 claude-* 名称，Claude 桌面版不接受；请改用 claude-* 模型或留空，或使用 Claude Code CLI",
                self.model.trim()
            )
        }
        let mut plan = Plan {
            executable,
            args,
            env: Vec::new(),
            remove_env: Vec::new(),
        };
        // 活动认证只能来自配置文件；父进程里的同名变量一律清掉，避免越过所选模式。
        plan.remove_env.extend(match self.agent {
            Agent::Codex => CODEX_KEYS.map(String::from).to_vec(),
            Agent::Claude => CLAUDE_KEYS.map(String::from).to_vec(),
        });
        if self.agent == Agent::Codex {
            plan.env.push((
                "CODEX_HOME".into(),
                self.roots.codex.to_string_lossy().into(),
            ));
        }
        if !apply_proxy(&mut plan, &self.proxy, desktop)? {
            // 直连时 OpenAI 云端域名会让 Codex 的 Electron 外壳长时间卡住，只能阻断；
            // 走代理时这些域名可正常访问，不再阻断。Claude 桌面版在 3P 模式下不访问 claude.ai。
            if desktop && self.agent == Agent::Codex && self.mode == Mode::Custom {
                plan.args
                    .push(format!("--host-resolver-rules={RESOLVER_RULES}"));
            }
        }
        Ok(plan)
    }
}
impl Plan {
    pub fn command(&self) -> Command {
        let mut cmd = Command::new(&self.executable);
        cmd.args(&self.args);
        if let Some(home) = dirs::home_dir() {
            cmd.current_dir(home);
        }
        for key in &self.remove_env {
            cmd.env_remove(key);
        }
        for (key, value) in &self.env {
            cmd.env(key, value);
        }
        cmd
    }
    pub fn spawn(&self) -> Result<Child> {
        self.command()
            .spawn()
            .with_context(|| format!("无法启动 {}", self.executable.display()))
    }

    pub fn spawn_desktop(&self) -> Result<()> {
        match self.command().spawn() {
            Ok(_) => Ok(()),
            Err(error) => {
                #[cfg(windows)]
                if error.kind() == std::io::ErrorKind::PermissionDenied {
                    if let Some(package) = windows::package_for(&self.executable)? {
                        return windows::spawn_packaged(self, &package);
                    }
                }
                Err(error).with_context(|| format!("无法启动 {}", self.executable.display()))
            }
        }
    }
}

pub fn desktop_executable(agent: Agent) -> Result<PathBuf> {
    desktop_executable_for(agent.into())
}
pub fn desktop_executable_for(client: Client) -> Result<PathBuf> {
    match client {
        Client::Antigravity => antigravity_executable(),
        Client::Codex | Client::Claude => {
            let agent = client.as_agent().expect("Codex/Claude 必为 Agent");
            #[cfg(windows)]
            {
                let packages = windows::installed_packages(agent).unwrap_or_default();
                if let Some(package) = packages.into_iter().next() {
                    return Ok(package.executable);
                }
                // 旧版 Claude 桌面安装器（Squirrel）装在用户目录，不是 MSIX 包。
                if agent == Agent::Claude {
                    if let Some(path) = dirs::data_local_dir()
                        .map(|dir| dir.join("AnthropicClaude").join("claude.exe"))
                        .filter(|path| path.is_file())
                    {
                        return Ok(path);
                    }
                }
            }
            #[cfg(target_os = "macos")]
            {
                let mut roots = vec![PathBuf::from("/Applications")];
                if let Some(home) = dirs::home_dir() {
                    roots.push(home.join("Applications"));
                }
                match agent {
                    Agent::Codex => {
                        if let Some(path) = macos_codex_executable_in(roots) {
                            return Ok(path);
                        }
                        // Spotlight 也可发现改名应用及 Applications 之外的安装位置；
                        // NUL 分隔保留含空格或换行的路径。
                        if let Ok(output) = Command::new("/usr/bin/mdfind")
                            .args(["-0", "kMDItemCFBundleIdentifier == 'com.openai.codex'"])
                            .output()
                        {
                            use std::os::unix::ffi::OsStrExt;
                            if output.status.success() {
                                for path in output
                                    .stdout
                                    .split(|byte| *byte == 0)
                                    .filter(|p| !p.is_empty())
                                {
                                    if let Some(executable) = macos_codex_bundle_executable(
                                        Path::new(std::ffi::OsStr::from_bytes(path)),
                                    ) {
                                        return Ok(executable);
                                    }
                                }
                            }
                        }
                    }
                    Agent::Claude => {
                        for root in roots {
                            let path = root.join("Claude.app/Contents/MacOS/Claude");
                            if path.is_file() {
                                return Ok(path);
                            }
                        }
                    }
                }
            }
            bail!(
                "未找到 {} 桌面客户端；请点击“安装客户端”，或在 CLI 使用 --executable 指定路径",
                agent.label()
            )
        }
    }
}
pub fn launch_desktop(settings: Settings) -> Result<()> {
    Launch::Agent(Box::new(settings)).launch_desktop()
}

#[cfg(target_os = "macos")]
fn macos_codex_executable_in(roots: impl IntoIterator<Item = PathBuf>) -> Option<PathBuf> {
    for root in roots {
        for name in ["ChatGPT.app", "Codex.app"] {
            if let Some(executable) = macos_codex_bundle_executable(&root.join(name)) {
                return Some(executable);
            }
        }
        // Spotlight 关闭时仍可通过有限深度扫描发现改名或子目录中的应用；
        // 不进入 .app 包内部，也不递归跟随目录符号链接。
        for entry in walkdir::WalkDir::new(&root)
            .max_depth(3)
            .sort_by_file_name()
            .into_iter()
            .filter_entry(|entry| {
                entry.depth() == 0 || entry.path().extension().is_none_or(|ext| ext != "app")
            })
            .filter_map(Result::ok)
        {
            if !entry.file_type().is_dir() {
                continue;
            }
            let Ok(children) = std::fs::read_dir(entry.path()) else {
                continue;
            };
            let mut bundles: Vec<_> = children
                .filter_map(Result::ok)
                .map(|child| child.path())
                .filter(|path| path.extension().is_some_and(|ext| ext == "app"))
                .collect();
            bundles.sort();
            for bundle in bundles {
                if let Some(executable) = macos_codex_bundle_executable(&bundle) {
                    return Some(executable);
                }
            }
        }
    }
    None
}

#[cfg(target_os = "macos")]
fn macos_codex_bundle_executable(bundle: &Path) -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    let info = plist::Value::from_file(bundle.join("Contents/Info.plist")).ok()?;
    let dictionary = info.as_dictionary()?;
    if dictionary.get("CFBundleIdentifier")?.as_string()? != "com.openai.codex" {
        return None;
    }
    let name = dictionary.get("CFBundleExecutable")?.as_string()?;
    // CFBundleExecutable 必须是文件名，拒绝路径或相对目录段。
    if name.is_empty() || name.contains('/') || name == "." || name == ".." {
        return None;
    }
    let executable = bundle.join("Contents/MacOS").join(name);
    let metadata = executable.metadata().ok()?;
    (metadata.is_file() && metadata.permissions().mode() & 0o111 != 0).then_some(executable)
}

#[cfg(any(windows, target_os = "macos", test))]
fn find_antigravity_in(candidates: impl IntoIterator<Item = PathBuf>) -> Option<PathBuf> {
    candidates.into_iter().find(|path| path.is_file())
}

pub fn antigravity_executable() -> Result<PathBuf> {
    #[cfg(windows)]
    {
        let mut candidates = Vec::new();
        if let Some(dir) = dirs::data_local_dir() {
            candidates.push(
                dir.join("Programs")
                    .join("antigravity")
                    .join("Antigravity.exe"),
            );
        }
        if let Some(dir) = std::env::var_os("ProgramFiles").map(PathBuf::from) {
            candidates.push(dir.join("Antigravity").join("Antigravity.exe"));
        }
        if let Some(path) = find_antigravity_in(candidates) {
            return Ok(path);
        }
        bail!(
            "未找到 Antigravity 桌面客户端（已检查 %LOCALAPPDATA%\\Programs\\antigravity\\Antigravity.exe）；请确认已安装，或在 CLI 使用 --executable 指定路径"
        )
    }
    #[cfg(target_os = "macos")]
    {
        let mut candidates = vec![PathBuf::from(
            "/Applications/Antigravity.app/Contents/MacOS/Antigravity",
        )];
        if let Some(home) = dirs::home_dir() {
            candidates.push(home.join("Applications/Antigravity.app/Contents/MacOS/Antigravity"));
        }
        if let Some(path) = find_antigravity_in(candidates) {
            return Ok(path);
        }
        bail!(
            "未找到 Antigravity 桌面客户端（已检查 /Applications 与 ~/Applications）；请确认已安装，或在 CLI 使用 --executable 指定路径"
        )
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        bail!(
            "Linux 不支持自动查找 Antigravity 桌面客户端；如已安装请在 CLI 使用 --executable 指定路径"
        )
    }
}

fn running_processes() -> Result<Vec<(u32, String)>> {
    #[cfg(windows)]
    {
        windows::running_processes()
    }
    #[cfg(target_os = "macos")]
    {
        let output = Command::new("/bin/ps")
            .args(["-A", "-o", "pid=,comm="])
            .output()
            .context("执行 /bin/ps 检查运行进程失败")?;
        if !output.status.success() {
            bail!(
                "/bin/ps 退出码异常（{}）：{}",
                output.status,
                String::from_utf8_lossy(&output.stderr).trim()
            );
        }
        let mut list = Vec::new();
        for line in String::from_utf8_lossy(&output.stdout).lines() {
            let trimmed = line.trim();
            let Some((pid_str, comm)) = trimmed.split_once(char::is_whitespace) else {
                continue;
            };
            let Ok(pid) = pid_str.parse::<u32>() else {
                continue;
            };
            if let Some(name) = Path::new(comm.trim()).file_name().and_then(|n| n.to_str()) {
                list.push((pid, name.to_owned()));
            }
        }
        Ok(list)
    }
    #[cfg(target_os = "linux")]
    {
        let mut list = Vec::new();
        for entry in std::fs::read_dir("/proc").context("读取 /proc 检查运行进程失败")? {
            let Ok(entry) = entry else {
                continue;
            };
            let Some(pid) = entry
                .file_name()
                .to_str()
                .and_then(|s| s.parse::<u32>().ok())
            else {
                continue;
            };
            let path = entry.path();
            let name = std::fs::read_link(path.join("exe"))
                .ok()
                .and_then(|target| target.file_name().map(|n| n.to_string_lossy().into_owned()))
                .or_else(|| {
                    std::fs::read_to_string(path.join("comm"))
                        .ok()
                        .map(|s| s.trim_end_matches(['\r', '\n']).to_owned())
                });
            if let Some(name) = name {
                list.push((pid, name));
            }
        }
        Ok(list)
    }
    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
    {
        bail!("当前平台不支持检查进程运行状态")
    }
}

fn matches_running_process(processes: &[(u32, String)], self_pid: u32, target_name: &str) -> bool {
    processes.iter().any(|(pid, name)| {
        if *pid == self_pid {
            return false;
        }
        if cfg!(any(windows, target_os = "macos")) {
            name.eq_ignore_ascii_case(target_name)
        } else {
            name == target_name
        }
    })
}

fn antigravity_process_names() -> &'static [&'static str] {
    #[cfg(windows)]
    {
        &["Antigravity.exe", "language_server.exe", "agy.exe"]
    }
    #[cfg(not(windows))]
    {
        &["Antigravity", "language_server", "agy"]
    }
}

fn check_processes_not_running_with(
    list_processes: impl FnOnce() -> Result<Vec<(u32, String)>>,
    self_pid: u32,
    targets: &[&str],
) -> Result<()> {
    let processes = list_processes().map_err(|error| {
        anyhow::anyhow!(
            "无法检查 Antigravity / agy CLI 运行状态（{error:#}）；为避免运行中的进程与凭据切换冲突，已阻止修改凭据，请确认完全退出后重试"
        )
    })?;
    for target in targets {
        if matches_running_process(&processes, self_pid, target) {
            bail!(
                "检测到 {target} 正在运行；切换或修改 Antigravity 登录凭据前请先完全退出 Antigravity 桌面版（含托盘或后台进程）与 agy CLI"
            );
        }
    }
    Ok(())
}

/// 切换或修改 Antigravity 凭据前校验桌面版与 agy CLI 均未运行；检测失败采用 fail-closed 策略。
pub fn check_antigravity_and_cli_not_running() -> Result<()> {
    check_processes_not_running_with(
        running_processes,
        std::process::id(),
        antigravity_process_names(),
    )
}

pub fn is_antigravity_running(executable: &Path) -> Result<bool> {
    let target = executable
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|s| !s.is_empty())
        .context("无法确定 Antigravity 可执行文件名")?;
    let processes = running_processes()?;
    Ok(matches_running_process(
        &processes,
        std::process::id(),
        target,
    ))
}

fn spawn_antigravity_with(
    plan: &Plan,
    is_running: impl FnOnce(&Path) -> Result<bool>,
) -> Result<()> {
    if plan
        .executable
        .parent()
        .is_some_and(|parent| !parent.as_os_str().is_empty())
        && !plan.executable.is_file()
    {
        bail!(
            "未找到 Antigravity 可执行文件：{}",
            plan.executable.display()
        );
    }
    match is_running(&plan.executable) {
        Ok(true) => bail!(
            "Antigravity 正在运行；请先完全退出 Antigravity（含托盘或后台进程）后再通过 acs 启动，否则代理设置不会生效"
        ),
        Err(error) => bail!(
            "无法检查 Antigravity 运行状态（{error:#}）；为避免已运行实例忽略代理设置，已阻止启动，请确认完全退出后重试"
        ),
        Ok(false) => {}
    }
    plan.spawn()?;
    Ok(())
}

pub fn spawn_antigravity(plan: &Plan) -> Result<()> {
    spawn_antigravity_with(plan, is_antigravity_running)
}
pub fn cli_executable(agent: Agent) -> PathBuf {
    let stem = match agent {
        Agent::Codex => "codex",
        Agent::Claude => "claude",
    };
    #[cfg(windows)]
    if let Some(path) = std::env::var_os("PATH") {
        for directory in std::env::split_paths(&path) {
            for extension in ["exe", "cmd"] {
                let candidate = directory.join(format!("{stem}.{extension}"));
                if candidate.is_file() {
                    return candidate;
                }
            }
        }
    }
    PathBuf::from(stem)
}
pub fn open_download(agent: Agent, updates: bool) -> Result<()> {
    open_download_for(agent.into(), updates)
}
pub fn open_download_for(client: Client, updates: bool) -> Result<()> {
    if !client.capabilities().download_links {
        bail!("{} 暂不提供安装或更新下载入口", client.label());
    }
    let agent = client.as_agent().expect("提供下载入口的客户端必为 Agent");
    if agent == Agent::Claude {
        // 桌面版自带更新；下载地址按平台跳转到最新安装包，需要浏览器请求。
        let url = if updates {
            "https://claude.com/download"
        } else if cfg!(target_os = "macos") {
            "https://claude.ai/api/desktop/darwin/universal/dmg/latest/redirect"
        } else if cfg!(all(windows, target_arch = "aarch64")) {
            "https://claude.ai/api/desktop/win32/arm64/setup/latest/redirect"
        } else if cfg!(windows) {
            "https://claude.ai/api/desktop/win32/x64/setup/latest/redirect"
        } else {
            "https://code.claude.com/docs/en/setup"
        };
        open::that(url)?;
        return Ok(());
    }
    #[cfg(windows)]
    {
        let uri = if updates {
            "ms-windows-store://downloadsandupdates"
        } else {
            "ms-windows-store://pdp/?ProductId=9PLM9XGG6VKS"
        };
        if open::that(uri).is_ok() {
            return Ok(());
        }
        open::that("https://apps.microsoft.com/detail/9PLM9XGG6VKS")?;
    }
    #[cfg(not(windows))]
    {
        let _ = updates;
        open::that("https://chatgpt.com/codex")?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    #[test]
    fn antigravity_plan_sets_proxy_flag_and_env_with_loopback_bypass_and_omits_when_empty() {
        let before: BTreeMap<_, _> = std::env::vars_os().collect();
        let with_proxy = AntigravitySettings {
            proxy: "http://127.0.0.1:7890/".into(),
        }
        .plan(PathBuf::from("Antigravity.exe"), vec!["--example".into()])
        .unwrap();
        assert_eq!(
            with_proxy.args,
            vec!["--example", "--proxy-server=http://127.0.0.1:7890"]
        );
        let env: BTreeMap<_, _> = with_proxy.env.iter().cloned().collect();
        assert_eq!(
            env.get("HTTP_PROXY").map(String::as_str),
            Some("http://127.0.0.1:7890")
        );
        assert_eq!(
            env.get("HTTPS_PROXY").map(String::as_str),
            Some("http://127.0.0.1:7890")
        );
        assert_eq!(
            env.get("ALL_PROXY").map(String::as_str),
            Some("http://127.0.0.1:7890")
        );
        let no_proxy = env.get("NO_PROXY").map(String::as_str).unwrap_or("");
        assert!(no_proxy.contains("localhost"));
        assert!(no_proxy.contains("127.0.0.1"));
        assert!(no_proxy.contains("::1"));
        assert_eq!(env.get("NODE_USE_ENV_PROXY").map(String::as_str), Some("1"));
        assert!(with_proxy.remove_env.is_empty());

        let without_proxy = AntigravitySettings {
            proxy: "   ".into(),
        }
        .plan(PathBuf::from("Antigravity.exe"), vec!["--example".into()])
        .unwrap();
        assert_eq!(without_proxy.args, vec!["--example"]);
        assert!(without_proxy.env.is_empty());
        assert!(without_proxy.remove_env.is_empty());

        assert!(AntigravitySettings {
            proxy: "http://user:pass@127.0.0.1:7890".into(),
        }
        .plan(PathBuf::from("Antigravity.exe"), Vec::new())
        .is_err());

        assert_eq!(before, std::env::vars_os().collect());
    }

    #[test]
    fn antigravity_discovery_and_running_checks_block_missing_running_and_probe_errors() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("Antigravity.exe");
        let existing = dir.path().join("bin").join("Antigravity.exe");
        std::fs::create_dir_all(existing.parent().unwrap()).unwrap();
        std::fs::write(&existing, b"example").unwrap();
        assert_eq!(
            find_antigravity_in([missing.clone(), existing.clone()]),
            Some(existing.clone())
        );
        assert_eq!(find_antigravity_in([missing.clone()]), None);

        let plan_missing = AntigravitySettings {
            proxy: "http://127.0.0.1:7890".into(),
        }
        .plan(missing, Vec::new())
        .unwrap();
        let err = spawn_antigravity_with(&plan_missing, |_| Ok(false)).unwrap_err();
        assert!(err.to_string().contains("未找到"), "{err:#}");

        let plan_existing = AntigravitySettings {
            proxy: "http://127.0.0.1:7890".into(),
        }
        .plan(existing, Vec::new())
        .unwrap();
        let running = spawn_antigravity_with(&plan_existing, |_| Ok(true)).unwrap_err();
        assert!(running.to_string().contains("正在运行"), "{running:#}");
        assert!(running.to_string().contains("完全退出"), "{running:#}");

        let failed_check =
            spawn_antigravity_with(&plan_existing, |_| bail!("example probe error")).unwrap_err();
        assert!(
            failed_check
                .to_string()
                .contains("无法检查 Antigravity 运行状态"),
            "{failed_check:#}"
        );
        assert!(
            failed_check.to_string().contains("已阻止启动"),
            "{failed_check:#}"
        );
    }

    #[test]
    fn process_enumeration_finds_current_process_and_matcher_excludes_self() {
        let processes = running_processes().unwrap();
        let self_pid = std::process::id();
        let self_name = std::env::current_exe()
            .unwrap()
            .file_name()
            .unwrap()
            .to_string_lossy()
            .into_owned();
        assert!(
            processes
                .iter()
                .any(|(pid, name)| *pid == self_pid && name.eq_ignore_ascii_case(&self_name)),
            "expected current process ({self_pid}, {self_name}) in process snapshot"
        );
        let sample = vec![
            (self_pid, "Antigravity.exe".to_owned()),
            (self_pid + 1, "Other.exe".to_owned()),
        ];
        assert!(!matches_running_process(
            &sample,
            self_pid,
            "Antigravity.exe"
        ));
        let other = vec![(self_pid + 2, "antigravity.exe".to_owned())];
        if cfg!(any(windows, target_os = "macos")) {
            assert!(matches_running_process(&other, self_pid, "Antigravity.exe"));
        }
        let exact = vec![(self_pid + 3, "Antigravity".to_owned())];
        assert!(matches_running_process(&exact, self_pid, "Antigravity"));
        assert!(!matches_running_process(
            &exact,
            self_pid,
            "acs-antigravity"
        ));
    }

    #[test]
    fn antigravity_credential_guard_blocks_desktop_language_server_agy_and_probe_errors() {
        let self_pid = std::process::id();
        let targets = antigravity_process_names();
        // 仅自身或无关进程运行时放行。
        assert!(check_processes_not_running_with(
            || Ok(vec![
                (self_pid, targets[0].to_owned()),
                (self_pid + 1, "unrelated".to_owned()),
            ]),
            self_pid,
            targets,
        )
        .is_ok());
        // 任一受管进程（桌面版、language_server、agy）运行中均阻止。
        for name in targets {
            let err = check_processes_not_running_with(
                || Ok(vec![(self_pid + 10, (*name).to_owned())]),
                self_pid,
                targets,
            )
            .unwrap_err();
            assert!(err.to_string().contains(name), "{err:#}");
            assert!(err.to_string().contains("完全退出"), "{err:#}");
        }
        // 枚举失败时 fail-closed 阻止修改凭据。
        let err =
            check_processes_not_running_with(|| bail!("example enum failure"), self_pid, targets)
                .unwrap_err();
        assert!(err.to_string().contains("已阻止修改凭据"), "{err:#}");
    }

    #[test]
    fn antigravity_spawn_passes_proxy_env_and_args_to_child_without_mutating_parent() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("probe.txt");
        let before: BTreeMap<_, _> = std::env::vars_os().collect();
        #[cfg(windows)]
        let (exe, base_args) = {
            let script = dir.path().join("example-ag-probe.cmd");
            std::fs::write(
                &script,
                format!(
                    "@echo off\r\necho HTTP=%HTTP_PROXY%>\"{}\"\r\necho HTTPS=%HTTPS_PROXY%>>\"{}\"\r\necho NO=%NO_PROXY%>>\"{}\"\r\necho ARGS=%*>>\"{}\"\r\n",
                    out.display(),
                    out.display(),
                    out.display(),
                    out.display()
                ),
            )
            .unwrap();
            let comspec = std::env::var_os("ComSpec").unwrap_or_else(|| "cmd.exe".into());
            (
                PathBuf::from(comspec),
                vec!["/c".into(), script.to_string_lossy().into_owned()],
            )
        };
        #[cfg(unix)]
        let (exe, base_args) = {
            use std::os::unix::fs::PermissionsExt;
            let script = dir.path().join("example-ag-probe.sh");
            std::fs::write(
                &script,
                format!(
                    "#!/bin/sh\nprintf 'HTTP=%s\\nHTTPS=%s\\nNO=%s\\nARGS=%s\\n' \"$HTTP_PROXY\" \"$HTTPS_PROXY\" \"$NO_PROXY\" \"$*\" > '{}'\n",
                    out.display()
                ),
            )
            .unwrap();
            std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
            (script, Vec::new())
        };
        let plan = AntigravitySettings {
            proxy: "http://127.0.0.1:7890".into(),
        }
        .plan(exe, base_args)
        .unwrap();
        spawn_antigravity_with(&plan, |_| Ok(false)).unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let text = loop {
            if let Ok(text) = std::fs::read_to_string(&out) {
                if text
                    .lines()
                    .last()
                    .is_some_and(|line| line.starts_with("ARGS="))
                    && text.ends_with('\n')
                {
                    break text;
                }
            }
            assert!(
                std::time::Instant::now() < deadline,
                "antigravity probe did not finish writing output"
            );
            std::thread::sleep(std::time::Duration::from_millis(30));
        };
        assert!(text.contains("HTTP=http://127.0.0.1:7890"), "{text}");
        assert!(text.contains("HTTPS=http://127.0.0.1:7890"), "{text}");
        assert!(text.contains("NO=localhost,127.0.0.1,::1"), "{text}");
        assert!(
            text.contains("--proxy-server=http://127.0.0.1:7890"),
            "{text}"
        );
        assert_eq!(before, std::env::vars_os().collect());
    }
}

#[cfg(all(test, target_os = "macos"))]
mod macos_tests {
    use super::*;
    use std::fs;

    fn app(root: &Path, name: &str, executable: &str, identifier: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let executable_name = executable;
        let contents = root.join(name).join("Contents");
        let executable = contents.join("MacOS").join(executable);
        fs::create_dir_all(executable.parent().unwrap()).unwrap();
        fs::write(&executable, b"example").unwrap();
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o755)).unwrap();
        let mut info = plist::Dictionary::new();
        info.insert(
            "CFBundleExecutable".into(),
            plist::Value::String(executable_name.into()),
        );
        info.insert(
            "CFBundleIdentifier".into(),
            plist::Value::String(identifier.into()),
        );
        plist::to_file_xml(contents.join("Info.plist"), &info).unwrap();
        executable
    }

    #[test]
    fn discovers_current_and_legacy_codex_bundle_names() {
        for (bundle, executable) in [("ChatGPT.app", "ChatGPT"), ("Codex.app", "Codex")] {
            let directory = tempfile::tempdir().unwrap();
            let expected = app(directory.path(), bundle, executable, "com.openai.codex");
            assert_eq!(
                macos_codex_executable_in([directory.path().to_path_buf()]),
                Some(expected)
            );
        }
    }

    #[test]
    fn discovers_renamed_nested_bundle_after_missing_root() {
        let directory = tempfile::tempdir().unwrap();
        let expected = app(
            directory.path(),
            "Tools/My renamed client.app",
            "Different Binary",
            "com.openai.codex",
        );
        assert_eq!(
            macos_codex_executable_in([directory.path().join("missing"), directory.path().into()]),
            Some(expected)
        );
    }

    #[test]
    fn rejects_non_executable_and_unsafe_executable_names() {
        use std::os::unix::fs::PermissionsExt;
        let directory = tempfile::tempdir().unwrap();
        let executable = app(directory.path(), "Codex.app", "Codex", "com.openai.codex");
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(macos_codex_bundle_executable(&directory.path().join("Codex.app")).is_none());
        app(
            directory.path(),
            "Unsafe.app",
            "../outside",
            "com.openai.codex",
        );
        assert!(macos_codex_bundle_executable(&directory.path().join("Unsafe.app")).is_none());
    }

    #[test]
    fn ignores_non_codex_chatgpt_bundle() {
        let directory = tempfile::tempdir().unwrap();
        app(
            directory.path(),
            "ChatGPT.app",
            "ChatGPT",
            "com.openai.chat",
        );
        assert_eq!(
            macos_codex_executable_in([directory.path().to_path_buf()]),
            None
        );
    }
}
