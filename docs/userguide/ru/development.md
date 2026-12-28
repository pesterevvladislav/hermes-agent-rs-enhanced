# Разработка

Эта страница для тех, кто меняет исходный код. Здесь описаны устройство проекта, клиентские приложения и проверки перед pull request.

## Соберите и проверьте

Нужны Rust и Cargo. Для клиентских приложений нужны ещё Node.js 20 или новее, npm и pnpm.

```bash
cargo build -p hermes-cli
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --all --check
```

## Устройство кода

Пакеты Rust лежат в `crates/`. В таблице опущена приставка `hermes-`.

| Пакеты | Зачем нужны |
|---|---|
| `cli`, `file-search` | Команды, интерфейс терминала, поиск через `@` |
| `agent`, `intelligence` | Цикл агента, провайдеры, выбор модели, контекст, память |
| `core`, `config` | Общие типы, ошибки, трейты и настройки |
| `tools`, `environments`, `skills` | Инструменты, подтверждения, терминалы и навыки |
| `gateway`, `server`, `cron` | Мессенджеры, HTTP, WebSocket и расписание |
| `mcp`, `acp`, `bus`, `transport` | Протоколы и передача сообщений |
| `eval`, `parity-tests`, `telemetry` | Бенчмарки, сравнение с эталоном, OpenTelemetry и Prometheus |

Главные трейты: `LlmProvider`, `ToolHandler`, `PlatformAdapter`, `TerminalBackend`, `MemoryProvider` и `AgentService`. Вызовы инструментов могут быть в формате Hermes, Anthropic, OpenAI, Qwen, Llama или DeepSeek. Hermes может определить формат и сам.

Адаптеры мессенджеров — это фичи Cargo в `hermes-gateway`. Чтобы проверить один из них, включите его фичу:

```bash
cargo test -p hermes-gateway --features telegram
```

## Клиентские приложения

Каждый блок начинается в корне репозитория. Приложения и SDK ищут сервер на порту 8787, поэтому запустите его так: `hermes-rs serve --port 8787`. Прокси billion-context использует тот же порт: не запускайте на нём обоих.

Веб-панель написана на React и Vite. Её сервер разработки передаёт запросы `/api` на этот порт:

```bash
cd apps/dashboard
npm install
npm run dev
```

Веб-приложение и приложение Electron для Linux, macOS и Windows — один проект. Есть и [чек-лист по Electron](../../../apps/web-app/electron/TAURI_PARITY.md).

```bash
cd apps/web-app
pnpm install
pnpm dev:web       # веб-приложение
pnpm dev:desktop   # приложение Electron
pnpm dist:linux    # пакет для Linux, есть также dist:mac и dist:win
```

Мобильное приложение написано на React Native и Expo. Оно показывает сессии и ответы в реальном времени:

```bash
cd apps/mobile-app
pnpm install
pnpm ios       # симулятор iOS
pnpm android   # эмулятор Android
pnpm start     # Expo Go
```

## SDK протокола

SDK на TypeScript подключает редактор или другой клиент. Для двух последних команд нужен запущенный сервер:

```bash
cd sdk/typescript
pnpm install
pnpm build
pnpm test
HERMES_E2E_BASE=http://127.0.0.1:8787 pnpm test:e2e
HERMES_SCHEMA_BASE=http://127.0.0.1:8787 pnpm sync:protocol
```

## Перед pull request

1. Прочитайте [правила проекта](../../../CODE_OF_CONDUCT.md). В них описано, как оформить коммит и не опубликовать ключи и личные данные.
2. Выполните четыре команды из начала этой страницы.
3. Запустите скрипты для тех частей, которые вы изменили:

| Скрипт в `scripts/ci/` | Что проверяет |
|---|---|
| `smoke.sh` | Релизную сборку |
| `keypath-e2e.sh` | Главные сценарии |
| `protocol-sdk-check.sh` | SDK протокола |
| `protocol-e2e-local.sh` | SDK с локальным сервером. Сервер скрипт запускает и останавливает сам. |
| `protocol-matrix-check.sh` | Что протокол одинаков в Rust, TypeScript и мобильном приложении |
| `electron-check.sh` | Приложение Electron |
| `mobile-check.sh` | Мобильное приложение |

После правки веб-панели выполните `npm run build` в `apps/dashboard`. Выпуск клиентов описан в [заметках о CI/CD](../../../CI_CD_RUNBOOK.md).

## Происхождение и лицензия

Проект основан на [Hermes Agent](https://github.com/NousResearch/hermes-agent) от [Nous Research](https://nousresearch.com) и на [порте на Rust](https://github.com/Lumio-Research/hermes-agent-rs) от Lumio Research. Эталонная версия — [`v2026.4.13`](https://github.com/NousResearch/hermes-agent/tree/v2026.4.13), коммит `1af2e18d408a9dcc2c61d6fc1eef5c6667f8e254`.

Лицензия: [Unlicense](../../../LICENSE).

---

[Оглавление](README.md)
