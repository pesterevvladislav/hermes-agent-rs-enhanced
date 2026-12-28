# 開発

このページは、ソースコードを変更する人向けです。プロジェクトの構成、クライアントアプリ、プルリクエスト前の確認事項を説明します。

## ビルドと確認

RustとCargoが必要です。クライアントアプリには、Node.js 20以降、npm、pnpmも必要です。

```bash
cargo build -p hermes-cli
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --all --check
```

## ソースコードの構成

Rustのパッケージは`crates/`にあります。表では、接頭辞`hermes-`を省略しています。

| パッケージ | 用途 |
|---|---|
| `cli`、`file-search` | コマンド、ターミナルインターフェイス、`@`による検索 |
| `agent`、`intelligence` | エージェントループ、プロバイダー、モデルの選択、コンテキスト、メモリ |
| `core`、`config` | 共通の型、エラー、トレイト、設定 |
| `tools`、`environments`、`skills` | ツール、承認、ターミナル、スキル |
| `gateway`、`server`、`cron` | メッセンジャー、HTTP、WebSocket、スケジュール |
| `mcp`、`acp`、`bus`、`transport` | プロトコルとメッセージの転送 |
| `eval`、`parity-tests`、`telemetry` | ベンチマーク、リファレンス実装との比較、OpenTelemetryとPrometheus |

主なトレイトは、`LlmProvider`、`ToolHandler`、`PlatformAdapter`、`TerminalBackend`、`MemoryProvider`、`AgentService`です。ツール呼び出しには、Hermes、Anthropic、OpenAI、Qwen、Llama、DeepSeekの形式を使えます。Hermesが形式を自動で判別することもできます。

メッセンジャーのアダプターは、`hermes-gateway`のCargoフィーチャーです。アダプターをテストするには、対応するフィーチャーを有効にします。

```bash
cargo test -p hermes-gateway --features telegram
```

## クライアントアプリ

どのブロックも、リポジトリのルートから始めます。アプリとSDKはポート8787でサーバーを探すため、サーバーは`hermes-rs serve --port 8787`で起動してください。billion-contextプロキシも同じポートを使います。両方をこのポートで同時に動かさないでください。

WebパネルはReactとViteを使います。開発サーバーは、`/api`へのリクエストをこのポートに送ります。

```bash
cd apps/dashboard
npm install
npm run dev
```

Webアプリと、Linux、macOS、Windows向けのElectronアプリは、1つのプロジェクトです。[Electronチェックリスト](../../../apps/web-app/electron/TAURI_PARITY.md)も参照してください。

```bash
cd apps/web-app
pnpm install
pnpm dev:web       # Webアプリ
pnpm dev:desktop   # Electronアプリ
pnpm dist:linux    # Linux用パッケージ。dist:macとdist:winもあり
```

モバイルアプリはReact NativeとExpoを使います。セッションと回答をリアルタイムで表示します。

```bash
cd apps/mobile-app
pnpm install
pnpm ios       # iOSシミュレーター
pnpm android   # Androidエミュレーター
pnpm start     # Expo Go
```

## プロトコルSDK

TypeScript SDKは、エディターなどのクライアントを接続します。最後の2つのコマンドには、起動中のサーバーが必要です。

```bash
cd sdk/typescript
pnpm install
pnpm build
pnpm test
HERMES_E2E_BASE=http://127.0.0.1:8787 pnpm test:e2e
HERMES_SCHEMA_BASE=http://127.0.0.1:8787 pnpm sync:protocol
```

## プルリクエストの前に

1. [行動規範](../../../CODE_OF_CONDUCT.md)を読みます。コミットの書き方と、キーや個人情報をコミットに含めない方法が書かれています。
2. このページの冒頭にある4つのコマンドを実行します。
3. 変更した部分のスクリプトを実行します。

| `scripts/ci/`のスクリプト | 確認する内容 |
|---|---|
| `smoke.sh` | リリースビルド |
| `keypath-e2e.sh` | 主要なシナリオ |
| `protocol-sdk-check.sh` | プロトコルSDK |
| `protocol-e2e-local.sh` | ローカルサーバーを使ったSDK。サーバーの起動と停止も自動で実行。 |
| `protocol-matrix-check.sh` | Rust、TypeScript、モバイルアプリのプロトコルの一致 |
| `electron-check.sh` | Electronアプリ |
| `mobile-check.sh` | モバイルアプリ |

Webパネルを変更した後は、`apps/dashboard`で`npm run build`を実行してください。クライアントのリリースについては、[CI/CDメモ](../../../CI_CD_RUNBOOK.md)で説明しています。

## 由来とライセンス

このプロジェクトは、[Nous Research](https://nousresearch.com)の[Hermes Agent](https://github.com/NousResearch/hermes-agent)と、Lumio Researchによる[Rust移植版](https://github.com/Lumio-Research/hermes-agent-rs)をもとにしています。リファレンスのバージョンは[`v2026.4.13`](https://github.com/NousResearch/hermes-agent/tree/v2026.4.13)、コミットは`1af2e18d408a9dcc2c61d6fc1eef5c6667f8e254`です。

ライセンス：[Unlicense](../../../LICENSE)。

---

[目次](README.md)
