# Planovi i ciljevi

Na ovoj stranici je opisano kako da odobrite plan pre nego što agent izmeni fajlove i kako da ga pustite da radi dok ne završi zadatak.

## Prvo napravite plan

```text
/plan Dodaj pretragu po naslovu sesije
```

Agent proučava zadatak i odgovara kontrolnom listom. Hermes je čuva u `.hermes/plans/<date>_<time>-<task>.md` u radnom direktorijumu. Zatim plan odobravate, vraćate na doradu ili odbijate. Odobreni plan postaje cilj i rad počinje.

| Komanda | Rezultat |
|---|---|
| `/plan use PATH` | Učitava postojeći plan |
| `/plan show` | Prikazuje tekući plan |
| `/progress` | Prikazuje procenat završenih stavki, tekuću stavku, poslednji pregled i cilj |
| `/sync` | Poredi plan sa stanjem u Gitu i ispravlja oznake |
| `/review [PATH]` | Traži od podagenta sa čistim kontekstom da proveri rad |

## Postavljanje cilja

Uz cilj agent nastavlja rad bez vaših poruka. Posle svakog kruga model proverava rezultat. Rad se završava kada je cilj ispunjen, kada ga nešto blokira ili kada se dostigne ograničenje broja krugova.

| Komanda | Rezultat |
|---|---|
| `/goal TEXT` | Postavlja cilj bez plana |
| `/goal status` | Prikazuje stanje |
| `/goal pause`, `/goal resume` | Zaustavlja rad i nastavlja ga |
| `/goal clear` | Uklanja cilj |
| `/goal add TEXT`, `/goal remove N` | Dodaje ili uklanja uslov cilja |
| `/goal subgoals` | Prikazuje uslove |

`goals.max_turns` određuje ograničenje: podrazumevano 20 krugova, najviše 255. Dok podagenti rade u pozadini, cilj čeka i ne troši krugove.

## Automatski pregled

Kada plan izgleda završeno, pregled počinje sam. Odgovor je `APPROVE` ili `REQUEST_CHANGES`. Agent dobija kritične i ozbiljne nalaze i ispravlja ih. Posle tri odbijanja cilj se pauzira. `/goal resume` daje još tri pokušaja.

## Šta agent ne može da radi tokom plana

Tokom `/plan` i `/sync` alati za fajlove su zatvoreni. Tokom `/plan` uz to i Linux kernel (Landlock) zaustavlja komande u terminalu koje prave, menjaju, preimenuju ili brišu fajlove. Zato tamo ne rade kompajliranje i `cargo test`.

Za Landlock je potreban Linux 6.2 ili noviji. Na starijem kernelu, kao i uz Docker, SSH ili terminal u oblaku, Hermes odbija takve komande.

Zaštita **ne** obuhvata:

- dozvole i vremena fajlova;
- mrežu;
- Unix sokete, na primer `docker.sock`;
- alate MCP servera;
- podagente u pozadini koji su pokrenuti pre plana.

Tokom `/sync` i `/review` komande u terminalu mogu da upisuju u fajlove. To zabranjuje samo uputstvo koje model dobija.

## Zaustavljanje pre nego što se kvota potroši

Uz pretplatu na Claude ili Codex Hermes prati petočasovnu kvotu i zaustavlja se na vreme, tako da se nijedan korak ne izgubi.

```yaml
limits:
  warn_at: 10
  stop_at: 6
```

| Podešavanje | Šta se dešava kada preostane taj procenat |
|---|---|
| `warn_at` | Novi podagenti se ne pokreću |
| `stop_at` | Rad se zaustavlja i stanje se čuva |

Vrednost `0` isključuje to ograničenje. Kada se dostigne `stop_at`, dešava se sledeće:

1. Hermes zaustavlja sve podagente i upisuje stanje u fajl plana ovog razgovora.
2. Agent dovršava svoje beleške u tom fajlu. Ništa drugo ne može da radi.
3. Hermes prikazuje putanju fajla u terminalu i u Telegramu.
4. Cilj je pauziran dok ga ne nastavite. Ograničenje prestaje kada se kvota resetuje.

Fajl plana je poslednji `.md` fajl koji je razgovor izmenio u `docs/tasks` ili `docs/plans`. Ako takav fajl ne postoji, Hermes koristi `<home>/plans/<chat>.md`.

---

[Sadržaj](README.md) · Sledeće: [Podagenti](subagents.md)
