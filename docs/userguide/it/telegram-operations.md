# Telegram: script e riavvii

Questa pagina è per chi gestisce il bot. Mostra come inviare messaggi da uno script, collegare un topic a una chat del terminale e riavviare il bot senza perdere lavoro.

## Invia un messaggio da uno script

```bash
hermes-rs send --to telegram:CHAT_ID "Build finished"
hermes-rs send --to telegram:CHAT_ID:THREAD_ID "Build finished"
hermes-rs send --to telegram:CHAT_ID --new-topic "Build" "Build started"
```

`--new-topic` crea un topic in una chat privata e ne stampa l'indirizzo, anche con `-q`, che nasconde il messaggio di successo. Per questo il bot ha bisogno di Threaded Mode. Il comando legge il testo anche da stdin.

L'agente non ha bisogno di questo comando. Invia i messaggi con il suo strumento `send_message`.

Il testo è in Markdown. `platforms.telegram.parse_markdown: false` invia testo semplice. Questa impostazione vale anche per le risposte del bot.

## Da dove proviene il token

Hermes cerca il token in questo ordine:

1. `TELEGRAM_BOT_TOKEN` nell'ambiente;
2. `TELEGRAM_BOT_TOKEN` in `<home>/.env`;
3. `platforms.telegram.token` in `config.yaml`.

`platforms.telegram.base_url: http://HOST:PORT` invia le richieste al tuo server Bot API.

## Continua una chat del terminale in Telegram

Quando una chat del terminale scrive in un topic, questo topic diventa il topic della chat.

- Il tuo messaggio nel topic arriva come input al terminale aperto e interrompe il turno corrente.
- Una risposta al messaggio di un subagente arriva a quel subagente.
- Se il terminale è chiuso, il bot esegue il turno nella cartella della chat e risponde nel topic.
- Un testo da Telegram non approva mai un comando pericoloso del terminale.

| Impostazione in `platforms.telegram` | Risultato |
|---|---|
| `autostart: false` | Il terminale non avvia il bot |
| `report_turns: true` | La risposta di ogni turno del terminale arriva anche nel topic |

L'agente legge il suo topic con lo strumento `read_topic`.

## Riavvia il bot senza perdere lavoro

```bash
hermes-rs gateway restart --detach
```

Un processo separato attende la fine di tutti i turni, i subagenti, le attività in background e le attività pianificate. L'attesa non ha limiti di tempo e il bot continua a rispondere. Poi il nuovo bot si avvia con gli stessi argomenti, la stessa cartella e lo stesso ambiente.

Hermes controlla il nuovo bot per 15 secondi. Se non si avvia, riparte il programma precedente da `<home>/backup/hermes-gateway-prev`. Il log è `<home>/logs/gateway-restart.log`.

Per avviare un'altra build, aggiungi `--binary PATH`.

`gateway restart` senza `--detach` ferma subito il lavoro e avvia il bot in questo terminale. I subagenti in esecuzione vanno persi.

## Che cosa resta dopo un riavvio

- Le chat e le loro impostazioni restano in `<home>/gateway/sessions`.
- Un turno interrotto dal riavvio continua se l'ultima attività nella sua chat risale a meno di 1 ora prima.
- La modalità `/yolo` è disattivata dopo un riavvio.
- `gateway restart` risponde ai messaggi arrivati durante il riavvio. `gateway start` non risponde ai messaggi arrivati mentre il bot era spento.

## Se Telegram limita le richieste

Quando Telegram risponde con l'errore 429, `send` stampa il tempo di attesa, attende e riprova. Attende al massimo 3 volte. Se Telegram chiede più di 300 secondi, il comando fallisce subito.

`hermes-rs -v send …` mostra ogni richiesta senza il testo e senza il token. Per il bot, imposta `RUST_LOG=hermes_gateway=debug`.

Se è stato il terminale ad avviare il bot, il log del bot è `<home>/logs/gateway-autostart.log`.

---

[Indice](README.md) · Avanti: [Permessi e rischi](permissions.md)
