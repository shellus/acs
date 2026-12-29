# CLI 维护与分发

## Codex 与 Claude Code 的安装

```sh
acs agent status
acs agent install codex,claude
acs agent update all
acs agent uninstall claude --yes
```

`install` 与 `update` 等价：未安装或低于 npm 最新正式版本时安装最新版，已是最新或更高版本（如预发布版）时不改动。`uninstall` 默认保留客户端配置；`--purge` 同时删除配置目录，包括账号凭据与对话，配置目录是符号链接时拒绝删除。这些命令需要 Node.js/npm，不读取账号配置。

## 安装 CLI

发布资产就绪后，Linux x86_64：

```sh
curl -fsSL https://raw.githubusercontent.com/shellus/acs/main/scripts/install.sh | bash
```

Windows x64 PowerShell：

```powershell
irm https://raw.githubusercontent.com/shellus/acs/main/scripts/install.ps1 | iex
```

默认安装到 Linux 的 ~/.local/bin/acs、Windows 的 ~/bin/acs.exe。ACS_INSTALL_DIR 可显式指定目录；脚本不写用户 PATH，完成后提示将目录加入 PATH。不需要 GUI、Node 或 npm 来运行安装脚本或 CLI 的既有账号功能。Linux 安装需要 Bash、curl、sha256sum、od 等基础命令。

离线安装使用相同脚本与校验逻辑：将对应 CLI 和 .sha256 放在一个目录，设置 ACS_RELEASE_DIR；安装目录用 ACS_INSTALL_DIR 指定。ACS_RELEASE_BASE 可指定已审核的发布镜像，资产名与校验格式必须一致。

| 平台 | 原始 CLI 资产 | 校验文件 |
| --- | --- | --- |
| Windows x64 | acs-cli-windows-x64.exe | 同名追加 .sha256 |
| Linux x64 静态 musl | acs-cli-linux-x64-musl | 同名追加 .sha256 |
| macOS Apple Silicon | acs-cli-macos-arm64 | 同名追加 .sha256 |
| macOS Intel | acs-cli-macos-x86_64 | 同名追加 .sha256 |

工作流保留版本化归档（macOS GUI 与 CLI 归档为 Intel / Apple Silicon 通用产物，自更新原始 CLI 仍按架构分别发布 `acs-cli-macos-arm64` 与 `acs-cli-macos-x86_64` 以兼容既有客户端的 Mach-O 单架构校验），并为每个 CLI 资产生成标准 SHA-256 条目。Linux 仍使用 x86_64-unknown-linux-musl 构建，额外检查不存在 ELF 动态解释器。校验文件与 payload 必须一起发布；仅修改工作流不会补齐既有 Release 的资产。

## 自更新

self update 查询 acs 的最新 GitHub Release，只选本平台的原始 CLI 与同名 .sha256。SHA-256 必须恰好一条且匹配；同时检查 PE/ELF/Mach-O 的平台头，Linux 拒绝带动态解释器的 ELF。不支持的平台、缺失资产、重复校验、下载中断或校验失败均不替换现有程序。

非终端自更新必须 --yes；交互终端先确认。下载通过可替换 Downloader，生产默认 HTTPS GitHub API。验证完成后在可执行文件同级写临时文件并同步，再原子替换。Windows 将运行中的 CLI 移到 .old，再放入新文件，失败恢复原名；.old 可能仍由旧进程占用，需要关闭旧进程后再执行下一次更新。此链路不更新 GUI。
