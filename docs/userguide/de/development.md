# Entwicklung

Diese Seite richtet sich an alle, die den Quellcode ändern. Sie zeigt den Aufbau des Projekts, die Client-Apps und die Prüfungen vor einem Pull Request.

## Bauen und prüfen

Sie brauchen Rust und Cargo. Für die Client-Apps brauchen Sie außerdem Node.js 20 oder neuer, npm und pnpm.

```bash
cargo build -p hermes-cli
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --all --check
```

## Aufbau des Quellcodes

Die Rust-Pakete liegen in `crates/`. Die Tabelle lässt das Präfix `hermes-` weg.

| Pakete | Zweck |
|---|---|
| `cli`, `file-search` | Befehle, Terminaloberfläche, Suche mit `@` |
| `agent`, `intelligence` | Agentenschleife, Anbieter, Modellauswahl, Kontext, Gedächtnis |
| `core`, `config` | Gemeinsame Typen, Fehler, Traits und Einstellungen |
| `tools`, `environments`, `skills` | Tools, Freigaben, Terminals und Skills |
| `gateway`, `server`, `cron` | Messenger, HTTP, WebSocket und Zeitplan |
| `mcp`, `acp`, `bus`, `transport` | Protokolle und Transport der Nachrichten |
| `eval`, `parity-tests`, `telemetry` | Benchmarks, Vergleich mit der Referenz, OpenTelemetry und Prometheus |

Die wichtigsten Traits sind `LlmProvider`, `ToolHandler`, `PlatformAdapter`, `TerminalBackend`, `MemoryProvider` und `AgentService`. Tool-Aufrufe können das Format von Hermes, Anthropic, OpenAI, Qwen, Llama oder DeepSeek haben. Hermes kann das Format auch selbst erkennen.

Die Messenger-Adapter sind Cargo-Features von `hermes-gateway`. Um einen davon zu testen, schalten Sie sein Feature ein:

```bash
cargo test -p hermes-gateway --features telegram
```

## Client-Apps

Jeder Block beginnt im Stammordner des Repositorys. Die Apps und das SDK suchen den Server auf Port 8787. Starten Sie ihn deshalb mit `hermes-rs serve --port 8787`. Der Proxy billion-context verwendet denselben Port: Lassen Sie nicht beide darauf laufen.

Das Web-Panel verwendet React und Vite. Sein Entwicklungsserver sendet `/api`-Anfragen an diesen Port:

```bash
cd apps/dashboard
npm install
npm run dev
```

Die Web-App und die Electron-App für Linux, macOS und Windows sind ein gemeinsames Projekt. Siehe auch die [Electron-Checkliste](../../../apps/web-app/electron/TAURI_PARITY.md).

```bash
cd apps/web-app
pnpm install
pnpm dev:web       # Web-App
pnpm dev:desktop   # Electron-App
pnpm dist:linux    # Paket für Linux, auch dist:mac und dist:win
```

Die mobile App verwendet React Native und Expo. Sie zeigt die Sitzungen und die Antworten live:

```bash
cd apps/mobile-app
pnpm install
pnpm ios       # iOS-Simulator
pnpm android   # Android-Emulator
pnpm start     # Expo Go
```

## Protokoll-SDK

Das TypeScript-SDK verbindet einen Editor oder einen anderen Client. Für die letzten beiden Befehle muss ein Server laufen:

```bash
cd sdk/typescript
pnpm install
pnpm build
pnpm test
HERMES_E2E_BASE=http://127.0.0.1:8787 pnpm test:e2e
HERMES_SCHEMA_BASE=http://127.0.0.1:8787 pnpm sync:protocol
```

## Vor einem Pull Request

1. Lesen Sie den [Verhaltenskodex](../../../CODE_OF_CONDUCT.md). Er zeigt, wie Sie einen Commit schreiben und wie Sie Schlüssel und persönliche Daten daraus heraushalten.
2. Führen Sie die vier Befehle vom Anfang dieser Seite aus.
3. Führen Sie die Skripte für die Teile aus, die Sie geändert haben:

| Skript in `scripts/ci/` | Was es prüft |
|---|---|
| `smoke.sh` | Release-Build |
| `keypath-e2e.sh` | Wichtigste Szenarien |
| `protocol-sdk-check.sh` | Protokoll-SDK |
| `protocol-e2e-local.sh` | SDK mit einem lokalen Server. Das Skript startet und stoppt den Server selbst. |
| `protocol-matrix-check.sh` | Gleiches Protokoll in Rust, TypeScript und der mobilen App |
| `electron-check.sh` | Electron-App |
| `mobile-check.sh` | Mobile App |

Nach einer Änderung am Web-Panel führen Sie `npm run build` in `apps/dashboard` aus. Die [CI/CD-Notizen](../../../CI_CD_RUNBOOK.md) beschreiben das Release der Clients.

## Herkunft und Lizenz

Das Projekt basiert auf [Hermes Agent](https://github.com/NousResearch/hermes-agent) von [Nous Research](https://nousresearch.com) und auf der [Rust-Portierung](https://github.com/Lumio-Research/hermes-agent-rs) von Lumio Research. Die Referenzversion ist [`v2026.4.13`](https://github.com/NousResearch/hermes-agent/tree/v2026.4.13), Commit `1af2e18d408a9dcc2c61d6fc1eef5c6667f8e254`.

Lizenz: [Unlicense](../../../LICENSE).

---

[Inhalt](README.md)
