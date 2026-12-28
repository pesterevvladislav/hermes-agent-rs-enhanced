# Desenvolvimento

Esta página é para quem altera o código-fonte. Ela mostra a estrutura do projeto, os aplicativos cliente e as verificações antes de um pull request.

## Compilar e verificar

Você precisa do Rust e do Cargo. Os aplicativos cliente também precisam do Node.js 20 ou mais recente, do npm e do pnpm.

```bash
cargo build -p hermes-cli
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --all --check
```

## Estrutura do código-fonte

Os pacotes Rust ficam em `crates/`. A tabela omite o prefixo `hermes-`.

| Pacotes | Finalidade |
|---|---|
| `cli`, `file-search` | Comandos, interface do terminal, pesquisa com `@` |
| `agent`, `intelligence` | Loop do agente, provedores, escolha do modelo, contexto, memória |
| `core`, `config` | Tipos comuns, erros, traits e configurações |
| `tools`, `environments`, `skills` | Ferramentas, aprovações, terminais e skills |
| `gateway`, `server`, `cron` | Aplicativos de mensagens, HTTP, WebSocket e agendador |
| `mcp`, `acp`, `bus`, `transport` | Protocolos e transporte de mensagens |
| `eval`, `parity-tests`, `telemetry` | Benchmarks, comparação com a referência, OpenTelemetry e Prometheus |

Os traits principais são `LlmProvider`, `ToolHandler`, `PlatformAdapter`, `TerminalBackend`, `MemoryProvider` e `AgentService`. As chamadas de ferramentas podem ter o formato do Hermes, da Anthropic, da OpenAI, do Qwen, do Llama ou do DeepSeek. O Hermes também consegue identificar o formato sozinho.

Os adaptadores de aplicativos de mensagens são features do Cargo em `hermes-gateway`. Para testar um deles, ative a feature correspondente:

```bash
cargo test -p hermes-gateway --features telegram
```

## Aplicativos cliente

Cada bloco começa na raiz do repositório. Os aplicativos e o SDK procuram o servidor na porta 8787, por isso inicie-o com `hermes-rs serve --port 8787`. O proxy billion-context usa a mesma porta: não execute os dois nela.

O painel web usa React e Vite. O servidor de desenvolvimento dele envia as requisições `/api` para essa porta:

```bash
cd apps/dashboard
npm install
npm run dev
```

O aplicativo web e o aplicativo Electron para Linux, macOS e Windows são um só projeto. Consulte também a [lista de verificação do Electron](../../../apps/web-app/electron/TAURI_PARITY.md).

```bash
cd apps/web-app
pnpm install
pnpm dev:web       # aplicativo web
pnpm dev:desktop   # aplicativo Electron
pnpm dist:linux    # pacote para Linux, também dist:mac e dist:win
```

O aplicativo móvel usa React Native e Expo. Ele mostra as sessões e as respostas ao vivo:

```bash
cd apps/mobile-app
pnpm install
pnpm ios       # simulador do iOS
pnpm android   # emulador do Android
pnpm start     # Expo Go
```

## SDK do protocolo

O SDK em TypeScript conecta um editor ou outro cliente. Os dois últimos comandos precisam de um servidor em execução:

```bash
cd sdk/typescript
pnpm install
pnpm build
pnpm test
HERMES_E2E_BASE=http://127.0.0.1:8787 pnpm test:e2e
HERMES_SCHEMA_BASE=http://127.0.0.1:8787 pnpm sync:protocol
```

## Antes de um pull request

1. Leia o [código de conduta](../../../CODE_OF_CONDUCT.md). Ele mostra como escrever um commit e como manter chaves e dados pessoais fora dele.
2. Execute os quatro comandos do início desta página.
3. Execute os scripts das partes que você alterou:

| Script em `scripts/ci/` | O que ele verifica |
|---|---|
| `smoke.sh` | Build de release |
| `keypath-e2e.sh` | Cenários principais |
| `protocol-sdk-check.sh` | SDK do protocolo |
| `protocol-e2e-local.sh` | SDK com um servidor local. O próprio script inicia e encerra o servidor. |
| `protocol-matrix-check.sh` | O mesmo protocolo em Rust, em TypeScript e no aplicativo móvel |
| `electron-check.sh` | Aplicativo Electron |
| `mobile-check.sh` | Aplicativo móvel |

Depois de uma alteração no painel web, execute `npm run build` em `apps/dashboard`. As [notas de CI/CD](../../../CI_CD_RUNBOOK.md) descrevem o lançamento dos clientes.

## Origem e licença

O projeto se baseia no [Hermes Agent](https://github.com/NousResearch/hermes-agent) da [Nous Research](https://nousresearch.com) e no [port em Rust](https://github.com/Lumio-Research/hermes-agent-rs) da Lumio Research. A versão de referência é [`v2026.4.13`](https://github.com/NousResearch/hermes-agent/tree/v2026.4.13), commit `1af2e18d408a9dcc2c61d6fc1eef5c6667f8e254`.

Licença: [Unlicense](../../../LICENSE).

---

[Sumário](README.md)
