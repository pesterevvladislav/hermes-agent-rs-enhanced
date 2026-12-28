# Piani e obiettivi

Questa pagina mostra come approvare un piano prima che l'agente modifichi i file e come lasciarlo lavorare finché il compito non è finito.

## Prima crea un piano

```text
/plan Aggiungi una ricerca per titolo della sessione
```

L'agente studia il compito e risponde con una checklist. Hermes la salva in `.hermes/plans/<date>_<time>-<task>.md` nella cartella di lavoro. Poi tu approvi il piano, lo rimandi indietro o lo rifiuti. Un piano approvato diventa un obiettivo e il lavoro inizia.

| Comando | Risultato |
|---|---|
| `/plan use PATH` | Carica un piano esistente |
| `/plan show` | Mostra il piano corrente |
| `/progress` | Mostra la percentuale di voci completate, la voce corrente, l'ultima revisione e l'obiettivo |
| `/sync` | Confronta il piano con Git e corregge le spunte |
| `/review [PATH]` | Chiede a un subagente con un contesto pulito di controllare il lavoro |

## Imposta un obiettivo

Con un obiettivo l'agente continua senza i tuoi messaggi. Dopo ogni turno un modello controlla il risultato. Il lavoro termina quando l'obiettivo è raggiunto, quando qualcosa lo blocca o quando si raggiunge il limite di turni.

| Comando | Risultato |
|---|---|
| `/goal TEXT` | Imposta un obiettivo senza un piano |
| `/goal status` | Mostra lo stato |
| `/goal pause`, `/goal resume` | Ferma il lavoro e lo riprende |
| `/goal clear` | Rimuove l'obiettivo |
| `/goal add TEXT`, `/goal remove N` | Aggiunge o rimuove una condizione dell'obiettivo |
| `/goal subgoals` | Mostra le condizioni |

`goals.max_turns` imposta il limite: 20 turni per impostazione predefinita, 255 al massimo. Mentre lavorano i subagenti in background, l'obiettivo attende e non consuma turni.

## Revisione automatica

Quando un piano sembra completato, la revisione parte da sola. Risponde `APPROVE` o `REQUEST_CHANGES`. L'agente riceve i problemi critici e gravi e li corregge. Dopo tre rifiuti l'obiettivo va in pausa. `/goal resume` concede altri tre tentativi.

## Che cosa l'agente non può fare durante un piano

Durante `/plan` e `/sync` gli strumenti per i file sono bloccati. Durante `/plan` il kernel Linux (Landlock) blocca anche i comandi del terminale che creano, modificano, rinominano o eliminano file. Per questo in quella fase le build e `cargo test` non funzionano.

Landlock richiede Linux 6.2 o versioni successive. Con un kernel più vecchio, e con un terminale Docker, SSH o cloud, Hermes rifiuta questi comandi.

La protezione **non** copre:

- i permessi e le date dei file;
- la rete;
- i socket Unix, per esempio `docker.sock`;
- gli strumenti dei server MCP;
- i subagenti in background avviati prima del piano.

Durante `/sync` e `/review` i comandi del terminale possono scrivere file. A vietarlo è solo l'istruzione data al modello.

## Fermarsi prima che la quota finisca

Con un abbonamento Claude o Codex, Hermes controlla la quota di 5 ore e si ferma in tempo, così nessun passo va perso.

```yaml
limits:
  warn_at: 10
  stop_at: 6
```

| Impostazione | Quando resta questa percentuale |
|---|---|
| `warn_at` | Non si avvia nessun nuovo subagente |
| `stop_at` | Il lavoro si ferma e lo stato viene salvato |

Il valore `0` disattiva questo limite. A `stop_at` succede questo:

1. Hermes ferma tutti i subagenti e scrive lo stato nel file del piano della chat.
2. L'agente completa i suoi appunti in questo file. Non può fare altro.
3. Hermes mostra il percorso del file nel terminale e in Telegram.
4. L'obiettivo resta in pausa finché non lo riprendi. La restrizione termina quando la quota si azzera.

Il file del piano è l'ultimo file `.md` che la chat ha modificato in `docs/tasks` o `docs/plans`. Se non ce n'è nessuno, Hermes usa `<home>/plans/<chat>.md`.

---

[Indice](README.md) · Avanti: [Subagenti](subagents.md)
