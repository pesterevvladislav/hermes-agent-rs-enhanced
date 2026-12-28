# Comandi

Questa pagina elenca i comandi del programma e i comandi della chat. `hermes-rs --help` e `/help` mostrano le stesse informazioni per la tua versione.

## Comandi del programma

Scrivili dopo `hermes-rs`.

### Chat e compiti

| Comando | Funzione |
|---|---|
| nessun comando | Apre la chat |
| `chat -q "TEXT"` | Esegue una sola richiesta e termina |
| `send` | Invia un messaggio a Telegram |
| `cron` | Esegue attività pianificate: `list`, `create`, `delete`, `pause`, `resume`, `run`, `history` |
| `sessions` | Elenca, esporta, rinomina ed elimina le chat salvate |

### Configurazione

| Comando | Funzione |
|---|---|
| `setup` | Avvia la configurazione guidata |
| `auth` | Gestisce l'accesso e la disconnessione: `login`, `login-key`, `import`, `logout`, `status` |
| `model` | Mostra i modelli con il tipo di accesso e il prezzo |
| `config` | Mostra, controlla e modifica le impostazioni |
| `profile` | Elenca, crea e cambia i profili |
| `memory` | Collega un servizio di memoria: `setup`, `status`, `off` |

### Strumenti ed estensioni

| Comando | Funzione |
|---|---|
| `tools` | Attiva e disattiva gli strumenti |
| `skills` | Trova, installa e controlla le skill |
| `plugins` | Installa e aggiorna i plugin |
| `mcp` | Gestisce i server MCP |

### Server

| Comando | Funzione |
|---|---|
| `gateway` | Avvia, ferma e riavvia il bot delle app di messaggistica |
| `serve` | Avvia l'API HTTP con il gateway e la pianificazione |
| `acp` | Collega un editor |
| `cloud` | Esegue gli agenti nel cloud |

### Manutenzione

| Comando | Funzione |
|---|---|
| `doctor` | Trova i problemi di configurazione |
| `status` | Mostra lo stato |
| `logs` | Mostra il log, `-f` lo segue |
| `backup`, `import` | Salva le impostazioni e le ripristina |
| `update`, `version`, `uninstall` | Aggiorna il programma, mostra la versione, rimuove il programma |
| `completion` | Stampa lo script di completamento per la tua shell |

### Opzioni comuni

| Opzione | Funzione |
|---|---|
| `-c`, `--continue` | Apre la chat più recente |
| `--resume ID` | Apre una chat in base al suo id |
| `-m MODEL` | Seleziona il modello |
| `-p NAME` | Seleziona il profilo |
| `-v` | Mostra più dettagli |
| `--fullscreen` | Usa la modalità a schermo intero |

## Comandi della chat

Digita `/` per vedere l'elenco. Enter esegue il comando evidenziato.

### Chat e cronologia

| Comando | Funzione |
|---|---|
| `/new`, `/clear` | Avvia una nuova chat. In Telegram `/clear` svuota la chat corrente, come `/reset` |
| `/reset` | Svuota la chat corrente |
| `/retry` | Invia di nuovo l'ultimo messaggio |
| `/undo`, `/redo`, `/rewind` | Va indietro e avanti nei messaggi |
| `/resume [ID]`, `/sessions` | Apre una chat salvata |
| `/save`, `/load`, `/export [PATH]` | Salva, carica ed esporta la chat |
| `/title`, `/history`, `/copy [N]` | Titolo, messaggi, copia di una risposta |

### Controllo del lavoro

| Comando | Funzione |
|---|---|
| `/stop [ID]` | Ferma il lavoro o un subagente |
| `/steer [ID] TEXT` | Corregge l'agente o un subagente durante il lavoro |
| `/queue TEXT` | Invia il testo dopo il turno corrente |
| `/background TEXT` | Avvia un'attività in background |
| `/agents` | Mostra i subagenti |
| `/restart` | Riavvia il programma con la stessa chat |

### Piani, obiettivi e reputazione

| Comando | Funzione |
|---|---|
| `/plan`, `/sync`, `/review`, `/progress` | Gestisce un [piano](plans-and-goals.md) |
| `/goal` | Gestisce un [obiettivo](plans-and-goals.md#imposta-un-obiettivo) |
| `/honor`, `/score`, `/study` | Mostra e modifica il [punteggio e le lezioni](honor.md). `/score` equivale a `/honor` |

### File e immagini

| Comando | Funzione |
|---|---|
| `/cd [PATH]` | Mostra o cambia la cartella di lavoro |
| `/diff` | Mostra le modifiche in Git |
| `/rollback [N]` | Ripristina i file degli ultimi turni |
| `/paste`, `/image PATH` | Allega un'immagine |
| `/init [NOTES]` | Scrive `AGENTS.md` |

### Modello e contesto

| Comando | Funzione |
|---|---|
| `/model [NAME]` | Mostra o cambia il modello |
| `/reasoning` | Nasconde o mostra il ragionamento |
| `/usage` | Mostra i token, il costo e la quota |
| `/context`, `/compress` | Mostra il contesto o lo comprime |
| `/memory` | Mostra la memoria dell'agente |
| `/personality` | Mostra o cambia la personalità |

### Impostazioni e strumenti

| Comando | Funzione |
|---|---|
| `/config` | Mostra o modifica le impostazioni |
| `/tools`, `/skills`, `/plugins`, `/mcp` | Mostra che cosa è collegato |
| `/reload_mcp` | Legge di nuovo i server MCP dalle impostazioni |
| `/verbose` | Nasconde o mostra le righe degli strumenti |
| `/yolo` | Disattiva o riattiva le richieste di conferma per i comandi pericolosi |
| `/policy` | Gestisce le policy. Richiede `HERMES_POLICY_ADMIN_TOKEN`. |
| `/status`, `/help`, `/quit` | Stato, aiuto, uscita |

---

[Indice](README.md) · Avanti: [Integrazioni](integrations.md)
