# Integrações

Esta página mostra como conectar o Hermes a outros programas: por HTTP, MCP, um editor, aplicativos de mensagens ou seus próprios scripts.

## Iniciar a API HTTP

```bash
hermes-rs serve                         # API, gateway e agendador
hermes-rs serve --no-gateway            # API e agendador
hermes-rs serve --no-gateway --no-cron  # somente a API
```

O servidor escuta em `127.0.0.1:3000`. `--host` e `--port` mudam o endereço. Outro host exige uma chave em `HERMES_HTTP_API_KEY`; sem ela, o servidor não inicia. Os clientes enviam essa chave como `Authorization: Bearer KEY`.

O [painel web e os aplicativos cliente](development.md#aplicativos-cliente) usam essa API.

## Conectar ferramentas por MCP

Adicione o servidor ao `config.yaml`:

```yaml
mcp_servers:
  local:
    command: my-mcp-server
  remote:
    url: https://example.com/mcp
```

`/mcp` mostra os servidores e as ferramentas deles. `/reload_mcp` lê as configurações de novo.

`hermes-rs mcp serve` faz o contrário: oferece as ferramentas do Hermes a outros programas.

## Conectar um editor

`hermes-rs acp start` inicia o [Agent Client Protocol](https://agentclientprotocol.com) para os editores compatíveis com ele.

## Escolher onde os comandos são executados

Por padrão, os comandos do agente são executados no seu computador. Você pode transferi-los para outro lugar:

```yaml
terminal:
  backend: docker
  timeout: 120
```

`backend` pode ser `local`, `docker`, `ssh`, `daytona`, `modal` ou `singularity`. `timeout` é em segundos.

## Executar seu próprio script em um evento

O Hermes pode iniciar seu comando antes de uma requisição ao modelo, antes e depois de uma chamada de ferramenta, no início de uma sessão e quando você envia uma mensagem:

```yaml
hooks:
  pre_llm_call:
    - command: "/home/user/bin/add-context"
```

`pre_llm_call` é executado uma vez por turno, também para os subagentes, mas não para as revisões em segundo plano. O script responde com JSON:

| Resposta | Resultado |
|---|---|
| `{"context": "TEXT"}` | Adiciona o texto à mensagem |
| `{"decision": "block", "reason": "TEXT"}` | Interrompe o turno e mostra o motivo |

## Conectar outros aplicativos de mensagens

O programa tem adaptadores para Telegram, Discord, Slack, WhatsApp, Signal, Matrix, Mattermost, DingTalk, Feishu, WeCom, Weixin, QQ, BlueBubbles, e-mail, SMS e Home Assistant. `hermes-rs gateway setup` ajuda você a configurá-los. Este guia descreve em detalhes apenas o [Telegram](telegram.md).

## Conectar um serviço de memória

`hermes-rs memory setup` conecta um destes serviços: Byterover, Hindsight, Holographic, Honcho, Mem0, OpenViking, RetainDB ou Supermemory.

---

[Sumário](README.md) · A seguir: [Desenvolvimento](development.md)
