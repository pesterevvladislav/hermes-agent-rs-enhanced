# Instalacija

Na ovoj stranici je opisano kako da kompajlirate Hermes, započnete prvi razgovor i odvojite podešavanja od Python Hermesa.

## Instalacija jednom komandom

Instalacionom programu nisu potrebna administratorska prava. On dodaje komandu `hermes-rs` za trenutnog korisnika i čuva podešavanja u `~/.hermes-rs`.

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

Otvorite novi terminal. Zatim povežite model i pokrenite agenta:

```bash
hermes-rs setup
hermes-rs
```

Sledeća dva odeljka su vam potrebna samo ako kompajlirate program iz izvornog koda.

## Kompajliranje i pokretanje

Potrebni su vam Git, Rust i Cargo. Pokrenite ove komande u korenskom direktorijumu repozitorijuma:

```bash
cargo build -p hermes-cli
scripts/hermes setup
scripts/hermes
```

`setup` traži model i ključ. Ključ se ne vidi dok ga kucate.

U razgovoru izaberite model i zadajte zadatak:

```text
/model
Pronađi ulaznu tačku CLI-ja i objasni kako zahtev stiže do modela.
```

Za jedan zadatak iz skripte koristite `chat -q`:

```bash
scripts/hermes chat -q "Show which files are changed in Git"
```

## Pravljenje komande hermes-rs

Na ostalim stranicama koristi se kratko ime `hermes-rs`. Dodajte `~/.local/bin` u `PATH`, a zatim jednom napravite link:

```bash
mkdir -p "$HOME/.local/bin"
ln -s "$PWD/scripts/hermes" "$HOME/.local/bin/hermes-rs"
hermes-rs
```

Skripta pokreće noviju od dve kompajlirane verzije: `target/debug/hermes` ili `target/release/hermes`. Kad izmenite izvorni kod, ponovo kompajlirajte program. `HERMES_USE_CARGO=1 hermes-rs` uvek pokreće program pomoću alata Cargo.

## Upotreba uporedo sa Python Hermesom

Ova dva programa ne dele podešavanja:

| Program | Direktorijum sa podešavanjima |
|---|---|
| Python `hermes` | `~/.hermes` |
| `hermes-rs` | `~/.hermes-rs` |

Svaki direktorijum ima svoj `config.yaml` i `.env`. Promenljiva `HERMES_HOME` bira drugi direktorijum. U ovom uputstvu `<home>` označava direktorijum koji je u upotrebi.

Ako binarni fajl pokrenete direktno, bez skripte, on koristi `~/.hermes`. Postavite `HERMES_HOME` da bi podešavanja ostala odvojena.

## Korišćenje profila

Profil je zaseban skup podešavanja u `<home>/profiles/<name>`. Izaberite ga opcijom `-p`:

```bash
hermes-rs -p work
```

Skripta za pokretanje prepoznaje i dva imena linkova. Ona biraju profile `master-codex` i `master-opencode`:

```bash
ln -s "$PWD/scripts/hermes" "$HOME/.local/bin/hermes-rs-codex"
ln -s "$PWD/scripts/hermes" "$HOME/.local/bin/hermes-rs-opencode"
```

Ako kopirate profil iz Python Hermesa, proverite prijavu, hukove i pravila odobravanja. Profil za OpenCode Console može da koristi Responses API i `key_cmd`, komandu koja ispisuje pristupni token. Tada pravila radnog prostora na servisu Console važe za svaki poziv alata i mogu da ga blokiraju.

## Kompajliranje release verzije

```bash
cargo build --release -p hermes-cli
```

Fajl je `target/release/hermes`. Možete da ga kopirate na drugi računar sa istim sistemom i istim tipom procesora.

## Pokretanje u Dockeru

`Dockerfile` iz ovog repozitorijuma kompajlira program i čuva sve podatke u `/data`. Montirajte tamo trajni volumen. Kontejner radi pod korisnikom `hermes`, a ne kao root.

## Instaliranje verzije Lumio Research

Ovaj projekat je zasnovan na portu koji je napravio Lumio Research. Njihove verzije su starije ili imaju drugačije funkcije od ovog repozitorijuma.

Instalater prepoznaje vaš sistem i procesor:

```bash
curl -fsSL https://raw.githubusercontent.com/Lumio-Research/hermes-agent-rs/main/scripts/install.sh | bash
```

Cargo može da kompajlira isti projekat iz Git repozitorijuma:

```bash
cargo install --git https://github.com/Lumio-Research/hermes-agent-rs hermes-cli --locked
```

Postoje i [gotovi fajlovi](https://github.com/Lumio-Research/hermes-agent-rs/releases) i Docker slika `ghcr.io/lumio-research/hermes-agent-rs`. Ta slika čuva podatke u `/root/.hermes`.

---

[Sadržaj](README.md) · Sledeće: [Modeli i prijava](models.md)
