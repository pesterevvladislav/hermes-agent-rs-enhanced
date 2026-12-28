# Installation

Diese Seite zeigt, wie Sie Hermes bauen, den ersten Chat starten und die Einstellungen von Python Hermes getrennt halten.

## Mit einem Befehl installieren

Das Installationsprogramm braucht keine Administratorrechte. Es legt den Befehl `hermes-rs` für den aktuellen Benutzer an und speichert die Einstellungen in `~/.hermes-rs`.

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

Öffnen Sie ein neues Terminal. Verbinden Sie dann ein Modell und starten Sie den Agenten:

```bash
hermes-rs setup
hermes-rs
```

Die nächsten zwei Abschnitte brauchen Sie nur, wenn Sie das Programm aus dem Quellcode bauen.

## Bauen und starten

Sie brauchen Git, Rust und Cargo. Führen Sie diese Befehle im Stammordner des Repositorys aus:

```bash
cargo build -p hermes-cli
scripts/hermes setup
scripts/hermes
```

`setup` fragt nach einem Modell und einem Schlüssel. Während Sie den Schlüssel eingeben, bleibt er verborgen.

Wählen Sie im Chat ein Modell und geben Sie eine Aufgabe ein:

```text
/model
Finde den Einstiegspunkt der CLI und erkläre, wie eine Anfrage zum Modell gelangt.
```

Für eine einzelne Aufgabe aus einem Skript verwenden Sie `chat -q`:

```bash
scripts/hermes chat -q "Show which files are changed in Git"
```

## Den Befehl hermes-rs anlegen

Die anderen Seiten verwenden den Kurznamen `hermes-rs`. Nehmen Sie `~/.local/bin` in Ihren `PATH` auf und legen Sie dann einmalig den Link an:

```bash
mkdir -p "$HOME/.local/bin"
ln -s "$PWD/scripts/hermes" "$HOME/.local/bin/hermes-rs"
hermes-rs
```

Das Skript startet den neueren der beiden Builds, `target/debug/hermes` oder `target/release/hermes`. Wenn Sie den Quellcode ändern, bauen Sie das Programm neu. `HERMES_USE_CARGO=1 hermes-rs` startet immer über Cargo.

## Neben Python Hermes verwenden

Die beiden Programme teilen sich keine Einstellungen:

| Programm | Ordner mit den Einstellungen |
|---|---|
| Python `hermes` | `~/.hermes` |
| `hermes-rs` | `~/.hermes-rs` |

Jeder Ordner hat eine eigene `config.yaml` und eine eigene `.env`. Mit der Variablen `HERMES_HOME` wählen Sie einen anderen Ordner. In diesem Handbuch steht `<home>` für den Ordner, der gerade verwendet wird.

Wenn Sie die Programmdatei direkt starten, also ohne das Skript, verwendet sie `~/.hermes`. Setzen Sie `HERMES_HOME`, um die Einstellungen getrennt zu halten.

## Profile verwenden

Ein Profil ist ein eigener Satz von Einstellungen in `<home>/profiles/<name>`. Sie wählen es mit `-p`:

```bash
hermes-rs -p work
```

Das Startskript kennt außerdem zwei Linknamen. Sie wählen die Profile `master-codex` und `master-opencode`:

```bash
ln -s "$PWD/scripts/hermes" "$HOME/.local/bin/hermes-rs-codex"
ln -s "$PWD/scripts/hermes" "$HOME/.local/bin/hermes-rs-opencode"
```

Wenn Sie ein Profil aus Python Hermes kopieren, prüfen Sie die Anmeldung, die Hooks und die Freigaberegeln. Ein Profil für die OpenCode Console kann die Responses API und `key_cmd` verwenden, einen Befehl, der das Zugriffstoken ausgibt. Dann gelten die Regeln des Console-Workspace für jeden Tool-Aufruf und können ihn blockieren.

## Eine Release-Version bauen

```bash
cargo build --release -p hermes-cli
```

Die Datei heißt `target/release/hermes`. Sie können sie auf einen anderen Computer mit demselben System und demselben Prozessortyp kopieren.

## In Docker ausführen

Das `Dockerfile` dieses Repositorys baut das Programm und legt alle Daten in `/data` ab. Binden Sie dort ein dauerhaftes Volume ein. Der Container läuft unter dem Benutzer `hermes`, nicht als root.

## Einen Build von Lumio Research installieren

Dieses Projekt basiert auf der Portierung von Lumio Research. Deren Builds sind älter oder haben andere Funktionen als dieses Repository.

Das Installationsskript erkennt Ihr System und Ihren Prozessor:

```bash
curl -fsSL https://raw.githubusercontent.com/Lumio-Research/hermes-agent-rs/main/scripts/install.sh | bash
```

Cargo kann dasselbe Projekt aus Git bauen:

```bash
cargo install --git https://github.com/Lumio-Research/hermes-agent-rs hermes-cli --locked
```

Außerdem gibt es [fertige Dateien](https://github.com/Lumio-Research/hermes-agent-rs/releases) und das Docker-Image `ghcr.io/lumio-research/hermes-agent-rs`. Dieses Image legt seine Daten in `/root/.hermes` ab.

---

[Inhalt](README.md) · Weiter: [Modelle und Anmeldung](models.md)
