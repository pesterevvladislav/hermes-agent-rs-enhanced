# Desarrollo

Esta página es para quienes modifican el código fuente. Explica la estructura del proyecto, las aplicaciones cliente y las comprobaciones antes de una pull request.

## Compilar y comprobar

Necesitas Rust y Cargo. Las aplicaciones cliente necesitan además Node.js 20 o posterior, npm y pnpm.

```bash
cargo build -p hermes-cli
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --all --check
```

## Estructura del código fuente

Los paquetes de Rust están en `crates/`. La tabla omite el prefijo `hermes-`.

| Paquetes | Función |
|---|---|
| `cli`, `file-search` | Comandos, interfaz de terminal, búsqueda con `@` |
| `agent`, `intelligence` | Bucle del agente, proveedores, elección del modelo, contexto, memoria |
| `core`, `config` | Tipos comunes, errores, traits y configuración |
| `tools`, `environments`, `skills` | Herramientas, aprobaciones, terminales y habilidades |
| `gateway`, `server`, `cron` | Servicios de mensajería, HTTP, WebSocket y tareas programadas |
| `mcp`, `acp`, `bus`, `transport` | Protocolos y transporte de mensajes |
| `eval`, `parity-tests`, `telemetry` | Benchmarks, comparación con la referencia, OpenTelemetry y Prometheus |

Los traits principales son `LlmProvider`, `ToolHandler`, `PlatformAdapter`, `TerminalBackend`, `MemoryProvider` y `AgentService`. Las llamadas a herramientas pueden tener el formato de Hermes, Anthropic, OpenAI, Qwen, Llama o DeepSeek. Hermes también puede detectar el formato por sí mismo.

Los adaptadores de mensajería son features de Cargo de `hermes-gateway`. Para probar uno de ellos, activa su feature:

```bash
cargo test -p hermes-gateway --features telegram
```

## Aplicaciones cliente

Cada bloque empieza en la raíz del repositorio. Las aplicaciones y el SDK buscan el servidor en el puerto 8787, así que inícialo con `hermes-rs serve --port 8787`. El proxy billion-context usa el mismo puerto: no ejecutes los dos en él.

El panel web usa React y Vite. Su servidor de desarrollo envía las solicitudes de `/api` a este puerto:

```bash
cd apps/dashboard
npm install
npm run dev
```

La aplicación web y la aplicación Electron para Linux, macOS y Windows son un mismo proyecto. Consulta también la [lista de comprobación de Electron](../../../apps/web-app/electron/TAURI_PARITY.md).

```bash
cd apps/web-app
pnpm install
pnpm dev:web       # aplicación web
pnpm dev:desktop   # aplicación Electron
pnpm dist:linux    # paquete para Linux, también dist:mac y dist:win
```

La aplicación móvil usa React Native y Expo. Muestra las sesiones y las respuestas en vivo:

```bash
cd apps/mobile-app
pnpm install
pnpm ios       # simulador de iOS
pnpm android   # emulador de Android
pnpm start     # Expo Go
```

## SDK del protocolo

El SDK de TypeScript conecta un editor u otro cliente. Los dos últimos comandos necesitan un servidor en marcha:

```bash
cd sdk/typescript
pnpm install
pnpm build
pnpm test
HERMES_E2E_BASE=http://127.0.0.1:8787 pnpm test:e2e
HERMES_SCHEMA_BASE=http://127.0.0.1:8787 pnpm sync:protocol
```

## Antes de una pull request

1. Lee el [código de conducta](../../../CODE_OF_CONDUCT.md). Explica cómo escribir un commit y cómo mantener las claves y los datos personales fuera de él.
2. Ejecuta los cuatro comandos del principio de esta página.
3. Ejecuta los scripts de las partes que cambiaste:

| Script en `scripts/ci/` | Qué comprueba |
|---|---|
| `smoke.sh` | Compilación release |
| `keypath-e2e.sh` | Escenarios principales |
| `protocol-sdk-check.sh` | SDK del protocolo |
| `protocol-e2e-local.sh` | SDK con un servidor local. El propio script inicia y detiene el servidor. |
| `protocol-matrix-check.sh` | El mismo protocolo en Rust, TypeScript y la aplicación móvil |
| `electron-check.sh` | Aplicación Electron |
| `mobile-check.sh` | Aplicación móvil |

Después de cambiar el panel web, ejecuta `npm run build` en `apps/dashboard`. Las [notas de CI/CD](../../../CI_CD_RUNBOOK.md) describen la publicación de los clientes.

## Origen y licencia

El proyecto se basa en [Hermes Agent](https://github.com/NousResearch/hermes-agent) de [Nous Research](https://nousresearch.com) y en la [adaptación a Rust](https://github.com/Lumio-Research/hermes-agent-rs) de Lumio Research. La versión de referencia es [`v2026.4.13`](https://github.com/NousResearch/hermes-agent/tree/v2026.4.13), commit `1af2e18d408a9dcc2c61d6fc1eef5c6667f8e254`.

Licencia: [Unlicense](../../../LICENSE).

---

[Contenido](README.md)
