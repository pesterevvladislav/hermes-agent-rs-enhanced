# Développement

Cette page s’adresse aux personnes qui modifient le code source. Elle présente la structure du projet, les applications clientes et les vérifications à faire avant une pull request.

## Compiler et vérifier

Il vous faut Rust et Cargo. Les applications clientes demandent aussi Node.js 20 ou une version plus récente, npm et pnpm.

```bash
cargo build -p hermes-cli
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --all --check
```

## Structure du code source

Les paquets Rust se trouvent dans `crates/`. Le tableau omet le préfixe `hermes-`.

| Paquets | Rôle |
|---|---|
| `cli`, `file-search` | Commandes, interface du terminal, recherche avec `@` |
| `agent`, `intelligence` | Boucle de l’agent, fournisseurs, choix du modèle, contexte, mémoire |
| `core`, `config` | Types communs, erreurs, traits et réglages |
| `tools`, `environments`, `skills` | Outils, approbations, terminaux et compétences |
| `gateway`, `server`, `cron` | Messageries, HTTP, WebSocket et tâches planifiées |
| `mcp`, `acp`, `bus`, `transport` | Protocoles et transport des messages |
| `eval`, `parity-tests`, `telemetry` | Bancs d’essai, comparaison avec la référence, OpenTelemetry et Prometheus |

Les traits principaux sont `LlmProvider`, `ToolHandler`, `PlatformAdapter`, `TerminalBackend`, `MemoryProvider` et `AgentService`. Les appels d’outils peuvent avoir le format de Hermes, d’Anthropic, d’OpenAI, de Qwen, de Llama ou de DeepSeek. Hermes peut aussi détecter le format lui-même.

Les adaptateurs de messagerie sont des features Cargo de `hermes-gateway`. Pour tester l’un d’eux, activez sa feature&nbsp;:

```bash
cargo test -p hermes-gateway --features telegram
```

## Applications clientes

Chaque bloc commence à la racine du dépôt. Les applications et le SDK cherchent le serveur sur le port 8787&nbsp;: lancez-le donc avec `hermes-rs serve --port 8787`. Le proxy billion-context utilise le même port&nbsp;: ne lancez pas les deux sur ce port.

Le panneau web utilise React et Vite. Son serveur de développement envoie les requêtes `/api` à ce port&nbsp;:

```bash
cd apps/dashboard
npm install
npm run dev
```

L’application web et l’application Electron pour Linux, macOS et Windows forment un seul projet. Voir aussi la [liste de contrôle Electron](../../../apps/web-app/electron/TAURI_PARITY.md).

```bash
cd apps/web-app
pnpm install
pnpm dev:web       # application web
pnpm dev:desktop   # application Electron
pnpm dist:linux    # paquet pour Linux, aussi dist:mac et dist:win
```

L’application mobile utilise React Native et Expo. Elle affiche les sessions et les réponses en direct&nbsp;:

```bash
cd apps/mobile-app
pnpm install
pnpm ios       # simulateur iOS
pnpm android   # émulateur Android
pnpm start     # Expo Go
```

## SDK du protocole

Le SDK TypeScript connecte un éditeur ou un autre client. Les deux dernières commandes ont besoin d’un serveur en marche&nbsp;:

```bash
cd sdk/typescript
pnpm install
pnpm build
pnpm test
HERMES_E2E_BASE=http://127.0.0.1:8787 pnpm test:e2e
HERMES_SCHEMA_BASE=http://127.0.0.1:8787 pnpm sync:protocol
```

## Avant une pull request

1. Lisez le [code de conduite](../../../CODE_OF_CONDUCT.md). Il montre comment écrire un commit et comment en exclure les clés et les données personnelles.
2. Exécutez les quatre commandes du début de cette page.
3. Exécutez les scripts des parties que vous avez modifiées&nbsp;:

| Script dans `scripts/ci/` | Ce qu’il vérifie |
|---|---|
| `smoke.sh` | Compilation de production |
| `keypath-e2e.sh` | Scénarios principaux |
| `protocol-sdk-check.sh` | SDK du protocole |
| `protocol-e2e-local.sh` | SDK avec un serveur local. Le script lance et arrête lui-même le serveur. |
| `protocol-matrix-check.sh` | Même protocole en Rust, en TypeScript et dans l’application mobile |
| `electron-check.sh` | Application Electron |
| `mobile-check.sh` | Application mobile |

Après une modification du panneau web, exécutez `npm run build` dans `apps/dashboard`. Les [notes CI/CD](../../../CI_CD_RUNBOOK.md) décrivent la publication des clients.

## Origine et licence

Le projet se fonde sur [Hermes Agent](https://github.com/NousResearch/hermes-agent) de [Nous Research](https://nousresearch.com) et sur le [portage en Rust](https://github.com/Lumio-Research/hermes-agent-rs) de Lumio Research. La version de référence est [`v2026.4.13`](https://github.com/NousResearch/hermes-agent/tree/v2026.4.13), commit `1af2e18d408a9dcc2c61d6fc1eef5c6667f8e254`.

Licence&nbsp;: [Unlicense](../../../LICENSE).

---

[Sommaire](README.md)
