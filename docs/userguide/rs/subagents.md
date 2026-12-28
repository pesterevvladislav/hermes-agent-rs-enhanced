# Podagenti

Podagent je zaseban agent koji obavlja jedan deo posla. Na ovoj stranici je opisano kako da pokrenete podagente, pratite ih i usmeravate.

## Pokretanje podagenta

Zatražite to običnim rečima, na primer: „Proveri ova tri modula paralelno pomoću podagenata.“ Agent koristi alat `delegate_task`. Može da pokrene jedan zadatak ili više njih istovremeno.

Da biste sami pokrenuli zadatak u pozadini, koristite `/background TEXT`.

Svaki podagent može da ima svoju ulogu, model i profil. Uz profil dobija `SOUL.md` tog profila. Nikada ne dobija `SOUL.md` glavnog agenta. Podagent ne može da pokreće sopstvene podagente.

## Rad u pozadini

U pozadinskom režimu glavni agent ne čeka. Kada podagent završi, razgovor započinje novi krug sa njegovim rezultatom. Ako je razgovor zauzet, rezultat čeka.

Zakazani zadaci, API i `chat -q` nemaju naredni krug. Tamo poziv čeka rezultat.

## Praćenje podagenata

Ctrl+T otvara listu. Enter otvara prozor jednog podagenta sa njegovim zadatkom, razmišljanjem, pozivima alata i odgovorima.

| Taster u prozoru | Rezultat |
|---|---|
| Strelice, PageUp, PageDown, točkić miša | Pomeranje sadržaja |
| Tab | Sledeći podagent |
| `e` | Ispravka zadatka |
| `x` | Zaustavljanje podagenta |

`/agents` prikazuje listu sa sortiranjem, filterima, istorijom i vremenskom linijom. Liste prikazuju samo podagente otvorenog razgovora. Ako napustite razgovor, njegovi podagenti nastavljaju rad i ponovo ih vidite kada se vratite.

## Usmeravanje i zaustavljanje

| Komanda | Rezultat |
|---|---|
| `/steer ID TEXT` | Šalje ispravku jednom podagentu |
| `/stop ID` | Zaustavlja jednog podagenta |
| `/stop` | Zaustavlja tekući krug i sve podagente u pozadini |

Ctrl+C zaustavlja samo tekući krug. Podagenti u pozadini nastavljaju rad.

## Postavljanje ograničenja

Podrazumevano nema ograničenja. Možete da ih postavite u `config.yaml`:

| Podešavanje | Ograničenje |
|---|---|
| `delegation.max_iterations` | Broj koraka |
| `delegation.child_timeout_seconds` | Vreme bez aktivnosti |

## Dozvole podagenta

Podagent ne može da vas pita za opasnu komandu. Takva komanda se izvršava samo ako je pokriva pravilo „Always Allow“. Pogledajte [Dozvole i rizike](permissions.md).

## Gde se nalaze rezultati

Hermes čuva korake u `<home>/subagents/<id>.jsonl`. Samo vlasnik može da čita ovaj fajl. Posle restarta programa agent može da pročita završen izveštaj alatom `subagents`.

---

[Sadržaj](README.md) · Sledeće: [Telegram bot](telegram.md)
