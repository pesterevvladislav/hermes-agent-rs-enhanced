# 安装

本页介绍如何构建 Hermes、开始第一次对话，以及如何让它的设置与 Python 版 Hermes 互不干扰。

## 一条命令安装

安装程序不需要管理员权限。它为当前用户添加 `hermes-rs` 命令，并把设置保存在 `~/.hermes-rs`。

**Linux**

```bash
curl -fsSL https://raw.githubusercontent.com/pesterevvladislav/hermes-agent-rs-enhanced/refs/heads/main/scripts/install.sh | sh
```

**macOS**

```bash
curl -fsSL https://raw.githubusercontent.com/pesterevvladislav/hermes-agent-rs-enhanced/refs/heads/main/scripts/install.sh | sh
```

**Windows (PowerShell)**

```powershell
irm https://raw.githubusercontent.com/pesterevvladislav/hermes-agent-rs-enhanced/refs/heads/main/scripts/install.ps1 | iex
```

打开一个新终端。然后连接模型并启动代理：

```bash
hermes-rs setup
hermes-rs
```

只有从源代码构建程序时，才需要后面两节。

## 构建并启动

你需要 Git、Rust 和 Cargo。在仓库根目录运行以下命令：

```bash
cargo build -p hermes-cli
scripts/hermes setup
scripts/hermes
```

`setup` 会询问模型和密钥。输入密钥时，屏幕上不会显示它。

进入对话后，选择模型并布置任务：

```text
/model
找到 CLI 的入口点，并说明一个请求是如何到达模型的。
```

如果要从脚本运行单个任务，请使用 `chat -q`：

```bash
scripts/hermes chat -q "Show which files are changed in Git"
```

## 创建 hermes-rs 命令

其他页面都使用短名称 `hermes-rs`。把 `~/.local/bin` 加入 `PATH`，然后创建链接，只需一次：

```bash
mkdir -p "$HOME/.local/bin"
ln -s "$PWD/scripts/hermes" "$HOME/.local/bin/hermes-rs"
hermes-rs
```

脚本会启动 `target/debug/hermes` 和 `target/release/hermes` 中较新的那个。修改源代码后，请重新构建。`HERMES_USE_CARGO=1 hermes-rs` 始终通过 Cargo 启动。

## 与 Python 版 Hermes 并存

这两个程序不共用设置：

| 程序 | 设置目录 |
|---|---|
| Python 版 `hermes` | `~/.hermes` |
| `hermes-rs` | `~/.hermes-rs` |

每个目录都有自己的 `config.yaml` 和 `.env`。变量 `HERMES_HOME` 可以指定另一个目录。在本指南中，`<home>` 指当前使用的目录。

如果你不通过脚本，而是直接启动二进制文件，它会使用 `~/.hermes`。请设置 `HERMES_HOME`，把两套设置分开。

## 使用配置档

配置档是一套独立的设置，位于 `<home>/profiles/<name>`。用 `-p` 选择配置档：

```bash
hermes-rs -p work
```

启动脚本还能识别两个链接名称，它们分别选择配置档 `master-codex` 和 `master-opencode`：

```bash
ln -s "$PWD/scripts/hermes" "$HOME/.local/bin/hermes-rs-codex"
ln -s "$PWD/scripts/hermes" "$HOME/.local/bin/hermes-rs-opencode"
```

如果你从 Python 版 Hermes 复制配置档，请检查登录信息、钩子和审批规则。OpenCode Console 的配置档可以使用 Responses API 和 `key_cmd`，后者是一条输出访问令牌的命令。这时，Console 工作区的规则适用于每一次工具调用，并且可以阻止该调用。

## 构建发布版本

```bash
cargo build --release -p hermes-cli
```

生成的文件是 `target/release/hermes`。你可以把它复制到系统和处理器类型相同的另一台电脑上。

## 在 Docker 中运行

本仓库的 `Dockerfile` 会构建程序，并把所有数据保存在 `/data` 中。请在那里挂载一个持久卷。容器以用户 `hermes` 的身份运行，而不是 root。

## 安装 Lumio Research 的构建版本

本项目基于 Lumio Research 的移植版。他们的构建版本比本仓库旧，或者功能与本仓库不同。

安装脚本会自动识别你的系统和处理器：

```bash
curl -fsSL https://raw.githubusercontent.com/Lumio-Research/hermes-agent-rs/main/scripts/install.sh | bash
```

Cargo 也可以从 Git 构建同一个项目：

```bash
cargo install --git https://github.com/Lumio-Research/hermes-agent-rs hermes-cli --locked
```

此外还有[现成的文件](https://github.com/Lumio-Research/hermes-agent-rs/releases)和 Docker 镜像 `ghcr.io/lumio-research/hermes-agent-rs`。该镜像把数据保存在 `/root/.hermes` 中。

---

[目录](README.md) · 下一页：[模型与登录](models.md)
