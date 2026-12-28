# Sviluppo

Questa pagina è per chi modifica il codice sorgente. Mostra la struttura del progetto, le app client e i controlli da fare prima di una pull request.

## Compila e controlla

Ti servono Rust e Cargo. Le app client richiedono anche Node.js 20 o versioni successive, npm e pnpm.

```bash
cargo build -p hermes-cli
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --all --check
```

## Struttura del codice sorgente

I pacchetti Rust si trovano in `crates/`. La tabella omette il prefisso `hermes-`.

| Pacchetti | Funzione |
|---|---|
| `cli`, `file-search` | Comandi, interfaccia del terminale, ricerca con `@` |
| `agent`, `intelligence` | Ciclo dell'agente, provider, scelta del modello, contesto, memoria |
| `core`, `config` | Tipi comuni, errori, trait e impostazioni |
| `tools`, `environments`, `skills` | Strumenti, approvazioni, terminali e skill |
| `gateway`, `server`, `cron` | App di messaggistica, HTTP, WebSocket e pianificazione |
| `mcp`, `acp`, `bus`, `transport` | Protocolli e trasporto dei messaggi |
| `eval`, `parity-tests`, `telemetry` | Benchmark, confronto con la versione di riferimento, OpenTelemetry e Prometheus |

I trait principali sono `LlmProvider`, `ToolHandler`, `PlatformAdapter`, `TerminalBackend`, `MemoryProvider` e `AgentService`. Le chiamate agli strumenti possono avere il formato di Hermes, Anthropic, OpenAI, Qwen, Llama o DeepSeek. Hermes può anche rilevare il formato da solo.

Gli adattatori per le app di messaggistica sono feature Cargo di `hermes-gateway`. Per testarne uno, attiva la sua feature:

```bash
cargo test -p hermes-gateway --features telegram
```

## App client

Ogni blocco parte dalla radice del repository. Le app e l'SDK cercano il server sulla porta 8787, quindi avvialo con `hermes-rs serve --port 8787`. Il proxy billion-context usa la stessa porta: non assegnarla a entrambi.

Il pannello web usa React e Vite. Il suo server di sviluppo invia le richieste `/api` a questa porta:

```bash
cd apps/dashboard
npm install
npm run dev
```

L'app web e l'app Electron per Linux, macOS e Windows sono un unico progetto. Vedi anche la [checklist di Electron](../../../apps/web-app/electron/TAURI_PARITY.md).

```bash
cd apps/web-app
pnpm install
pnpm dev:web       # app web
pnpm dev:desktop   # app Electron
pnpm dist:linux    # pacchetto per Linux, anche dist:mac e dist:win
```

L'app mobile usa React Native ed Expo. Mostra le sessioni e le risposte in tempo reale:

```bash
cd apps/mobile-app
pnpm install
pnpm ios       # simulatore iOS
pnpm android   # emulatore Android
pnpm start     # Expo Go
```

## SDK del protocollo

L'SDK TypeScript collega un editor o un altro client. Gli ultimi due comandi richiedono un server in esecuzione:

```bash
cd sdk/typescript
pnpm install
pnpm build
pnpm test
HERMES_E2E_BASE=http://127.0.0.1:8787 pnpm test:e2e
HERMES_SCHEMA_BASE=http://127.0.0.1:8787 pnpm sync:protocol
```

## Prima di una pull request

1. Leggi il [codice di condotta](../../../CODE_OF_CONDUCT.md). Mostra come scrivere un commit e come evitare che contenga chiavi e dati personali.
2. Esegui i quattro comandi all'inizio di questa pagina.
3. Esegui gli script per le parti che hai modificato:

| Script in `scripts/ci/` | Che cosa controlla |
|---|---|
| `smoke.sh` | Build release |
| `keypath-e2e.sh` | Scenari principali |
| `protocol-sdk-check.sh` | SDK del protocollo |
| `protocol-e2e-local.sh` | SDK con un server locale. Avvia e ferma il server da solo. |
| `protocol-matrix-check.sh` | Stesso protocollo in Rust, TypeScript e nell'app mobile |
| `electron-check.sh` | App Electron |
| `mobile-check.sh` | App mobile |

Dopo una modifica del pannello web, esegui `npm run build` in `apps/dashboard`. Le [note su CI/CD](../../../CI_CD_RUNBOOK.md) descrivono il rilascio dei client.

## Origine e licenza

Il progetto si basa su [Hermes Agent](https://github.com/NousResearch/hermes-agent) di [Nous Research](https://nousresearch.com) e sul [port in Rust](https://github.com/Lumio-Research/hermes-agent-rs) di Lumio Research. La versione di riferimento è [`v2026.4.13`](https://github.com/NousResearch/hermes-agent/tree/v2026.4.13), commit `1af2e18d408a9dcc2c61d6fc1eef5c6667f8e254`.

Licenza: [Unlicense](../../../LICENSE).

---

[Indice](README.md)
