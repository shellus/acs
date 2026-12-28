# AGENTS.md

## 项目边界

- 项目采用 Rust 共享核心（`crates/core`）、独立 CLI（`crates/cli`）和 Tauri GUI（`src-tauri`、`ui`）。业务校验只在核心实现，不得在前端复制。
- Windows/macOS GUI 使用系统 WebView；Windows 便携 EXE 依赖 WebView2，安装包可处理缺失运行时。Linux CLI 必须构建为 musl 静态二进制，不依赖 GUI、Node.js 运行时或外部 SQLite 动态库。环境功能可在运行时调用系统 git、Node.js/npm；未使用环境功能时不得探测或要求这些工具。
- 不添加启动器级单实例锁。重复启动行为应继续交给官方桌面应用处理。
- 打开程序始终显示配置窗口，只有“启动”按钮触发客户端启动；不添加自动启动、启动倒计时、全局空格入口或 Enter 默认启动按钮。
- 保存按钮放在各自 Tab 内，保存成功后留在设置页；底部“启动”只读取已保存配置，有未保存修改时提示并阻止启动。保存会改写运行中客户端读取的活动文件时，写盘前直接强制退出受影响的客户端及其子进程树，不提示、不询问：Codex 的 `config.toml` / `auth.json` / `.env` 结束桌面版与 `codex` CLI；Claude Code 的 `settings.json` / `.credentials.json` / `~/.claude.json` 只结束 `claude` CLI，`Claude-3p` 配置只结束 Claude 桌面版；Antigravity 凭据结束桌面版、`language_server` 与 `agy`。桌面版按安装目录或 MSIX 包族（不限版本）匹配，只结束 CLI 时排除同名桌面版；跳过 acs 自身及祖先进程；Codex app-server daemon 不强制结束，写盘后若在运行则自动调用官方 `daemon restart`，失败时才保留重启提示。点击“启动”时先强制退出已在运行的同一桌面版再启动。强制退出失败或检测失败时阻止继续（fail-closed）。打开设置、切换 Tab 或未改动活动文件的保存不结束任何进程。仅在启动请求成功后退出启动器，失败留在设置页。
- “关闭”、标题栏关闭和 Esc 共用未保存修改检查；关闭不撤销已保存配置。保存与启动前校验目标文件读取基线，冲突时保留草稿并阻止覆盖；启动不得使用配置库 Key 补足活动认证。
- Electron 外壳的 OpenAI 云端域名阻断不能影响内置 Codex app-server 对自定义 API 的访问；阻断只用于直连的自定义 API，配置了代理时以代理代替阻断。
- CLI 终端入口使用备用屏幕全屏 TUI，退出、错误、panic 和 Ctrl+C 必须恢复终端。界面导航不落盘；就地表单仅在保存时落盘，未改动的表单取消不确认。OAuth 必须临时退出全屏，以独占一行的纯文本输出完整授权链接，完成后返回。非终端无参继续输出列表，子命令保留非交互语义。
- CLI 新增在同时支持官方账号与自定义 API 的客户端先使用独立的官方 / API 二选一控件，类型不得作为文本输入；仅支持官方账号的客户端（Antigravity）直接进入名称表单；官方账号表单只有名称。新增 Codex 官方账号保存后进入登录确认，支持就地保存官方代理再登录；Claude 官方账号仅提示在终端运行 `claude /login`，并说明桌面版登录不共享给命令行；Antigravity 官方账号提示在桌面版或终端运行 `agy` 登录，并说明桌面版与 `agy` CLI 共用凭据。程序替换输入内容时重建 Input，输入操作与渲染都须保证 UTF-8 光标边界安全。

## Agent 环境

- 环境业务集中在 `crates/core/src/environment`，账号和环境共用路径解析、操作锁、原子写和事务。指令与 Skills 支持 Codex、Claude、Antigravity；环境数据仓库独立，来源由本机配置决定，代码不得依赖源码树中的 `agent-env/`。
- 普通读取只支持当前严格 YAML 与 `.vendor-snapshot.yaml` 格式，拒绝未知字段和 Agent。旧环境数据只允许经显式一次性导入转换，不添加自动兼容分支。
- apply/status/diff 只消费已提交的 local/vendor；上游获取、build、patch 仅由显式 lock/vendor 维护入口执行。Node Skill 的本机依赖在暂存目录按锁准备。
- 只复制、移动和替换确实新增、更新、删除的单个 Skill；未变化的 Skill 与无关非受管内容不触碰。status/diff 不复制 Skills 根；整根接管是例外。多 Skill 与文件提交失败必须逆序恢复，保留并报告回滚期间的外部修改。
- Codex 禁用块与账号 TOML 保存共用文件和锁；双方必须保留另一方内容、原换行及未知字段。损坏标记与计划后配置、来源、安装版本或 Skills 变化必须阻止旧计划应用。
- 状态栏由 Profile 中 claude/antigravity 的 `statusline` 声明，acs 只独占设置文件的 `statusLine` 键、保留其余键；不解析或识别命令内容，不为任何第三方工具（如采集器包装命令）添加特例。未声明不读取设置文件，移除声明只删除未被改动的受管值。
- TUI 环境页只调用核心计划、进度与诊断；确认后应用同一份展示计划，过期时重新读取并再次确认。外部命令、暂存和旧计划清理必须在后台；退出不得中断正在执行的文件事务。导航不保存本机选择。
- 环境 TUI 仅提供状态、变更、应用与诊断；lock/vendor、自更新、导入和 Agent 卸载保留 CLI 入口，不在 Tauri GUI 增加环境页。测试通过临时 Paths 与可替换执行器隔离，不安装真实全局包。

## 配置与 Provider

- `model_provider` 是历史对话使用的 provider ID；自定义 API 模式固定为 `custom`，官方账号模式使用内置 `openai`。
- 表单中的“提供者名称”只对应 `[model_providers.custom].name`，不得作为 provider ID 写入历史数据。
- 模式切换更新 `config.toml`、`auth.json` 与本机 `~/.acs/profiles.json`；切换 Tab 不落盘。保存或登录实际改动 Codex 活动配置、凭据或托管代理区块时，在强制退出受影响客户端后自动增量解除本地历史会话的账号归属（移除 rollout `session_meta.payload` 中的 `account_scoped`、`creator_user_id`、`creator_account_id`，并将 SQLite 历史表中的 `creator_user_id`、`creator_account_id` 置 `NULL`），不生成全量备份且不得隐式改写历史对话的 `model_provider`。
- Codex 官方模式支持 acs 核心的 PKCE 授权链接与粘贴完整回调 URL 登录，也可由官方客户端登录；后续 OAuth 刷新仍由官方客户端负责。Claude 登录与刷新由官方客户端负责。回调须严格校验地址及 state，换 token 与保存失败不得留下半写凭据，不记录回调 code 或 token。官方启动不得携带域名阻断或自定义 API 环境变量；仅凭本地凭证存在不得声称账号有效。
- 所有 OAuth 入口在授权链接前显示实际换令牌代理：官方代理优先，未设置时按普通 HTTP 客户端的环境 / 系统代理发现并遵守 NO_PROXY，无可用路线才直连。路线在开始时冻结，显示与实际请求须一致，不隐式使用其他模式的代理。空官方代理给出地区限制提示；地区不支持错误指向登录确认的 p 和 CLI proxy 命令，服务端正文与凭据不进入错误日志。
- 顶层客户端通过 `Client` 枚举（Codex、Claude、Antigravity）和 `Capabilities` 能力声明统一建模（区分 `official_accounts` 与 `custom_api`），在 GUI、CLI、TUI 中处于同一层级并共用选择、草稿、未保存检查、保存和启动流程。`Agent` 枚举保持只含 Codex 与 Claude，供自定义 API 表单、自定义配置迁移和 npm 包管理使用；环境配置与状态使用 Client，拒绝未知 Agent。
- Antigravity 具备官方账号管理与切换、独立 HTTP 代理配置和桌面版启动三项能力，不提供自定义 API、内置 OAuth、历史修复、npm 包管理或自定义配置导入导出；不具备的能力在 GUI/TUI 中不出现，不放占位控件，CLI 对不支持的操作返回明确错误。
- Antigravity 官方账号库与代理保存在 `~/.acs/profiles.json` 的 `antigravity` 段（`official_accounts`、`selected_official`、`proxy_url`，兼容仅含 `proxy_url` 或无该段的既有配置库），配置 ID 与 Codex / Claude 全局唯一；登录由 Antigravity 桌面版或 `agy` CLI 自身完成，两者共用系统凭据存储（Windows 凭据管理器通用凭据、macOS Keychain；Linux 回退文件已存在或无可用 Secret Service 时读写 `~/.gemini/antigravity-cli/` 下的文件，否则使用 Secret Service）。agy 1.6 起凭据分旧登录（`gemini:antigravity` / `antigravity-oauth-token`）与统一登录（`gemini:antigravity-unified` / `antigravity-oauth-token-unified`）两个槽位，由 unified session 标记文件（密钥环模式 `~/.gemini/antigravity-unified-session`，Linux 文件模式 `antigravity-oauth-token-unified-session`）决定生效槽位；两种凭据由不同 OAuth client 签发，不得改写 `unified` 字段或互换槽位，写入时按凭据的 `unified` 字段选择槽位并同步标记，读取与清除只作用于生效槽位。切换账号时统一切换两者，仅凭本地凭据存在不得声称账号有效。凭据变更纳入 `Store` 基线、外部修改检测、操作锁与多目标失败回滚，且写盘前强制退出 Antigravity 桌面版（`Antigravity`/`language_server`）与 `agy` CLI（agy 会回写刷新后的令牌），强制退出失败时阻止写入；凭据与 token 不进入日志或错误信息。保存 Antigravity 不改动 Codex / Claude 的活动配置与快照，不借用它们的代理，不修改系统代理或用户环境变量；代理仅用于从 acs 启动桌面版，不影响 `agy` CLI。非空代理启动时同时注入 `--proxy-server` 与代理环境变量（`NO_PROXY` 覆盖 `localhost,127.0.0.1,::1`），空代理时两者都不添加；启动前强制退出已在运行的 Antigravity 与 agy 后再启动（强制退出失败时阻止启动）。
- 官方代理按客户端保存在 `official_proxy_url`，自定义 API 代理按配置保存在 `custom_proxy_url`；当前模式生效的代理同步到 Codex `.env` 的 `ACS PROXY` 标记区块和 Claude `settings.json` 的 env，并注入桌面启动参数和子进程环境。不得修改 Windows 系统代理或用户环境变量；生效代理为空时只移除管理区块或键，保留原有内容。回归覆盖地址校验、父进程环境不变、幂等、禁用、模式保留、异常标记预检及包含 `.env` 的目标文件保存失败回滚。
- 切换前保留当前凭证及各模式模型设置，官方退出登录后不得恢复旧令牌。多文件保存失败必须尝试恢复原状态并阻止启动。
- 认证类型由 `auth.json` 决定，不写入 `forced_login_method`；存在显式限制时提示冲突。`cli_auth_credentials_store` 默认不写，已有 `file` 保留，其他显式存储方式提示冲突。
- acs 只管理 `model_providers.custom`；两种模式下均原样保留目标配置中的其他 provider，不将其写入配置库。`~/.acs/profiles.json` 的 `model_providers_toml` 只保存 custom 的完整 TOML 片段，保留其未知字段和嵌套表。官方模式将活动 custom 替换为名称、`wire_api = "responses"` 与 `requires_openai_auth = true` 的精简定义，供历史对话解析，不携带自定义地址、Key、认证覆盖或请求头；自定义模式恢复 custom 快照后更新表单字段。重复保存不得用官方模式的精简定义覆盖快照。
- 数据格式变更只做一次性迁移，不在程序中保留旧版本兼容分支或升级测试。
- Claude 桌面版的自定义 API 只通过 `Claude-3p` 的 `configLibrary` acs 条目与 `deploymentMode` 切换，不写 `disableDeploymentModeChooser` 或 `HKCU\SOFTWARE\Policies\Claude`；切回官方只移除 acs 条目及其连接字段，保留用户条目。
- 桌面窗口几何写入 `~/.acs/window.json`，不进入目标文件基线，也不因记住尺寸触发外部变化校验；只在退出时落盘，失败仅记日志，不阻断退出或启动。记住的位置不在任何显示器上时放弃该位置。
- 不静默删除 profile 或路由覆盖配置；发现与目标模式冲突时，在落盘前提示并阻止切换。
- 自定义配置迁移通过核心 export-custom/import-custom，只传自定义配置，不传官方账号或令牌。导入只写配置库，保留所有活动目标文件原字节；无法完整匹配迁入项的本机活动配置另存并选中，不因导入切换或规范化现场。ID 冲突重新分配，重复导入幂等。
- 历史 `model_provider` 对齐修复只能由 GUI“修复对话”按钮、TUI `h` 或 CLI `repair` 命令显式触发：按当前生效的 Codex 模式将历史对话的 `model_provider` 对齐为 `openai` 或 `custom`，同时解除账号归属绑定。进度必须来自真实工作量，GUI 以临时 `n/total` 进度区展示。
- 显式历史修复在修改 rollout 或 SQLite 前必须创建备份；显式修复与自动增量解绑均使用 SQLite 单事务，失败时恢复已改写的 rollout 并阻止误报成功。

## 安全与测试

- 不得把真实 API Key、API 地址、账号、本机路径或 Codex 配置提交到仓库。
- README 截图只能捕获应用窗口，并使用隔离 fixture 与明显的 `example` 占位值；不得包含桌面背景、终端、用户名或真实配置。`docs/images/*.png` 取自 `npm test` 输出的 `.impeccable/review/<默认窗口宽>-<模式>.png`，界面布局变更后必须同步替换，不保留与当前界面不符的图片。
- Rust 测试显式传入临时 Store；正式 GUI 自动化必须设置 `ACS_HOME`、`CODEX_HOME`、`CLAUDE_CONFIG_DIR`、`ACS_CLAUDE_DESKTOP_DIR`、`ACS_ANTIGRAVITY_DIR` 并指向隔离 fixture，禁止测试读取真实用户目录或真实系统凭据管理器。
- 测试入口放在 Rust tests 或 `#[cfg(test)]` 中，不得进入正式 EXE，不得添加运行时测试后门。
- TUI 的状态、按键与缓冲区渲染测试不依赖真实终端；发布前在隔离 fixture 的伪终端核对宽屏、80 列、窄屏、表单、错误、确认与帮助的字符网格。真实配置迁移前备份，验证导入字段及活动文件字节，敏感值只经文件传输，临时传输文件用完删除。
- TUI 回归遍历每个状态的全部支持按键及固定种子的随机序列，断言光标为合法 UTF-8 边界并渲染小尺寸窗口；Unix 使用测试二进制的独立 PTY panic 探针验证恢复发生在错误输出前。探针仅位于 cfg(test)，不添加正式程序的 panic 触发入口。
- 修改同步逻辑时至少验证：成功更新、无变更幂等、数据库失败回滚、备份存在，以及保存配置不会触发同步。

## 构建与发布产物

- 构建命令以 `README.md` 为准，Windows GUI 产物为 `acs-gui.exe`，CLI 为 `acs`（Windows 带 `.exe`），macOS GUI 为 `.app`。
- 源码行为改变后必须重新构建正式 EXE，并确认测试入口未进入正式二进制。
- 正式 EXE 与发布 ZIP 不进入 Git 跟踪，只能作为 GitHub Release 资产分发。
- Windows 便携 ZIP 只包含正式 `acs-gui.exe`；发布前确认 ZIP 内 EXE 与对应正式 EXE 的 SHA-256 一致。CLI 与其他平台产物独立打包。
- Release tag 使用语义化版本；同一版本的 tag、标题、ZIP 文件名与发布说明必须一致。
- 提交前检查 `git status`、staged diff、敏感信息扫描结果和构建验证结果。
