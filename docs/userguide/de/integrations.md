# Integrationen

Diese Seite zeigt, wie Sie Hermes mit anderen Programmen verbinden: über HTTP, MCP, einen Editor, Messenger oder eigene Skripte.

## Die HTTP-API starten

```bash
hermes-rs serve                         # API, Gateway und Zeitplan
hermes-rs serve --no-gateway            # API und Zeitplan
hermes-rs serve --no-gateway --no-cron  # nur API
```

Der Server lauscht auf `127.0.0.1:3000`. `--host` und `--port` ändern die Adresse. Für einen anderen Host ist ein Schlüssel in `HERMES_HTTP_API_KEY` nötig, sonst startet der Server nicht. Die Clients senden diesen Schlüssel als `Authorization: Bearer KEY`.

Das [Web-Panel und die Client-Apps](development.md#client-apps) verwenden diese API.

## Tools über MCP verbinden

Tragen Sie den Server in `config.yaml` ein:

```yaml
mcp_servers:
  local:
    command: my-mcp-server
  remote:
    url: https://example.com/mcp
```

`/mcp` zeigt die Server und ihre Tools. `/reload_mcp` liest die Einstellungen erneut.

`hermes-rs mcp serve` macht das Gegenteil: Es stellt die Tools von Hermes anderen Programmen bereit.

## Einen Editor verbinden

`hermes-rs acp start` startet das [Agent Client Protocol](https://agentclientprotocol.com) für Editoren, die es unterstützen.

## Festlegen, wo Befehle laufen

Standardmäßig laufen die Befehle des Agenten auf Ihrem Computer. Sie können sie an einen anderen Ort verlegen:

```yaml
terminal:
  backend: docker
  timeout: 120
```

`backend` kann `local`, `docker`, `ssh`, `daytona`, `modal` oder `singularity` sein. `timeout` gilt in Sekunden.

## Bei einem Ereignis ein eigenes Skript ausführen

Hermes kann Ihren Befehl vor einer Anfrage an das Modell starten, vor und nach einem Tool-Aufruf, am Anfang einer Sitzung und bei Ihrer Nachricht:

```yaml
hooks:
  pre_llm_call:
    - command: "/home/user/bin/add-context"
```

`pre_llm_call` läuft einmal pro Runde, auch bei Subagenten, aber nicht bei Reviews im Hintergrund. Das Skript antwortet mit JSON:

| Antwort | Ergebnis |
|---|---|
| `{"context": "TEXT"}` | Fügt den Text zur Nachricht hinzu |
| `{"decision": "block", "reason": "TEXT"}` | Stoppt die Runde und zeigt den Grund |

## Andere Messenger verbinden

Das Programm hat Adapter für Telegram, Discord, Slack, WhatsApp, Signal, Matrix, Mattermost, DingTalk, Feishu, WeCom, Weixin, QQ, BlueBubbles, E-Mail, SMS und Home Assistant. `hermes-rs gateway setup` hilft Ihnen, sie einzurichten. Dieses Handbuch beschreibt nur [Telegram](telegram.md) ausführlich.

## Einen Speicherdienst verbinden

`hermes-rs memory setup` verbindet einen dieser Dienste: Byterover, Hindsight, Holographic, Honcho, Mem0, OpenViking, RetainDB oder Supermemory.

---

[Inhalt](README.md) · Weiter: [Entwicklung](development.md)
