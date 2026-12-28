# Komande

Na ovoj stranici su navedene komande programa i komande razgovora. `hermes-rs --help` i `/help` prikazuju iste informacije za vašu verziju.

## Komande programa

Pišite ih posle `hermes-rs`.

### Razgovor i zadaci

| Komanda | Namena |
|---|---|
| bez komande | Otvara razgovor |
| `chat -q "TEXT"` | Izvršava jedan zahtev i završava rad |
| `send` | Šalje poruku u Telegram |
| `cron` | Pokreće zadatke po rasporedu: `list`, `create`, `delete`, `pause`, `resume`, `run`, `history` |
| `sessions` | Prikazuje, izvozi, preimenuje i briše sačuvane razgovore |

### Podešavanje

| Komanda | Namena |
|---|---|
| `setup` | Pokreće čarobnjak za podešavanje |
| `auth` | Prijavljuje i odjavljuje: `login`, `login-key`, `import`, `logout`, `status` |
| `model` | Prikazuje modele sa načinom pristupa i cenom |
| `config` | Prikazuje, proverava i menja podešavanja |
| `profile` | Prikazuje i pravi profile i prelazi sa jednog na drugi |
| `memory` | Povezuje servis za memoriju: `setup`, `status`, `off` |

### Alati i proširenja

| Komanda | Namena |
|---|---|
| `tools` | Uključuje i isključuje alate |
| `skills` | Pronalazi, instalira i proverava veštine |
| `plugins` | Instalira i ažurira dodatke |
| `mcp` | Upravlja MCP serverima |

### Serveri

| Komanda | Namena |
|---|---|
| `gateway` | Pokreće, zaustavlja i restartuje bota za mesindžere |
| `serve` | Pokreće HTTP API sa gejtvejem i rasporedom |
| `acp` | Povezuje editor |
| `cloud` | Pokreće agente u oblaku |

### Održavanje

| Komanda | Namena |
|---|---|
| `doctor` | Pronalazi probleme u podešavanju |
| `status` | Prikazuje stanje |
| `logs` | Prikazuje log, a `-f` ga prati |
| `backup`, `import` | Čuva podešavanja i vraća ih |
| `update`, `version`, `uninstall` | Ažurira program, prikazuje verziju, uklanja program |
| `completion` | Ispisuje skriptu za dopunjavanje komandi u vašoj školjci |

### Zajedničke opcije

| Opcija | Namena |
|---|---|
| `-c`, `--continue` | Otvara najnoviji razgovor |
| `--resume ID` | Otvara razgovor po ID-u |
| `-m MODEL` | Bira model |
| `-p NAME` | Bira profil |
| `-v` | Prikazuje više detalja |
| `--fullscreen` | Koristi režim preko celog ekrana |

## Komande razgovora

Otkucajte `/` da biste videli listu. Enter pokreće označenu komandu.

### Razgovor i istorija

| Komanda | Namena |
|---|---|
| `/new`, `/clear` | Započinje novi razgovor. U Telegramu `/clear` prazni tekući razgovor, kao i `/reset` |
| `/reset` | Prazni tekući razgovor |
| `/retry` | Ponovo šalje poslednju poruku |
| `/undo`, `/redo`, `/rewind` | Vraća se unazad i ide unapred kroz poruke |
| `/resume [ID]`, `/sessions` | Otvara sačuvani razgovor |
| `/save`, `/load`, `/export [PATH]` | Čuva, učitava i izvozi razgovor |
| `/title`, `/history`, `/copy [N]` | Naslov, poruke, kopija odgovora |

### Upravljanje radom

| Komanda | Namena |
|---|---|
| `/stop [ID]` | Zaustavlja rad ili jednog podagenta |
| `/steer [ID] TEXT` | Usmerava agenta ili jednog podagenta tokom rada |
| `/queue TEXT` | Šalje tekst posle tekućeg kruga |
| `/background TEXT` | Pokreće zadatak u pozadini |
| `/agents` | Prikazuje podagente |
| `/restart` | Restartuje program sa istim razgovorom |

### Planovi, ciljevi i ugled

| Komanda | Namena |
|---|---|
| `/plan`, `/sync`, `/review`, `/progress` | Radi sa [planom](plans-and-goals.md) |
| `/goal` | Radi sa [ciljem](plans-and-goals.md#postavljanje-cilja) |
| `/honor`, `/score`, `/study` | Prikazuje i menja [ocenu i pouke](honor.md). `/score` je isto što i `/honor` |

### Fajlovi i slike

| Komanda | Namena |
|---|---|
| `/cd [PATH]` | Prikazuje ili menja radni direktorijum |
| `/diff` | Prikazuje izmene u Gitu |
| `/rollback [N]` | Vraća fajlove iz poslednjih krugova |
| `/paste`, `/image PATH` | Prilaže sliku |
| `/init [NOTES]` | Piše `AGENTS.md` |

### Model i kontekst

| Komanda | Namena |
|---|---|
| `/model [NAME]` | Prikazuje ili menja model |
| `/reasoning` | Sakriva ili prikazuje razmišljanje |
| `/usage` | Prikazuje tokene, cenu i kvotu |
| `/context`, `/compress` | Prikazuje kontekst ili ga sažima |
| `/memory` | Prikazuje memoriju agenta |
| `/personality` | Prikazuje ili menja ličnost |

### Podešavanja i alati

| Komanda | Namena |
|---|---|
| `/config` | Prikazuje ili menja podešavanja |
| `/tools`, `/skills`, `/plugins`, `/mcp` | Prikazuje šta je povezano |
| `/reload_mcp` | Ponovo čita MCP servere iz podešavanja |
| `/verbose` | Sakriva ili prikazuje linije alata |
| `/yolo` | Isključuje ili uključuje pitanja o opasnim komandama |
| `/policy` | Upravlja politikama. Potreban je `HERMES_POLICY_ADMIN_TOKEN`. |
| `/status`, `/help`, `/quit` | Stanje, pomoć, izlaz |

---

[Sadržaj](README.md) · Sledeće: [Integracije](integrations.md)
