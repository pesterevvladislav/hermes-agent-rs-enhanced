# Modelle und Anmeldung

Diese Seite zeigt, wie Sie ein Modell verbinden: mit einem Abo, mit einem API-Schlüssel oder auf Ihrem eigenen Computer.

## Mit einem Abo anmelden

```bash
hermes-rs auth login anthropic
hermes-rs auth login openai-codex
hermes-rs auth status
```

Anthropic öffnet eine Anmeldeseite im Browser. Codex zeigt einen Code, den Sie auf der Website von Codex eingeben. Hermes speichert eigene Anmeldedaten und erneuert die Tokens.

`auth status` zeigt, woher die Anmeldung stammt und wann sie abläuft. `auth logout` beendet sie.

## Einen API-Schlüssel verwenden

Tragen Sie den Schlüssel in `<home>/.env` ein:

```bash
ANTHROPIC_API_KEY=your-key
```

`hermes-rs auth import openrouter` importiert einen OpenRouter-Schlüssel.

Steht dieselbe Einstellung an mehreren Stellen, gilt diese Reihenfolge:

1. eine Variable des Prozesses;
2. die Datei `.env`;
3. `config.yaml`.

Wenn ein Wert einen anderen ersetzt, steht das im Log.

## Ein Modell wählen

| Befehl | Ergebnis |
|---|---|
| `/model` | Zeigt die Modelle, die Sie verwenden können |
| `/model gpt-4o` | Prüft das Modell und wechselt zu ihm |
| `hermes-rs model` | Zeigt dieselbe Liste außerhalb des Chats |
| `hermes-rs -m MODEL` | Startet den Chat mit diesem Modell |

Die Liste kommt live von Anthropic, Codex und OpenAI. Eine Markierung zeigt, wie Sie bezahlen: `[Claude plan]` oder `[Codex plan]` bei einem Abo, `[Paid $in/$out]` bei einem Schlüssel. Der Preis gilt in US-Dollar für 1 Million Tokens.

## Verbrauch und Kontingent ansehen

`/usage` zeigt die Tokens, die Kosten der Sitzung und den Teil der letzten Anfrage, der aus dem Cache kam. Bei Anthropic, Codex und OpenRouter zeigt der Befehl auch den Verbrauch des Kontos.

Mit einem Claude- oder Codex-Abo zeigt die Statuszeile, wie viel noch übrig ist:

```text
5 Stunden ▰▰▰▰▰▰▰▱▱▱ 70 % übrig, Reset in 2 h 35 min │ Woche ▰▰▱▱▱▱▱▱▱▱ 25 % übrig, Reset in 8 h 35 min
```

Die Farbe wechselt unter 50 %, 25 % und 5 %. Das Zeichen `~` markiert alte Zahlen. Ein Strich bedeutet, dass der Anbieter keine Daten gesendet hat. In einem schmalen Fenster bleiben nur die Prozentwerte.

Hermes kann die Arbeit anhalten, bevor das Kontingent aufgebraucht ist. Siehe [Pläne und Ziele](plans-and-goals.md#anhalten-bevor-das-kontingent-aufgebraucht-ist).

## Ein lokales Modell mit Ollama verwenden

Starten Sie [Ollama](https://ollama.com) und wählen Sie ein Modell, das Sie installiert haben: `/model ollama:qwen:latest`. Sie brauchen keinen Schlüssel.

Um die Auswahl zu behalten, tragen Sie sie in `config.yaml` ein:

```yaml
model: ollama:qwen:latest
llm_providers:
  ollama:
    num_ctx: 32768
```

| Einstellung | Wo Hermes sucht, in dieser Reihenfolge |
|---|---|
| Adresse | `llm_providers.ollama.base_url`, dann `OLLAMA_HOST`, dann `http://127.0.0.1:11434` |
| Größe des Kontexts | `llm_providers.ollama.num_ctx`, dann `num_ctx` des Modells, dann das Fenster des Modells bis 65.536 Tokens |

Ein größerer Kontext braucht mehr Arbeitsspeicher.

## Wenn eine Anfrage fehlschlägt

Hermes sendet die Anfrage erneut, wenn ein Stream abbricht, der Server vorübergehend einen Fehler meldet oder ein Rate-Limit greift. Hat das Modell nur Überlegungen geliefert, fordert Hermes es auf, die Antwort zu Ende zu schreiben. Das Log `<home>/logs/hermes.log` zeigt zu jedem Fehler das Modell und die ID der Anfrage.

---

[Inhalt](README.md) · Weiter: [Terminal](terminal.md)
