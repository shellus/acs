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
    /// 启动前强制退出同一客户端已在运行的桌面版，确保代理与启动参数生效（Electron 单实例会忽略新参数）。
    pub fn spawn_desktop(&self, plan: &Plan) -> Result<()> {
        match self {
            Launch::Agent(settings) => {
                let mut matcher = desktop_matcher(settings.agent.into());
                matcher.executables.push(plan.executable.clone());
                force_quit(&matcher)?;
                plan.spawn_desktop()
            }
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
        #[cfg(windows)]
        if let Some(package) = windows::package_for(&self.executable) {
            return windows::spawn_packaged(self, &package);
        }
        self.command()
            .spawn()
            .map(|_| ())
            .with_context(|| format!("无法启动 {}", self.executable.display()))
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

/// 运行中的进程：可执行文件名、父进程、可执行文件路径与创建时间（无权限读取时为空）。
/// 创建时间只用于同平台内比较先后，判断父进程 PID 是否已被复用。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct ProcessInfo {
    pub pid: u32,
    pub ppid: u32,
    pub name: String,
    pub path: Option<PathBuf>,
    pub start: Option<u64>,
}

fn running_processes() -> Result<Vec<ProcessInfo>> {
    #[cfg(windows)]
    {
        windows::running_processes()
    }
    #[cfg(target_os = "macos")]
    {
        let output = Command::new("/bin/ps")
            .args(["-A", "-o", "pid=,ppid=,comm="])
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
            let mut fields = line.trim_start().splitn(3, char::is_whitespace);
            let (Some(pid), Some(rest)) = (fields.next(), fields.next()) else {
                continue;
            };
            let (Ok(pid), Some(comm)) = (pid.parse::<u32>(), fields.next()) else {
                continue;
            };
            let ppid = rest.trim().parse::<u32>().unwrap_or(0);
            let comm = Path::new(comm.trim());
            // `comm` 可能是相对的 argv[0]；可执行文件绝对路径以 proc_pidpath 为准。
            let path =
                macos_process_path(pid).or_else(|| comm.is_absolute().then(|| comm.to_path_buf()));
            let name = path
                .as_deref()
                .unwrap_or(comm)
                .file_name()
                .and_then(|n| n.to_str())
                .map(str::to_owned);
            if let Some(name) = name {
                list.push(ProcessInfo {
                    pid,
                    ppid,
                    name,
                    path,
                    start: None,
                });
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
            let dir = entry.path();
            let path = std::fs::read_link(dir.join("exe")).ok();
            let name = path
                .as_ref()
                .and_then(|target| target.file_name().map(|n| n.to_string_lossy().into_owned()))
                .or_else(|| {
                    std::fs::read_to_string(dir.join("comm"))
                        .ok()
                        .map(|s| s.trim_end_matches(['\r', '\n']).to_owned())
                });
            // /proc/<pid>/stat：`pid (comm) state ppid ... starttime(第 22 项)`，comm 可含空格，从最后一个 `)` 之后解析。
            let stat = std::fs::read_to_string(dir.join("stat")).unwrap_or_default();
            let fields: Vec<&str> = stat
                .rsplit_once(')')
                .map(|(_, rest)| rest.split_whitespace().collect())
                .unwrap_or_default();
            // 僵尸进程已退出、只等父进程回收，不会再读写配置，也无法被结束。
            if matches!(fields.first(), Some(&"Z" | &"X")) {
                continue;
            }
            let ppid = fields.get(1).and_then(|v| v.parse().ok()).unwrap_or(0);
            let start = fields.get(19).and_then(|v| v.parse().ok());
            if let Some(name) = name {
                list.push(ProcessInfo {
                    pid,
                    ppid,
                    name,
                    path,
                    start,
                });
            }
        }
        Ok(list)
    }
    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
    {
        bail!("当前平台不支持检查进程运行状态")
    }
}

#[cfg(target_os = "macos")]
fn macos_process_path(pid: u32) -> Option<PathBuf> {
    use std::os::unix::ffi::OsStrExt;
    extern "C" {
        fn proc_pidpath(pid: i32, buffer: *mut std::ffi::c_void, size: u32) -> i32;
    }
    const PROC_PIDPATHINFO_MAXSIZE: usize = 4096;
    let mut buffer = vec![0u8; PROC_PIDPATHINFO_MAXSIZE];
    let len = unsafe { proc_pidpath(pid as i32, buffer.as_mut_ptr().cast(), buffer.len() as u32) };
    (len > 0).then(|| PathBuf::from(std::ffi::OsStr::from_bytes(&buffer[..len as usize])))
}

/// 强制结束进程；进程已退出或无权限时忽略，由调用方重新枚举确认结果。
fn terminate_process(pid: u32) {
    #[cfg(windows)]
    windows::terminate(pid);
    #[cfg(unix)]
    {
        let _ = Command::new("kill")
            .args(["-KILL", &pid.to_string()])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
    }
}

/// 需要强制退出的进程：按可执行文件名、安装目录前缀、MSIX 包族或完整路径匹配，并连带其子进程树。
#[derive(Clone, Debug, Default)]
pub(crate) struct Matcher {
    pub label: String,
    pub names: Vec<&'static str>,
    pub roots: Vec<PathBuf>,
    /// 不直接匹配的目录与包族：由 acs 通过官方命令重启的 Codex app-server daemon；
    /// 只结束 CLI 时的桌面版（Windows 上桌面版 `Claude.exe` 与 CLI `claude.exe` 同名）。
    pub exclude_roots: Vec<PathBuf>,
    pub exclude_package_families: Vec<String>,
    /// MSIX 包族 `<包名>_<发布者 ID>`：匹配任意版本的包目录 `<包名>_<版本>_<架构>_<资源>_<发布者 ID>`，
    /// 覆盖已安装更新但旧版本仍在运行的情况。
    pub package_families: Vec<String>,
    pub executables: Vec<PathBuf>,
}

fn path_key(path: &Path) -> String {
    let text = path.to_string_lossy();
    let text = text.trim_end_matches(['/', '\\']);
    if cfg!(windows) {
        text.replace('/', "\\").to_lowercase()
    } else {
        text.to_owned()
    }
}

impl Matcher {
    fn matches(&self, process: &ProcessInfo) -> bool {
        let sep = std::path::MAIN_SEPARATOR;
        let under = |key: &str, root: &Path| {
            let root = path_key(root);
            !root.is_empty() && (key == root || key.starts_with(&format!("{root}{sep}")))
        };
        let in_family = |key: &str, families: &[String]| {
            key.split(['/', '\\']).any(|component| {
                let parts: Vec<&str> = component.split('_').collect();
                parts.len() == 5
                    && families.iter().any(|family| {
                        family.eq_ignore_ascii_case(&format!("{}_{}", parts[0], parts[4]))
                    })
            })
        };
        let key = process.path.as_deref().map(path_key);
        if key.as_deref().is_some_and(|key| {
            self.exclude_roots.iter().any(|root| under(key, root))
                || in_family(key, &self.exclude_package_families)
        }) {
            return false;
        }
        // 仅 Windows 文件名不区分大小写；macOS 上 Claude CLI 的 `claude` 不能匹配桌面版 `Claude`。
        let name_matches = self.names.iter().any(|name| {
            if cfg!(windows) {
                process.name.eq_ignore_ascii_case(name)
            } else {
                process.name == *name
            }
        });
        if name_matches {
            return true;
        }
        let Some(key) = key else {
            return false;
        };
        in_family(&key, &self.package_families)
            || self.executables.iter().any(|exe| path_key(exe) == key)
            || self.roots.iter().any(|root| under(&key, root))
    }
}

/// 当前进程及其祖先进程；强制退出时跳过它们，避免结束调用 acs 的终端或 Agent 导致事务中断。
fn lineage(processes: &[ProcessInfo], self_pid: u32) -> std::collections::HashSet<u32> {
    let parents: std::collections::HashMap<u32, u32> =
        processes.iter().map(|p| (p.pid, p.ppid)).collect();
    let mut protected = std::collections::HashSet::from([self_pid]);
    let mut current = self_pid;
    while let Some(&parent) = parents.get(&current) {
        if parent == 0 || !protected.insert(parent) {
            break;
        }
        current = parent;
    }
    protected
}

/// 匹配进程及其子进程树（桌面版拉起的 app-server 等可能位于安装目录之外），跳过受保护进程。
/// 子进程创建时间早于父进程时说明父 PID 已被复用，不视为子进程。
fn victims<'a>(
    processes: &'a [ProcessInfo],
    protected: &std::collections::HashSet<u32>,
    matcher: &Matcher,
) -> Vec<&'a ProcessInfo> {
    let by_pid: std::collections::HashMap<u32, &ProcessInfo> =
        processes.iter().map(|p| (p.pid, p)).collect();
    let mut selected: std::collections::HashSet<u32> = processes
        .iter()
        .filter(|p| !protected.contains(&p.pid) && matcher.matches(p))
        .map(|p| p.pid)
        .collect();
    loop {
        let added: Vec<u32> = processes
            .iter()
            .filter(|p| {
                !selected.contains(&p.pid)
                    && !protected.contains(&p.pid)
                    && p.ppid != p.pid
                    && selected.contains(&p.ppid)
                    && by_pid
                        .get(&p.ppid)
                        .is_some_and(|parent| match (parent.start, p.start) {
                            (Some(parent), Some(child)) => child >= parent,
                            _ => true,
                        })
            })
            .map(|p| p.pid)
            .collect();
        if added.is_empty() {
            break;
        }
        selected.extend(added);
    }
    processes
        .iter()
        .filter(|p| selected.contains(&p.pid))
        .collect()
}

fn force_quit_with(
    list: &dyn Fn() -> Result<Vec<ProcessInfo>>,
    terminate: &dyn Fn(u32),
    matcher: &Matcher,
    self_pid: u32,
    timeout: std::time::Duration,
) -> Result<()> {
    let deadline = std::time::Instant::now() + timeout;
    loop {
        let processes = list().map_err(|error| {
            anyhow::anyhow!(
                "无法检查 {} 运行状态（{error:#}）；为避免运行中的进程与配置切换冲突，已阻止继续",
                matcher.label
            )
        })?;
        let protected = lineage(&processes, self_pid);
        let victims = victims(&processes, &protected, matcher);
        if victims.is_empty() {
            return Ok(());
        }
        if std::time::Instant::now() >= deadline {
            let names: Vec<String> = victims
                .iter()
                .map(|p| format!("{}（PID {}）", p.name, p.pid))
                .collect();
            bail!(
                "无法强制退出 {}：{} 仍在运行，已阻止继续",
                matcher.label,
                names.join("、")
            );
        }
        for victim in victims {
            terminate(victim.pid);
        }
        std::thread::sleep(std::time::Duration::from_millis(150));
    }
}

fn force_quit(matcher: &Matcher) -> Result<()> {
    force_quit_with(
        &running_processes,
        &terminate_process,
        matcher,
        std::process::id(),
        std::time::Duration::from_secs(5),
    )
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

/// Codex / Claude 桌面版的安装目录；只匹配桌面版，不包括 npm 安装的 CLI。
fn desktop_roots(agent: Agent) -> Vec<PathBuf> {
    #[allow(unused_mut)]
    let mut roots = Vec::new();
    #[cfg(windows)]
    {
        if agent == Agent::Claude {
            if let Some(dir) = dirs::data_local_dir()
                .map(|dir| dir.join("AnthropicClaude"))
                .filter(|dir| dir.is_dir())
            {
                roots.push(dir);
            }
        }
    }
    #[cfg(target_os = "macos")]
    {
        if let Some(bundle) = desktop_executable_for(agent.into())
            .ok()
            .and_then(|exe| exe.ancestors().nth(3).map(Path::to_path_buf))
        {
            roots.push(bundle);
        }
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    let _ = agent;
    roots
}

/// 需要强制退出的客户端范围：桌面版与 / 或 CLI。Antigravity 的桌面版与 agy CLI 共用凭据，总是一起结束。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct QuitScope {
    pub client: Client,
    pub desktop: bool,
    pub cli: bool,
}

fn cli_process_name(agent: Agent) -> &'static str {
    match (agent, cfg!(windows)) {
        (Agent::Codex, true) => "codex.exe",
        (Agent::Codex, false) => "codex",
        (Agent::Claude, true) => "claude.exe",
        (Agent::Claude, false) => "claude",
    }
}

fn scope_matcher(scope: QuitScope, codex_home: Option<&Path>) -> Matcher {
    let Some(agent) = scope.client.as_agent() else {
        return Matcher {
            label: "Antigravity 桌面版与 agy CLI".into(),
            names: antigravity_process_names().to_vec(),
            ..Default::default()
        };
    };
    let mut matcher = Matcher::default();
    let mut parts = Vec::new();
    let roots = desktop_roots(agent);
    #[cfg(windows)]
    let families = windows::package_families(agent);
    #[cfg(not(windows))]
    let families: Vec<String> = Vec::new();
    if scope.desktop {
        parts.push("桌面版");
        matcher.roots = roots;
        matcher.package_families = families;
    } else {
        matcher.exclude_roots = roots;
        matcher.exclude_package_families = families;
    }
    if scope.cli {
        parts.push("CLI");
        matcher.names.push(cli_process_name(agent));
        if let (Agent::Codex, Some(home)) = (agent, codex_home) {
            matcher
                .exclude_roots
                .push(home.join("packages").join("app-server-daemon"));
        }
    }
    matcher.label = format!("{} {}", agent.label(), parts.join("与"));
    matcher
}

/// 切换配置或凭据前强制退出客户端及其子进程树，跳过 acs 自身及祖先进程（调用 acs 的终端或 Agent）。
/// Codex / Claude 桌面版按安装目录匹配，CLI 按进程名匹配；Codex app-server daemon 不在此结束，由保存后自动重启。
/// Antigravity 结束桌面版、language_server 与 agy CLI（agy 会回写刷新后的令牌）。枚举失败或超时仍在运行时阻止继续。
pub fn force_quit_scope(scope: QuitScope, roots: &crate::Roots) -> Result<()> {
    force_quit(&scope_matcher(scope, Some(&roots.codex)))
}

fn desktop_matcher(client: Client) -> Matcher {
    scope_matcher(
        QuitScope {
            client,
            desktop: true,
            cli: false,
        },
        None,
    )
}

fn spawn_antigravity_with(plan: &Plan, quit: impl FnOnce(&Matcher) -> Result<()>) -> Result<()> {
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
    let mut matcher = desktop_matcher(Client::Antigravity);
    matcher.executables.push(plan.executable.clone());
    quit(&matcher)?;
    plan.spawn()?;
    Ok(())
}

pub fn spawn_antigravity(plan: &Plan) -> Result<()> {
    spawn_antigravity_with(plan, force_quit)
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
    #[cfg(target_os = "linux")]
    #[test]
    fn exited_but_unreaped_children_are_not_running_processes() {
        let mut child = std::process::Command::new("sleep")
            .arg("30")
            .spawn()
            .unwrap();
        let pid = child.id();
        let listed = || {
            super::running_processes()
                .unwrap()
                .iter()
                .any(|p| p.pid == pid)
        };
        assert!(listed());
        child.kill().unwrap();
        let state = || std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap();
        while !state().contains(") Z ") {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(!listed());
        child.wait().unwrap();
    }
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
    fn antigravity_discovery_and_spawn_force_quits_before_launch() {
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

        let plan = |exe: PathBuf| {
            AntigravitySettings {
                proxy: "http://127.0.0.1:7890".into(),
            }
            .plan(exe, Vec::new())
            .unwrap()
        };
        let err = spawn_antigravity_with(&plan(missing), |_| Ok(())).unwrap_err();
        assert!(err.to_string().contains("未找到"), "{err:#}");

        // 启动前以桌面版、agy 与实际可执行文件为目标强制退出；强制退出失败时不启动。
        let err = spawn_antigravity_with(&plan(existing.clone()), |matcher| {
            assert!(matcher.names.contains(&antigravity_process_names()[2]));
            assert_eq!(matcher.executables, vec![existing.clone()]);
            bail!("example quit failure")
        })
        .unwrap_err();
        assert!(err.to_string().contains("example quit failure"), "{err:#}");
    }

    #[test]
    fn process_enumeration_reports_current_process_path_and_lineage() {
        let processes = running_processes().unwrap();
        let self_pid = std::process::id();
        let current = std::fs::canonicalize(std::env::current_exe().unwrap()).unwrap();
        let me = processes
            .iter()
            .find(|p| p.pid == self_pid)
            .expect("current process in snapshot");
        assert!(me
            .name
            .eq_ignore_ascii_case(&current.file_name().unwrap().to_string_lossy()));
        let path = std::fs::canonicalize(me.path.as_ref().expect("current process path")).unwrap();
        assert_eq!(path_key(&path), path_key(&current));
        let protected = lineage(&processes, self_pid);
        assert!(protected.contains(&self_pid));
        assert!(me.ppid == 0 || protected.contains(&me.ppid));
    }

    fn process(pid: u32, ppid: u32, name: &str, path: Option<&Path>) -> ProcessInfo {
        ProcessInfo {
            pid,
            ppid,
            name: name.into(),
            path: path.map(Path::to_path_buf),
            start: None,
        }
    }

    #[test]
    fn force_quit_kills_matching_desktop_and_agy_but_spares_cli_ancestors_and_fails_closed() {
        use std::sync::Mutex;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("Example.App");
        let inside = root.join("app").join("Example.exe");
        let sibling = dir.path().join("Example.AppOther").join("Example.exe");
        let cli = dir.path().join("npm").join("codex.exe");
        let agy = antigravity_process_names()[2];
        let table = Mutex::new(vec![
            process(1, 0, "init", None),
            process(10, 1, agy, None), // 调用 acs 的 agy：祖先进程，不结束
            process(11, 10, "acs", None),
            process(20, 1, agy, None),
            process(21, 1, "Example.exe", Some(&inside)),
            process(22, 1, "Example.exe", Some(&sibling)),
            process(23, 1, "codex.exe", Some(&cli)),
        ]);
        let killed = Mutex::new(Vec::new());
        let matcher = Matcher {
            label: "example".into(),
            names: antigravity_process_names().to_vec(),
            roots: vec![root.clone()],
            ..Default::default()
        };
        force_quit_with(
            &|| Ok(table.lock().unwrap().clone()),
            &|pid| {
                killed.lock().unwrap().push(pid);
                table.lock().unwrap().retain(|p| p.pid != pid);
            },
            &matcher,
            11,
            std::time::Duration::from_secs(5),
        )
        .unwrap();
        let mut killed = killed.into_inner().unwrap();
        killed.sort();
        assert_eq!(killed, vec![20, 21]);

        // 无匹配进程时不结束任何进程。
        force_quit_with(
            &|| Ok(table.lock().unwrap().clone()),
            &|pid| panic!("unexpected kill {pid}"),
            &matcher,
            11,
            std::time::Duration::from_secs(5),
        )
        .unwrap();

        // 枚举失败 fail-closed。
        let err = force_quit_with(
            &|| bail!("example enum failure"),
            &|_| {},
            &matcher,
            11,
            std::time::Duration::from_secs(5),
        )
        .unwrap_err();
        assert!(err.to_string().contains("已阻止继续"), "{err:#}");

        // 结束后仍在运行（无权限或立即重启）时超时阻止。
        let stubborn = vec![process(30, 1, agy, None)];
        let err = force_quit_with(
            &|| Ok(stubborn.clone()),
            &|_| {},
            &matcher,
            11,
            std::time::Duration::from_millis(300),
        )
        .unwrap_err();
        assert!(err.to_string().contains("PID 30"), "{err:#}");
    }

    #[test]
    fn victims_include_process_tree_package_family_versions_and_skip_excluded_daemon() {
        let base = if cfg!(windows) {
            PathBuf::from(r"C:\Program Files\WindowsApps")
        } else {
            PathBuf::from("/opt/apps")
        };
        let old_version = base
            .join("Example.Codex_1.0.0.0_x64__examplepub")
            .join("app")
            .join("Example.exe");
        let other_publisher = base
            .join("Example.Codex_1.0.0.0_x64__otherpub")
            .join("app")
            .join("Example.exe");
        let home = base.join("home").join(".codex");
        let daemon = home
            .join("packages")
            .join("app-server-daemon")
            .join("bin")
            .join(cli_process_name(Agent::Codex));
        let bundled = base
            .join("home")
            .join("bin")
            .join(cli_process_name(Agent::Codex));
        let started = |pid, ppid, name: &str, path: Option<&Path>, start| ProcessInfo {
            start: Some(start),
            ..process(pid, ppid, name, path)
        };
        let processes = vec![
            started(1, 0, "init", None, 0),
            started(10, 1, "Example.exe", Some(&old_version), 100),
            started(11, 10, "app-server", Some(&bundled), 110), // 子进程：位于安装目录外
            started(12, 11, "shell", None, 120),                // 孙进程
            started(13, 10, "stale", None, 50),                 // 父 PID 被复用：早于父进程创建
            started(20, 1, "Example.exe", Some(&other_publisher), 100),
            started(30, 1, cli_process_name(Agent::Codex), Some(&daemon), 100),
            started(31, 1, cli_process_name(Agent::Codex), None, 100),
        ];
        let matcher = Matcher {
            label: "example".into(),
            names: vec![cli_process_name(Agent::Codex)],
            package_families: vec!["Example.Codex_examplepub".into()],
            exclude_roots: vec![home.join("packages").join("app-server-daemon")],
            ..Default::default()
        };
        let protected = lineage(&processes, 1);
        let mut pids: Vec<u32> = victims(&processes, &protected, &matcher)
            .iter()
            .map(|p| p.pid)
            .collect();
        pids.sort();
        assert_eq!(pids, vec![10, 11, 12, 31]);
    }

    #[test]
    fn cli_only_scope_spares_same_named_desktop_in_excluded_package() {
        let desktop = PathBuf::from("apps")
            .join("Example.Claude_1.0.0.0_x64__examplepub")
            .join("app")
            .join(cli_process_name(Agent::Claude));
        let matcher = Matcher {
            label: "example".into(),
            names: vec![cli_process_name(Agent::Claude)],
            exclude_package_families: vec!["Example.Claude_examplepub".into()],
            ..Default::default()
        };
        assert!(!matcher.matches(&process(
            1,
            0,
            cli_process_name(Agent::Claude),
            Some(&desktop)
        )));
        assert!(matcher.matches(&process(2, 0, cli_process_name(Agent::Claude), None)));
    }

    #[test]
    fn cli_names_are_case_sensitive_outside_windows() {
        let matcher = scope_matcher(
            QuitScope {
                client: Client::Claude,
                desktop: false,
                cli: true,
            },
            None,
        );
        let desktop = process(5, 1, "Claude", None);
        let cli = process(6, 1, cli_process_name(Agent::Claude), None);
        assert!(matcher.matches(&cli));
        assert!(!matcher.matches(&desktop));
        assert!(matcher.label.contains("CLI") && !matcher.label.contains("桌面版"));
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
        spawn_antigravity_with(&plan, |_| Ok(())).unwrap();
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
