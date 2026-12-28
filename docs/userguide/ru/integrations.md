# Интеграции

Здесь описано, как связать Hermes с другими программами: через HTTP, MCP, редактор, мессенджеры или свои скрипты.

## Запустите HTTP API

```bash
hermes-rs serve                         # API, шлюз и расписание
hermes-rs serve --no-gateway            # API и расписание
hermes-rs serve --no-gateway --no-cron  # только API
```

Сервер слушает `127.0.0.1:3000`. Адрес меняют `--host` и `--port`. Для другого хоста нужен ключ в `HERMES_HTTP_API_KEY`, иначе сервер не запустится. Клиенты передают этот ключ в заголовке `Authorization: Bearer KEY`.

Через этот API работают [веб-панель и клиентские приложения](development.md#клиентские-приложения).

## Подключите инструменты через MCP

Добавьте сервер в `config.yaml`:

```yaml
mcp_servers:
  local:
    command: my-mcp-server
  remote:
    url: https://example.com/mcp
```

`/mcp` показывает серверы и их инструменты. `/reload_mcp` заново читает настройки.

`hermes-rs mcp serve` делает обратное: отдаёт инструменты Hermes другим программам.

## Подключите редактор

`hermes-rs acp start` запускает [Agent Client Protocol](https://agentclientprotocol.com) для редакторов, которые его поддерживают.

## Выберите, где выполняются команды

По умолчанию команды агента выполняются на вашем компьютере. Их можно перенести в другое место:

```yaml
terminal:
  backend: docker
  timeout: 120
```

`backend` принимает значения `local`, `docker`, `ssh`, `daytona`, `modal` и `singularity`. `timeout` задаётся в секундах.

## Запустите свой скрипт по событию

Hermes может запустить вашу команду перед запросом к модели, до и после вызова инструмента, в начале сессии и на ваше сообщение:

```yaml
hooks:
  pre_llm_call:
    - command: "/home/user/bin/add-context"
```

`pre_llm_call` срабатывает один раз за ход, в том числе у подагентов, но не при фоновых проверках. Скрипт отвечает в JSON:

| Ответ | Что происходит |
|---|---|
| `{"context": "TEXT"}` | Добавляет текст к сообщению |
| `{"decision": "block", "reason": "TEXT"}` | Останавливает ход и показывает причину |

## Подключите другие мессенджеры

В программе есть адаптеры для Telegram, Discord, Slack, WhatsApp, Signal, Matrix, Mattermost, DingTalk, Feishu, WeCom, Weixin, QQ, BlueBubbles, почты, SMS и Home Assistant. Настроить их помогает `hermes-rs gateway setup`. Подробно в этом руководстве описан только [Telegram](telegram.md).

## Подключите сервис памяти

`hermes-rs memory setup` подключает один из сервисов: Byterover, Hindsight, Holographic, Honcho, Mem0, OpenViking, RetainDB или Supermemory.

---

[Оглавление](README.md) · Дальше: [Разработка](development.md)
