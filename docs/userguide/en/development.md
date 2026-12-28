# Development

This page is for people who change the source code. It shows the structure of the project, the client apps and the checks before a pull request.

## Build and check

You need Rust and Cargo. The client apps also need Node.js 20 or newer, npm and pnpm.

```bash
cargo build -p hermes-cli
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --all --check
```

## Source code structure

The Rust packages are in `crates/`. The table omits the prefix `hermes-`.

| Packages | Purpose |
|---|---|
| `cli`, `file-search` | Commands, terminal interface, search with `@` |
| `agent`, `intelligence` | Agent loop, providers, model choice, context, memory |
| `core`, `config` | Common types, errors, traits and settings |
| `tools`, `environments`, `skills` | Tools, approvals, terminals and skills |
| `gateway`, `server`, `cron` | Messengers, HTTP, WebSocket and schedule |
| `mcp`, `acp`, `bus`, `transport` | Protocols and message transport |
| `eval`, `parity-tests`, `telemetry` | Benchmarks, comparison with the reference, OpenTelemetry and Prometheus |

The main traits are `LlmProvider`, `ToolHandler`, `PlatformAdapter`, `TerminalBackend`, `MemoryProvider` and `AgentService`. Tool calls can have the format of Hermes, Anthropic, OpenAI, Qwen, Llama or DeepSeek. Hermes can also find the format itself.

The messenger adapters are Cargo features of `hermes-gateway`. To test one of them, turn its feature on:

```bash
cargo test -p hermes-gateway --features telegram
```

## Client apps

Each block starts in the root of the repository. The apps and the SDK look for the server on port 8787, so start it with `hermes-rs serve --port 8787`. The billion-context proxy uses the same port: do not run both on it.

The web panel uses React and Vite. Its development server sends `/api` requests to this port:

```bash
cd apps/dashboard
npm install
npm run dev
```

The web app and the Electron app for Linux, macOS and Windows are one project. See also the [Electron checklist](../../../apps/web-app/electron/TAURI_PARITY.md).

```bash
cd apps/web-app
pnpm install
pnpm dev:web       # web app
pnpm dev:desktop   # Electron app
pnpm dist:linux    # package for Linux, also dist:mac and dist:win
```

The mobile app uses React Native and Expo. It shows the sessions and the answers live:

```bash
cd apps/mobile-app
pnpm install
pnpm ios       # iOS simulator
pnpm android   # Android emulator
pnpm start     # Expo Go
```

## Protocol SDK

The TypeScript SDK connects an editor or another client. The last two commands need a running server:

```bash
cd sdk/typescript
pnpm install
pnpm build
pnpm test
HERMES_E2E_BASE=http://127.0.0.1:8787 pnpm test:e2e
HERMES_SCHEMA_BASE=http://127.0.0.1:8787 pnpm sync:protocol
```

## Before a pull request

1. Read the [code of conduct](../../../CODE_OF_CONDUCT.md). It shows how to write a commit and how to keep keys and personal data out of it.
2. Run the four commands from the start of this page.
3. Run the scripts for the parts that you changed:

| Script in `scripts/ci/` | What it checks |
|---|---|
| `smoke.sh` | Release build |
| `keypath-e2e.sh` | Main scenarios |
| `protocol-sdk-check.sh` | Protocol SDK |
| `protocol-e2e-local.sh` | SDK with a local server. It starts and stops the server itself. |
| `protocol-matrix-check.sh` | Same protocol in Rust, TypeScript and the mobile app |
| `electron-check.sh` | Electron app |
| `mobile-check.sh` | Mobile app |

After a change of the web panel, run `npm run build` in `apps/dashboard`. The [CI/CD notes](../../../CI_CD_RUNBOOK.md) describe the release of the clients.

## Origin and license

The project is based on [Hermes Agent](https://github.com/NousResearch/hermes-agent) by [Nous Research](https://nousresearch.com) and on the [Rust port](https://github.com/Lumio-Research/hermes-agent-rs) by Lumio Research. The reference version is [`v2026.4.13`](https://github.com/NousResearch/hermes-agent/tree/v2026.4.13), commit `1af2e18d408a9dcc2c61d6fc1eef5c6667f8e254`.

License: [Unlicense](../../../LICENSE).

---

[Contents](README.md)
