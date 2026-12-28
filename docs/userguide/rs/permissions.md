# Dozvole i rizici

Hermes pokreće komande na vašem računaru. Ova stranica objašnjava kada vas prethodno pita, šta dozvoljava svako dugme i koji rizici ostaju.

## Kada Hermes pita

Pre nego što pokrene opasnu komandu, Hermes prikazuje tu komandu i razlog. U Telegramu pitanje čeka 5 minuta, a zatim se komanda odbija. `approval.timeout` određuje to vreme u sekundama. U terminalu pitanje nema vremensko ograničenje.

Podagenti, zakazani zadaci, `chat -q` i API ne mogu da pitaju. Tamo se opasna komanda izvršava samo ako je pokriva pravilo „Always Allow“.

> **Ovo nije izolovano okruženje (sandbox).** Hermes poredi komandu sa listom obrazaca. Komanda koja ne odgovara nijednom obrascu izvršava se bez pitanja. Da biste izolovali agenta, pokrenite ga u kontejneru ili pod zasebnim korisnikom.

## Šta dozvoljava svaki izbor

| Izbor | Šta dozvoljava | Koliko dugo |
|---|---|---|
| Allow Session | Tačno ovu komandu | U Telegramu do `/new`, u terminalu dok ne zatvorite program |
| Always Allow | Sve komande sa istim početkom u ovom direktorijumu | Trajno, i posle restarta |
| `/yolo` | Sve komande bez pitanja, osim zabranjenih | U Telegramu do `/new` ili do restarta, u terminalu dok ne zatvorite program |

## Kako radi Always Allow

Pravilo čine direktorijum i početak komande. Kartica prikazuje šta će Hermes zapamtiti, na primer `Always Allow: rm in /home/user/work/x`.

| Vaša komanda | Šta Hermes pamti |
|---|---|
| `git push origin main` | `git push` |
| `docker logs web` | `docker logs` |
| `rm -rf /tmp/build` | `rm` |

- Pravilo važi samo u ovom direktorijumu, a ne i u njegovim poddirektorijumima.
- Hermes poredi cele reči: `rm` dozvoljava `rm x`, ali ne i `rmdir x`.
- Ako linija sadrži više komandi, za svaku od njih potrebno je pravilo.
- Za liniju sa preusmeravanjem (`>`) ili supstitucijom (`$(…)`) Hermes uvek pita.
- Skripta alata `execute_code` ne može da dobije trajno pravilo.
- Podagenti, zakazani zadaci, `chat -q` i API koriste ista pravila.

## Ukidanje pravila

Pravila se nalaze u `<home>/approval_allow.yaml`. Obrišite liniju sa pravilom.

`approval.allow_permanent: false` uklanja dugme „Always Allow“. Pravila u fajlu i dalje važe.

## Zabrana komande

Dodajte obrazac u `approval.deny` u `config.yaml`. `*` zamenjuje bilo koji tekst, a `?` zamenjuje jedan znak:

```yaml
approval:
  deny:
    - "git push --force*"
```

Ova pravila i ugrađene zabrane imaju prednost nad „Always Allow“ i `/yolo`.

## Poznati rizici

1. **„Always Allow“ za komandu koja pokreće drugu komandu daje veoma široku dozvolu.** `bash -c '…'` pamti se kao `bash`, `sudo -n …` kao `sudo`, `env A=1 …` kao `env`, a `timeout 60 …` kao `timeout 60`. Posle toga se svaka komanda sa tim početkom izvršava u direktorijumu bez pitanja. Pročitajte karticu pre nego što pritisnete dugme.
2. **Bez `admin_users` svaki dozvoljeni korisnik bota može da ga prebaci u bilo koji direktorijum.** `/cd PATH` menja direktorijum za sve razgovore. Postavite `admin_users` kada bota koristi više od jedne osobe.
3. **Log sadrži lozinke.** `<home>/logs/hermes.log` čuva komande i njihov izlaz u izvornom obliku.
4. **Linije `MEDIA:/path` iz Python Hermesa ne rade.** Takva linija ostaje običan tekst. Agent šalje fajlove alatom `send_message`.

Ako zaštita za veštine odbije neku veštinu, Hermes upisuje odbijanje u `<home>/failed-guards` i u tom zapisu sakriva tajne podatke. `HERMES_REFUSAL_DIR` postavlja drugi direktorijum.

---

[Sadržaj](README.md) · Sledeće: [Ugled i pouke](honor.md)
