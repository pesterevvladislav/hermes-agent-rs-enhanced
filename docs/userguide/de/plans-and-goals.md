# Pläne und Ziele

Diese Seite zeigt, wie Sie einen Plan freigeben, bevor der Agent Dateien ändert, und wie Sie ihn arbeiten lassen, bis die Aufgabe erledigt ist.

## Zuerst einen Plan erstellen

```text
/plan Füge eine Suche nach dem Titel der Sitzung hinzu
```

Der Agent untersucht die Aufgabe und antwortet mit einer Checkliste. Hermes speichert sie in `.hermes/plans/<date>_<time>-<task>.md` im Arbeitsordner. Danach geben Sie den Plan frei, schicken ihn zurück oder lehnen ihn ab. Ein freigegebener Plan wird zum Ziel, und die Arbeit beginnt.

| Befehl | Ergebnis |
|---|---|
| `/plan use PATH` | Lädt einen vorhandenen Plan |
| `/plan show` | Zeigt den aktuellen Plan |
| `/progress` | Zeigt den Prozentsatz der erledigten Punkte, den aktuellen Punkt, das letzte Review und das Ziel |
| `/sync` | Vergleicht den Plan mit Git und korrigiert die Häkchen |
| `/review [PATH]` | Lässt einen Subagenten mit leerem Kontext die Arbeit prüfen |

## Ein Ziel setzen

Mit einem Ziel arbeitet der Agent ohne Ihre Nachrichten weiter. Nach jeder Runde prüft ein Modell das Ergebnis. Die Arbeit endet, wenn das Ziel erreicht ist, etwas sie blockiert oder die Höchstzahl der Runden erreicht ist.

| Befehl | Ergebnis |
|---|---|
| `/goal TEXT` | Setzt ein Ziel ohne Plan |
| `/goal status` | Zeigt den Stand |
| `/goal pause`, `/goal resume` | Hält die Arbeit an und setzt sie fort |
| `/goal clear` | Entfernt das Ziel |
| `/goal add TEXT`, `/goal remove N` | Fügt eine Bedingung des Ziels hinzu oder entfernt sie |
| `/goal subgoals` | Zeigt die Bedingungen |

`goals.max_turns` legt die Höchstzahl fest: standardmäßig 20 Runden, maximal 255. Solange Subagenten im Hintergrund arbeiten, wartet das Ziel und verbraucht keine Runden.

## Automatisches Review

Wenn ein Plan fertig aussieht, startet das Review von selbst. Es antwortet mit `APPROVE` oder `REQUEST_CHANGES`. Der Agent erhält die kritischen und die schwerwiegenden Befunde und behebt sie. Nach drei Ablehnungen pausiert das Ziel. `/goal resume` gibt drei weitere Versuche.

## Was der Agent während eines Plans nicht tun kann

Während `/plan` und `/sync` sind die Datei-Tools gesperrt. Während `/plan` blockiert außerdem der Linux-Kernel (Landlock) Terminalbefehle, die Dateien anlegen, ändern, umbenennen oder löschen. Deshalb laufen Builds und `cargo test` dort nicht.

Landlock braucht Linux 6.2 oder neuer. Auf einem älteren Kernel und mit einem Docker-, SSH- oder Cloud-Terminal lehnt Hermes solche Befehle ab.

Der Schutz umfasst **nicht**:

- Berechtigungen und Zeitstempel von Dateien;
- das Netzwerk;
- Unix-Sockets, zum Beispiel `docker.sock`;
- Tools von MCP-Servern;
- Subagenten im Hintergrund, die vor dem Plan gestartet sind.

Während `/sync` und `/review` können Terminalbefehle Dateien schreiben. Nur die Anweisung an das Modell verbietet das.

## Anhalten, bevor das Kontingent aufgebraucht ist

Mit einem Claude- oder Codex-Abo überwacht Hermes das 5-Stunden-Kontingent und hält rechtzeitig an, damit kein Schritt verloren geht.

```yaml
limits:
  warn_at: 10
  stop_at: 6
```

| Einstellung | Wenn dieser Prozentsatz übrig ist |
|---|---|
| `warn_at` | Es startet kein neuer Subagent |
| `stop_at` | Die Arbeit stoppt, und der Stand wird gespeichert |

Der Wert `0` schaltet diese Grenze aus. Bei `stop_at` geschieht Folgendes:

1. Hermes stoppt alle Subagenten und schreibt den Stand in die Plandatei des Chats.
2. Der Agent schreibt seine Notizen in dieser Datei zu Ende. Etwas anderes kann er nicht tun.
3. Hermes zeigt den Pfad der Datei im Terminal und in Telegram.
4. Das Ziel pausiert, bis Sie es fortsetzen. Die Einschränkung endet, wenn das Kontingent zurückgesetzt wird.

Die Plandatei ist die letzte `.md`-Datei, die der Chat in `docs/tasks` oder `docs/plans` geändert hat. Gibt es keine, verwendet Hermes `<home>/plans/<chat>.md`.

---

[Inhalt](README.md) · Weiter: [Subagenten](subagents.md)
