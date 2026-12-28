# Installazione

Questa pagina mostra come compilare Hermes, avviare la prima chat e tenere le impostazioni separate da quelle di Hermes Python.

## Installa con un solo comando

Il programma di installazione non richiede diritti di amministratore. Aggiunge il comando `hermes-rs` per l'utente corrente e tiene le impostazioni in `~/.hermes-rs`.

**Linux**

```bash
curl -fsSL https://raw.githubusercontent.com/pesterevvladislav/hermes-agent-rs-enhanced/refs/heads/main/scripts/install.sh | sh
```

**macOS**

```bash
curl -fsSL https://raw.githubusercontent.com/pesterevvladislav/hermes-agent-rs-enhanced/refs/heads/main/scripts/install.sh | sh
```

**Windows (PowerShell)**

```powershell
irm https://raw.githubusercontent.com/pesterevvladislav/hermes-agent-rs-enhanced/refs/heads/main/scripts/install.ps1 | iex
```

Apri un nuovo terminale. Poi collega un modello e avvia l'agente:

```bash
hermes-rs setup
hermes-rs
```

Le due sezioni successive servono solo se compili il programma dal codice sorgente.

## Compila e avvia

Ti servono Git, Rust e Cargo. Esegui questi comandi nella radice del repository:

```bash
cargo build -p hermes-cli
scripts/hermes setup
scripts/hermes
```

`setup` chiede un modello e una chiave. Mentre la digiti, la chiave resta nascosta.

Nella chat scegli un modello e assegna un compito:

```text
/model
Trova il punto di ingresso della CLI e spiega come una richiesta arriva al modello.
```

Per eseguire un solo compito da uno script, usa `chat -q`:

```bash
scripts/hermes chat -q "Show which files are changed in Git"
```

## Crea il comando hermes-rs

Le altre pagine usano il nome breve `hermes-rs`. Aggiungi `~/.local/bin` al tuo `PATH`, poi crea il collegamento una sola volta:

```bash
mkdir -p "$HOME/.local/bin"
ln -s "$PWD/scripts/hermes" "$HOME/.local/bin/hermes-rs"
hermes-rs
```

Lo script avvia la più recente delle due build, `target/debug/hermes` o `target/release/hermes`. Dopo aver modificato il codice sorgente, ricompila. `HERMES_USE_CARGO=1 hermes-rs` avvia sempre il programma tramite Cargo.

## Usalo accanto a Hermes Python

I due programmi non condividono le impostazioni:

| Programma | Cartella delle impostazioni |
|---|---|
| Python `hermes` | `~/.hermes` |
| `hermes-rs` | `~/.hermes-rs` |

Ogni cartella ha i propri `config.yaml` e `.env`. La variabile `HERMES_HOME` seleziona un'altra cartella. In questa guida `<home>` è la cartella in uso.

Se avvii direttamente il binario, senza lo script, il programma usa `~/.hermes`. Imposta `HERMES_HOME` per tenere separate le impostazioni.

## Usa i profili

Un profilo è un insieme separato di impostazioni in `<home>/profiles/<name>`. Selezionalo con `-p`:

```bash
hermes-rs -p work
```

Lo script di avvio riconosce anche due nomi di collegamento, che selezionano i profili `master-codex` e `master-opencode`:

```bash
ln -s "$PWD/scripts/hermes" "$HOME/.local/bin/hermes-rs-codex"
ln -s "$PWD/scripts/hermes" "$HOME/.local/bin/hermes-rs-opencode"
```

Se copi un profilo da Hermes Python, controlla l'accesso, gli hook e le regole di approvazione. Un profilo di OpenCode Console può usare la Responses API e `key_cmd`, un comando che stampa il token di accesso. In questo caso le regole del workspace della Console si applicano a ogni chiamata a uno strumento e possono bloccarla.

## Compila una versione release

```bash
cargo build --release -p hermes-cli
```

Il file è `target/release/hermes`. Puoi copiarlo su un altro computer con lo stesso sistema e lo stesso tipo di processore.

## Esegui in Docker

Il `Dockerfile` di questo repository compila il programma e conserva tutti i dati in `/data`. Monta lì un volume permanente. Il container gira con l'utente `hermes`, non come root.

## Installa una build di Lumio Research

Questo progetto si basa sul port di Lumio Research. Le loro build sono più vecchie di questo repository o hanno funzioni diverse.

Il programma di installazione rileva il tuo sistema e il tuo processore:

```bash
curl -fsSL https://raw.githubusercontent.com/Lumio-Research/hermes-agent-rs/main/scripts/install.sh | bash
```

Cargo può compilare lo stesso progetto da Git:

```bash
cargo install --git https://github.com/Lumio-Research/hermes-agent-rs hermes-cli --locked
```

Sono disponibili anche [file pronti](https://github.com/Lumio-Research/hermes-agent-rs/releases) e l'immagine Docker `ghcr.io/lumio-research/hermes-agent-rs`. Questa immagine conserva i dati in `/root/.hermes`.

---

[Indice](README.md) · Avanti: [Modelli e accesso](models.md)
