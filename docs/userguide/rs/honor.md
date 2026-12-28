# Ugled i pouke

Ugled (Honor) je ocena koju dajete agentu. Niska ocena ograničava agenta, a svaka ozbiljna greška postaje zapisana pouka. Ugled je podrazumevano isključen.

## Uključivanje ugleda

Koristite `/honor on` u razgovoru ili upišite podešavanje u `config.yaml`:

```yaml
honor:
  enabled: true
  mode: observe
  lessons_dir: ~/lessons
```

| Režim | Rezultat |
|---|---|
| `observe` | Hermes samo broji poene i čuva pouke |
| `enforce` | Niska ocena uz to i ograničava agenta. Ovo je podrazumevani režim. |

## Kako da čitate ocenu

Ocena se kreće od −25 do +25. Jedna zvezdica je 5 poena. Prikazuje je linija iznad polja za unos:

```text
H +4  │  Honor −6 ★⯪
```

`Honor` je ocena ove sesije. Nova sesija počinje od 0. `H` je dugoročna ocena: medijana tri medijane, za projekat, za agenta i za nivo razmišljanja.

## Kako se ocena menja

Ugled dodeljujete samo vi. Agent ne može da ga zaradi sopstvenim proverama.

| Događaj | Poeni |
|---|---|
| Pošaljete `/honor +N` (N od 1 do 25) | +N |
| Vaša provera `! COMMAND` ranije nije prolazila, a prolazi posle izmene koja nije promenila nijedan test | +2 |
| Pošaljete `/honor -N` (N od 1 do 25) | −N |
| Izmena koju je napravio agent pokvarila je proveru koja je ranije prolazila | −5 |
| Zabranite ono što je agent uradio („nemoj to više nikada da radiš“) | −5 |
| Agent ponavlja isti neuspeli poziv bez ikakve promene | −1 |

Da biste povukli pogrešan `/honor -10`, pošaljite `/honor +10`.

## Šta donosi niska ocena

Ovi koraci važe samo u režimu `enforce`:

| Ocena | Rezultat |
|---|---|
| −5 | Agent vidi razloge |
| −10 | Agent mora da napiše pouke |
| −15 | Alati za fajlove se zatvaraju dok pouka ne bude napisana |
| −20 | Alati za fajlove ostaju zatvoreni i posle napisane pouke, sve dok ne podignete ocenu iznad −15 |
| −25 | Krug se zaustavlja i cilj se pauzira do `/goal resume` |

Terminal ostaje otvoren, pa agent i dalje može da traži uzrok. Ugled nikada ne menja odobrenja i pravila zaštite.

## Pouke

Posle kazne od 3 ili više poena agent piše pouku sa delovima `What:`, `Why:` i `Right:`. Linija `Match:` nije obavezna. Hermes proverava fajl i prikazuje pouku pre sličnog poziva.

| Komanda | Rezultat |
|---|---|
| `/honor` | Prikazuje ocene i razloge |
| `/honor on`, `/honor off` | Uključuje ili isključuje ugled i čuva podešavanje |
| `/study` | Prikazuje pouke |
| `/study quiz` | Ispituje agenta o jednoj pouci |

U Telegramu samo administrator može da menja ugled. Ako nijedan administrator nije postavljen, to može svaki korisnik iz `allowed_users`. U Telegramu `on` i `off` počinju da važe tek posle restarta bota.

## Gde se nalaze podaci

- Pouke: direktorijum `honor.lessons_dir`, podrazumevano `<home>/lessons`.
- Ocene: `<home>/honor.db`.
- Dnevnici: `honor-project.jsonl`, `honor-agent.jsonl`, `honor-effort.jsonl` i `honor-session.jsonl` u `/var/log/hermes-rs`. Napravite taj direktorijum i dozvolite svom korisniku da upisuje u njega. Bez tog direktorijuma linije čekaju u bazi podataka.

Agent radi pod vašim korisnikom. Ugled pomaže protiv grešaka, a ne protiv programa koji se namerno krije.

---

[Sadržaj](README.md) · Sledeće: [Komande](commands.md)
