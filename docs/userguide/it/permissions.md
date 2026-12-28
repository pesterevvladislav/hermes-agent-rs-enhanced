# Permessi e rischi

Hermes esegue comandi sul tuo computer. Questa pagina spiega quando ti chiede conferma prima di farlo, che cosa consente ogni pulsante e quali rischi restano.

## Quando Hermes chiede conferma

Prima di un comando pericoloso Hermes mostra il comando e il motivo. In Telegram la domanda resta in attesa per 5 minuti, poi il comando viene rifiutato. `approval.timeout` imposta questo tempo in secondi. Nel terminale la domanda non ha limiti di tempo.

I subagenti, le attività pianificate, `chat -q` e l'API non possono chiedere conferma. In questi casi un comando pericoloso viene eseguito solo se lo copre una regola «Always Allow».

> **Questa non è una sandbox.** Hermes confronta il comando con un elenco di pattern. Un comando che non corrisponde a nessun pattern viene eseguito senza conferma. Per isolare l'agente, eseguilo in un container o con un utente separato.

## Che cosa consente ogni scelta

| Scelta | Che cosa consente | Per quanto tempo |
|---|---|---|
| Allow Session | Esattamente questo comando | In Telegram fino a `/new`, nel terminale fino alla chiusura del programma |
| Always Allow | Tutti i comandi con lo stesso inizio in questa cartella | In modo permanente, anche dopo un riavvio |
| `/yolo` | Tutti i comandi senza conferma, tranne quelli vietati | In Telegram fino a `/new` o a un riavvio, nel terminale fino alla chiusura del programma |

## Come funziona Always Allow

La regola è formata dalla cartella e dall'inizio del comando. La scheda mostra che cosa ricorderà Hermes, per esempio `Always Allow: rm in /home/user/work/x`.

| Il tuo comando | Che cosa ricorda Hermes |
|---|---|
| `git push origin main` | `git push` |
| `docker logs web` | `docker logs` |
| `rm -rf /tmp/build` | `rm` |

- La regola vale solo in questa cartella, non nelle sue sottocartelle.
- Hermes confronta parole intere: `rm` consente `rm x`, ma non `rmdir x`.
- Se una riga contiene più comandi, ognuno di essi richiede una regola.
- Una riga con un reindirizzamento (`>`) o una sostituzione (`$(…)`) richiede sempre conferma.
- Uno script di `execute_code` non può ottenere una regola permanente.
- I subagenti, le attività pianificate, `chat -q` e l'API usano le stesse regole.

## Revoca una regola

Le regole si trovano in `<home>/approval_allow.yaml`. Elimina la riga della regola.

`approval.allow_permanent: false` rimuove il pulsante «Always Allow». Le regole nel file restano valide.

## Vieta un comando

Aggiungi un pattern a `approval.deny` in `config.yaml`. `*` sostituisce qualsiasi testo, `?` sostituisce un solo carattere:

```yaml
approval:
  deny:
    - "git push --force*"
```

Queste regole e i divieti integrati prevalgono su «Always Allow» e su `/yolo`.

## Rischi noti

1. **«Always Allow» su un comando wrapper ha un effetto molto ampio.** `bash -c '…'` salva `bash`, `sudo -n …` salva `sudo`, `env A=1 …` salva `env`, `timeout 60 …` salva `timeout 60`. Da quel momento ogni comando con questo inizio viene eseguito nella cartella senza conferma. Leggi la scheda prima di premere il pulsante.
2. **Senza `admin_users`, ogni utente autorizzato del bot può spostarlo in qualsiasi cartella.** `/cd PATH` cambia la cartella per tutte le chat. Imposta `admin_users` quando più di una persona usa il bot.
3. **Il log contiene password.** `<home>/logs/hermes.log` conserva i comandi e il loro output così come sono.
4. **Le righe `MEDIA:/path` di Hermes Python non funzionano.** Una riga di questo tipo resta testo. L'agente invia i file con `send_message`.

Se il controllo di sicurezza delle skill rifiuta una skill, Hermes registra il rifiuto in `<home>/failed-guards` e oscura i segreti che contiene. `HERMES_REFUSAL_DIR` imposta un'altra cartella.

---

[Indice](README.md) · Avanti: [Reputazione e lezioni](honor.md)
