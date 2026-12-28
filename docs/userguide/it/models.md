# Modelli e accesso

Questa pagina mostra come collegare un modello: con un abbonamento, con una chiave API o sul tuo computer.

## Accedi con un abbonamento

```bash
hermes-rs auth login anthropic
hermes-rs auth login openai-codex
hermes-rs auth status
```

Anthropic apre una pagina di accesso nel browser. Codex mostra un codice da inserire sul suo sito web. Hermes conserva i propri dati di accesso e rinnova i token.

`auth status` mostra da dove proviene l'accesso e quando scade. `auth logout` lo termina.

## Usa una chiave API

Inserisci la chiave in `<home>/.env`:

```bash
ANTHROPIC_API_KEY=your-key
```

`hermes-rs auth import openrouter` importa una chiave di OpenRouter.

Se la stessa impostazione si trova in più punti, vale questo ordine:

1. una variabile del processo;
2. il file `.env`;
3. `config.yaml`.

Il log segnala quando un valore ne sostituisce un altro.

## Scegli un modello

| Comando | Risultato |
|---|---|
| `/model` | Mostra i modelli che puoi usare |
| `/model gpt-4o` | Controlla il modello e lo attiva |
| `hermes-rs model` | Mostra lo stesso elenco fuori dalla chat |
| `hermes-rs -m MODEL` | Avvia la chat con questo modello |

L'elenco arriva in tempo reale da Anthropic, Codex e OpenAI. Un'etichetta mostra come paghi: `[Claude plan]` o `[Codex plan]` per un abbonamento, `[Paid $in/$out]` per una chiave. Il prezzo è in dollari USA per 1 milione di token.

## Controlla consumo e quota

`/usage` mostra i token, il costo della sessione e la parte dell'ultima richiesta che proviene dalla cache. Per Anthropic, Codex e OpenRouter mostra anche il consumo dell'account.

Con un abbonamento Claude o Codex, la riga di stato mostra quanto resta:

```text
5 ore ▰▰▰▰▰▰▰▱▱▱ 70% rimasto, reset tra 2h 35m │ settimana ▰▰▱▱▱▱▱▱▱▱ 25% rimasto, reset tra 8h 35m
```

Il colore cambia sotto il 50%, il 25% e il 5%. Il segno `~` indica dati vecchi. Un trattino significa che il provider non ha inviato dati. In una finestra stretta restano solo le percentuali.

Hermes può fermare il lavoro prima che la quota finisca. Vedi [Piani e obiettivi](plans-and-goals.md#fermarsi-prima-che-la-quota-finisca).

## Usa un modello locale con Ollama

Avvia [Ollama](https://ollama.com) e seleziona un modello che hai installato: `/model ollama:qwen:latest`. Non serve alcuna chiave.

Per mantenere la scelta, scrivila in `config.yaml`:

```yaml
model: ollama:qwen:latest
llm_providers:
  ollama:
    num_ctx: 32768
```

| Impostazione | Dove cerca Hermes, in questo ordine |
|---|---|
| Indirizzo | `llm_providers.ollama.base_url`, poi `OLLAMA_HOST`, poi `http://127.0.0.1:11434` |
| Dimensione del contesto | `llm_providers.ollama.num_ctx`, poi `num_ctx` del modello, poi la finestra del modello fino a 65.536 token |

Un contesto più grande richiede più memoria.

## Se una richiesta fallisce

Hermes invia di nuovo la richiesta dopo uno stream interrotto, un errore temporaneo del server o un limite di frequenza. Se il modello ha restituito solo il ragionamento, Hermes gli chiede di completare la risposta. Il log `<home>/logs/hermes.log` mostra il modello e l'id della richiesta per ogni errore.

---

[Indice](README.md) · Avanti: [Terminale](terminal.md)
