# Agent 环境

acs 在各机器拉取独立环境仓库，为启用的 Codex、Claude 和 Antigravity 同步全局指令与 Skills，并管理 Codex 和 Claude 的安装版本及 Codex 禁用项。账号、自定义 API、登录凭据和代理继续由账号功能管理，不进入环境仓库。AGS 的环境管理能力已并入 acs，旧机器使用[显式导入](agent-env-cutover.md)切换。

## 配置与日常同步

```sh
acs env source set https://example.com/agent-env.git --branch main
acs env source show
acs env configure --profile default --agents codex,claude
acs env status
acs env diff
acs env apply --yes
acs env status
acs agent status all
acs doctor
```

来源可为本地目录或 Git URL；本地目录使用当前内容，不 checkout 分支，远端来源按配置分支更新本机缓存。configure 可只修改 Profile 或 Agent；这些选择保存在 `ACS_HOME/environment.yaml`，默认 `~/.acs`。status/diff 展示具体变化但不写目标内容；没有漂移时 apply 不改写文件或时间。非终端 apply 必须显式 `--yes`。

比对所有 Skill 时忽略任意层级的 `__pycache__` 目录和 `*.pyc` 文件。只有这些缓存存在差异时，apply 保留原目录和本机缓存。

使用 `acs env configure --profile default --agents all` 启用三个客户端，也可以用 `--agents antigravity` 单独选择 Antigravity（别名 `agy`）。Profile 的 `agents` 中须声明相应客户端。Antigravity 使用 `~/.gemini/GEMINI.md` 和 `~/.gemini/config/skills`，不管理 agy 二进制或凭据。它也能发现 `~/.agents/skills`，同名时优先使用自己的目录；若更高优先级的历史目录（`~/.gemini/antigravity-cli/skills`、`~/.gemini/skills`）存在与受管 Skill 同名的真实副本，`status`/`diff` 会报告为漂移并在 `apply` 时移除，非同名自建 Skill 与指向受管目录的符号链接保持不变。

环境仓库示例片段如下。先在所有主机升级到 acs 3.6.0 或更新版本，旧版本会拒绝新增字段。可选的 `extra` 按客户端追加文件内容，公共指令没有结尾换行时自动补一个换行。

```yaml
instructions:
  global: instructions/global.md
  extra:
    antigravity: instructions/antigravity.md
profiles:
  default:
    include: ['local:*', 'vendor:*']
    agents:
      codex: {}
      claude: {}
      antigravity: {}
```

Codex Skills 使用 `~/.agents/skills`，Claude 使用其配置目录下的 `skills`。`CODEX_HOME` 与 `CLAUDE_CONFIG_DIR` 控制配置根，`ACS_HOME` 控制 acs 本机数据。`acs --root <目录> ...` 将账号配置、环境缓存/状态与三个 Agent 目标一起隔离；不读取真实用户环境。

apply 只使用已发布 local/vendor 内容，不执行上游 build/patch。Node Skill 新增或更新时可能按 package-lock 执行 npm ci；需要 git、Node.js/npm 和相应网络。Codex 或 Claude 缺失或版本不足时，确认应用后可能运行 npm 全局安装。pin 表示精确版本，否则锁定版本是最低要求；无关非受管内容保留，同名接管与用户修改的受管内容会在计划中列出。

## TUI

终端运行 `acs`，按 `v` / F3 或 Tab 切到环境页。页面展示来源、Profile、启用 Agent、安装版本和逐项漂移；`R` 刷新、`a` 查看确认、`y` 应用、`n` / Esc 取消，`d` 诊断。↑↓/j k、PgUp/PgDn、Home/End 滚动完整长列表，Esc/q 返回账号页。

应用复用确认时的计划，基线变化时拒绝旧计划并重新读取，必须再次确认。后台阶段计数和等待时间持续更新；Ctrl+C 请求任务完成后退出，避免中断事务。来源/Profile 未配置时页面提供 CLI 配置命令。完整按键见 [CLI 用法](usage.md#全屏-tui)。

## 仓库维护与开发检出

环境仓库包含严格 version 2 的 `environment.yaml`、`environment.lock`，以及 instructions、local、vendor、sources/build/patch 声明。vendor 元数据为 `skills/vendor/.vendor-snapshot.yaml`；只支持当前文件名。环境仓库的内容与快照必须一起更新。

在 acs 根目录开发时，约定单独 clone 到固定的 `agent-env/`；acs 已忽略该路径，不能添加为子模块或提交其中内容。现有独立工作副本/worktree 不自动搬动，运行时代码不假定此目录存在：

```sh
git clone https://example.com/agent-env.git agent-env
acs env validate --repo ./agent-env
acs env vendor --repo ./agent-env
acs env source set <agent-env的绝对路径>
```

本地来源建议使用绝对路径，相对路径按运行命令时的工作目录解释；Windows 可用 `(Resolve-Path ./agent-env).Path` 得到绝对路径。常规客户端从远端配置来源，不要求检出到 acs 源码目录。`env lock/vendor`、SHA-256 安装脚本、`doctor` 和 CLI 自更新见 [CLI 维护与分发](cli-maintenance.md)，数据与核心入口见 [开发规范](../dev-spec/agent-environment.md)。
