mod display;
mod environment;
mod interactive;
use acs_core::{Agent, Client, CustomFields, Draft, Mode, Roots, Session, Store};
use anyhow::{bail, Context, Result};
use clap::{Args, CommandFactory, Parser, Subcommand, ValueEnum};
use std::{
    io::{self, IsTerminal, Write},
    path::PathBuf,
};

#[derive(Parser)]
#[command(
    version,
    about = "管理 Codex、Claude 与 Antigravity 的连接与启动；无参进入全屏 TUI，显式启动客户端"
)]
struct Cli {
    /// 把全部配置根目录放到该目录下，用于隔离测试
    #[arg(long, global = true)]
    root: Option<PathBuf>,
    /// 客户端；run、proxy 与 TUI 使用，ls 用它过滤
    #[arg(long, value_enum, global = true)]
    agent: Option<ClientArg>,
    #[command(subcommand)]
    command: Option<Action>,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
enum ClientArg {
    Codex,
    Claude,
    Antigravity,
}
impl From<ClientArg> for Client {
    fn from(value: ClientArg) -> Self {
        match value {
            ClientArg::Codex => Client::Codex,
            ClientArg::Claude => Client::Claude,
            ClientArg::Antigravity => Client::Antigravity,
        }
    }
}
#[derive(Clone, Copy, ValueEnum)]
enum Kind {
    Official,
    Custom,
}
impl From<Kind> for Mode {
    fn from(k: Kind) -> Self {
        match k {
            Kind::Official => Mode::Official,
            Kind::Custom => Mode::Custom,
        }
    }
}
/// 自定义 API 的可编辑字段；未给出的字段保持原值。
#[derive(Args, Default)]
struct ApiFields {
    /// 提供者显示名称
    #[arg(short, long)]
    provider: Option<String>,
    #[arg(short, long)]
    url: Option<String>,
    /// API Key；写在命令行会进入 shell 历史与进程列表
    #[arg(short, long)]
    key: Option<String>,
    #[arg(short, long)]
    model: Option<String>,
    #[arg(short, long)]
    effort: Option<String>,
    /// 此配置的 HTTP 代理，空字符串表示直连
    #[arg(long)]
    proxy: Option<String>,
}
impl ApiFields {
    fn apply(&self, f: &mut CustomFields) {
        let pairs = [
            (&self.provider, &mut f.provider_name),
            (&self.url, &mut f.base_url),
            (&self.key, &mut f.api_key),
            (&self.model, &mut f.model),
            (&self.effort, &mut f.effort),
            (&self.proxy, &mut f.proxy_url),
        ];
        for (value, slot) in pairs {
            if let Some(value) = value {
                *slot = value.clone();
            }
        }
    }
    fn is_empty(&self) -> bool {
        self.provider.is_none()
            && self.url.is_none()
            && self.key.is_none()
            && self.model.is_none()
            && self.effort.is_none()
            && self.proxy.is_none()
    }
}

#[derive(Subcommand)]
enum Action {
    /// 逐项诊断依赖、环境、Agent 版本及文件漂移
    Doctor,
    /// CLI 版本与校验更新（不更新 GUI）
    #[command(name = "self")]
    SelfCommand {
        #[command(subcommand)]
        command: SelfAction,
    },
    /// 管理 Agent 的 npm 全局安装；与 --agent 客户端选择参数独立
    Agent {
        #[command(subcommand)]
        command: environment::AgentCommand,
    },
    /// 管理 Agent 环境来源与本机选择
    Env {
        #[command(subcommand)]
        command: environment::Command,
    },
    /// 列出全部客户端配置与代理状态；无参且连接终端时进入 TUI
    #[command(alias = "list")]
    Ls,
    /// 输出完整编辑草稿（包含凭据），可配合 apply 使用
    Export,
    /// 应用 export 的 JSON 文件，校验文件内 revision
    Apply { file: PathBuf },
    /// 导出仅含自定义 API 的可迁移配置包（含 Key，不含官方账号）
    ExportCustom { file: PathBuf },
    /// 导入自定义配置包，只写配置库，保留当前生效文件
    ImportCustom { file: PathBuf },
    /// 新增配置并保存；不启动
    Add {
        #[arg(value_enum)]
        agent: Option<ClientArg>,
        #[arg(value_enum)]
        kind: Option<Kind>,
        name: Option<String>,
        /// 复制已有自定义 API 配置作为初值
        #[arg(short, long)]
        copy: Option<String>,
        #[command(flatten)]
        fields: ApiFields,
    },
    /// 按 ID、ID 前缀或名称定位自定义 API 配置并修改
    Edit {
        target: Option<String>,
        #[command(flatten)]
        fields: ApiFields,
    },
    /// 按 ID、ID 前缀或名称定位并切换配置；不启动
    Use { target: Option<String> },
    /// 按 ID、ID 前缀或名称定位并改名
    Mv { target: String, name: String },
    /// 按 ID、ID 前缀或名称定位并删除
    Rm {
        target: Option<String>,
        #[arg(short, long)]
        yes: bool,
    },
    /// Codex 官方账号通过粘贴浏览器回调 URL 登录，成功后设为当前
    Login { target: String },
    /// 设置客户端代理（Codex/Claude 官方代理；Antigravity 仅用于从 acs 启动桌面版，不影响 agy CLI）；空字符串禁用；不带参数只显示
    Proxy { url: Option<String> },
    /// 修复 Codex 历史对话的 provider ID 并解除账号归属绑定；先备份
    Repair {
        #[arg(short, long)]
        yes: bool,
    },
    /// 重启正在运行的 Codex app-server daemon
    RestartAppServer {
        /// 确认中断 daemon 上正在运行的轮次
        #[arg(long, short)]
        yes: bool,
    },
    /// 启动已保存配置；--agent 选择客户端（Codex/Claude 默认 CLI，Antigravity 启动桌面版）
    Run {
        /// 启动桌面客户端
        #[arg(short, long)]
        desktop: bool,
        /// 指定客户端可执行文件，跳过自动查找
        #[arg(short = 'x', long)]
        executable: Option<PathBuf>,
        /// 只输出启动计划，不启动
        #[arg(short = 'n', long)]
        dry_run: bool,
        /// 传给客户端自身的参数
        #[arg(last = true)]
        args: Vec<String>,
    },
}

#[derive(Subcommand)]
enum SelfAction {
    Version,
    Update {
        #[arg(long, short)]
        yes: bool,
    },
}

fn main() {
    if let Err(error) = run() {
        eprintln!("操作失败：{error:#}");
        std::process::exit(1);
    }
}
fn confirm(yes: bool, message: &str) -> Result<()> {
    if yes {
        return Ok(());
    }
    if terminal() {
        if interactive::confirmed(message)? {
            return Ok(());
        }
        bail!("已取消，未修改文件");
    }
    eprint!("{message} [y/N] ");
    io::stderr().flush()?;
    let mut input = String::new();
    io::stdin().read_line(&mut input)?;
    if !input.trim().eq_ignore_ascii_case("y") {
        bail!("已取消，未修改文件")
    }
    Ok(())
}
/// 配置 ID 全局唯一，因此 ID、ID 前缀和名称足以定位客户端与模式，不必再写 kind。
/// 按精确 ID、ID 前缀、精确名称、名称前缀逐级匹配；某一级命中多项时要求说得更具体。
fn locate(draft: &Draft, query: &str) -> Result<(Client, Mode, String)> {
    let mut all = Vec::new();
    for agent in Agent::ALL {
        let d = draft.agent(agent);
        for mode in [Mode::Official, Mode::Custom] {
            for p in d.library.profiles(mode) {
                all.push((Client::from(agent), mode, p.id.clone(), p.name.clone()));
            }
        }
    }
    for p in &draft.antigravity.official_accounts {
        all.push((
            Client::Antigravity,
            Mode::Official,
            p.id.clone(),
            p.name.clone(),
        ));
    }
    let matched = |rank: usize| -> Vec<_> {
        all.iter()
            .filter(|(_, _, id, name)| match rank {
                0 => id == query,
                1 => id.starts_with(query),
                2 => name.as_deref().is_some_and(|n| n.trim() == query),
                _ => name.as_deref().is_some_and(|n| n.trim().starts_with(query)),
            })
            .collect()
    };
    for rank in 0..4 {
        match matched(rank).as_slice() {
            [] => continue,
            [only] => return Ok((only.0, only.1, only.2.clone())),
            many => bail!(
                "{query} 匹配到多项配置，请使用以下 ID 之一：{}",
                many.iter()
                    .map(|(c, m, id, _)| format!("{id}（{} {}）", c.label(), m.label()))
                    .collect::<Vec<_>>()
                    .join("、")
            ),
        }
    }
    bail!("找不到配置 {query}")
}

fn ensure_client_matches(selected: Option<ClientArg>, actual: Client, id: &str) -> Result<()> {
    if let Some(expected) = selected.map(Client::from) {
        if expected != actual {
            bail!(
                "配置 {id} 属于 {}，与 --agent {} 不一致",
                actual.label(),
                expected.label()
            );
        }
    }
    Ok(())
}

fn check_client_capability(action: &Action, selected: Option<ClientArg>) -> Result<()> {
    let client = selected.map(Client::from);
    match action {
        Action::Add { agent, kind, .. } => {
            if let Some(c) = agent.or(selected).map(Client::from) {
                let caps = c.capabilities();
                if !caps.has_profiles() {
                    bail!(
                        "{} 当前不支持添加配置；请使用 acs --agent {} proxy 设置代理",
                        c.label(),
                        c.label().to_ascii_lowercase()
                    );
                }
                if matches!(kind, Some(Kind::Custom)) && !caps.custom_api {
                    bail!(
                        "{} 不支持自定义 API 配置；仅支持官方账号（official）与独立代理",
                        c.label()
                    );
                }
                if matches!(kind, Some(Kind::Official)) && !caps.official_accounts {
                    bail!("{} 不支持官方账号管理", c.label());
                }
            }
        }
        Action::Edit { .. } => {
            if let Some(c) = client {
                if !c.capabilities().custom_api {
                    bail!("{} 不支持自定义 API 编辑；官方账号改名请用 mv", c.label());
                }
            }
        }
        Action::Use { .. } | Action::Mv { .. } | Action::Rm { .. } => {
            if let Some(c) = client {
                if !c.capabilities().has_profiles() {
                    bail!(
                        "{} 当前不支持配置条目管理；请使用 acs --agent {} proxy 设置代理",
                        c.label(),
                        c.label().to_ascii_lowercase()
                    );
                }
            }
        }
        Action::Login { .. } => {
            if let Some(c) = client {
                if !c.capabilities().oauth_login {
                    bail!("{} 不支持 CLI OAuth 登录；仅 Codex 官方账号支持", c.label());
                }
            }
        }
        Action::Repair { .. } => {
            if let Some(c) = client {
                if !c.capabilities().history_repair {
                    bail!("{} 不支持历史对话修复；仅 Codex 支持", c.label());
                }
            }
        }
        Action::RestartAppServer { .. } => {
            if let Some(c) = client {
                if !c.capabilities().daemon_restart {
                    bail!("{} 不支持 app-server daemon 重启；仅 Codex 支持", c.label());
                }
            }
        }
        Action::ExportCustom { .. } | Action::ImportCustom { .. } => {
            if let Some(c) = client {
                if !c.capabilities().custom_api {
                    bail!("{} 不支持自定义 API 配置导入导出", c.label());
                }
            }
        }
        _ => {}
    }
    Ok(())
}

fn run() -> Result<()> {
    let cli = Cli::parse();
    if let Some(action) = &cli.command {
        check_client_capability(action, cli.agent)?;
    }
    if !terminal() {
        let missing = match &cli.command {
            Some(Action::Add {
                agent, kind, name, ..
            }) => agent.is_none() || kind.is_none() || name.is_none(),
            Some(
                Action::Edit { target, .. } | Action::Use { target } | Action::Rm { target, .. },
            ) => target.is_none(),
            _ => false,
        };
        if missing {
            Cli::command()
                .error(
                    clap::error::ErrorKind::MissingRequiredArgument,
                    "非终端输入必须提供完整参数；使用 acs <命令> --help 查看用法",
                )
                .exit();
        }
    }
    if cli.agent.is_some()
        && matches!(
            &cli.command,
            Some(
                Action::Env { .. }
                    | Action::Agent { .. }
                    | Action::Doctor
                    | Action::SelfCommand { .. }
            )
        )
    {
        Cli::command()
            .error(
                clap::error::ErrorKind::ArgumentConflict,
                "env/agent/doctor/self 命令使用自己的选择参数，不能同时使用全局 --agent",
            )
            .exit();
    }
    if let Some(Action::Env { command }) = cli.command {
        return environment::run(command, cli.root.as_deref());
    }
    if let Some(Action::Agent { command }) = cli.command {
        return environment::agents(command, cli.root.as_deref());
    }
    if let Some(Action::SelfCommand { command }) = cli.command {
        match command {
            SelfAction::Version => println!("acs CLI {}", env!("CARGO_PKG_VERSION")),
            SelfAction::Update { yes } => {
                if !yes && !terminal() {
                    Cli::command()
                        .error(
                            clap::error::ErrorKind::MissingRequiredArgument,
                            "非终端自更新必须提供 --yes",
                        )
                        .exit();
                }
                confirm(yes, "下载、校验并更新 acs CLI？")?;
                let version = acs_core::self_update::update(
                    &acs_core::self_update::HttpDownloader::new()?,
                    acs_core::self_update::RELEASE_API,
                    &std::env::current_exe()?,
                    std::env::consts::OS,
                    std::env::consts::ARCH,
                )?;
                println!("CLI 已更新至 {version}");
            }
        }
        return Ok(());
    }
    if matches!(cli.command, Some(Action::Doctor)) {
        let paths = match &cli.root {
            Some(p) => acs_core::environment::Paths::under(p),
            None => acs_core::environment::Paths::discover()?,
        };
        let report =
            acs_core::environment::doctor(&paths, &acs_core::environment::command::SystemRunner);
        for c in &report.checks {
            println!(
                "{} {}：{}",
                if c.ok { "通过" } else { "失败" },
                c.name,
                c.detail
            );
            if !c.ok {
                println!("  修复：{}", c.fix);
            }
        }
        if !report.healthy() {
            bail!("诊断发现需处理的项目");
        }
        return Ok(());
    }
    let store = match &cli.root {
        Some(path) => Store::new(Roots::under(path)),
        None => Store::discover()?,
    };
    let result = match cli.command {
        None if terminal() => interactive::menu(store.clone(), cli.agent, cli.root.as_deref()),
        Some(action) if terminal() => {
            interactive::dispatch(store.clone(), action, cli.agent, cli.root.as_deref())
        }
        action => execute(store.clone(), action.unwrap_or(Action::Ls), cli.agent),
    };
    if let Err(error) = &result {
        store.log("CLI", &format!("{error:#}"));
    }
    result
}
fn execute(store: Store, action: Action, selected: Option<ClientArg>) -> Result<()> {
    check_client_capability(&action, selected)?;
    if let Action::RestartAppServer { yes } = action {
        if !yes && !terminal() {
            bail!(
                "{} 请传入 --yes 确认。",
                acs_core::codex_daemon::INTERRUPTION
            );
        }
        confirm(yes, acs_core::codex_daemon::INTERRUPTION)?;
        println!(
            "{}",
            acs_core::codex_daemon::restart(&store.roots)?.message()
        );
        return Ok(());
    }
    if let Action::Repair { yes } = action {
        let provider = acs_core::history::target_provider(&store)?;
        confirm(
            yes,
            &format!(
                "将 Codex 的 sessions、archived_sessions 和 SQLite 历史的 provider ID 对齐为当前模式（{provider}）并解除账号归属绑定；请先关闭正在写入历史的 Codex。继续？"
            ),
        )?;
        let report = acs_core::history::repair(&store, |p| {
            if io::stderr().is_terminal() {
                eprint!("\r{} {}/{}      ", p.phase, p.completed, p.total);
                let _ = io::stderr().flush();
            } else {
                eprintln!("{} {}/{}", p.phase, p.completed, p.total);
            }
        });
        if io::stderr().is_terminal() {
            eprintln!();
        }
        let report = report?;
        println!("{}", serde_json::to_string_pretty(&report)?);
        return Ok(());
    }
    let mut session = Session::open(store)?;
    let revision = session.view().revision;
    let mut draft: Draft = session.original.clone();
    match action {
        Action::Doctor | Action::SelfCommand { .. } | Action::Agent { .. } | Action::Env { .. } => {
            unreachable!("env 在配置会话打开前分发")
        }
        Action::ExportCustom { file } => {
            let count = acs_core::transfer::export(session.store.clone(), &file)?;
            println!("已导出 {count} 条自定义配置");
            Ok(())
        }
        Action::ImportCustom { file } => {
            let count = acs_core::transfer::import(session.store.clone(), &file)?;
            println!("已导入 {count} 条配置；当前生效配置未改写");
            Ok(())
        }
        Action::Ls => {
            display::list(&draft, selected.map(Into::into));
            Ok(())
        }
        Action::Export => {
            println!("{}", serde_json::to_string_pretty(&session.view())?);
            Ok(())
        }
        Action::Apply { file } => {
            let v: acs_core::View = serde_json::from_slice(&std::fs::read(file)?)?;
            let saved = session.save(&v.revision, &v.draft)?;
            println!("已保存配置；未启动客户端");
            daemon_notice(saved.daemon_restart_recommended());
            Ok(())
        }
        Action::Add {
            agent,
            kind,
            name,
            copy,
            fields,
        } => {
            let client: Client = required(agent, "add <agent> <kind> <name>")?.into();
            let mode: Mode = required(kind, "add <agent> <kind> <name>")?.into();
            let name = required(name, "add <agent> <kind> <name>")?;
            if mode == Mode::Custom && !client.capabilities().custom_api {
                bail!(
                    "{} 不支持自定义 API 配置；仅支持官方账号（official）与独立代理",
                    client.label()
                );
            }
            if mode == Mode::Official && !fields.is_empty() {
                bail!("官方账号的凭据由官方客户端登录维护，请只给出名称")
            }
            let id = prepare_add(&mut draft, client, mode, &name, copy.as_deref(), &fields)?;
            save(&mut session, &revision, &draft, client)?;
            eprintln!("配置 ID：{id}");
            if mode == Mode::Official {
                let adopted = match client.as_agent() {
                    Some(agent) => session
                        .original
                        .agent(agent)
                        .library
                        .official_accounts
                        .iter()
                        .find(|p| p.id == id),
                    None => session
                        .original
                        .antigravity
                        .official_accounts
                        .iter()
                        .find(|p| p.id == id),
                }
                .filter(|p| p.official_auth.is_some())
                .map(|p| p.email.clone().or_else(|| p.account_id.clone()));
                match adopted {
                    Some(Some(who)) => eprintln!("已将当前登录 {who} 归属到该账号"),
                    Some(None) => eprintln!("已将当前登录归属到该账号"),
                    None if client == Client::Antigravity => eprintln!(
                        "请在 Antigravity 桌面版或终端运行 agy 登录（桌面版与 agy CLI 共用同一份凭据）；登录后 acs 会自动归属到该账号"
                    ),
                    None => {}
                }
            }
            Ok(())
        }
        Action::Edit { target, fields } => {
            let (client, mode, id) = locate(&draft, &required(target, "请提供配置 ID 或名称")?)?;
            ensure_client_matches(selected, client, &id)?;
            if mode == Mode::Official || !client.capabilities().custom_api {
                bail!("官方账号的凭据由官方客户端登录维护；改名请用 mv")
            }
            let agent = client
                .as_agent()
                .context("当前客户端不支持自定义 API 编辑")?;
            fields.apply(
                draft
                    .agent_mut(agent)
                    .custom_fields
                    .get_mut(&id)
                    .context("API 表单缺失")?,
            );
            save(&mut session, &revision, &draft, client)
        }
        Action::Use { target } => {
            let (client, mode, id) = locate(&draft, &required(target, "请提供配置 ID 或名称")?)?;
            ensure_client_matches(selected, client, &id)?;
            match client.as_agent() {
                Some(agent) => {
                    let target = draft.agent_mut(agent);
                    target.mode = mode;
                    target.library.select(mode, id);
                }
                None => draft.antigravity.select(id),
            }
            save(&mut session, &revision, &draft, client)
        }
        Action::Mv { target, name } => {
            let (client, mode, id) = locate(&draft, &target)?;
            ensure_client_matches(selected, client, &id)?;
            draft.rename_profile(client, mode, &id, &name)?;
            save(&mut session, &revision, &draft, client)
        }
        Action::Rm { target, yes } => {
            let (client, mode, id) = locate(&draft, &required(target, "请提供配置 ID 或名称")?)?;
            ensure_client_matches(selected, client, &id)?;
            confirm(
                yes,
                &format!("删除 {} 的配置 {} 并保存？", client.label(), id),
            )?;
            draft.delete_profile(client, mode, &id)?;
            save(&mut session, &revision, &draft, client)
        }
        Action::Login { target } => {
            let (client, mode, id) = locate(&draft, &target)?;
            ensure_client_matches(selected, client, &id)?;
            if client != Client::Codex || mode != Mode::Official {
                bail!("登录仅支持 Codex 官方账号配置")
            }
            if let Some(restart_recommended) = login_command(session.store.clone(), &id)? {
                daemon_notice(restart_recommended);
            }
            Ok(())
        }
        Action::Proxy { url } => {
            let client = selected.map(Client::from).unwrap_or(Client::Codex);
            let Some(url) = url else {
                println!("{}", draft.client_proxy(client));
                return Ok(());
            };
            draft.set_client_proxy(client, url);
            save(&mut session, &revision, &draft, client)
        }
        Action::Run {
            desktop,
            executable,
            dry_run,
            args,
        } => {
            let client = selected.map(Client::from).unwrap_or(Client::Codex);
            let caps = client.capabilities();
            let desktop = desktop || (!caps.cli_launch && caps.desktop_launch);
            let launch = session.launch_for(&revision, &draft, client)?;
            let executable = match executable {
                Some(p) => p,
                None if desktop => acs_core::launch::desktop_executable_for(client)?,
                None => acs_core::launch::cli_executable(
                    client.as_agent().context("当前客户端不支持 CLI 启动")?,
                ),
            };
            let plan = launch.plan(executable, desktop, args)?;
            if dry_run {
                println!("{}", serde_json::to_string_pretty(&plan)?);
            } else if desktop {
                launch.spawn_desktop(&plan)?;
            } else {
                let status = plan.spawn()?.wait()?;
                std::process::exit(status.code().unwrap_or(1));
            }
            Ok(())
        }
        Action::Repair { .. } | Action::RestartAppServer { .. } => unreachable!(),
    }
}
fn login_command(store: Store, id: &str) -> Result<Option<bool>> {
    let login = acs_core::oauth::Login::begin(store, id)?;
    println!("{}", login.route().summary());
    if let Some(warning) = login.route().warning() {
        eprintln!("{warning}");
    }
    println!(
        "在任意有浏览器的机器打开以下链接并登录：\n{}",
        login.authorization_url()
    );
    eprintln!("跳转 localhost 后页面打不开也可，粘贴地址栏完整回调 URL（留空取消）：");
    io::stdout().flush()?;
    let mut callback = String::new();
    io::stdin().read_line(&mut callback)?;
    if callback.trim().is_empty() {
        println!("已取消登录；已保存的配置和代理保留");
        return Ok(None);
    }
    let restart_recommended = login.complete(&callback)?;
    println!("已保存 Codex 官方登录凭据并设为当前；后续刷新由官方客户端负责");
    Ok(Some(restart_recommended))
}
fn save(session: &mut Session, revision: &str, draft: &Draft, client: Client) -> Result<()> {
    let saved = session.save_client(revision, draft, client)?;
    println!("已保存配置；未启动客户端");
    daemon_notice(saved.daemon_restart_recommended());
    Ok(())
}
fn daemon_notice(restart_recommended: bool) {
    if restart_recommended {
        eprintln!(
            "{} {} 执行 acs restart-app-server --yes。",
            acs_core::codex_daemon::STALE,
            acs_core::codex_daemon::INTERRUPTION,
        );
    }
}
fn prepare_add(
    draft: &mut Draft,
    client: Client,
    mode: Mode,
    name: &str,
    copy: Option<&str>,
    fields: &ApiFields,
) -> Result<String> {
    let copy_id = copy
        .map(|q| -> Result<String> {
            let (c, m, id) = locate(draft, q)?;
            if c != client || m != Mode::Custom || mode != Mode::Custom {
                bail!("只能复制同一客户端的自定义 API 配置")
            }
            Ok(id)
        })
        .transpose()?;
    let id = draft.add_profile(client, mode, name, copy_id.as_deref())?;
    if let Some(agent) = client.as_agent() {
        let target = draft.agent_mut(agent);
        if mode == Mode::Custom {
            fields.apply(target.custom_fields.get_mut(&id).context("API 表单缺失")?);
        }
        target.mode = mode;
    }
    Ok(id)
}
fn terminal() -> bool {
    io::stdin().is_terminal() && io::stdout().is_terminal()
}
fn required<T>(value: Option<T>, usage: &str) -> Result<T> {
    value.with_context(|| format!("缺少参数：{usage}；使用 acs --help 查看用法"))
}
