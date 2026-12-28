# Ehre und Lektionen

Ehre (Honor) ist ein Punktestand, den Sie dem Agenten geben. Ein niedriger Stand schränkt den Agenten ein, und aus jedem schweren Fehler wird eine schriftliche Lektion. Standardmäßig ist die Ehre ausgeschaltet.

## Die Ehre einschalten

Verwenden Sie `/honor on` im Chat, oder tragen Sie die Einstellung in `config.yaml` ein:

```yaml
honor:
  enabled: true
  mode: observe
  lessons_dir: ~/lessons
```

| Modus | Ergebnis |
|---|---|
| `observe` | Hermes zählt nur die Punkte und bewahrt die Lektionen auf |
| `enforce` | Ein niedriger Stand schränkt den Agenten zusätzlich ein. Das ist der Standardmodus. |

## Den Punktestand lesen

Der Stand reicht von −25 bis +25. Ein Stern steht für 5 Punkte. Die Zeile über dem Eingabefeld zeigt ihn:

```text
H +4  │  Honor −6 ★⯪
```

`Honor` ist der Stand dieser Sitzung. Eine neue Sitzung beginnt bei 0. `H` ist der langfristige Stand: der Median aus drei Medianen, je einem für das Projekt, für den Agenten und für den Denkaufwand.

## Wie sich der Punktestand ändert

Nur Sie vergeben Ehre. Der Agent kann sie nicht mit eigenen Prüfungen verdienen.

| Ereignis | Punkte |
|---|---|
| Sie senden `/honor +N` (N von 1 bis 25) | +N |
| Ihre Prüfung `! COMMAND` schlug vorher fehl und gelingt nach einer Änderung, die keinen Test verändert hat | +2 |
| Sie senden `/honor -N` (N von 1 bis 25) | −N |
| Nach einer Änderung des Agenten schlägt eine Prüfung fehl, die vorher gelang | −5 |
| Sie verbieten, was der Agent getan hat („Mach das nie wieder“) | −5 |
| Der Agent wiederholt denselben fehlgeschlagenen Aufruf unverändert | −1 |

Um ein falsches `/honor -10` zurückzunehmen, senden Sie `/honor +10`.

## Was ein niedriger Punktestand bewirkt

Diese Stufen wirken nur im Modus `enforce`:

| Stand | Ergebnis |
|---|---|
| −5 | Der Agent sieht die Gründe |
| −10 | Der Agent muss die Lektionen schreiben |
| −15 | Die Datei-Tools sind gesperrt, bis die Lektion geschrieben ist |
| −20 | Die Datei-Tools bleiben gesperrt, bis Sie außerdem den Stand über −15 anheben |
| −25 | Die Runde stoppt, und das Ziel pausiert bis `/goal resume` |

Das Terminal bleibt offen, damit der Agent weiter nach der Ursache suchen kann. Die Ehre ändert nie die Freigaben und die Schutzregeln.

## Lektionen

Nach einem Abzug von 3 oder mehr Punkten schreibt der Agent eine Lektion mit den Teilen `What:`, `Why:` und `Right:`. Die Zeile `Match:` ist optional. Hermes prüft die Datei und zeigt die Lektion vor einem ähnlichen Aufruf.

| Befehl | Ergebnis |
|---|---|
| `/honor` | Zeigt die Punktestände und die Gründe |
| `/honor on`, `/honor off` | Schaltet die Ehre ein oder aus und speichert die Einstellung |
| `/study` | Zeigt die Lektionen |
| `/study quiz` | Fragt den Agenten zu einer Lektion ab |

In Telegram kann nur ein Admin die Ehre ändern. Ist kein Admin festgelegt, kann es jeder Benutzer aus `allowed_users`. In Telegram wirken `on` und `off` erst nach einem Neustart des Bots.

## Wo die Daten liegen

- Lektionen: der Ordner `honor.lessons_dir`, standardmäßig `<home>/lessons`.
- Punktestände: `<home>/honor.db`.
- Journale: `honor-project.jsonl`, `honor-agent.jsonl`, `honor-effort.jsonl` und `honor-session.jsonl` in `/var/log/hermes-rs`. Legen Sie diesen Ordner an und geben Sie Ihrem Benutzer Schreibrechte. Ohne den Ordner warten die Zeilen in der Datenbank.

Der Agent läuft unter Ihrem Benutzer. Die Ehre hilft gegen Fehler, nicht gegen ein Programm, das sich absichtlich versteckt.

---

[Inhalt](README.md) · Weiter: [Befehle](commands.md)
