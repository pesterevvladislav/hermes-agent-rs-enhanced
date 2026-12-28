# Integraciones

Esta página explica cómo conectar Hermes con otros programas: por HTTP, por MCP, desde un editor, con servicios de mensajería o con tus propios scripts.

## Iniciar la API HTTP

```bash
hermes-rs serve                         # API, pasarela y tareas programadas
hermes-rs serve --no-gateway            # API y tareas programadas
hermes-rs serve --no-gateway --no-cron  # solo la API
```

El servidor escucha en `127.0.0.1:3000`. `--host` y `--port` cambian la dirección. Otro host necesita una clave en `HERMES_HTTP_API_KEY`; sin ella, el servidor no se inicia. Los clientes envían esta clave como `Authorization: Bearer KEY`.

El [panel web y las aplicaciones cliente](development.md#aplicaciones-cliente) usan esta API.

## Conectar herramientas por MCP

Añade el servidor a `config.yaml`:

```yaml
mcp_servers:
  local:
    command: my-mcp-server
  remote:
    url: https://example.com/mcp
```

`/mcp` muestra los servidores y sus herramientas. `/reload_mcp` lee de nuevo la configuración.

`hermes-rs mcp serve` hace lo contrario: ofrece las herramientas de Hermes a otros programas.

## Conectar un editor

`hermes-rs acp start` inicia el [Agent Client Protocol](https://agentclientprotocol.com) para los editores que lo admiten.

## Elegir dónde se ejecutan los comandos

Por defecto, los comandos del agente se ejecutan en tu equipo. Puedes llevarlos a otro lugar:

```yaml
terminal:
  backend: docker
  timeout: 120
```

`backend` puede ser `local`, `docker`, `ssh`, `daytona`, `modal` o `singularity`. `timeout` se indica en segundos.

## Ejecutar tu propio script ante un evento

Hermes puede lanzar tu comando antes de una solicitud al modelo, antes y después de una llamada a una herramienta, al empezar una sesión y al recibir tu mensaje:

```yaml
hooks:
  pre_llm_call:
    - command: "/home/user/bin/add-context"
```

`pre_llm_call` se ejecuta una vez por turno, también para los subagentes, pero no para las revisiones en segundo plano. El script responde con JSON:

| Respuesta | Resultado |
|---|---|
| `{"context": "TEXT"}` | Añade el texto al mensaje |
| `{"decision": "block", "reason": "TEXT"}` | Detiene el turno y muestra el motivo |

## Conectar otros servicios de mensajería

El programa tiene adaptadores para Telegram, Discord, Slack, WhatsApp, Signal, Matrix, Mattermost, DingTalk, Feishu, WeCom, Weixin, QQ, BlueBubbles, correo electrónico, SMS y Home Assistant. `hermes-rs gateway setup` te ayuda a configurarlos. Esta guía describe en detalle solo [Telegram](telegram.md).

## Conectar un servicio de memoria

`hermes-rs memory setup` conecta uno de estos servicios: Byterover, Hindsight, Holographic, Honcho, Mem0, OpenViking, RetainDB o Supermemory.

---

[Contenido](README.md) · Siguiente: [Desarrollo](development.md)
