# Reputazione e lezioni

La reputazione (Honor) è un punteggio che assegni all'agente. Un punteggio basso limita l'agente e ogni errore grave diventa una lezione scritta. La reputazione è disattivata per impostazione predefinita.

## Attiva la reputazione

Usa `/honor on` nella chat oppure scrivi l'impostazione in `config.yaml`:

```yaml
honor:
  enabled: true
  mode: observe
  lessons_dir: ~/lessons
```

| Modalità | Risultato |
|---|---|
| `observe` | Hermes si limita a contare i punti e a conservare le lezioni |
| `enforce` | Inoltre, un punteggio basso limita l'agente. È la modalità predefinita. |

## Leggi il punteggio

Il punteggio va da −25 a +25. Una stella vale 5 punti. La riga sopra il campo di input lo mostra:

```text
H +4  │  Honor −6 ★⯪
```

`Honor` è il punteggio di questa sessione. Una nuova sessione parte da 0. `H` è il punteggio a lungo termine: la mediana di tre mediane, una per il progetto, una per l'agente e una per il livello di ragionamento.

## Come cambia il punteggio

Solo tu assegni la reputazione. L'agente non può guadagnarla con i propri controlli.

| Evento | Punti |
|---|---|
| Invii `/honor +N` (N da 1 a 25) | +N |
| Il tuo controllo `! COMMAND` prima falliva e ora riesce dopo una modifica che non ha toccato alcun test | +2 |
| Invii `/honor -N` (N da 1 a 25) | −N |
| Una modifica dell'agente ha rotto un controllo che prima riusciva | −5 |
| Vieti ciò che l'agente ha fatto («non farlo mai più») | −5 |
| L'agente ripete la stessa chiamata fallita senza cambiarla | −1 |

Per annullare un `/honor -10` sbagliato, invia `/honor +10`.

## Che cosa comporta un punteggio basso

Queste soglie funzionano solo in modalità `enforce`:

| Punteggio | Risultato |
|---|---|
| −5 | L'agente vede i motivi |
| −10 | L'agente deve scrivere le lezioni |
| −15 | Gli strumenti per i file si bloccano finché la lezione non è scritta |
| −20 | Gli strumenti per i file restano bloccati finché tu non riporti anche il punteggio sopra −15 |
| −25 | Il turno si ferma e l'obiettivo resta in pausa fino a `/goal resume` |

Il terminale resta disponibile, quindi l'agente può ancora cercare la causa. La reputazione non cambia mai le approvazioni e le regole di protezione.

## Lezioni

Dopo una penalità di 3 o più punti l'agente scrive una lezione con le parti `What:`, `Why:` e `Right:`. La riga `Match:` è facoltativa. Hermes controlla il file e mostra la lezione prima di una chiamata simile.

| Comando | Risultato |
|---|---|
| `/honor` | Mostra i punteggi e i motivi |
| `/honor on`, `/honor off` | Attiva o disattiva la reputazione e salva l'impostazione |
| `/study` | Mostra le lezioni |
| `/study quiz` | Interroga l'agente su una lezione |

In Telegram solo un amministratore può cambiare la reputazione. Se non è impostato alcun amministratore, può farlo ogni utente elencato in `allowed_users`. In Telegram `on` e `off` hanno effetto solo dopo un riavvio del bot.

## Dove si trovano i dati

- Lezioni: la cartella `honor.lessons_dir`, per impostazione predefinita `<home>/lessons`.
- Punteggi: `<home>/honor.db`.
- Registri: `honor-project.jsonl`, `honor-agent.jsonl`, `honor-effort.jsonl` e `honor-session.jsonl` in `/var/log/hermes-rs`. Crea questa cartella e consenti al tuo utente di scriverci. Senza la cartella le righe restano in attesa nel database.

L'agente viene eseguito con il tuo utente. La reputazione aiuta contro gli errori, non contro un programma che si nasconde di proposito.

---

[Indice](README.md) · Avanti: [Comandi](commands.md)
