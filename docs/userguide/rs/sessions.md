# Sesije i istorija

Na ovoj stranici je opisano kako da nastavite stari razgovor, sačuvate ga kao fajl, poništite izmene i održite dugačak razgovor brzim.

## Nastavak razgovora

Hermes čuva razgovor posle svakog koraka. Ako krug ne uspe ili ga zaustavite, završeni koraci ostaju.

| Komanda | Rezultat |
|---|---|
| `hermes-rs -c` | Otvara najnoviji razgovor |
| `hermes-rs --resume ID` | Otvara razgovor po ID-u ili po početku ID-a |
| `/resume`, `/sessions` | Prikazuje sačuvane razgovore |
| `/resume ID` | Otvara jedan od njih |

Agent može i da pretražuje tekst starih razgovora alatom `session_search`.

## Upravljanje tekućim razgovorom

| Komanda | Rezultat |
|---|---|
| `/new` | Započinje novi razgovor |
| `/reset` | Prazni tekući razgovor |
| `/retry` | Ponovo šalje poslednju poruku |
| `/title [NAME]` | Prikazuje ili menja naslov |
| `/history` | Prikazuje poruke |
| `/copy [N]` | Kopira odgovor |
| `/save`, `/load` | Čuva razgovor ili učitava sačuvani |

`/load` vraća aktivan cilj u pauziranom stanju.

## Poništavanje poruka i izmena u fajlovima

| Komanda | Rezultat |
|---|---|
| `/undo` | Uklanja poslednju razmenu poruka |
| `/redo` | Vraća je |
| `/rewind` | Vraća razgovor na poruku koju izaberete |
| `/rollback [N]` | Vraća fajlove koje su poslednji krugovi izmenili |
| `/diff [staged\|all] [--stat] [PATH]` | Prikazuje izmene u Gitu |

`/rollback` zna samo za izmene koje su napravili alati `write_file` i `patch`. Ne može da poništi ono što je uradila komanda u terminalu.

## Izvoz razgovora

`/export [PATH]` upisuje razgovor kao Markdown: tekst, razmišljanje, pozive alata i rezultate. Podrazumevani fajl je `<home>/exports/<session_id>.md`.

Pročitajte fajl pre nego što ga podelite. U njemu mogu da budu lozinke i privatni podaci.

## Kako da dugačak razgovor ostane brz

`/context` prikazuje koliko je popunjen prozor konteksta. Hermes sažima razgovor kada zahtev dostigne 100.000 tokena ili polovinu prozora modela, šta god je manje. Drugi model piše sažetak starih poruka. Ako to ne uspe, istorija se ne menja.

| Podešavanje u `config.yaml` | Rezultat |
|---|---|
| `session.compression_threshold_tokens: 60000` | Sažima ranije |
| `session.compression_threshold_tokens: 0` | Koristi samo ograničenje od polovine prozora |
| `session.compression_enabled: false` | Isključuje automatsko sažimanje |

`/compress` odmah sažima razgovor.

Možete da koristite i proksi billion-context. Ako `config.yaml` sadrži adresu `http://127.0.0.1:8787/bili/`, sažimanje obavlja proksi. Skripta za pokretanje pokreće `bili` ako on ne radi. Proksi nastavlja da radi i kada zatvorite Hermes.

## Trajna uputstva za agenta

Hermes čita pravila projekta iz fajlova `AGENTS.md`, `AGENTS.override.md`, `CLAUDE.md` i `.cursorrules`. `/init` pravi ili ažurira `AGENTS.md`.

`/memory` prikazuje šta agent pamti između razgovora. `hermes-rs memory setup` povezuje spoljni servis za memoriju.

## Gde se nalaze fajlovi

| Fajl | Sadržaj |
|---|---|
| `<home>/sessions/<session_id>.json` | Razgovor |
| `<home>/exports/` | Izvezeni razgovori |
| `<home>/images/` | Priložene slike |
| `<home>/logs/hermes.log` | Log |

**Log sadrži sve u izvornom obliku**: poruke, odgovore, komande i njihov izlaz. Lozinka u komandi tamo je vidljiva. Samo vlasnik fajla može da ga čita. Nikada ne prilažite ceo log uz javnu prijavu problema.

`logging.max_size_mb` određuje veličinu log fajla (podrazumevano 5), a `logging.backup_count` broj starih kopija (podrazumevano 3).

---

[Sadržaj](README.md) · Sledeće: [Planovi i ciljevi](plans-and-goals.md)
