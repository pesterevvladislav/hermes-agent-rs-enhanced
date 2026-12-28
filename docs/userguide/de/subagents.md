# Subagenten

Ein Subagent ist ein eigener Agent, der einen Teil der Arbeit erledigt. Diese Seite zeigt, wie Sie Subagenten starten, beobachten und korrigieren.

## Einen Subagenten starten

Bitten Sie einfach darum, zum Beispiel: „Prüfe die drei Module parallel mit Subagenten.“ Der Agent verwendet das Tool `delegate_task`. Er kann eine Aufgabe oder mehrere gleichzeitig starten.

Um selbst eine Hintergrundaufgabe zu starten, verwenden Sie `/background TEXT`.

Jeder Subagent kann eine eigene Rolle, ein eigenes Modell und ein eigenes Profil haben. Mit einem Profil erhält er die `SOUL.md` dieses Profils. Die `SOUL.md` des Hauptagenten erhält er nie. Ein Subagent kann keine eigenen Subagenten starten.

## Im Hintergrund arbeiten

Im Hintergrundmodus wartet der Hauptagent nicht. Wenn ein Subagent fertig ist, beginnt der Chat eine neue Runde mit dessen Ergebnis. Ist der Chat beschäftigt, wartet das Ergebnis.

Geplante Aufgaben, die API und `chat -q` haben keine spätere Runde. Dort wartet der Aufruf auf das Ergebnis.

## Subagenten beobachten

Ctrl+T öffnet die Liste. Enter öffnet das Fenster eines Subagenten mit seiner Aufgabe, seinen Überlegungen, Tool-Aufrufen und Antworten.

| Taste im Fenster | Ergebnis |
|---|---|
| Pfeiltasten, PageUp, PageDown, Mausrad | Blättern |
| Tab | Nächster Subagent |
| `e` | Die Aufgabe korrigieren |
| `x` | Den Subagenten stoppen |

`/agents` zeigt die Liste mit Sortierung, Filtern, Verlauf und Zeitleiste. Die Listen zeigen nur die Subagenten des geöffneten Chats. Wenn Sie den Chat verlassen, arbeiten seine Subagenten weiter. Sie sehen sie wieder, wenn Sie zurückkehren.

## Korrigieren oder stoppen

| Befehl | Ergebnis |
|---|---|
| `/steer ID TEXT` | Sendet eine Korrektur an einen Subagenten |
| `/stop ID` | Stoppt einen Subagenten |
| `/stop` | Stoppt die aktuelle Runde und alle Subagenten im Hintergrund |

Ctrl+C stoppt nur die aktuelle Runde. Die Subagenten im Hintergrund arbeiten weiter.

## Grenzen setzen

Standardmäßig gibt es keine Grenzen. Sie können sie in `config.yaml` festlegen:

| Einstellung | Grenze |
|---|---|
| `delegation.max_iterations` | Anzahl der Schritte |
| `delegation.child_timeout_seconds` | Zeit ohne Aktivität |

## Berechtigungen eines Subagenten

Ein Subagent kann Sie bei einem gefährlichen Befehl nicht fragen. Ein solcher Befehl läuft nur, wenn eine „Always Allow“-Regel ihn abdeckt. Siehe [Berechtigungen und Risiken](permissions.md).

## Wo die Ergebnisse liegen

Hermes speichert die Schritte in `<home>/subagents/<id>.jsonl`. Nur der Eigentümer kann diese Datei lesen. Nach einem Neustart des Programms kann der Agent einen fertigen Bericht mit dem Tool `subagents` lesen.

---

[Inhalt](README.md) · Weiter: [Telegram-Bot](telegram.md)
