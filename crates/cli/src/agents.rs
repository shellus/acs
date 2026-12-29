use acs_core::{packages, Agent, Roots};
use anyhow::Result;
use clap::{CommandFactory, Subcommand};

#[derive(Subcommand)]
pub enum AgentCommand {
    /// 安装或更新到 npm 最新版本
    #[command(alias = "update")]
    Install {
        #[arg(value_delimiter = ',', required = true)]
        agents: Vec<Target>,
    },
    /// 卸载命令行，默认保留客户端配置
    Uninstall {
        #[arg(value_delimiter = ',', required = true)]
        agents: Vec<Target>,
        /// 同时删除客户端配置目录（含账号凭据与对话）
        #[arg(long)]
        purge: bool,
        #[arg(long, short)]
        yes: bool,
    },
    /// 查看已安装版本与 npm 最新版本
    Status {
        #[arg(value_delimiter = ',')]
        agents: Vec<Target>,
    },
}
#[derive(Clone)]
pub enum Target {
    One(Agent),
    All,
}
impl std::str::FromStr for Target {
    type Err = anyhow::Error;
    fn from_str(s: &str) -> Result<Self> {
        Ok(if s == "all" {
            Self::All
        } else {
            Self::One(s.parse()?)
        })
    }
}
fn expand(targets: Vec<Target>) -> Vec<Agent> {
    Agent::ALL
        .into_iter()
        .filter(|a| {
            targets
                .iter()
                .any(|t| matches!(t, Target::All) || matches!(t, Target::One(x) if x == a))
        })
        .collect()
}
pub fn run(command: AgentCommand, roots: &Roots) -> Result<()> {
    let npm = &packages::SystemNpm;
    match command {
        AgentCommand::Install { agents } => {
            for agent in expand(agents) {
                println!("{}", packages::install(npm, agent)?);
            }
        }
        AgentCommand::Status { agents } => {
            let agents = if agents.is_empty() {
                Agent::ALL.to_vec()
            } else {
                expand(agents)
            };
            for agent in agents {
                let latest = packages::latest(npm, agent)?;
                println!(
                    "{}：{}",
                    agent.label(),
                    match packages::installed(npm, agent)? {
                        None => format!("未安装，最新 {latest}"),
                        Some(v) if packages::up_to_date(&v, &latest) => format!("{v}，已是最新"),
                        Some(v) => format!("{v}，可更新到 {latest}"),
                    }
                );
            }
        }
        AgentCommand::Uninstall { agents, purge, yes } => {
            if !yes && !super::terminal() {
                super::Cli::command()
                    .error(
                        clap::error::ErrorKind::MissingRequiredArgument,
                        "非终端卸载必须提供 --yes",
                    )
                    .exit();
            }
            let agents = expand(agents);
            let names: Vec<_> = agents.iter().map(|a| a.label()).collect();
            super::confirm(
                yes,
                &format!(
                    "卸载 {}，{}？",
                    names.join("、"),
                    if purge {
                        "并删除其配置目录（含账号凭据与对话）"
                    } else {
                        "保留其配置"
                    }
                ),
            )?;
            for agent in agents {
                let root = match agent {
                    Agent::Codex => &roots.codex,
                    Agent::Claude => &roots.claude,
                };
                packages::uninstall(npm, agent, purge.then_some(root))?;
            }
            println!("卸载完成");
        }
    }
    Ok(())
}
