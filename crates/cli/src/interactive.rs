mod environment;
#[cfg(test)]
mod environment_tests;
mod view;
use super::*;
use crossterm::{
    event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers},
    execute,
    terminal::{disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen},
};
use ratatui::{backend::CrosstermBackend, Terminal};
use std::time::Duration;
type Screen = Terminal<CrosstermBackend<io::Stdout>>;
struct TerminalGuard;
impl TerminalGuard {
    fn enter() -> Result<Self> {
        static HOOK: std::sync::Once = std::sync::Once::new();
        HOOK.call_once(|| {
            let old = std::panic::take_hook();
            std::panic::set_hook(Box::new(move |info| {
                TerminalGuard::restore();
                old(info);
            }));
        });
        enable_raw_mode()?;
        if let Err(e) = execute!(io::stdout(), EnterAlternateScreen, crossterm::cursor::Hide) {
            let _ = disable_raw_mode();
            return Err(e.into());
        }
        Ok(Self)
    }
    fn restore() {
        let _ = execute!(io::stdout(), crossterm::cursor::Show, LeaveAlternateScreen);
        let _ = disable_raw_mode();
    }
}
impl Drop for TerminalGuard {
    fn drop(&mut self) {
        Self::restore();
    }
}
pub fn confirmed(title: &str) -> Result<bool> {
    let _guard = TerminalGuard::enter()?;
    let mut screen = Screen::new(CrosstermBackend::new(io::stdout()))?;
    loop {
        screen.draw(|f| view::confirmation(f, title))?;
        if let Event::Key(k) = event::read()? {
            if k.kind == KeyEventKind::Release {
                continue;
            }
            match k.code {
                KeyCode::Char('y') => return Ok(true),
                KeyCode::Esc | KeyCode::Char('n') | KeyCode::Char('q') => return Ok(false),
                KeyCode::Char('c') if k.modifiers.contains(KeyModifiers::CONTROL) => {
                    return Ok(false)
                }
                _ => {}
            }
        }
    }
}
#[derive(Clone, PartialEq)]
struct Input {
    label: &'static str,
    value: String,
    cursor: usize,
}
impl Input {
    fn new(label: &'static str, value: String) -> Self {
        let cursor = value.len();
        Self {
            label,
            value,
            cursor,
        }
    }
    fn key(&mut self, k: KeyEvent) {
        self.cursor = self.position();
        match k.code {
            KeyCode::Home => self.cursor = 0,
            KeyCode::End => self.cursor = self.value.len(),
            KeyCode::Left => {
                self.cursor = self.value[..self.cursor]
                    .char_indices()
                    .next_back()
                    .map(|(i, _)| i)
                    .unwrap_or(0)
            }
            KeyCode::Right => {
                if let Some(c) = self.value[self.cursor..].chars().next() {
                    self.cursor += c.len_utf8();
                }
            }
            KeyCode::Backspace => {
                if self.cursor > 0 {
                    let at = self.value[..self.cursor]
                        .char_indices()
                        .next_back()
                        .unwrap()
                        .0;
                    self.value.drain(at..self.cursor);
                    self.cursor = at;
                }
            }
            KeyCode::Delete => {
                if let Some(c) = self.value[self.cursor..].chars().next() {
                    self.value.drain(self.cursor..self.cursor + c.len_utf8());
                }
            }
            KeyCode::Char('u') if k.modifiers.contains(KeyModifiers::CONTROL) => {
                self.value.clear();
                self.cursor = 0;
            }
            KeyCode::Char(c)
                if !k
                    .modifiers
                    .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
            {
                self.value.insert(self.cursor, c);
                self.cursor += c.len_utf8();
            }
            _ => {}
        }
    }
    fn position(&self) -> usize {
        let mut pos = self.cursor.min(self.value.len());
        while !self.value.is_char_boundary(pos) {
            pos -= 1;
        }
        pos
    }
}
#[derive(Clone)]
enum FormKind {
    Custom(String),
    New(Option<String>),
    Rename(String, Mode),
    Proxy,
}
struct Form {
    kind: FormKind,
    mode: Mode,
    inputs: Vec<Input>,
    original: Vec<String>,
    focus: usize,
    error: String,
}
impl Form {
    fn dirty(&self) -> bool {
        self.inputs
            .iter()
            .map(|i| &i.value)
            .ne(self.original.iter())
    }
    fn count(&self) -> usize {
        if matches!(self.kind, FormKind::New(_)) && self.mode == Mode::Official {
            1
        } else {
            self.inputs.len()
        }
    }
    fn get(&self, i: usize) -> String {
        self.inputs[i].value.clone()
    }
}
#[derive(Clone)]
enum Confirm {
    Delete(String, Mode),
    Discard,
    Repair,
    RestartDaemon { changed: bool },
    Launch,
}
#[derive(Debug, PartialEq)]
enum Effect {
    None,
    Quit,
    Login(String),
    Launch(bool),
    Repair,
    RestartDaemon,
    EnvRefresh,
    EnvApply,
    EnvDoctor,
    EnvBack,
}
struct App {
    session: Session,
    client: Client,
    index: usize,
    filter: String,
    filtering: bool,
    form: Option<Form>,
    confirm: Option<Confirm>,
    help: bool,
    detail_scroll: u16,
    message: String,
    error: bool,
    type_picker: bool,
    login: Option<LoginPrompt>,
    environment: environment::Page,
    environment_open: bool,
    quit_after_environment: bool,
}
struct LoginPrompt {
    id: String,
    proxy: Input,
    editing: bool,
    error: String,
    route: std::result::Result<acs_core::oauth::LoginRoute, String>,
}
impl App {
    fn new(store: Store, client: Client, paths: acs_core::environment::Paths) -> Result<Self> {
        let mut app = Self {
            session: Session::open(store)?,
            client,
            index: 0,
            filter: String::new(),
            filtering: false,
            form: None,
            confirm: None,
            help: false,
            detail_scroll: 0,
            message: "就绪 · 高亮仅查看，Enter 设为当前；s 显式启动".into(),
            error: false,
            type_picker: false,
            login: None,
            environment: environment::Page::new(paths),
            environment_open: false,
            quit_after_environment: false,
        };
        app.focus_current();
        Ok(app)
    }
    fn rows(&self) -> Vec<(Mode, acs_core::config::Profile)> {
        let matches_filter = |p: &acs_core::config::Profile| {
            format!(
                "{} {} {}",
                p.name.as_deref().unwrap_or(""),
                p.email.as_deref().unwrap_or(""),
                p.id
            )
            .to_lowercase()
            .contains(&self.filter.to_lowercase())
        };
        let Some(agent) = self.client.as_agent() else {
            return self
                .session
                .original
                .antigravity
                .official_accounts
                .iter()
                .filter(|p| matches_filter(p))
                .cloned()
                .map(|p| (Mode::Official, p))
                .collect();
        };
        let d = self.session.original.agent(agent);
        [Mode::Official, Mode::Custom]
            .into_iter()
            .flat_map(|m| {
                d.library
                    .profiles(m)
                    .iter()
                    .filter(|p| matches_filter(p))
                    .cloned()
                    .map(move |p| (m, p))
            })
            .collect()
    }
    fn selected(&self) -> Option<(Mode, acs_core::config::Profile)> {
        self.rows().get(self.index).cloned()
    }
    fn focus_current(&mut self) {
        let Some(agent) = self.client.as_agent() else {
            let selected = &self.session.original.antigravity.selected_official;
            self.index = self
                .rows()
                .iter()
                .position(|(_, p)| p.id == *selected)
                .unwrap_or(0);
            return;
        };
        let d = self.session.original.agent(agent);
        self.index = self
            .rows()
            .iter()
            .position(|(m, p)| d.mode == *m && d.library.selection(*m) == p.id)
            .unwrap_or(0);
    }
    fn result(&mut self, r: Result<()>, success: &str) {
        match r {
            Ok(()) => {
                self.message = success.into();
                self.error = false;
            }
            Err(e) => {
                self.message = format!("{e:#}");
                self.error = true;
            }
        }
    }
    fn save(&mut self, d: &Draft) -> Result<()> {
        let saved = self
            .session
            .save_client(&self.session.view().revision, d, self.client)?;
        self.offer_daemon_restart(saved.daemon_restart_recommended());
        Ok(())
    }
    fn offer_daemon_restart(&mut self, recommended: bool) {
        if recommended {
            self.confirm = Some(Confirm::RestartDaemon { changed: true });
        }
    }
    fn reload(&mut self) -> Result<()> {
        self.session = Session::open(self.session.store.clone())?;
        self.index = self.index.min(self.rows().len().saturating_sub(1));
        Ok(())
    }
    fn begin(&mut self, kind: FormKind) -> Result<()> {
        if matches!(kind, FormKind::Proxy) {
            let label = if self.client.capabilities().custom_api {
                "官方 HTTP 代理"
            } else {
                "HTTP 代理"
            };
            let inputs = vec![Input::new(
                label,
                self.session.original.client_proxy(self.client).to_owned(),
            )];
            self.form = Some(Form {
                kind,
                mode: Mode::Official,
                original: inputs.iter().map(|i| i.value.clone()).collect(),
                inputs,
                focus: 0,
                error: String::new(),
            });
            self.detail_scroll = 0;
            return Ok(());
        }
        if matches!(kind, FormKind::Custom(_)) && !self.client.capabilities().custom_api {
            bail!("{} 不支持自定义 API 配置", self.client.label());
        }
        if matches!(kind, FormKind::New(Some(_))) && !self.client.capabilities().custom_api {
            bail!("{} 不支持复制自定义 API 配置", self.client.label());
        }
        if let Some(agent) = self.client.as_agent() {
            let d = self.session.original.agent(agent);
            let mut mode = Mode::Custom;
            let mut fields = CustomFields::blank(agent);
            let mut name = String::new();
            if let Some((m, p)) = self.selected() {
                mode = m;
                name = p.name.unwrap_or_default();
                if let Some(f) = d.custom_fields.get(&p.id) {
                    fields = f.clone();
                }
            }
            let inputs = match &kind {
                FormKind::Proxy => unreachable!(),
                FormKind::Rename(_, _) => vec![Input::new("名称", name)],
                FormKind::Custom(_) => custom_inputs(name, fields),
                FormKind::New(copy) => {
                    if copy.is_none() {
                        mode = Mode::Official;
                        name = String::new();
                        fields = CustomFields::blank(agent);
                    } else {
                        name.push_str(" 副本");
                    }
                    custom_inputs(name, fields)
                }
            };
            self.form = Some(Form {
                kind,
                mode,
                original: inputs.iter().map(|i| i.value.clone()).collect(),
                inputs,
                focus: 0,
                error: String::new(),
            });
        } else {
            let name = match &kind {
                FormKind::Rename(_, _) => self
                    .selected()
                    .and_then(|(_, p)| p.name)
                    .unwrap_or_default(),
                FormKind::New(None) => String::new(),
                FormKind::Proxy | FormKind::Custom(_) | FormKind::New(Some(_)) => unreachable!(),
            };
            let inputs = vec![Input::new("名称", name)];
            self.form = Some(Form {
                kind,
                mode: Mode::Official,
                original: inputs.iter().map(|i| i.value.clone()).collect(),
                inputs,
                focus: 0,
                error: String::new(),
            });
        }
        self.detail_scroll = 0;
        Ok(())
    }
    fn ask_login(&mut self, id: String) {
        let proxy = self
            .session
            .original
            .codex
            .library
            .official_proxy_url
            .clone()
            .unwrap_or_default();
        let route = acs_core::oauth::LoginRoute::resolve(&proxy).map_err(|e| format!("{e:#}"));
        self.login = Some(LoginPrompt {
            id,
            proxy: Input::new("官方 HTTP 代理", proxy),
            editing: false,
            error: String::new(),
            route,
        });
        self.message = "登录前请确认换令牌代理；p 编辑代理，y / Enter 登录，Esc 稍后".into();
        self.error = false;
    }
    fn save_login_proxy(&mut self) -> Result<()> {
        let value = self
            .login
            .as_ref()
            .context("登录确认不存在")?
            .proxy
            .value
            .clone();
        let mut draft = self.session.original.clone();
        draft.codex.library.official_proxy_url = Some(value);
        self.save(&draft)?;
        let value = self
            .session
            .original
            .codex
            .library
            .official_proxy_url
            .clone()
            .unwrap_or_default();
        let prompt = self.login.as_mut().unwrap();
        prompt.route = acs_core::oauth::LoginRoute::resolve(&value).map_err(|e| format!("{e:#}"));
        prompt.proxy = Input::new("官方 HTTP 代理", value);
        prompt.editing = false;
        prompt.error.clear();
        Ok(())
    }
    fn login_key(&mut self, k: KeyEvent) -> Effect {
        let editing = self.login.as_ref().unwrap().editing;
        if editing {
            if k.code == KeyCode::Esc {
                let value = self
                    .session
                    .original
                    .codex
                    .library
                    .official_proxy_url
                    .clone()
                    .unwrap_or_default();
                let prompt = self.login.as_mut().unwrap();
                prompt.proxy = Input::new("官方 HTTP 代理", value);
                prompt.editing = false;
                prompt.error.clear();
            } else if matches!(k.code, KeyCode::Enter | KeyCode::F(2))
                || (k.code == KeyCode::Char('s') && k.modifiers.contains(KeyModifiers::CONTROL))
            {
                match self.save_login_proxy() {
                    Ok(()) => {
                        self.message = "官方代理已保存；y / Enter 继续登录".into();
                        self.error = false;
                        if k.code == KeyCode::Enter && self.confirm.is_none() {
                            return Effect::Login(self.login.take().unwrap().id);
                        }
                    }
                    Err(e) => {
                        let message = format!("{e:#}");
                        self.login.as_mut().unwrap().error = message.clone();
                        self.result(Err(e), "");
                    }
                }
            } else {
                self.login.as_mut().unwrap().proxy.key(k);
            }
        } else {
            match k.code {
                KeyCode::Esc | KeyCode::Char('n') | KeyCode::Char('q') => {
                    self.login = None;
                    self.message = "已保存账号；稍后高亮该账号按 l 登录".into();
                    self.error = false;
                }
                KeyCode::Char('p') => self.login.as_mut().unwrap().editing = true,
                KeyCode::Char('y') | KeyCode::Enter => {
                    return Effect::Login(self.login.take().unwrap().id)
                }
                _ => {}
            }
        }
        Effect::None
    }
    fn save_form(&mut self) -> Result<()> {
        let f = self.form.as_ref().context("表单不存在")?;
        let mut draft = self.session.original.clone();
        let mut created_official = None;
        match &f.kind {
            FormKind::Proxy => draft.set_client_proxy(self.client, f.get(0)),
            FormKind::Rename(id, m) => {
                draft.rename_profile(self.client, *m, id, &f.get(0))?;
            }
            FormKind::Custom(id) => {
                let agent = self
                    .client
                    .as_agent()
                    .context("当前客户端不支持自定义 API 配置")?;
                let d = draft.agent_mut(agent);
                d.rename(Mode::Custom, id, &f.get(0))?;
                d.custom_fields.insert(id.clone(), fields_from(f, 0));
            }
            FormKind::New(copy) => {
                let id = draft.add_profile(
                    self.client,
                    f.mode,
                    &f.get(0),
                    if f.mode == Mode::Custom {
                        copy.as_deref()
                    } else {
                        None
                    },
                )?;
                if let Some(agent) = self.client.as_agent() {
                    let d = draft.agent_mut(agent);
                    if f.mode == Mode::Custom {
                        d.custom_fields.insert(id.clone(), fields_from(f, 0));
                    }
                    d.mode = f.mode;
                }
                if f.mode == Mode::Official {
                    created_official = Some(id);
                }
            }
        }
        self.save(&draft)?;
        self.form = None;
        self.message = "已保存配置；未启动客户端".into();
        if let Some(id) = created_official {
            self.filter.clear();
            let adopted = match self.client.as_agent() {
                Some(agent) => self
                    .session
                    .original
                    .agent(agent)
                    .library
                    .official_accounts
                    .iter()
                    .find(|p| p.id == id),
                None => self
                    .session
                    .original
                    .antigravity
                    .official_accounts
                    .iter()
                    .find(|p| p.id == id),
            }
            .filter(|p| p.official_auth.is_some())
            .map(|p| p.email.clone().or_else(|| p.account_id.clone()));
            if let Some(who) = adopted {
                self.message = match who {
                    Some(who) => format!(
                        "已保存{}官方账号，并将当前登录 {who} 归属到该账号",
                        self.client.label()
                    ),
                    None => format!(
                        "已保存{}官方账号，并将当前登录归属到该账号",
                        self.client.label()
                    ),
                };
            } else if self.client.capabilities().oauth_login {
                self.ask_login(id);
            } else if self.client == Client::Antigravity {
                self.message =
                    "已保存 Antigravity 官方账号；请在桌面版或终端运行 agy 登录（桌面版与 agy CLI 共用凭据）"
                        .into();
            } else {
                self.message = "已保存 Claude 官方账号；请启动 Claude 客户端完成登录".into();
            }
        }
        self.focus_current();
        Ok(())
    }
    fn key(&mut self, k: KeyEvent) -> Effect {
        if k.kind == KeyEventKind::Release {
            return Effect::None;
        }
        if k.code == KeyCode::Char('c') && k.modifiers.contains(KeyModifiers::CONTROL) {
            if self.environment.busy() {
                self.quit_after_environment = true;
                self.environment.notice =
                    "已请求退出；当前任务完成后恢复终端并退出，避免中断事务。".into();
                return Effect::None;
            }
            return Effect::Quit;
        }
        if self.environment_open && !self.help {
            if k.code == KeyCode::Char('?') {
                self.help = true;
                return Effect::None;
            }
            if !self.environment.busy() && self.environment.state != environment::State::Confirm {
                match k.code {
                    KeyCode::Tab | KeyCode::Right => {
                        self.environment_open = false;
                        self.client = Client::Codex;
                        self.focus_current();
                        return Effect::None;
                    }
                    KeyCode::BackTab | KeyCode::Left => {
                        self.environment_open = false;
                        self.client = Client::Antigravity;
                        self.focus_current();
                        return Effect::None;
                    }
                    _ => {}
                }
            }
            return self.environment.key(k);
        }
        if self.help {
            if matches!(
                k.code,
                KeyCode::Esc | KeyCode::Char('?') | KeyCode::Char('q')
            ) {
                self.help = false;
            }
            return Effect::None;
        }
        if self.login.is_some() && self.confirm.is_none() {
            return self.login_key(k);
        }
        if self.type_picker {
            match k.code {
                KeyCode::Esc | KeyCode::Char('q') => {
                    self.type_picker = false;
                    self.form = None;
                    self.message = "已取消新增".into();
                }
                KeyCode::Enter => {
                    self.type_picker = false;
                    self.form.as_mut().unwrap().focus = 0;
                    self.message = "填写名称；F2 保存，Esc 取消".into();
                }
                KeyCode::Left
                | KeyCode::Right
                | KeyCode::Up
                | KeyCode::Down
                | KeyCode::Tab
                | KeyCode::BackTab => {
                    let form = self.form.as_mut().unwrap();
                    form.mode = if form.mode == Mode::Official {
                        Mode::Custom
                    } else {
                        Mode::Official
                    };
                }
                KeyCode::Home | KeyCode::Char('1') => {
                    self.form.as_mut().unwrap().mode = Mode::Official
                }
                KeyCode::End | KeyCode::Char('2') => {
                    self.form.as_mut().unwrap().mode = Mode::Custom
                }
                _ => {}
            }
            return Effect::None;
        }
        if let Some(c) = self.confirm.clone() {
            if matches!(c, Confirm::RestartDaemon { .. }) {
                self.confirm = None;
                return if matches!(k.code, KeyCode::Enter | KeyCode::Char('y' | 'Y')) {
                    Effect::RestartDaemon
                } else {
                    Effect::None
                };
            }
            if matches!(
                k.code,
                KeyCode::Esc | KeyCode::Char('n') | KeyCode::Char('q')
            ) {
                self.confirm = None;
                return Effect::None;
            }
            if matches!(c, Confirm::Launch) {
                let caps = self.client.capabilities();
                if !caps.cli_launch && caps.desktop_launch {
                    if matches!(k.code, KeyCode::Enter | KeyCode::Char('y' | '1' | '2')) {
                        self.confirm = None;
                        return Effect::Launch(true);
                    }
                } else {
                    let desktop = k.code == KeyCode::Char('2') && !cfg!(target_os = "linux");
                    if desktop || k.code == KeyCode::Char('1') || k.code == KeyCode::Enter {
                        self.confirm = None;
                        return Effect::Launch(desktop);
                    }
                }
            } else if k.code == KeyCode::Char('y') {
                self.confirm = None;
                match c {
                    Confirm::Discard => {
                        self.form = None;
                        self.message = "已放弃修改".into();
                    }
                    Confirm::Repair => return Effect::Repair,
                    Confirm::Delete(id, m) => {
                        let mut d = self.session.original.clone();
                        let r = d
                            .delete_profile(self.client, m, &id)
                            .and_then(|_| self.save(&d));
                        self.result(r, "已删除并保存");
                        self.index = self.index.min(self.rows().len().saturating_sub(1));
                    }
                    Confirm::Launch | Confirm::RestartDaemon { .. } => {}
                }
            }
            return Effect::None;
        }
        if self.form.is_some() {
            if k.code == KeyCode::Esc {
                if self.form.as_ref().unwrap().dirty() {
                    self.confirm = Some(Confirm::Discard);
                } else {
                    self.form = None;
                    self.message = "未修改，已返回".into();
                }
            } else if k.code == KeyCode::F(2)
                || (k.code == KeyCode::Char('s') && k.modifiers.contains(KeyModifiers::CONTROL))
            {
                let r = self.save_form();
                if let Err(e) = &r {
                    self.form.as_mut().unwrap().error = format!("{e:#}");
                }
                if let Err(e) = r {
                    self.result(Err(e), "");
                } else {
                    self.error = false;
                }
            } else {
                let f = self.form.as_mut().unwrap();
                match k.code {
                    KeyCode::Up | KeyCode::BackTab => f.focus = f.focus.saturating_sub(1),
                    KeyCode::Down | KeyCode::Tab | KeyCode::Enter => {
                        f.focus = (f.focus + 1) % f.count()
                    }
                    _ => f.inputs[f.focus].key(k),
                }
            }
            return Effect::None;
        }
        if self.filtering {
            match k.code {
                KeyCode::Esc | KeyCode::Enter => self.filtering = false,
                KeyCode::Backspace => {
                    self.filter.pop();
                }
                KeyCode::Char(c) => self.filter.push(c),
                _ => {}
            }
            self.index = 0;
            return Effect::None;
        }
        match k.code {
            KeyCode::Char('q') | KeyCode::Esc => return Effect::Quit,
            KeyCode::Char('v') | KeyCode::F(3) => {
                self.environment_open = true;
                return Effect::EnvRefresh;
            }
            KeyCode::Up | KeyCode::Char('k') => {
                self.index = self.index.saturating_sub(1);
                self.detail_scroll = 0;
            }
            KeyCode::Down | KeyCode::Char('j') => {
                self.index = (self.index + 1).min(self.rows().len().saturating_sub(1));
                self.detail_scroll = 0;
            }
            KeyCode::Left | KeyCode::Right | KeyCode::Tab | KeyCode::BackTab => {
                let forward = matches!(k.code, KeyCode::Right | KeyCode::Tab);
                let position = Client::ALL
                    .iter()
                    .position(|c| *c == self.client)
                    .unwrap_or(0);
                if (forward && position + 1 == Client::ALL.len()) || (!forward && position == 0) {
                    self.environment_open = true;
                    return Effect::EnvRefresh;
                }
                self.client = if forward {
                    Client::ALL[position + 1]
                } else {
                    Client::ALL[position - 1]
                };
                self.index = 0;
                self.filter.clear();
                self.detail_scroll = 0;
                self.focus_current();
            }
            KeyCode::PageDown => self.detail_scroll = self.detail_scroll.saturating_add(5),
            KeyCode::PageUp => self.detail_scroll = self.detail_scroll.saturating_sub(5),
            KeyCode::Char('/') => {
                if !self.client.capabilities().has_profiles() {
                    self.result(
                        Err(anyhow::anyhow!(
                            "{} 当前仅支持代理配置（p）与桌面启动（s）",
                            self.client.label()
                        )),
                        "",
                    );
                } else {
                    self.filtering = true;
                    self.filter.clear();
                }
            }
            KeyCode::Char('?') => self.help = true,
            KeyCode::Char('n') => {
                let r = self.begin(FormKind::New(None));
                let caps = self.client.capabilities();
                if caps.official_accounts && caps.custom_api {
                    self.type_picker = r.is_ok();
                    self.result(r, "新增配置：先选择官方账号或自定义 API");
                } else {
                    self.type_picker = false;
                    self.result(r, "新增官方账号 · 填写名称后 F2 保存");
                }
            }
            KeyCode::Char('p') => {
                let r = self.begin(FormKind::Proxy);
                let hint = if self.client.capabilities().custom_api {
                    "编辑官方代理 · F2 保存"
                } else {
                    "编辑桌面版代理 · F2 保存"
                };
                self.result(r, hint);
            }
            KeyCode::Char('s') => self.confirm = Some(Confirm::Launch),
            KeyCode::Char('b') if self.client.capabilities().daemon_restart => {
                self.confirm = Some(Confirm::RestartDaemon { changed: false });
            }
            KeyCode::Char('h') => {
                if !self.client.capabilities().history_repair {
                    self.result(
                        Err(anyhow::anyhow!(
                            "{} 不支持历史对话修复；仅 Codex 支持",
                            self.client.label()
                        )),
                        "",
                    );
                } else {
                    self.confirm = Some(Confirm::Repair);
                }
            }
            KeyCode::Char('R') => {
                let r = self.reload();
                self.result(r, "已重新读取配置");
            }
            _ => {
                if let Some((m, p)) = self.selected() {
                    match k.code {
                        KeyCode::Enter => {
                            let mut draft = self.session.original.clone();
                            match self.client.as_agent() {
                                Some(agent) => {
                                    let d = draft.agent_mut(agent);
                                    d.mode = m;
                                    d.library.select(m, p.id);
                                }
                                None => draft.antigravity.select(p.id),
                            }
                            let r = self.save(&draft);
                            self.result(r, "已设为当前；未启动客户端");
                        }
                        KeyCode::Char('e') => {
                            let kind = if m == Mode::Custom {
                                FormKind::Custom(p.id)
                            } else {
                                FormKind::Rename(p.id, m)
                            };
                            let r = self.begin(kind);
                            self.result(r, "编辑配置 · F2 保存");
                        }
                        KeyCode::Char('c') => {
                            let r = self.begin(FormKind::New(Some(p.id)));
                            self.result(r, "复制为新配置 · F2 保存");
                        }
                        KeyCode::Char('r') => {
                            let r = self.begin(FormKind::Rename(p.id, m));
                            self.result(r, "改名 · F2 保存");
                        }
                        KeyCode::Char('d') => self.confirm = Some(Confirm::Delete(p.id, m)),
                        KeyCode::Char('l') => {
                            if self.client.capabilities().oauth_login && m == Mode::Official {
                                self.ask_login(p.id);
                            } else if self.client == Client::Antigravity {
                                self.result(
                                    Err(anyhow::anyhow!(
                                        "Antigravity 账号请在桌面版或终端运行 agy 登录（两者共用凭据）"
                                    )),
                                    "",
                                );
                            } else {
                                self.result(
                                    Err(anyhow::anyhow!(
                                        "Claude 官方账号请在终端运行 claude /login 登录；API 配置无需 OAuth"
                                    )),
                                    "",
                                );
                            }
                        }
                        _ => {}
                    }
                } else if self.client == Client::Antigravity
                    && matches!(k.code, KeyCode::Char('c' | 'l'))
                {
                    let msg = if k.code == KeyCode::Char('c') {
                        "Antigravity 不支持自定义 API 配置"
                    } else {
                        "Antigravity 账号请在桌面版或终端运行 agy 登录（两者共用凭据）"
                    };
                    self.result(Err(anyhow::anyhow!(msg)), "");
                }
            }
        }
        Effect::None
    }
}
fn custom_inputs(name: String, f: CustomFields) -> Vec<Input> {
    [
        ("名称", name),
        ("提供者名称", f.provider_name),
        ("API 地址", f.base_url),
        ("API Key", f.api_key),
        ("模型", f.model),
        ("思考层级", f.effort),
        ("HTTP 代理", f.proxy_url),
    ]
    .into_iter()
    .map(|(l, v)| Input::new(l, v))
    .collect()
}
fn fields_from(f: &Form, o: usize) -> CustomFields {
    CustomFields {
        provider_name: f.get(o + 1),
        base_url: f.get(o + 2),
        api_key: f.get(o + 3),
        model: f.get(o + 4),
        effort: f.get(o + 5),
        proxy_url: f.get(o + 6),
    }
}
pub fn menu(
    store: Store,
    selected: Option<ClientArg>,
    root: Option<&std::path::Path>,
) -> Result<()> {
    run_tui(store, selected, None, root)
}
pub fn dispatch(
    store: Store,
    action: Action,
    selected: Option<ClientArg>,
    root: Option<&std::path::Path>,
) -> Result<()> {
    let tui = match &action {
        Action::Add {
            agent,
            kind,
            name,
            fields,
            ..
        } => agent.is_none() || kind.is_none() || name.is_none() || fields.is_empty(),
        Action::Edit { target, fields } => target.is_none() || fields.is_empty(),
        Action::Use { target } | Action::Rm { target, .. } => target.is_none(),
        _ => false,
    };
    if tui {
        run_tui(store, selected, Some(action), root)
    } else {
        execute(store, action, selected)
    }
}
fn run_tui(
    store: Store,
    selected: Option<ClientArg>,
    initial: Option<Action>,
    root: Option<&std::path::Path>,
) -> Result<()> {
    let paths = match root {
        Some(root) => acs_core::environment::Paths::under(root),
        None => acs_core::environment::Paths::discover()?,
    };
    let mut app = App::new(
        store.clone(),
        selected.map(Into::into).unwrap_or(Client::Codex),
        paths,
    )?;
    match initial {
        Some(Action::Add {
            agent,
            kind,
            name,
            copy,
            fields,
        }) => {
            if let Some(a) = agent {
                app.client = a.into();
            }
            app.begin(FormKind::New(copy))?;
            let form = app.form.as_mut().unwrap();
            if app.client.capabilities().custom_api {
                if let Some(k) = kind {
                    form.mode = k.into();
                } else {
                    app.type_picker = true;
                }
                let mut f = fields_from(form, 0);
                fields.apply(&mut f);
                form.inputs = custom_inputs(name.unwrap_or_else(|| form.get(0)), f);
            } else {
                form.mode = Mode::Official;
                form.inputs = vec![Input::new("名称", name.unwrap_or_else(|| form.get(0)))];
            }
            form.original = form.inputs.iter().map(|i| i.value.clone()).collect();
        }
        Some(Action::Edit {
            target: Some(q), ..
        }) => {
            let (c, m, id) = locate(&app.session.original, &q)?;
            app.client = c;
            app.index = app.rows().iter().position(|(_, p)| p.id == id).unwrap_or(0);
            app.begin(if m == Mode::Custom {
                FormKind::Custom(id)
            } else {
                FormKind::Rename(id, m)
            })?;
        }
        Some(Action::Edit { target: None, .. }) => app.message = "选择配置后按 e 编辑".into(),
        Some(Action::Rm { .. }) => app.message = "选择配置后按 d 删除；y 确认".into(),
        _ => {}
    }
    let mut guard = Some(TerminalGuard::enter()?);
    let mut screen = Screen::new(CrosstermBackend::new(io::stdout()))?;
    loop {
        if app.environment.poll() && !app.environment.busy() {
            // Environment apply may update Codex config.toml; refresh account baselines too.
            if let Err(e) = app.reload() {
                app.environment
                    .notice
                    .push_str(&format!("；账号状态读取失败：{e:#}"));
                app.result(Err(e), "");
            }
        }
        if app.quit_after_environment && !app.environment.busy() {
            break;
        }
        screen.draw(|f| view::draw(f, &app))?;
        if !event::poll(Duration::from_millis(200))? {
            continue;
        }
        let effect = match event::read()? {
            Event::Key(k) => app.key(k),
            Event::Resize(_, _) => {
                screen.clear()?;
                Effect::None
            }
            _ => Effect::None,
        };
        match effect {
            Effect::None => {}
            Effect::EnvBack => {
                app.environment_open = false;
            }
            Effect::EnvRefresh => app.environment.start(
                environment::Task::Refresh,
                acs_core::environment::command::SystemRunner,
            ),
            Effect::EnvDoctor => app.environment.start(
                environment::Task::Doctor,
                acs_core::environment::command::SystemRunner,
            ),
            Effect::EnvApply => {
                if let Some(plan) = app.environment.plan.take() {
                    app.environment.start(
                        environment::Task::Apply(plan),
                        acs_core::environment::command::SystemRunner,
                    );
                }
            }
            Effect::Quit => break,
            Effect::Login(id) => {
                drop(guard.take());
                match login_command(store.clone(), &id) {
                    Ok(Some(recommended)) => {
                        app.result(Ok(()), "登录完成，已保存并设为当前");
                        app.offer_daemon_restart(recommended);
                    }
                    Ok(None) => {
                        app.result(Ok(()), "已取消登录；已保存配置和代理保留，稍后按 l 登录")
                    }
                    Err(e) => app.result(Err(e), ""),
                }
                if let Err(e) = app.reload() {
                    app.result(Err(e), "");
                }
                guard = Some(TerminalGuard::enter()?);
                screen.clear()?;
            }
            Effect::Launch(desktop) => {
                let r = (|| -> Result<_> {
                    let launch = app.session.launch_for(
                        &app.session.view().revision,
                        &app.session.original,
                        app.client,
                    )?;
                    let exe = if desktop {
                        acs_core::launch::desktop_executable_for(app.client)?
                    } else {
                        acs_core::launch::cli_executable(
                            app.client.as_agent().context("当前客户端不支持 CLI 启动")?,
                        )
                    };
                    let plan = launch.plan(exe, desktop, Vec::new())?;
                    Ok((launch, plan))
                })();
                match r {
                    Ok((launch, plan)) => {
                        drop(guard.take());
                        let r = if desktop {
                            launch.spawn_desktop(&plan).map(|_| 0)
                        } else {
                            plan.spawn()
                                .and_then(|mut p| Ok(p.wait()?.code().unwrap_or(1)))
                        };
                        match r {
                            Ok(code) => std::process::exit(code),
                            Err(e) => {
                                app.result(Err(e), "");
                                guard = Some(TerminalGuard::enter()?);
                                screen.clear()?;
                            }
                        }
                    }
                    Err(e) => app.result(Err(e), ""),
                }
            }
            Effect::RestartDaemon => {
                app.result(Ok(()), "正在重启 Codex app-server daemon…");
                screen.draw(|f| view::draw(f, &app))?;
                match acs_core::codex_daemon::restart(&store.roots) {
                    Ok(outcome) => app.result(Ok(()), outcome.message()),
                    Err(e) => app.result(Err(e), ""),
                }
            }
            Effect::Repair => {
                let progress = std::cell::RefCell::new((&mut app, &mut screen));
                let report = acs_core::history::repair(&store, |p| {
                    let mut pair = progress.borrow_mut();
                    pair.0.message = format!("修复 {} {}/{}", p.phase, p.completed, p.total);
                    let (app, screen) = &mut *pair;
                    let _ = screen.draw(|f| view::draw(f, app));
                });
                match report {
                    Ok(r) if r.changed > 0 => {
                        app.result(
                            Ok(()),
                            &format!(
                                "已修复 {} 项（对齐 {} 并解绑账号）；备份已创建",
                                r.changed, r.provider
                            ),
                        );
                    }
                    Ok(r) => {
                        app.result(
                            Ok(()),
                            &format!("历史对话已对齐 {} 且无账号绑定，无需修改", r.provider),
                        );
                    }
                    Err(e) => app.result(Err(e), ""),
                }
            }
        }
    }
    drop(guard);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::backend::TestBackend;
    pub(super) fn fixture() -> (tempfile::TempDir, App) {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(Roots::under(dir.path()));
        let mut s = Session::open(store.clone()).unwrap();
        let mut d = s.original.clone();
        for a in Agent::ALL {
            let p = d.agent_mut(a);
            p.add(Mode::Official, "example 官方账号", None).unwrap();
            let id = p.add(Mode::Custom, "example 中文 API", None).unwrap();
            p.mode = Mode::Custom;
            p.custom_fields.insert(
                id,
                CustomFields {
                    provider_name: "example".into(),
                    base_url: "https://api.example.com/v1".into(),
                    api_key: "example-key".into(),
                    model: "example-model".into(),
                    effort: "medium".into(),
                    proxy_url: String::new(),
                },
            );
        }
        s.save(&s.view().revision, &d).unwrap();
        let mut app = App::new(
            store,
            Client::Codex,
            acs_core::environment::Paths::under(dir.path()),
        )
        .unwrap();
        app.index = 0;
        (dir, app)
    }
    fn key(app: &mut App, c: KeyCode) -> Effect {
        app.key(KeyEvent::new(c, KeyModifiers::NONE))
    }
    pub(super) fn grid(app: &App, width: u16, height: u16) -> String {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal.draw(|f| view::draw(f, app)).unwrap();
        let b = terminal.backend().buffer();
        (0..height)
            .map(|y| {
                use unicode_width::UnicodeWidthStr;
                let mut s = String::new();
                let mut x = 0;
                while x < width {
                    let symbol = b[(x, y)].symbol();
                    s.push_str(symbol);
                    x += symbol.width().max(1) as u16;
                }
                s
            })
            .collect::<Vec<_>>()
            .join("\n")
    }
    #[test]
    fn navigation_never_saves_and_untouched_cancel_needs_no_confirmation() {
        let (_dir, mut app) = fixture();
        let before = app.session.store.snapshot().unwrap();
        key(&mut app, KeyCode::Down);
        assert_eq!(app.index, 1);
        assert_eq!(app.session.store.snapshot().unwrap(), before);
        key(&mut app, KeyCode::Char('e'));
        assert!(app.form.is_some());
        key(&mut app, KeyCode::Esc);
        assert!(app.form.is_none() && app.confirm.is_none());
        key(&mut app, KeyCode::Tab);
        assert_eq!(app.client, Client::Claude);
        key(&mut app, KeyCode::Tab);
        assert_eq!(app.client, Client::Antigravity);
        assert_eq!(app.session.store.snapshot().unwrap(), before);
        assert_eq!(
            app.key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL)),
            Effect::Quit
        );
    }
    #[test]
    fn dirty_cancel_and_validation_failure_retain_form_and_explicit_discard_closes_it() {
        let (_dir, mut app) = fixture();
        key(&mut app, KeyCode::Down);
        key(&mut app, KeyCode::Char('e'));
        app.form.as_mut().unwrap().inputs[2] = Input::new("API 地址", "bad-url".into());
        let before = app.session.store.snapshot().unwrap();
        key(&mut app, KeyCode::F(2));
        assert!(app.form.as_ref().unwrap().error.contains("地址"));
        assert_eq!(app.form.as_ref().unwrap().get(2), "bad-url");
        assert_eq!(app.session.store.snapshot().unwrap(), before);
        key(&mut app, KeyCode::Esc);
        assert!(app.confirm.is_some());
        key(&mut app, KeyCode::Esc);
        assert!(app.form.is_some() && app.confirm.is_none());
        key(&mut app, KeyCode::Esc);
        key(&mut app, KeyCode::Char('y'));
        assert!(app.form.is_none());
    }
    #[test]
    fn layouts_and_overlays_render_without_wrapping_status_rows_or_losing_context() {
        let (_dir, mut app) = fixture();
        for (w, h) in [(120, 32), (80, 24), (60, 20), (20, 8)] {
            let g = grid(&app, w, h);
            assert!(g.contains(concat!("acs ", env!("CARGO_PKG_VERSION"))));
            if w >= 60 {
                assert!(g.contains("Codex") && g.contains("Claude"));
            }
        }
        key(&mut app, KeyCode::Down);
        key(&mut app, KeyCode::Char('e'));
        assert!(grid(&app, 80, 24).contains("编辑表单"));
        key(&mut app, KeyCode::Esc);
        key(&mut app, KeyCode::Char('d'));
        assert!(grid(&app, 80, 24).contains("确认操作"));
        key(&mut app, KeyCode::Esc);
        key(&mut app, KeyCode::Char('?'));
        assert!(grid(&app, 120, 32).contains("按键帮助"));
        assert_eq!(view::truncate("中文ab", 5), "中文…");
    }
    #[test]
    fn unicode_cursor_and_delete_keep_utf8_valid() {
        let mut i = Input::new("值", "中🙂文".into());
        i.key(KeyEvent::new(KeyCode::Left, KeyModifiers::NONE));
        i.key(KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE));
        assert_eq!(i.value, "中文");
        i.key(KeyEvent::new(KeyCode::Char('日'), KeyModifiers::NONE));
        assert_eq!(i.value, "中日文");
    }
    #[test]
    fn antigravity_tui_manages_accounts_proxy_desktop_launch_and_rejects_unsupported_actions() {
        let (_dir, mut app) = fixture();
        let codex_config =
            std::fs::read(app.session.store.roots.codex.join("config.toml")).unwrap();
        key(&mut app, KeyCode::Tab);
        key(&mut app, KeyCode::Tab);
        assert_eq!(app.client, Client::Antigravity);
        for (w, h) in [(120, 32), (80, 24), (60, 20), (20, 8)] {
            let g = grid(&app, w, h);
            if w >= 60 {
                assert!(
                    g.contains("Antigravity") && g.contains("agy"),
                    "{w}x{h}:\n{g}"
                );
            }
            if w >= 80 {
                assert!(g.contains("不影响 agy CLI"), "{w}x{h}:\n{g}");
            }
        }
        // 不支持的操作报错且不改动其他客户端。
        key(&mut app, KeyCode::Char('h'));
        assert!(app.confirm.is_none() && app.error);
        key(&mut app, KeyCode::Char('c'));
        assert!(app.form.is_none() && app.error);

        // n 直接进入单字段新增官方账号表单（不弹出官方 / API 二选一）。
        key(&mut app, KeyCode::Char('n'));
        assert!(!app.type_picker && app.form.is_some());
        assert_eq!(app.form.as_ref().unwrap().count(), 1);
        for c in "工作账号".chars() {
            key(&mut app, KeyCode::Char(c));
        }
        key(&mut app, KeyCode::F(2));
        assert!(app.form.is_none() && !app.error);
        assert_eq!(app.session.original.antigravity.official_accounts.len(), 1);
        assert!(app.message.contains("agy"), "{}", app.message);

        // 账号详情页仍清楚展示桌面版代理不影响 agy CLI 以及凭据共用提示。
        let detail_screen = grid(&app, 120, 32);
        assert!(detail_screen.contains("工作账号"), "{detail_screen}");
        assert!(detail_screen.contains("不影响 agy CLI"), "{detail_screen}");
        assert!(detail_screen.contains("共用"), "{detail_screen}");

        // r 改名、n 新增第二账号并 Enter 切换。
        key(&mut app, KeyCode::Char('r'));
        assert!(app.form.is_some());
        app.form.as_mut().unwrap().inputs[0] = Input::new("名称", "主力账号".into());
        key(&mut app, KeyCode::F(2));
        assert_eq!(
            app.session.original.antigravity.official_accounts[0]
                .name
                .as_deref(),
            Some("主力账号")
        );

        key(&mut app, KeyCode::Char('n'));
        for c in "备用账号".chars() {
            key(&mut app, KeyCode::Char(c));
        }
        key(&mut app, KeyCode::F(2));
        assert_eq!(app.session.original.antigravity.official_accounts.len(), 2);
        let first_id = app.session.original.antigravity.official_accounts[0]
            .id
            .clone();
        key(&mut app, KeyCode::Up);
        key(&mut app, KeyCode::Enter);
        assert_eq!(app.session.original.antigravity.selected_official, first_id);

        // d 删除确认。
        key(&mut app, KeyCode::Down);
        key(&mut app, KeyCode::Char('d'));
        assert!(app.confirm.is_some());
        key(&mut app, KeyCode::Char('y'));
        assert_eq!(app.session.original.antigravity.official_accounts.len(), 1);

        // l 提示由客户端登录，不弹出 OAuth。
        key(&mut app, KeyCode::Char('l'));
        assert!(app.login.is_none() && app.error && app.message.contains("agy"));

        // 编辑并保存 Antigravity 代理。
        key(&mut app, KeyCode::Char('p'));
        assert!(app.form.is_some());
        for c in "http://127.0.0.1:7890".chars() {
            key(&mut app, KeyCode::Char(c));
        }
        key(&mut app, KeyCode::F(2));
        assert!(app.form.is_none() && !app.error);
        assert_eq!(
            app.session.original.client_proxy(Client::Antigravity),
            "http://127.0.0.1:7890"
        );
        assert_eq!(
            std::fs::read(app.session.store.roots.codex.join("config.toml")).unwrap(),
            codex_config
        );
        // 启动确认只走桌面版。
        key(&mut app, KeyCode::Char('s'));
        assert!(grid(&app, 80, 24).contains("Antigravity 桌面版"));
        assert_eq!(key(&mut app, KeyCode::Enter), Effect::Launch(true));
        // Tab 切到环境页，Shift+Tab 回到 Antigravity。
        assert_eq!(key(&mut app, KeyCode::Tab), Effect::EnvRefresh);
        assert!(app.environment_open);
        app.environment.state = environment::State::Ready;
        key(&mut app, KeyCode::BackTab);
        assert!(!app.environment_open && app.client == Client::Antigravity);
    }
    #[test]
    fn new_official_account_offers_proxy_and_login_while_claude_explains_client_login() {
        for agent in Agent::ALL {
            let (_dir, mut app) = fixture();
            app.client = agent.into();
            key(&mut app, KeyCode::Char('n'));
            assert!(app.type_picker);
            for code in [
                KeyCode::Left,
                KeyCode::Right,
                KeyCode::Home,
                KeyCode::End,
                KeyCode::Backspace,
                KeyCode::Delete,
            ] {
                key(&mut app, code);
                assert!(app
                    .form
                    .as_ref()
                    .unwrap()
                    .inputs
                    .iter()
                    .all(|i| i.cursor <= i.value.len() && i.value.is_char_boundary(i.cursor)));
                grid(&app, 80, 24);
            }
            key(&mut app, KeyCode::Home);
            key(&mut app, KeyCode::Enter);
            assert_eq!(app.form.as_ref().unwrap().count(), 1);
            for c in "example 新官方账号".chars() {
                key(&mut app, KeyCode::Char(c));
            }
            key(&mut app, KeyCode::F(2));
            assert!(app.form.is_none());
            if agent == Agent::Codex {
                assert!(app.login.is_some());
                assert!(grid(&app, 120, 32).contains("地区限制"));
                key(&mut app, KeyCode::Char('p'));
                for c in "http://proxy.example.test:8080".chars() {
                    key(&mut app, KeyCode::Char(c));
                }
                key(&mut app, KeyCode::F(2));
                assert!(app.login.as_ref().unwrap().error.is_empty());
                assert_eq!(
                    app.session
                        .original
                        .codex
                        .library
                        .official_proxy_url
                        .as_deref(),
                    Some("http://proxy.example.test:8080")
                );
                let id = app.login.as_ref().unwrap().id.clone();
                assert_eq!(key(&mut app, KeyCode::Enter), Effect::Login(id));
            } else {
                assert!(app.login.is_none());
                assert!(app.message.contains("Claude 客户端"));
                let g = grid(&app, 120, 32);
                assert!(!g.contains("l 登录") && !g.contains("l登"));
            }
        }
    }
    fn assert_inputs(app: &App) {
        if let Some(form) = &app.form {
            assert!(form.focus < form.count());
            for input in &form.inputs {
                assert!(input.cursor <= input.value.len());
                assert!(input.value.is_char_boundary(input.cursor));
            }
        }
        if let Some(prompt) = &app.login {
            assert!(prompt.proxy.cursor <= prompt.proxy.value.len());
            assert!(prompt.proxy.value.is_char_boundary(prompt.proxy.cursor));
        }
    }
    #[test]
    fn daemon_restart_requires_confirmation_and_any_other_key_skips() {
        let (_dir, mut app) = fixture();
        assert_eq!(key(&mut app, KeyCode::Char('b')), Effect::None);
        assert!(grid(&app, 80, 24).contains("正在运行的轮次"));
        assert_eq!(key(&mut app, KeyCode::Enter), Effect::RestartDaemon);

        app.ask_login(
            app.session.original.codex.library.official_accounts[0]
                .id
                .clone(),
        );
        for confirm_key in [KeyCode::Char('y'), KeyCode::Enter, KeyCode::Char('x')] {
            app.offer_daemon_restart(true);
            let screen = grid(&app, 60, 20);
            assert!(screen.contains("旧凭据或配置"));
            assert!(screen.contains("其他键跳过"));
            let effect = key(&mut app, confirm_key);
            assert_eq!(
                effect,
                if confirm_key == KeyCode::Char('x') {
                    Effect::None
                } else {
                    Effect::RestartDaemon
                }
            );
            assert!(app.confirm.is_none());
            assert!(app.login.is_some());
        }
        app.login = None;
        for client in [Client::Claude, Client::Antigravity] {
            app.client = client;
            assert_eq!(key(&mut app, KeyCode::Char('b')), Effect::None);
            assert!(app.confirm.is_none());
        }
    }
    fn keys() -> Vec<KeyEvent> {
        let mut keys: Vec<_> = (32u8..=126)
            .map(|b| KeyEvent::new(KeyCode::Char(b as char), KeyModifiers::NONE))
            .collect();
        keys.extend(
            [
                KeyCode::Left,
                KeyCode::Right,
                KeyCode::Up,
                KeyCode::Down,
                KeyCode::Home,
                KeyCode::End,
                KeyCode::Backspace,
                KeyCode::Delete,
                KeyCode::Tab,
                KeyCode::BackTab,
                KeyCode::Enter,
                KeyCode::Esc,
                KeyCode::PageUp,
                KeyCode::PageDown,
                KeyCode::F(1),
                KeyCode::F(2),
                KeyCode::F(3),
                KeyCode::Char('中'),
                KeyCode::Char('日'),
                KeyCode::Char('🙂'),
                KeyCode::Char('\u{301}'),
            ]
            .into_iter()
            .map(|c| KeyEvent::new(c, KeyModifiers::NONE)),
        );
        keys.extend(
            ['u', 's', 'c'].map(|c| KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL)),
        );
        let mut release = KeyEvent::new(KeyCode::Char('n'), KeyModifiers::NONE);
        release.kind = KeyEventKind::Release;
        keys.push(release);
        keys
    }
    fn state(base: &App, kind: usize, client: Client) -> App {
        let mut app = App::new(
            base.session.store.clone(),
            client,
            base.environment.paths.clone(),
        )
        .unwrap();
        app.session.original = base.session.original.clone();
        app.session.baseline = base.session.baseline.clone();
        app.index = 0;
        let rows = app.rows();
        let official = rows
            .iter()
            .find(|(m, _)| *m == Mode::Official)
            .map(|(_, p)| p.id.clone());
        match kind {
            0 => {}
            1 => {
                key(&mut app, KeyCode::Char('n'));
            }
            2 | 3 => {
                key(&mut app, KeyCode::Char('n'));
                key(
                    &mut app,
                    if kind == 2 {
                        KeyCode::Home
                    } else {
                        KeyCode::End
                    },
                );
                key(&mut app, KeyCode::Enter);
            }
            4 => {
                app.index = 1;
                key(&mut app, KeyCode::Char('e'));
            }
            5 => {
                key(&mut app, KeyCode::Char('r'));
            }
            6 => {
                key(&mut app, KeyCode::Char('p'));
            }
            7 => {
                key(&mut app, KeyCode::Char('/'));
            }
            8 => {
                if let Some(id) = official {
                    app.confirm = Some(Confirm::Delete(id, Mode::Official));
                }
            }
            9 => {
                if client.capabilities().has_profiles() && !app.rows().is_empty() {
                    key(&mut app, KeyCode::Char('r'));
                } else {
                    key(&mut app, KeyCode::Char('p'));
                }
                key(&mut app, KeyCode::Char('中'));
                key(&mut app, KeyCode::Esc);
            }
            10 => app.confirm = Some(Confirm::Repair),
            11 => app.confirm = Some(Confirm::Launch),
            12 | 13 => {
                app.client = Client::Codex;
                app.ask_login(
                    base.session.original.codex.library.official_accounts[0]
                        .id
                        .clone(),
                );
                if kind == 13 {
                    key(&mut app, KeyCode::Char('p'));
                }
            }
            14 => app.help = true,
            15..=24 => environment_tests::set_state(&mut app, base, kind),
            25 | 26 => {
                app.confirm = Some(Confirm::RestartDaemon {
                    changed: kind == 26,
                });
            }
            _ => unreachable!(),
        }
        app
    }
    fn render_checked(app: &App, w: u16, h: u16) {
        assert_inputs(app);
        let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
        terminal.draw(|f| view::draw(f, app)).unwrap();
        assert_inputs(app);
    }
    #[test]
    fn every_supported_key_and_seeded_sequences_in_every_ui_state_keep_safe_cursor_and_render() {
        let (dir, mut base) = fixture();
        environment_tests::configure_fixture(&mut base, dir.path());
        // Synthetic route keeps broad state/render tests independent of platform proxy APIs.
        base.session.original.codex.library.official_proxy_url =
            Some("http://proxy.example.test:8080".into());
        base.session
            .original
            .set_client_proxy(Client::Antigravity, "http://proxy.example.test:7890".into());
        base.session
            .original
            .add_profile(Client::Antigravity, Mode::Official, "example ag 账号", None)
            .unwrap();
        let keys = keys();
        let sizes = [(120, 32), (80, 24), (60, 20), (20, 8), (1, 1), (0, 0)];
        for client in Client::ALL {
            let kinds: Vec<usize> = if client.capabilities().daemon_restart {
                (0..27).collect()
            } else if client.capabilities().custom_api {
                (0..25).collect()
            } else {
                vec![0, 1, 5, 6, 7, 8, 9, 11, 14]
            };
            for kind in kinds {
                for (i, key) in keys.iter().enumerate() {
                    let mut app = state(&base, kind, client);
                    let _ = app.key(*key);
                    let (w, h) = sizes[i % sizes.len()];
                    render_checked(&app, w, h);
                }
                for seed in 1..=4u64 {
                    let mut app = state(&base, kind, client);
                    let mut rng = seed * 701 + kind as u64;
                    for step in 0..96 {
                        rng = rng.wrapping_mul(6364136223846793005).wrapping_add(1);
                        let _ = app.key(keys[(rng >> 32) as usize % keys.len()]);
                        let (w, h) = sizes[step % sizes.len()];
                        render_checked(&app, w, h);
                    }
                }
            }
        }
    }
    #[test]
    fn renderer_and_editing_defend_against_stale_or_nonboundary_cursors() {
        let (_dir, mut app) = fixture();
        app.begin(FormKind::New(None)).unwrap();
        app.form.as_mut().unwrap().inputs[0] = Input {
            label: "名称",
            value: "官方账号".into(),
            cursor: 13,
        };
        grid(&app, 80, 24);
        key(&mut app, KeyCode::Left);
        assert_inputs(&app);
        app.form.as_mut().unwrap().inputs[0].cursor = 1;
        grid(&app, 60, 20);
        key(&mut app, KeyCode::Delete);
        assert_inputs(&app);
        app.form.as_mut().unwrap().inputs[0].cursor = usize::MAX;
        grid(&app, 20, 8);
        key(&mut app, KeyCode::Backspace);
        assert_inputs(&app);
    }
    #[test]
    #[ignore = "subprocess-only panic probe; invoked by the Unix PTY recovery test"]
    fn terminal_panic_probe() {
        let _guard = TerminalGuard::enter().unwrap();
        panic!("example terminal panic recovery probe");
    }
    #[test]
    #[cfg(unix)]
    fn panic_restores_real_pty_before_printing_the_panic() {
        let script = r#"
import os,pty,termios,fcntl,subprocess,select,time,sys,signal
signal.alarm(25)
master,slave=pty.openpty()
os.set_blocking(master,False)
def setup():
 os.setsid()
 fcntl.ioctl(slave,termios.TIOCSCTTY,0)
# Keep the session leader alive while inspecting attributes: macOS revokes its
# PTY when the leader exits, even if the outer process still holds the slave.
runner=r'''
import subprocess,sys,termios
before=termios.tcgetattr(0)
probe=subprocess.run([sys.argv[1],'--exact','interactive::tests::terminal_panic_probe','--ignored','--nocapture'],timeout=10)
assert probe.returncode!=0
after=termios.tcgetattr(0)
if sys.platform=='darwin':
 # XNU sets PENDIN when ICANON is restored; it is transient driver state.
 before[3]&=~termios.PENDIN
 after[3]&=~termios.PENDIN
assert after==before,(before,after)
print('ACS_PANIC_RECOVERY_OK',flush=True)
'''
child=subprocess.Popen([sys.executable,'-c',runner,sys.argv[1]],stdin=slave,stdout=slave,stderr=slave,preexec_fn=setup)
out=b''
deadline=time.monotonic()+15
while time.monotonic()<deadline:
 if select.select([master],[],[],.1)[0]:
  try: chunk=os.read(master,65536)
  except BlockingIOError: continue
  except OSError: break
  if not chunk: break
  out+=chunk
 if child.poll() is not None:
  drain_until=time.monotonic()+1
  while time.monotonic()<drain_until and select.select([master],[],[],.1)[0]:
   try: chunk=os.read(master,65536)
   except OSError: break
   if not chunk: break
   out+=chunk
  break
child.wait(timeout=5)
assert child.returncode==0,out.decode(errors='replace')
assert b'ACS_PANIC_RECOVERY_OK' in out
marker=out.index(b'example terminal panic recovery probe')
assert out.index(b'\x1b[?1049l')<marker
assert out.index(b'\x1b[?25h')<marker
os.close(master);os.close(slave)
"#;
        let result = std::process::Command::new("python3")
            .arg("-c")
            .arg(script)
            .arg(std::env::current_exe().unwrap())
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
    }
}
