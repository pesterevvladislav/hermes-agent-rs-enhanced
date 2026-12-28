# Bot Telegram

Questa pagina mostra come collegare il tuo bot, scegliere chi può usarlo e assegnare compiti dal telefono.

## Configura il bot

1. Crea un bot in [@BotFather](https://t.me/BotFather) e copia il suo token.
2. Salva il token: `hermes-rs auth login telegram`.
3. Aggiungi il tuo id numerico di Telegram a `<home>/config.yaml`:

```yaml
platforms:
  telegram:
    enabled: true
    allowed_users: ["YOUR_TELEGRAM_ID"]
    admin_users: ["YOUR_TELEGRAM_ID"]
    home_channel: "YOUR_TELEGRAM_ID"
```

4. Avvia il bot:

```bash
hermes-rs gateway start
```

Per usare il bot con un altro modello, esegui `hermes-rs gateway -m MODEL start`.

`home_channel` è la tua chat. L'agente scrive lì quando gli chiedi un messaggio su Telegram. La variabile `TELEGRAM_HOME_CHANNEL` fa lo stesso.

## Scegli chi può usare il bot

Il bot risponde solo agli utenti elencati in `allowed_users` e `admin_users`. Questa regola vale nelle chat private, nei gruppi e per i pulsanti di approvazione. Il bot scarta i messaggi delle altre persone e scrive il motivo nel log.

**Imposta `admin_users` quando più di una persona usa il bot.** Senza questa impostazione, ogni utente autorizzato può cambiare la cartella di lavoro per tutte le chat.

Con `platforms.telegram.unauthorized_dm_behavior: pair` uno sconosciuto riceve le istruzioni per chiedere l'accesso. Il bot non avvisa l'amministratore. Un amministratore autorizza la persona con `/approve ID` o la rifiuta con `/deny ID`. Questa approvazione vale fino al riavvio del bot. Per un accesso permanente aggiungi l'id a `allowed_users`.

## Lavora nei topic

Ogni topic è una chat separata con la propria cronologia. Puoi portare avanti più compiti in parallelo.

Per attivare i topic in una chat privata, apri la Mini App di BotFather: My bots → il tuo bot → Bot Settings → Threads Settings → Threaded Mode.

- Un messaggio normale fuori da un topic apre un nuovo topic. La prima riga ne diventa il nome.
- `/new [NAME]` apre un nuovo topic con una nuova sessione.
- `/reset` e `/clear` svuotano la sessione nello stesso topic.
- In un gruppo ogni topic ha un'unica sessione per tutti i suoi membri. Fuori dai topic ogni persona ha una sessione separata.
- Un thread di risposte in un gruppo normale non è un topic.

## Segui il lavoro

Mentre l'agente lavora, il bot mostra il ragionamento, le chiamate agli strumenti e il testo in un unico messaggio, che aggiorna man mano. Dopo 3 minuti scrive anche che cosa sta facendo, per esempio `⏳ Working — 3 min — running terminal`.

La risposta finale arriva come nuovo messaggio, così il telefono mostra una notifica. Una risposta lunga arriva in parti di massimo 4096 caratteri. Link, elenchi e codice mantengono la formattazione.

`/reasoning` nasconde o mostra il ragionamento in questa chat.

## Scrivi mentre l'agente lavora

| Che cosa invii | Risultato |
|---|---|
| Un messaggio normale | Ferma il turno corrente e avvia il successivo. Il testo già scritto resta. |
| `/queue TEXT` | Attende la fine del turno |
| `/steer TEXT` | Corregge l'agente dopo la successiva chiamata a uno strumento |
| `/btw TEXT` | Pone una domanda separata senza il contesto della chat |
| `/stop` | Ferma il turno e i subagenti in background, svuota la coda |
| `/status`, `/usage`, `/help` | Risponde subito |

Un messaggio normale non ferma i subagenti in background.

## Comandi nella chat

La maggior parte dei comandi del terminale funziona anche in Telegram, per esempio i piani, gli obiettivi e `/undo`. `/help` li mostra tutti. **Vengono eseguiti sul computer del bot**, quindi alcuni si comportano in modo diverso:

| Comando | In Telegram |
|---|---|
| `/copy [N]` | Invia la risposta come blocco di codice. Basta un tocco per copiarla. |
| `/paste`, `/image PATH` | Prende l'immagine dal computer del bot |
| `/cd PATH` | Cambia la cartella per tutte le chat. Con `admin_users`, può farlo solo un amministratore. |
| `/export NAME` | Scrive il file in `<home>/exports` e lo invia alla chat. Con `admin_users`, può farlo solo un amministratore. |
| `/diff`, `/config` | Invia un file se l'output è lungo |
| `/config set` | Rifiutato. Usa `/model`, `/personality` o il file di configurazione. |
| `/init [NOTES]` | Mette in coda un compito: l'agente scrive `AGENTS.md` |

Puoi anche inviare una foto al bot. Un modello in grado di vedere la riceve come immagine.

## Approva i comandi pericolosi

Il bot mostra una scheda con il comando, il motivo e i pulsanti. Se nessuno risponde entro 5 minuti, il comando non viene eseguito. La pagina [Permessi e rischi](permissions.md) spiega ogni pulsante.

---

[Indice](README.md) · Avanti: [Telegram: script e riavvii](telegram-operations.md)
