# Integrazioni

Questa pagina mostra come collegare Hermes ad altri programmi: tramite HTTP, MCP, un editor, le app di messaggistica o i tuoi script.

## Avvia l'API HTTP

```bash
hermes-rs serve                         # API, gateway e pianificazione
hermes-rs serve --no-gateway            # API e pianificazione
hermes-rs serve --no-gateway --no-cron  # solo API
```

Il server è in ascolto su `127.0.0.1:3000`. `--host` e `--port` cambiano l'indirizzo. Un altro host richiede una chiave in `HERMES_HTTP_API_KEY`, altrimenti il server non si avvia. I client inviano questa chiave come `Authorization: Bearer KEY`.

Il [pannello web e le app client](development.md#app-client) usano questa API.

## Collega strumenti tramite MCP

Aggiungi il server a `config.yaml`:

```yaml
mcp_servers:
  local:
    command: my-mcp-server
  remote:
    url: https://example.com/mcp
```

`/mcp` mostra i server e i loro strumenti. `/reload_mcp` legge di nuovo le impostazioni.

`hermes-rs mcp serve` fa il contrario: mette gli strumenti di Hermes a disposizione di altri programmi.

## Collega un editor

`hermes-rs acp start` avvia l'[Agent Client Protocol](https://agentclientprotocol.com) per gli editor che lo supportano.

## Scegli dove eseguire i comandi

Per impostazione predefinita i comandi dell'agente vengono eseguiti sul tuo computer. Puoi spostarli altrove:

```yaml
terminal:
  backend: docker
  timeout: 120
```

`backend` può essere `local`, `docker`, `ssh`, `daytona`, `modal` o `singularity`. `timeout` è in secondi.

## Esegui un tuo script quando si verifica un evento

Hermes può avviare un tuo comando prima di una richiesta al modello, prima e dopo una chiamata a uno strumento, all'inizio di una sessione e all'arrivo di un tuo messaggio:

```yaml
hooks:
  pre_llm_call:
    - command: "/home/user/bin/add-context"
```

`pre_llm_call` viene eseguito una volta per turno, anche per i subagenti, ma non per le revisioni in background. Lo script risponde in JSON:

| Risposta | Risultato |
|---|---|
| `{"context": "TEXT"}` | Aggiunge il testo al messaggio |
| `{"decision": "block", "reason": "TEXT"}` | Ferma il turno e mostra il motivo |

## Collega altre app di messaggistica

Il programma ha adattatori per Telegram, Discord, Slack, WhatsApp, Signal, Matrix, Mattermost, DingTalk, Feishu, WeCom, Weixin, QQ, BlueBubbles, email, SMS e Home Assistant. `hermes-rs gateway setup` ti aiuta a configurarli. Questa guida descrive in dettaglio solo [Telegram](telegram.md).

## Collega un servizio di memoria

`hermes-rs memory setup` collega uno di questi servizi: Byterover, Hindsight, Holographic, Honcho, Mem0, OpenViking, RetainDB o Supermemory.

---

[Indice](README.md) · Avanti: [Sviluppo](development.md)
