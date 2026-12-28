# Terminale

Questa pagina mostra come lavorare nella chat del terminale: scrivere un messaggio, allegare file, leggere lo schermo e correggere l'agente mentre lavora.

## Trova un file con @

Digita `@` e una parte del percorso. Hermes cerca in background in tutto l'albero delle cartelle e mostra subito i risultati.

La ricerca salta i file elencati in `.gitignore`. Imposta `display.respect_gitignore: false` per vedere anche quelli. Per trovare un file nascosto, inizia con un punto, per esempio `@.gitignore`.

## Allega un'immagine

| Azione | Risultato |
|---|---|
| Ctrl+V o `/paste` | Allega l'immagine dagli appunti |
| `/image PATH` | Allega un file immagine |
| Trascina un'immagine nella finestra | Allega questa immagine |

Hermes accetta PNG, JPEG, GIF e WebP. Riduce le immagini grandi e ne conserva una copia in `<home>/images`.

L'immagine appare nel campo di input come `[Image #1]`. Un solo Backspace rimuove l'intero segnaposto e l'immagine non viene inviata. Un testo lungo incollato funziona allo stesso modo.

Se il modello non può vedere le immagini, Hermes usa lo strumento `vision_analyze`. Senza questo strumento il tuo messaggio resta nel campo di input e Hermes ti spiega perché.

## Segui il lavoro

Ragionamento, testo e chiamate agli strumenti appaiono nell'ordine in cui avvengono. Ogni chiamata a uno strumento occupa una riga:

```text
💻 $ cargo test  12.4s
```

Una chiamata fallita inizia con una `✗` rossa e termina con il motivo, per esempio `[exit 1]`. La risposta finale si trova sotto l'intestazione `☤ Hermes`.

| Per fare questo | Usa |
|---|---|
| Aprire l'output dell'ultima chiamata | Enter con il campo di input vuoto durante il lavoro |
| Nascondere o mostrare il ragionamento | `/reasoning` |
| Nascondere il ragionamento fin dall'avvio | `display.show_reasoning: false` |
| Nascondere o mostrare le righe degli strumenti | `/verbose` |
| Sostituire le emoji con punti | `display.tool_icons: false` |
| Usare la modalità a schermo intero | `hermes-rs --fullscreen` |

## Leggi la riga di stato

La riga sotto il campo di input mostra il modello, la dimensione del contesto e questi segni:

| Segno | Significato |
|---|---|
| `◎` | Parte del prompt che proviene dalla cache |
| `●` o `○ cold` | La cache del prompt è attiva (con i minuti rimasti) o è scaduta |
| `◷` | Tempo medio di una richiesta |
| `↑` | Velocità |
| `⏲` | Durata dell'ultimo turno |
| `✓` | Tempo trascorso dall'ultima risposta |

La riga mostra anche l'età della chat, la cartella e il branch Git. Una finestra stretta mostra meno elementi.

## Scrivi mentre l'agente lavora

Un messaggio che invii durante il lavoro entra in una coda.

| Tasto | Risultato |
|---|---|
| Enter | Mette il messaggio in fondo alla coda. Il turno corrente continua. |
| ↑ con il campo di input vuoto | Apre un messaggio in coda per modificarlo. Enter lo rimette in testa alla coda. |
| Ctrl+X, poi Ctrl+S | Invia subito la coda. Se è in attesa un messaggio normale, il turno corrente si ferma. |
| Ctrl+Enter | Fa lo stesso in un terminale con il protocollo di tastiera kitty |
| Ctrl+X su un messaggio in coda | Lo elimina. Se premi Ctrl+S subito dopo, il testo eliminato viene inviato per primo. |
| Esc dopo Ctrl+X | Annulla l'attesa del secondo tasto |

Hermes unisce i messaggi normali in una sola richiesta, fino alla prima riga con `/command` o `!`. I comandi vengono eseguiti uno alla volta.

L'intestazione della coda mostra quali tasti funzionano nel tuo terminale. Se Ctrl+Enter si comporta come Enter, usa Ctrl+X, poi Ctrl+S. In WezTerm imposta `enable_kitty_keyboard = true` in `wezterm.lua`.

Per correggere l'agente senza fermarlo, digita `/steer TEXT`. L'agente legge il testo dopo la successiva chiamata a uno strumento.

## Ferma il lavoro

| Comando | Che cosa si ferma |
|---|---|
| Ctrl+C | Il turno corrente. I subagenti in background continuano. |
| `/stop` | Il turno corrente e tutti i subagenti in background |

Hermes chiude la richiesta al modello e chiede al comando in esecuzione di fermarsi. Dopo 2 secondi lo termina forzatamente. La parte già completata della risposta resta nella chat.

## Riavvia il programma

`/restart` riavvia Hermes nello stesso terminale e apre la stessa chat. Usalo dopo una nuova compilazione. Il modello, l'obiettivo, la coda e i subagenti in background continuano.

- Durante un turno, `/restart` prima ferma il turno. L'agente riceve una nota che gli chiede di controllare la chiamata interrotta.
- Un comando in background dello strumento `terminal` resta attivo. Un processo di cui Hermes legge l'output si ferma e l'agente riceve una nota al riguardo.
- Le righe in coda che iniziano con `/` o `!` vengono solo mostrate, non eseguite.
- Se il file del programma non esiste, Hermes rifiuta il riavvio e non si ferma nulla.

---

[Indice](README.md) · Avanti: [Sessioni e cronologia](sessions.md)
