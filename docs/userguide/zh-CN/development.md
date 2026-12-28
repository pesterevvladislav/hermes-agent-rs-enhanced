# 开发

本页面向修改源代码的人，介绍项目结构、客户端应用，以及提交 pull request 之前的检查。

## 构建与检查

你需要 Rust 和 Cargo。客户端应用还需要 Node.js 20 或更高版本、npm 和 pnpm。

```bash
cargo build -p hermes-cli
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --all --check
```

## 源代码结构

Rust 包位于 `crates/`。表中省略了前缀 `hermes-`。

| 包 | 用途 |
|---|---|
| `cli`、`file-search` | 命令、终端界面、用 `@` 搜索 |
| `agent`、`intelligence` | 代理循环、提供商、模型选择、上下文、记忆 |
| `core`、`config` | 公共类型、错误、trait 和设置 |
| `tools`、`environments`、`skills` | 工具、审批、终端和技能 |
| `gateway`、`server`、`cron` | 即时通讯软件、HTTP、WebSocket 和定时任务 |
| `mcp`、`acp`、`bus`、`transport` | 协议和消息传输 |
| `eval`、`parity-tests`、`telemetry` | 基准测试、与参考实现的对比、OpenTelemetry 和 Prometheus |

主要的 trait 有 `LlmProvider`、`ToolHandler`、`PlatformAdapter`、`TerminalBackend`、`MemoryProvider` 和 `AgentService`。工具调用可以采用 Hermes、Anthropic、OpenAI、Qwen、Llama 或 DeepSeek 的格式。Hermes 也可以自动识别格式。

即时通讯软件的适配器是 `hermes-gateway` 的 Cargo feature。要测试其中一个适配器，请启用它的 feature：

```bash
cargo test -p hermes-gateway --features telegram
```

## 客户端应用

每个代码块都从仓库根目录开始。这些应用和 SDK 会在端口 8787 上寻找服务器，因此请用 `hermes-rs serve --port 8787` 启动它。billion-context 代理服务器也使用这个端口：不要让两者同时占用它。

网页面板使用 React 和 Vite。它的开发服务器会把 `/api` 请求发送到这个端口：

```bash
cd apps/dashboard
npm install
npm run dev
```

网页应用与适用于 Linux、macOS 和 Windows 的 Electron 应用是同一个项目。另请参阅 [Electron 检查清单](../../../apps/web-app/electron/TAURI_PARITY.md)。

```bash
cd apps/web-app
pnpm install
pnpm dev:web       # 网页应用
pnpm dev:desktop   # Electron 应用
pnpm dist:linux    # Linux 安装包，另有 dist:mac 和 dist:win
```

移动应用使用 React Native 和 Expo。它会实时显示会话和回答：

```bash
cd apps/mobile-app
pnpm install
pnpm ios       # iOS 模拟器
pnpm android   # Android 模拟器
pnpm start     # Expo Go
```

## 协议 SDK

TypeScript SDK 用于连接编辑器或其他客户端。最后两条命令需要服务器正在运行：

```bash
cd sdk/typescript
pnpm install
pnpm build
pnpm test
HERMES_E2E_BASE=http://127.0.0.1:8787 pnpm test:e2e
HERMES_SCHEMA_BASE=http://127.0.0.1:8787 pnpm sync:protocol
```

## 提交 pull request 之前

1. 阅读[行为准则](../../../CODE_OF_CONDUCT.md)。它说明如何编写提交，以及如何避免把密钥和个人数据带入提交。
2. 运行本页开头的四条命令。
3. 针对你修改过的部分，运行相应的脚本：

| `scripts/ci/` 中的脚本 | 检查内容 |
|---|---|
| `smoke.sh` | 发布版本的构建 |
| `keypath-e2e.sh` | 主要场景 |
| `protocol-sdk-check.sh` | 协议 SDK |
| `protocol-e2e-local.sh` | SDK 与本地服务器。它会自行启动和停止服务器。 |
| `protocol-matrix-check.sh` | Rust、TypeScript 和移动应用中的协议是否一致 |
| `electron-check.sh` | Electron 应用 |
| `mobile-check.sh` | 移动应用 |

修改网页面板后，请在 `apps/dashboard` 中运行 `npm run build`。客户端的发布流程见 [CI/CD 说明](../../../CI_CD_RUNBOOK.md)。

## 来源与许可证

本项目基于 [Nous Research](https://nousresearch.com) 的 [Hermes Agent](https://github.com/NousResearch/hermes-agent)，以及 Lumio Research 的 [Rust 移植版](https://github.com/Lumio-Research/hermes-agent-rs)。参考版本是 [`v2026.4.13`](https://github.com/NousResearch/hermes-agent/tree/v2026.4.13)，提交 `1af2e18d408a9dcc2c61d6fc1eef5c6667f8e254`。

许可证：[Unlicense](../../../LICENSE)。

---

[目录](README.md)
