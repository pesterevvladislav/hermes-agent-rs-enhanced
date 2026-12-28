# Guida utente di Hermes Agent

Hermes è un agente IA scritto in Rust. Legge e modifica file, esegue comandi, cerca sul web e usa un browser. Puoi affidargli un compito dal terminale, da Telegram o tramite un'API HTTP.

È la tua prima volta con Hermes? Leggi [Installazione](installation.md), poi [Modelli e accesso](models.md). Dopo queste due pagine puoi avviare la tua prima chat.

## Indice

### Per iniziare

| Pagina | Che cosa impari |
|---|---|
| [Installazione](installation.md) | Compilare il programma, usarlo accanto a Hermes Python, usare i profili |
| [Modelli e accesso](models.md) | Accedere con un abbonamento o una chiave, cambiare modello, usare Ollama |

### Lavoro quotidiano

| Pagina | Che cosa impari |
|---|---|
| [Terminale](terminal.md) | Scrivere, trovare file con `@`, allegare immagini, usare la coda dei messaggi |
| [Sessioni e cronologia](sessions.md) | Continuare una chat, esportarla, annullare modifiche, comprimere il contesto |
| [Piani e obiettivi](plans-and-goals.md) | Approvare un piano prima del lavoro, far lavorare l'agente finché l'obiettivo non è raggiunto |
| [Subagenti](subagents.md) | Affidare parti di un compito ad altri agenti e seguirli in tempo reale |

### Telegram

| Pagina | Che cosa impari |
|---|---|
| [Bot Telegram](telegram.md) | Creare il bot, scegliere chi può usarlo, lavorare nei topic |
| [Telegram: script e riavvii](telegram-operations.md) | Inviare messaggi da uno script, collegare un topic a un terminale, riavviare il bot |

### Sicurezza e controllo

| Pagina | Che cosa impari |
|---|---|
| [Permessi e rischi](permissions.md) | Quali comandi richiedono la tua approvazione e che cosa consente «Always Allow» |
| [Reputazione e lezioni](honor.md) | Dare all'agente un punteggio di reputazione (Honor) e farlo imparare dagli errori |

### Riferimento

| Pagina | Che cosa impari |
|---|---|
| [Comandi](commands.md) | Tutti i comandi del programma e della chat |
| [Integrazioni](integrations.md) | API HTTP, MCP, editor, hook, terminali Docker e SSH |
| [Sviluppo](development.md) | Struttura del codice sorgente, app client, test |

## Termini usati in questa guida

| Termine | Significato |
|---|---|
| `hermes-rs` | Il comando che avvia il programma. La [pagina sull'installazione](installation.md) mostra come crearlo. |
| `<home>` | La cartella con le tue impostazioni, per impostazione predefinita `~/.hermes-rs` |
| Turno | Un tuo messaggio e tutto il lavoro dell'agente fino alla sua risposta |
| Sessione | Una chat con la sua cronologia |
| Gateway | Il processo che collega l'agente a Telegram e ad altre app di messaggistica |

## Altre lingue

[English](../en/README.md) · [Русский](../ru/README.md) · [日本語](../ja/README.md) · [简体中文](../zh-CN/README.md) · [繁體中文](../zh-TW/README.md) · [Français](../fr/README.md) · [Deutsch](../de/README.md) · [Srpski](../rs/README.md) · [Italiano](../it/README.md) · [Español](../es/README.md) · [Türkçe](../tr/README.md) · [Português](../pt-BR/README.md) · [العربية](../ar/README.md) · [한국어](../ko/README.md)
