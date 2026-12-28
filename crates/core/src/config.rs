use crate::{
    antigravity, claude, codex,
    launch::QuitScope,
    storage::{
        revision, Roots, Snapshot, Store, ANTIGRAVITY_CREDENTIAL, CLAUDE_ACCOUNT,
        CLAUDE_CREDENTIALS, CLAUDE_SETTINGS, CODEX_AUTH, CODEX_CONFIG, CODEX_ENV, DESKTOP_META,
        DESKTOP_MODE, DESKTOP_PROFILE, LIBRARY,
    },
};
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, HashSet};

/// 具备账号、自定义 API 与环境管理能力的 Agent。
/// 环境管理（YAML 严格解析、npm 安装与 Skills 部署）只支持这两个 Agent，拒绝未知值。
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "lowercase")]
pub enum Agent {
    #[default]
    Codex,
    Claude,
}
impl Agent {
    pub const ALL: [Agent; 2] = [Agent::Codex, Agent::Claude];
    pub fn label(self) -> &'static str {
        match self {
            Agent::Codex => "Codex",
            Agent::Claude => "Claude",
        }
    }
}
impl std::str::FromStr for Agent {
    type Err = anyhow::Error;
    fn from_str(s: &str) -> Result<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "codex" => Ok(Agent::Codex),
            "claude" => Ok(Agent::Claude),
            other => bail!("未知客户端 {other}，可选 codex 或 claude"),
        }
    }
}

/// 各客户端声明的能力边界；UI、CLI 与核心按能力决定行为，不靠散落特判。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Capabilities {
    /// 支持官方账号管理与切换
    pub official_accounts: bool,
    /// 支持自定义 API 配置管理（及导入导出）
    pub custom_api: bool,
    /// 支持独立 HTTP 代理管理
    pub proxy: bool,
    /// 支持 CLI 启动
    pub cli_launch: bool,
    /// 支持桌面客户端启动
    pub desktop_launch: bool,
    /// 支持 OAuth 回调登录
    pub oauth_login: bool,
    /// 支持重启本机托管的 Codex app-server daemon
    pub daemon_restart: bool,
    /// 支持历史对话 provider ID 修复
    pub history_repair: bool,
    /// 提供安装 / 更新下载入口
    pub download_links: bool,
}
impl Capabilities {
    /// 是否具备任一账号或配置库管理能力。
    pub const fn has_profiles(self) -> bool {
        self.official_accounts || self.custom_api
    }
}

/// acs 管理的顶层客户端。三个客户端处于同一层级，各自独立生效，通过能力声明表达差异。
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "lowercase")]
pub enum Client {
    #[default]
    Codex,
    Claude,
    Antigravity,
}
impl Client {
    pub const ALL: [Client; 3] = [Client::Codex, Client::Claude, Client::Antigravity];
    pub fn label(self) -> &'static str {
        match self {
            Client::Codex => "Codex",
            Client::Claude => "Claude",
            Client::Antigravity => "Antigravity",
        }
    }
    pub fn as_agent(self) -> Option<Agent> {
        match self {
            Client::Codex => Some(Agent::Codex),
            Client::Claude => Some(Agent::Claude),
            Client::Antigravity => None,
        }
    }
    pub const fn capabilities(self) -> Capabilities {
        match self {
            Client::Codex => Capabilities {
                official_accounts: true,
                custom_api: true,
                proxy: true,
                cli_launch: true,
                desktop_launch: true,
                oauth_login: true,
                daemon_restart: true,
                history_repair: true,
                download_links: true,
            },
            Client::Claude => Capabilities {
                official_accounts: true,
                custom_api: true,
                proxy: true,
                cli_launch: true,
                desktop_launch: true,
                oauth_login: false,
                daemon_restart: false,
                history_repair: false,
                download_links: true,
            },
            Client::Antigravity => Capabilities {
                official_accounts: true,
                custom_api: false,
                proxy: true,
                cli_launch: false,
                desktop_launch: true,
                oauth_login: false,
                daemon_restart: false,
                history_repair: false,
                download_links: false,
            },
        }
    }
}
impl From<Agent> for Client {
    fn from(agent: Agent) -> Self {
        match agent {
            Agent::Codex => Client::Codex,
            Agent::Claude => Client::Claude,
        }
    }
}
impl std::str::FromStr for Client {
    type Err = anyhow::Error;
    fn from_str(s: &str) -> Result<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "codex" => Ok(Client::Codex),
            "claude" => Ok(Client::Claude),
            "antigravity" => Ok(Client::Antigravity),
            other => bail!("未知客户端 {other}，可选 codex、claude 或 antigravity"),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    #[default]
    Official,
    Custom,
}
impl Mode {
    pub fn label(self) -> &'static str {
        match self {
            Mode::Official => "官方账号",
            Mode::Custom => "自定义 API",
        }
    }
}
impl std::str::FromStr for Mode {
    type Err = anyhow::Error;
    fn from_str(s: &str) -> Result<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "official" | "login" => Ok(Mode::Official),
            "custom" | "api" => Ok(Mode::Custom),
            other => bail!("未知模式 {other}，可选 login 或 api"),
        }
    }
}

#[derive(Clone, Default, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Profile {
    pub id: String,
    pub name: Option<String>,
    /// Codex 保存 auth.json 全文；Claude 保存 `{credentials, account}`。
    pub official_auth: Option<String>,
    pub account_id: Option<String>,
    pub email: Option<String>,
    pub account_name: Option<String>,
    pub custom_key: Option<String>,
    pub custom_model: Option<String>,
    pub custom_effort: Option<String>,
    /// Claude 的 API 地址；Codex 的地址在 `model_providers_toml` 里。
    pub custom_base_url: Option<String>,
    pub model_providers_toml: Option<String>,
    /// 自定义 API 自己的 HTTP 代理；海外中转站等需要代理，留空直连。
    pub custom_proxy_url: Option<String>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, Value>,
}
#[derive(Clone, Default, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Library {
    pub official_accounts: Vec<Profile>,
    pub custom_providers: Vec<Profile>,
    pub selected_official: String,
    pub selected_custom: String,
    pub official_model: Option<String>,
    pub official_effort: Option<String>,
    pub official_proxy_url: Option<String>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, Value>,
}
/// Antigravity 官方账号库与桌面版独立代理配置。
/// 不含自定义 API，不参与 Agent 环境管理；官方账号凭据由桌面版与 agy CLI 共用。
#[derive(Clone, Default, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Antigravity {
    pub official_accounts: Vec<Profile>,
    pub selected_official: String,
    pub proxy_url: String,
    #[serde(flatten)]
    pub extra: BTreeMap<String, Value>,
}
#[derive(Clone, Default, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Libraries {
    pub codex: Library,
    pub claude: Library,
    pub antigravity: Antigravity,
}
#[derive(Clone, Default, Debug, PartialEq, Serialize, Deserialize)]
pub struct CustomFields {
    pub provider_name: String,
    pub base_url: String,
    pub api_key: String,
    pub model: String,
    pub effort: String,
    #[serde(default)]
    pub proxy_url: String,
}
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AgentDraft {
    pub agent: Agent,
    pub mode: Mode,
    pub library: Library,
    pub custom_fields: BTreeMap<String, CustomFields>,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Draft {
    #[serde(default)]
    pub codex: AgentDraft,
    #[serde(default)]
    pub claude: AgentDraft,
    #[serde(default)]
    pub antigravity: Antigravity,
}
#[derive(Clone, Serialize, Deserialize)]
pub struct View {
    pub revision: String,
    pub draft: Draft,
    pub roots: Roots,
    #[serde(skip)]
    daemon_inputs_changed: bool,
}
impl View {
    pub fn daemon_restart_recommended(&self) -> bool {
        crate::codex_daemon::restart_recommended(&self.roots, self.daemon_inputs_changed)
    }
}
pub struct Session {
    pub store: Store,
    pub baseline: Snapshot,
    pub original: Draft,
}

pub(crate) fn text(bytes: &Option<Vec<u8>>) -> Result<&str> {
    Ok(std::str::from_utf8(bytes.as_deref().unwrap_or_default())?.trim_start_matches('\u{feff}'))
}
pub(crate) fn json(bytes: &Option<Vec<u8>>, label: &str) -> Result<Value> {
    let text = text(bytes)?;
    if text.trim().is_empty() {
        return Ok(Value::Object(Default::default()));
    }
    let v: Value = serde_json::from_str(text).with_context(|| format!("{label} 格式无效"))?;
    if !v.is_object() {
        bail!("{label} 必须是对象")
    }
    Ok(v)
}
pub(crate) fn nonempty(v: &Value) -> bool {
    v.as_str().is_some_and(|s| !s.trim().is_empty())
}
fn validate_profile_list<'a>(
    profiles: &'a [Profile],
    selected: &str,
    ids: &mut HashSet<&'a str>,
) -> Result<()> {
    for profile in profiles {
        if profile.id.len() != 8
            || !profile
                .id
                .bytes()
                .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
        {
            bail!("配置 ID 必须是 8 位小写十六进制字符")
        }
        if !ids.insert(profile.id.as_str()) {
            bail!(
                "配置 ID {} 重复；所有客户端和模式的 ID 必须全局唯一",
                profile.id
            )
        }
    }
    if (profiles.is_empty() && !selected.is_empty())
        || (!profiles.is_empty() && !profiles.iter().any(|p| p.id == selected))
    {
        bail!("选中的配置不存在")
    }
    Ok(())
}

fn validate_all_libraries(
    codex: &Library,
    claude: &Library,
    antigravity: &Antigravity,
) -> Result<()> {
    let mut ids = HashSet::new();
    for library in [codex, claude] {
        for mode in [Mode::Official, Mode::Custom] {
            validate_profile_list(library.profiles(mode), library.selection(mode), &mut ids)?;
        }
    }
    validate_profile_list(
        &antigravity.official_accounts,
        &antigravity.selected_official,
        &mut ids,
    )?;
    Ok(())
}

fn validate_libraries<'a>(libraries: impl IntoIterator<Item = &'a Library>) -> Result<()> {
    let mut ids = HashSet::new();
    for library in libraries {
        for mode in [Mode::Official, Mode::Custom] {
            validate_profile_list(library.profiles(mode), library.selection(mode), &mut ids)?;
        }
    }
    Ok(())
}

impl Antigravity {
    pub fn selected(&self) -> Option<&Profile> {
        self.official_accounts
            .iter()
            .find(|p| p.id == self.selected_official)
    }
    pub fn select(&mut self, id: String) {
        self.selected_official = id;
    }
    pub fn validate(&self) -> Result<()> {
        let mut ids = HashSet::new();
        validate_profile_list(&self.official_accounts, &self.selected_official, &mut ids)
    }
    pub fn add(&mut self, name: &str) -> Result<String> {
        self.add_avoiding(name, &HashSet::new())
    }
    pub(crate) fn add_avoiding(&mut self, name: &str, taken: &HashSet<String>) -> Result<String> {
        if name.trim().is_empty() {
            bail!("请输入配置名称")
        }
        let id = loop {
            let id = uuid::Uuid::new_v4().simple().to_string()[..8].to_owned();
            if !taken.contains(&id) && !self.official_accounts.iter().any(|p| p.id == id) {
                break id;
            }
        };
        let p = Profile {
            id: id.clone(),
            name: Some(name.trim().into()),
            ..Default::default()
        };
        self.official_accounts.push(p);
        self.selected_official = id.clone();
        Ok(id)
    }
    pub fn delete(&mut self, id: &str) -> Result<()> {
        let index = self
            .official_accounts
            .iter()
            .position(|p| p.id == id)
            .context("待删除配置不存在")?;
        self.official_accounts.remove(index);
        if self.selected_official == id {
            self.selected_official = self
                .official_accounts
                .first()
                .map(|p| p.id.clone())
                .unwrap_or_default();
        }
        Ok(())
    }
    pub fn rename(&mut self, id: &str, name: &str) -> Result<()> {
        if name.trim().is_empty() {
            bail!("请输入名称")
        }
        self.official_accounts
            .iter_mut()
            .find(|p| p.id == id)
            .context("配置不存在")?
            .name = Some(name.trim().into());
        Ok(())
    }
}

impl Library {
    pub fn profiles(&self, mode: Mode) -> &Vec<Profile> {
        if mode == Mode::Official {
            &self.official_accounts
        } else {
            &self.custom_providers
        }
    }
    pub fn profiles_mut(&mut self, mode: Mode) -> &mut Vec<Profile> {
        if mode == Mode::Official {
            &mut self.official_accounts
        } else {
            &mut self.custom_providers
        }
    }
    pub fn selection(&self, mode: Mode) -> &str {
        if mode == Mode::Official {
            &self.selected_official
        } else {
            &self.selected_custom
        }
    }
    pub fn select(&mut self, mode: Mode, id: String) {
        if mode == Mode::Official {
            self.selected_official = id;
        } else {
            self.selected_custom = id;
        }
    }
    pub fn selected(&self, mode: Mode) -> Option<&Profile> {
        self.profiles(mode)
            .iter()
            .find(|p| p.id == self.selection(mode))
    }
    pub fn validate(&self) -> Result<()> {
        validate_libraries([self])
    }
    /// 该模式生效的代理：官方账号共用客户端代理，自定义 API 使用选中配置自己的代理。
    pub fn proxy(&self, mode: Mode) -> &str {
        match mode {
            Mode::Official => self.official_proxy_url.as_deref(),
            Mode::Custom => self
                .selected(Mode::Custom)
                .and_then(|p| p.custom_proxy_url.as_deref()),
        }
        .unwrap_or_default()
    }
}
impl AgentDraft {
    pub fn new(agent: Agent, mode: Mode, library: Library) -> Result<Self> {
        let custom_fields = library
            .custom_providers
            .iter()
            .map(|p| Ok((p.id.clone(), CustomFields::read(agent, p)?)))
            .collect::<Result<_>>()?;
        Ok(Self {
            agent,
            mode,
            library,
            custom_fields,
        })
    }
    pub fn add(&mut self, mode: Mode, name: &str, copy: Option<&str>) -> Result<String> {
        if name.trim().is_empty() {
            bail!("请输入配置名称")
        }
        let mut p = if let Some(id) = copy {
            if mode == Mode::Official {
                bail!("官方账号请通过登录添加")
            }
            self.library
                .profiles(mode)
                .iter()
                .find(|p| p.id == id)
                .context("待复制配置不存在")?
                .clone()
        } else {
            Profile::default()
        };
        let fields = copy
            .and_then(|id| self.custom_fields.get(id))
            .cloned()
            .unwrap_or_else(|| CustomFields::blank(self.agent));
        p.id = loop {
            let id = uuid::Uuid::new_v4().simple().to_string()[..8].to_owned();
            if !self
                .library
                .official_accounts
                .iter()
                .chain(&self.library.custom_providers)
                .any(|p| p.id == id)
            {
                break id;
            }
        };
        p.name = Some(name.trim().into());
        let id = p.id.clone();
        self.library.profiles_mut(mode).push(p);
        self.library.select(mode, id.clone());
        if mode == Mode::Custom {
            self.custom_fields.insert(id.clone(), fields);
        }
        Ok(id)
    }
    pub fn delete(&mut self, mode: Mode, id: &str) -> Result<()> {
        let list = self.library.profiles_mut(mode);
        let index = list
            .iter()
            .position(|p| p.id == id)
            .context("待删除配置不存在")?;
        list.remove(index);
        let first = list.first().map(|p| p.id.clone()).unwrap_or_default();
        if self.library.selection(mode) == id {
            self.library.select(mode, first);
        }
        if mode == Mode::Custom {
            self.custom_fields.remove(id);
        }
        Ok(())
    }
    pub fn rename(&mut self, mode: Mode, id: &str, name: &str) -> Result<()> {
        if name.trim().is_empty() {
            bail!("请输入名称")
        }
        self.library
            .profiles_mut(mode)
            .iter_mut()
            .find(|p| p.id == id)
            .context("配置不存在")?
            .name = Some(name.trim().into());
        Ok(())
    }
    /// 把表单写回配置并规范化代理，返回当前模式选中的配置。
    pub(crate) fn resolve(&mut self) -> Result<Profile> {
        self.library.validate()?;
        let agent = self.agent;
        let fields = std::mem::take(&mut self.custom_fields);
        for p in &mut self.library.custom_providers {
            fields.get(&p.id).context("API 表单缺失")?.apply(agent, p)?;
        }
        self.custom_fields = fields;
        let proxy = normalize_proxy(
            self.library
                .official_proxy_url
                .as_deref()
                .unwrap_or_default(),
        )?;
        self.library.official_proxy_url = Some(proxy);
        Ok(self
            .library
            .selected(self.mode)
            .context("请先添加并选择配置")?
            .clone())
    }
}
impl Draft {
    pub fn agent(&self, agent: Agent) -> &AgentDraft {
        match agent {
            Agent::Codex => &self.codex,
            Agent::Claude => &self.claude,
        }
    }
    pub fn agent_mut(&mut self, agent: Agent) -> &mut AgentDraft {
        match agent {
            Agent::Codex => &mut self.codex,
            Agent::Claude => &mut self.claude,
        }
    }
    /// 客户端级代理：Codex / Claude 为官方账号共用代理，Antigravity 为桌面启动代理。
    pub fn client_proxy(&self, client: Client) -> &str {
        match client {
            Client::Codex => self
                .codex
                .library
                .official_proxy_url
                .as_deref()
                .unwrap_or(""),
            Client::Claude => self
                .claude
                .library
                .official_proxy_url
                .as_deref()
                .unwrap_or(""),
            Client::Antigravity => &self.antigravity.proxy_url,
        }
    }
    pub fn set_client_proxy(&mut self, client: Client, url: String) {
        match client {
            Client::Codex => self.codex.library.official_proxy_url = Some(url),
            Client::Claude => self.claude.library.official_proxy_url = Some(url),
            Client::Antigravity => self.antigravity.proxy_url = url,
        }
    }
    pub fn all_profile_ids(&self) -> HashSet<String> {
        let mut ids = HashSet::new();
        for agent in Agent::ALL {
            for mode in [Mode::Official, Mode::Custom] {
                for p in self.agent(agent).library.profiles(mode) {
                    ids.insert(p.id.clone());
                }
            }
        }
        for p in &self.antigravity.official_accounts {
            ids.insert(p.id.clone());
        }
        ids
    }
    pub fn add_profile(
        &mut self,
        client: Client,
        mode: Mode,
        name: &str,
        copy: Option<&str>,
    ) -> Result<String> {
        let caps = client.capabilities();
        match mode {
            Mode::Official if !caps.official_accounts => {
                bail!("{} 不支持官方账号管理", client.label())
            }
            Mode::Custom if !caps.custom_api => {
                bail!("{} 不支持自定义 API 配置", client.label())
            }
            _ => {}
        }
        let taken = self.all_profile_ids();
        match client.as_agent() {
            Some(agent) => {
                let id = self.agent_mut(agent).add(mode, name, copy)?;
                // 避免与其它客户端的已有 ID 冲突（极低概率）。
                if taken.contains(&id) {
                    let fresh = loop {
                        let candidate = uuid::Uuid::new_v4().simple().to_string()[..8].to_owned();
                        if !taken.contains(&candidate) {
                            break candidate;
                        }
                    };
                    let target = self.agent_mut(agent);
                    if let Some(p) = target
                        .library
                        .profiles_mut(mode)
                        .iter_mut()
                        .find(|p| p.id == id)
                    {
                        p.id = fresh.clone();
                    }
                    target.library.select(mode, fresh.clone());
                    if let Some(fields) = target.custom_fields.remove(&id) {
                        target.custom_fields.insert(fresh.clone(), fields);
                    }
                    return Ok(fresh);
                }
                Ok(id)
            }
            None => {
                if copy.is_some() {
                    bail!("官方账号请通过登录添加")
                }
                self.antigravity.add_avoiding(name, &taken)
            }
        }
    }
    pub fn delete_profile(&mut self, client: Client, mode: Mode, id: &str) -> Result<()> {
        match client.as_agent() {
            Some(agent) => self.agent_mut(agent).delete(mode, id),
            None => {
                if mode != Mode::Official {
                    bail!("{} 不支持自定义 API 配置", client.label())
                }
                self.antigravity.delete(id)
            }
        }
    }
    pub fn rename_profile(
        &mut self,
        client: Client,
        mode: Mode,
        id: &str,
        name: &str,
    ) -> Result<()> {
        match client.as_agent() {
            Some(agent) => self.agent_mut(agent).rename(mode, id, name),
            None => {
                if mode != Mode::Official {
                    bail!("{} 不支持自定义 API 配置", client.label())
                }
                self.antigravity.rename(id, name)
            }
        }
    }
}
impl CustomFields {
    pub fn blank(agent: Agent) -> Self {
        match agent {
            Agent::Codex => Self {
                provider_name: "custom".into(),
                effort: "medium".into(),
                ..Default::default()
            },
            Agent::Claude => Self::default(),
        }
    }
    pub fn read(agent: Agent, p: &Profile) -> Result<Self> {
        match agent {
            Agent::Codex => codex::fields(p),
            Agent::Claude => Ok(claude::fields(p)),
        }
    }
    pub fn validate(&self, agent: Agent) -> Result<()> {
        match agent {
            Agent::Codex => codex::validate_fields(self),
            Agent::Claude => claude::validate_fields(self),
        }
    }
    pub fn apply(&self, agent: Agent, p: &mut Profile) -> Result<()> {
        self.validate(agent)?;
        match agent {
            Agent::Codex => codex::apply_fields(self, p)?,
            Agent::Claude => claude::apply_fields(self, p),
        }
        p.custom_proxy_url = Some(normalize_proxy(&self.proxy_url)?);
        Ok(())
    }
}

impl Session {
    /// Preview selected-profile validation without writing or changing the active selection.
    pub fn profile_hints(&self, agent: Agent, mode: Mode, id: &str) -> Vec<String> {
        self.profile_hints_for(agent.into(), mode, id)
    }
    pub fn profile_hints_for(&self, client: Client, mode: Mode, id: &str) -> Vec<String> {
        let Some(agent) = client.as_agent() else {
            let mut draft = self.original.antigravity.clone();
            draft.select(id.into());
            let mut after = self.baseline.clone();
            let mut hints = Vec::new();
            if let Err(e) = antigravity::apply(&mut after, &self.baseline, &mut draft) {
                hints.push(format!("{e:#}"));
            }
            return hints;
        };
        let mut draft = self.original.agent(agent).clone();
        draft.mode = mode;
        draft.library.select(mode, id.into());
        let mut after = self.baseline.clone();
        let mut hints = Vec::new();
        let result = match agent {
            Agent::Codex => codex::apply(&mut after, &self.baseline, &mut draft),
            Agent::Claude => claude::apply(&mut after, &self.baseline, &mut draft),
        };
        if let Err(e) = result {
            hints.push(format!("{e:#}"));
        }
        if agent == Agent::Claude && mode == Mode::Custom {
            if let Some(p) = draft.library.selected(mode) {
                let settings = crate::launch::Settings {
                    agent,
                    mode,
                    proxy: String::new(),
                    roots: self.store.roots.clone(),
                    model: p.custom_model.clone().unwrap_or_default(),
                };
                if let Err(e) = settings.plan("client".into(), true, Vec::new()) {
                    hints.push(format!("{e:#}"));
                }
            }
        }
        hints
    }
    pub fn open(store: Store) -> Result<Self> {
        let baseline = store.snapshot()?;
        let libraries = libraries(&baseline)?;
        validate_all_libraries(&libraries.codex, &libraries.claude, &libraries.antigravity)?;
        let codex = codex::capture(libraries.codex, &baseline)?;
        let claude = claude::capture(libraries.claude, &baseline)?;
        let antigravity = antigravity::capture(libraries.antigravity, &baseline)?;
        let original = Draft {
            codex,
            claude,
            antigravity,
        };
        Ok(Self {
            store,
            baseline,
            original,
        })
    }
    pub fn view(&self) -> View {
        View {
            revision: revision(&self.baseline),
            draft: self.original.clone(),
            roots: self.store.roots.clone(),
            daemon_inputs_changed: false,
        }
    }
    pub fn check(&self, rev: &str) -> Result<()> {
        if rev != revision(&self.baseline) {
            bail!("读取版本已过期，请重新读取配置")
        }
        self.store.check(&self.baseline)
    }
    pub fn save(&mut self, rev: &str, draft: &Draft) -> Result<View> {
        self.save_scope(rev, draft, None)
    }
    pub fn save_for(&mut self, rev: &str, draft: &Draft, agent: Agent) -> Result<View> {
        self.save_client(rev, draft, agent.into())
    }
    pub fn save_client(&mut self, rev: &str, draft: &Draft, client: Client) -> Result<View> {
        self.save_scope(rev, draft, Some(client))
    }
    fn save_scope(&mut self, rev: &str, draft: &Draft, client: Option<Client>) -> Result<View> {
        let _lock = self.store.lock()?;
        self.check(rev)?;
        validate_all_libraries(
            &draft.codex.library,
            &draft.claude.library,
            &draft.antigravity,
        )?;
        let mut draft = draft.clone();
        let mut after = self.baseline.clone();
        let codex_changed = draft.codex != self.original.codex;
        let claude_changed = draft.claude != self.original.claude;
        let antigravity_changed = draft.antigravity != self.original.antigravity;
        // 当前客户端即使没有修改也执行校验；其他客户端只处理实际草稿变更。
        if codex_changed || client.is_none_or(|c| c == Client::Codex) {
            codex::apply(&mut after, &self.baseline, &mut draft.codex)?;
        }
        if claude_changed || client.is_none_or(|c| c == Client::Claude) {
            claude::apply(&mut after, &self.baseline, &mut draft.claude)?;
        }
        if antigravity_changed || client.is_none_or(|c| c == Client::Antigravity) {
            antigravity::apply(&mut after, &self.baseline, &mut draft.antigravity)?;
        }
        after[LIBRARY] = Some(serde_json::to_vec_pretty(&Libraries {
            codex: draft.codex.library.clone(),
            claude: draft.claude.library.clone(),
            antigravity: draft.antigravity.clone(),
        })?);
        let daemon_inputs_changed = crate::codex_daemon::inputs_changed(&self.baseline, &after)?;
        let affected = affected_scopes(&self.baseline, &after);
        let codex_active_changed = affected.iter().any(|s| s.client == Client::Codex);
        // 运行中的客户端会继续使用旧凭据或回写刷新后的旧令牌，写盘前强制退出受影响的客户端。
        for scope in affected {
            self.store.force_quit(scope)?;
        }
        // Codex 新建会话默认绑定创建账号（account_scoped），在活动配置或凭据变更时增量解除绑定，
        // 保证切换账号后新实例与重启后的 app-server daemon 可直接在 resume 列表中看到全部本地会话。
        if codex_active_changed {
            crate::history::unbind_accounts_locked(&self.store.roots.codex)?;
        }
        self.store.commit(&self.baseline, &after)?;
        // daemon 由官方命令重启；重启失败时保留提示，由界面提供手动重启。
        let daemon_inputs_changed =
            daemon_inputs_changed && self.store.restart_codex_daemon().is_err();
        self.baseline = after;
        self.original = draft;
        Ok(View {
            daemon_inputs_changed,
            ..self.view()
        })
    }
    pub fn launch_settings(&self, rev: &str, draft: &Draft) -> Result<crate::launch::Settings> {
        self.launch_settings_for(rev, draft, Agent::Codex)
    }
    pub fn launch_settings_for(
        &self,
        rev: &str,
        draft: &Draft,
        agent: Agent,
    ) -> Result<crate::launch::Settings> {
        match self.launch_for(rev, draft, agent.into())? {
            crate::launch::Launch::Agent(settings) => Ok(*settings),
            crate::launch::Launch::Antigravity(_) => unreachable!("Agent 客户端必返回 Agent 设置"),
        }
    }
    pub fn launch_for(
        &self,
        rev: &str,
        draft: &Draft,
        client: Client,
    ) -> Result<crate::launch::Launch> {
        self.check(rev)?;
        if draft != &self.original {
            bail!("有未保存修改，请先保存配置")
        }
        match client.as_agent() {
            Some(agent) => {
                let mode = match agent {
                    Agent::Codex => codex::launch_check(&self.baseline)?,
                    Agent::Claude => claude::launch_check(&self.baseline)?,
                };
                let library = &self.original.agent(agent).library;
                Ok(crate::launch::Launch::Agent(Box::new(
                    crate::launch::Settings {
                        agent,
                        mode,
                        proxy: normalize_proxy(library.proxy(mode))?,
                        roots: self.store.roots.clone(),
                        model: match mode {
                            Mode::Official => library.official_model.clone(),
                            Mode::Custom => {
                                library.selected(mode).and_then(|p| p.custom_model.clone())
                            }
                        }
                        .unwrap_or_default(),
                    },
                )))
            }
            None => {
                antigravity::launch_check(&self.baseline, &self.original.antigravity)?;
                Ok(crate::launch::Launch::Antigravity(
                    crate::launch::AntigravitySettings {
                        proxy: normalize_proxy(&self.original.antigravity.proxy_url)?,
                    },
                ))
            }
        }
    }
}

/// 本次写入会影响的运行中客户端：Codex 桌面版与 CLI 共用 config.toml / auth.json / .env；
/// Claude Code CLI 读取 settings.json / .credentials.json / ~/.claude.json，Claude 桌面版只读取 Claude-3p 配置；
/// Antigravity 桌面版与 agy 共用登录凭据。
fn affected_scopes(baseline: &Snapshot, after: &Snapshot) -> Vec<QuitScope> {
    let changed = |targets: &[usize]| targets.iter().any(|&i| baseline[i] != after[i]);
    let codex = changed(&[CODEX_CONFIG, CODEX_AUTH, CODEX_ENV]);
    let claude_cli = changed(&[CLAUDE_SETTINGS, CLAUDE_CREDENTIALS, CLAUDE_ACCOUNT]);
    let claude_desktop = changed(&[DESKTOP_MODE, DESKTOP_META, DESKTOP_PROFILE]);
    let antigravity = changed(&[ANTIGRAVITY_CREDENTIAL]);
    [
        (Client::Codex, codex, codex),
        (Client::Claude, claude_desktop, claude_cli),
        (Client::Antigravity, antigravity, antigravity),
    ]
    .into_iter()
    .filter(|&(_, desktop, cli)| desktop || cli)
    .map(|(client, desktop, cli)| QuitScope {
        client,
        desktop,
        cli,
    })
    .collect()
}

fn libraries(baseline: &Snapshot) -> Result<Libraries> {
    if let Some(bytes) = &baseline[LIBRARY] {
        let v: Value = serde_json::from_slice(bytes).context("profiles.json 格式无效")?;
        if !v["codex"].is_object() || !v["claude"].is_object() {
            bail!("profiles.json 配置结构不正确")
        }
        return Ok(serde_json::from_value(v)?);
    }
    Ok(Libraries::default())
}

pub fn normalize_proxy(raw: &str) -> Result<String> {
    if raw.trim().is_empty() {
        return Ok(String::new());
    }
    let u = url::Url::parse(raw.trim()).context("代理地址无效")?;
    if u.scheme() != "http"
        || u.host_str().is_none()
        || !u.username().is_empty()
        || u.password().is_some()
        || u.path() != "/"
        || u.query().is_some()
        || u.fragment().is_some()
        || u.port() == Some(0)
    {
        bail!("代理须为 http://主机:端口，不含账号密码、路径或查询参数")
    }
    Ok(u.as_str().trim_end_matches('/').into())
}
pub fn proxy_variables(proxy: &str) -> Vec<(&'static str, String)> {
    vec![
        ("HTTP_PROXY", proxy.into()),
        ("HTTPS_PROXY", proxy.into()),
        ("ALL_PROXY", proxy.into()),
        ("NO_PROXY", "localhost,127.0.0.1,::1".into()),
        ("NODE_USE_ENV_PROXY", "1".into()),
    ]
}
/// 旧标记来自 2.x，改名后仍要清理，避免遗留的代理变量继续生效。
const BLOCKS: [(&str, &str); 2] = [
    ("# BEGIN ACS PROXY", "# END ACS PROXY"),
    (
        "# BEGIN CHATGPT API ONLY PROXY",
        "# END CHATGPT API ONLY PROXY",
    ),
];
fn strip_block(original: &str, begin: &str, end: &str) -> Result<String> {
    let mut pos = 0;
    let mut markers = Vec::new();
    for line in original.split_inclusive('\n') {
        let bare = line.trim_end_matches(['\r', '\n']);
        if bare == begin || bare == end {
            markers.push((pos, pos + line.len(), bare));
        }
        pos += line.len();
    }
    if markers.is_empty() {
        return Ok(original.to_owned());
    }
    if markers.len() != 2 || markers[0].2 != begin || markers[1].2 != end {
        bail!(".env 的代理标记不完整、顺序错误或重复")
    }
    let mut start = markers[0].0;
    if start > 0 && original.as_bytes()[start - 1] == b'\n' {
        start -= 1;
        if start > 0 && original.as_bytes()[start - 1] == b'\r' {
            start -= 1;
        }
    }
    let prefix = &original[..start];
    let suffix = &original[markers[1].1..];
    Ok(format!(
        "{prefix}{}{suffix}",
        if !prefix.is_empty()
            && !suffix.is_empty()
            && !prefix.ends_with('\n')
            && !suffix.starts_with('\n')
        {
            "\n"
        } else {
            ""
        }
    ))
}
pub fn proxy_env(original: &str, proxy: &str) -> Result<String> {
    let mut clean = original.to_owned();
    for (begin, end) in BLOCKS {
        clean = strip_block(&clean, begin, end)?;
    }
    if proxy.is_empty() {
        return Ok(clean);
    }
    let (begin, end) = BLOCKS[0];
    let nl = if clean.contains("\r\n") { "\r\n" } else { "\n" };
    clean.push_str(nl);
    clean.push_str(begin);
    clean.push_str(nl);
    for (k, v) in proxy_variables(proxy) {
        clean.push_str(&format!("{k}={v}{nl}"));
    }
    clean.push_str(end);
    clean.push_str(nl);
    Ok(clean)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::TARGETS;

    #[test]
    fn affected_scopes_follow_what_each_client_reads() {
        let baseline: Snapshot = vec![None; TARGETS];
        let with = |targets: &[usize]| {
            let mut after = baseline.clone();
            for &i in targets {
                after[i] = Some(b"example".to_vec());
            }
            affected_scopes(&baseline, &after)
        };
        let scope = |client, desktop, cli| QuitScope {
            client,
            desktop,
            cli,
        };
        assert!(with(&[]).is_empty());
        assert!(with(&[LIBRARY]).is_empty());
        assert_eq!(with(&[CODEX_ENV]), vec![scope(Client::Codex, true, true)]);
        // Claude Code CLI 与桌面版读取不同文件，分别结束。
        assert_eq!(
            with(&[CLAUDE_SETTINGS, CLAUDE_CREDENTIALS]),
            vec![scope(Client::Claude, false, true)]
        );
        assert_eq!(
            with(&[DESKTOP_MODE]),
            vec![scope(Client::Claude, true, false)]
        );
        assert_eq!(
            with(&[
                CODEX_AUTH,
                CLAUDE_ACCOUNT,
                DESKTOP_PROFILE,
                ANTIGRAVITY_CREDENTIAL
            ]),
            vec![
                scope(Client::Codex, true, true),
                scope(Client::Claude, true, true),
                scope(Client::Antigravity, true, true),
            ]
        );
    }
}
