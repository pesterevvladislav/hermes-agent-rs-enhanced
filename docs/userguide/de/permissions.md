# Berechtigungen und Risiken

Hermes führt Befehle auf Ihrem Computer aus. Diese Seite erklärt, wann Hermes Sie vorher fragt, was jede Schaltfläche erlaubt und welche Risiken bleiben.

## Wann Hermes fragt

Vor einem gefährlichen Befehl zeigt Hermes den Befehl und den Grund. In Telegram wartet die Frage 5 Minuten, danach wird der Befehl abgelehnt. `approval.timeout` legt diese Zeit in Sekunden fest. Im Terminal hat die Frage kein Zeitlimit.

Subagenten, geplante Aufgaben, `chat -q` und die API können nicht fragen. Dort läuft ein gefährlicher Befehl nur, wenn eine „Always Allow“-Regel ihn abdeckt.

> **Das ist keine Sandbox.** Hermes vergleicht den Befehl mit einer Liste von Mustern. Passt kein Muster auf einen Befehl, läuft er ohne Rückfrage. Um den Agenten zu isolieren, führen Sie ihn in einem Container oder unter einem eigenen Benutzer aus.

## Was jede Auswahl erlaubt

| Auswahl | Was sie erlaubt | Wie lange |
|---|---|---|
| Allow Session | Genau diesen Befehl | In Telegram bis `/new`; im Terminal, bis Sie das Programm schließen |
| Always Allow | Alle Befehle mit demselben Anfang in diesem Ordner | Dauerhaft, auch nach einem Neustart |
| `/yolo` | Alle Befehle außer den verbotenen, ohne Rückfrage | In Telegram bis `/new` oder bis zu einem Neustart; im Terminal, bis Sie das Programm schließen |

## Wie Always Allow funktioniert

Die Regel besteht aus dem Ordner und dem Anfang des Befehls. Die Karte zeigt, was Hermes sich merken wird, zum Beispiel `Always Allow: rm in /home/user/work/x`.

| Ihr Befehl | Hermes merkt sich |
|---|---|
| `git push origin main` | `git push` |
| `docker logs web` | `docker logs` |
| `rm -rf /tmp/build` | `rm` |

- Die Regel gilt nur in diesem Ordner, nicht in seinen Unterordnern.
- Hermes vergleicht ganze Wörter: `rm` erlaubt `rm x`, aber nicht `rmdir x`.
- Enthält eine Zeile mehrere Befehle, braucht jeder davon eine Regel.
- Bei einer Zeile mit einer Umleitung (`>`) oder einer Ersetzung (`$(…)`) fragt Hermes immer.
- Für ein Skript von `execute_code` ist keine dauerhafte Regel möglich.
- Subagenten, geplante Aufgaben, `chat -q` und die API verwenden dieselben Regeln.

## Eine Regel zurücknehmen

Die Regeln stehen in `<home>/approval_allow.yaml`. Löschen Sie die Zeile der Regel.

`approval.allow_permanent: false` entfernt die Schaltfläche „Always Allow“. Die Regeln in der Datei gelten weiter.

## Einen Befehl verbieten

Fügen Sie in `config.yaml` ein Muster zu `approval.deny` hinzu. `*` ersetzt beliebigen Text, `?` ersetzt ein Zeichen:

```yaml
approval:
  deny:
    - "git push --force*"
```

Diese Regeln und die eingebauten Verbote haben Vorrang vor „Always Allow“ und `/yolo`.

## Bekannte Risiken

1. **„Always Allow“ bei einem Wrapper-Befehl erlaubt sehr viel.** `bash -c '…'` speichert `bash`, `sudo -n …` speichert `sudo`, `env A=1 …` speichert `env`, `timeout 60 …` speichert `timeout 60`. Danach läuft in diesem Ordner jeder Befehl mit diesem Anfang ohne Rückfrage. Lesen Sie die Karte, bevor Sie die Schaltfläche drücken.
2. **Ohne `admin_users` kann jeder zugelassene Benutzer den Bot in einen beliebigen Ordner wechseln lassen.** `/cd PATH` wechselt den Ordner für alle Chats. Setzen Sie `admin_users`, wenn mehr als eine Person den Bot nutzt.
3. **Das Log enthält Passwörter.** `<home>/logs/hermes.log` speichert Befehle und ihre Ausgabe unverändert.
4. **`MEDIA:/path`-Zeilen aus Python Hermes funktionieren nicht.** Eine solche Zeile bleibt Text. Der Agent sendet Dateien mit `send_message`.

Wenn der Skill-Schutz einen Skill ablehnt, schreibt Hermes die Ablehnung in `<home>/failed-guards` und macht die Geheimnisse darin unkenntlich. `HERMES_REFUSAL_DIR` legt einen anderen Ordner fest.

---

[Inhalt](README.md) · Weiter: [Ehre und Lektionen](honor.md)
