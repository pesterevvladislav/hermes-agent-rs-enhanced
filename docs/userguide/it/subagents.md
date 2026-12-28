# Subagenti

Un subagente è un agente separato che svolge una parte del lavoro. Questa pagina mostra come avviare i subagenti, seguirli e correggerli.

## Avvia un subagente

Chiedilo con parole semplici, per esempio: «Controlla i tre moduli in parallelo con dei subagenti». L'agente usa lo strumento `delegate_task`. Può avviare un solo compito o più compiti contemporaneamente.

Per avviare tu un'attività in background, usa `/background TEXT`.

Ogni subagente può avere il proprio ruolo, modello e profilo. Con un profilo riceve il `SOUL.md` di quel profilo. Non riceve mai il `SOUL.md` dell'agente principale. Un subagente non può avviare a sua volta altri subagenti.

## Lavora in background

In modalità background l'agente principale non attende. Quando un subagente termina, la chat avvia un nuovo turno con il suo risultato. Se la chat è occupata, il risultato resta in attesa.

Le attività pianificate, l'API e `chat -q` non hanno un turno successivo. In questi casi la chiamata attende il risultato.

## Segui i subagenti

Ctrl+T apre l'elenco. Enter apre la finestra di un subagente con il suo compito, il ragionamento, le chiamate agli strumenti e le risposte.

| Tasto nella finestra | Risultato |
|---|---|
| Frecce, PageUp, PageDown, rotella del mouse | Scorre il contenuto |
| Tab | Passa al subagente successivo |
| `e` | Corregge il compito |
| `x` | Ferma il subagente |

`/agents` mostra l'elenco con ordinamento, filtri, cronologia e una linea temporale. Gli elenchi mostrano solo i subagenti della chat aperta. Se lasci la chat, i suoi subagenti continuano e li ritrovi quando torni.

## Correggi o ferma

| Comando | Risultato |
|---|---|
| `/steer ID TEXT` | Invia una correzione a un subagente |
| `/stop ID` | Ferma un subagente |
| `/stop` | Ferma il turno corrente e tutti i subagenti in background |

Ctrl+C ferma solo il turno corrente. I subagenti in background continuano.

## Imposta i limiti

Per impostazione predefinita non ci sono limiti. Puoi impostarli in `config.yaml`:

| Impostazione | Limite |
|---|---|
| `delegation.max_iterations` | Numero di passi |
| `delegation.child_timeout_seconds` | Tempo senza attività |

## Permessi di un subagente

Un subagente non può farti domande su un comando pericoloso. Un comando di questo tipo viene eseguito solo se lo copre una regola «Always Allow». Vedi [Permessi e rischi](permissions.md).

## Dove si trovano i risultati

Hermes conserva i passi in `<home>/subagents/<id>.jsonl`. Solo il proprietario può leggere questo file. Dopo un riavvio del programma, l'agente può leggere un rapporto completato con lo strumento `subagents`.

---

[Indice](README.md) · Avanti: [Bot Telegram](telegram.md)
