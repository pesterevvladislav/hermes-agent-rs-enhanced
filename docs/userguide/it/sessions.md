# Sessioni e cronologia

Questa pagina mostra come continuare una vecchia chat, salvarla in un file, annullare modifiche e mantenere veloce una chat lunga.

## Continua una chat

Hermes salva la chat dopo ogni passo. Se un turno fallisce o lo fermi, i passi completati restano.

| Comando | Risultato |
|---|---|
| `hermes-rs -c` | Apre la chat più recente |
| `hermes-rs --resume ID` | Apre una chat in base al suo id o all'inizio dell'id |
| `/resume`, `/sessions` | Mostra le chat salvate |
| `/resume ID` | Ne apre una |

L'agente può anche cercare nel testo delle vecchie chat con lo strumento `session_search`.

## Gestisci la chat corrente

| Comando | Risultato |
|---|---|
| `/new` | Avvia una nuova chat |
| `/reset` | Svuota la chat corrente |
| `/retry` | Invia di nuovo l'ultimo messaggio |
| `/title [NAME]` | Mostra o cambia il titolo |
| `/history` | Mostra i messaggi |
| `/copy [N]` | Copia una risposta |
| `/save`, `/load` | Salva la chat o ne carica una salvata |

`/load` ripristina un obiettivo attivo mettendolo in pausa.

## Annulla messaggi e modifiche ai file

| Comando | Risultato |
|---|---|
| `/undo` | Rimuove l'ultimo scambio |
| `/redo` | Lo ripristina |
| `/rewind` | Torna a un messaggio che scegli |
| `/rollback [N]` | Ripristina i file modificati dagli ultimi turni |
| `/diff [staged\|all] [--stat] [PATH]` | Mostra le modifiche in Git |

`/rollback` conosce solo le modifiche degli strumenti `write_file` e `patch`. Non può annullare ciò che ha fatto un comando del terminale.

## Esporta una chat

`/export [PATH]` scrive la chat in Markdown: testo, ragionamento, chiamate agli strumenti e risultati. Il file predefinito è `<home>/exports/<session_id>.md`.

Leggi il file prima di condividerlo. Può contenere password e dati privati.

## Mantieni veloce una chat lunga

`/context` mostra quanto è piena la finestra di contesto. Hermes comprime la chat quando una richiesta raggiunge 100.000 token o metà della finestra del modello: vale il valore più basso. Un secondo modello scrive un riassunto dei vecchi messaggi. Se questa operazione fallisce, la cronologia non cambia.

| Impostazione in `config.yaml` | Risultato |
|---|---|
| `session.compression_threshold_tokens: 60000` | Comprime prima |
| `session.compression_threshold_tokens: 0` | Usa solo il limite di metà finestra |
| `session.compression_enabled: false` | Disattiva la compressione automatica |

`/compress` comprime subito la chat.

Puoi usare anche il proxy billion-context. Se `config.yaml` contiene l'indirizzo `http://127.0.0.1:8787/bili/`, la compressione è affidata al proxy. Lo script di avvio lancia `bili` quando non è in esecuzione. Il proxy resta in esecuzione dopo la chiusura di Hermes.

## Dai all'agente istruzioni permanenti

Hermes legge le regole del progetto da `AGENTS.md`, `AGENTS.override.md`, `CLAUDE.md` e `.cursorrules`. `/init` crea o aggiorna `AGENTS.md`.

`/memory` mostra che cosa l'agente ricorda da una chat all'altra. `hermes-rs memory setup` collega un servizio di memoria esterno.

## Dove si trovano i file

| File | Contenuto |
|---|---|
| `<home>/sessions/<session_id>.json` | La chat |
| `<home>/exports/` | Le chat esportate |
| `<home>/images/` | Le immagini allegate |
| `<home>/logs/hermes.log` | Il log |

**Il log contiene tutto così com'è**: messaggi, risposte, comandi e il loro output. Una password in un comando è visibile nel log. Solo il proprietario del file può leggerlo. Non allegare mai il log completo a una issue pubblica.

`logging.max_size_mb` imposta la dimensione del file di log (valore predefinito 5), `logging.backup_count` imposta il numero di vecchie copie (valore predefinito 3).

---

[Indice](README.md) · Avanti: [Piani e obiettivi](plans-and-goals.md)
