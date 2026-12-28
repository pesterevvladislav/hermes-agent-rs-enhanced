# Telegram bot

Na ovoj stranici je opisano kako da povežete sopstvenog bota, izaberete ko sme da ga koristi i zadajete zadatke sa telefona.

## Podešavanje bota

1. Napravite bota pomoću [@BotFather](https://t.me/BotFather) i kopirajte njegov token.
2. Sačuvajte token: `hermes-rs auth login telegram`.
3. Dodajte svoj brojčani Telegram ID u `<home>/config.yaml`:

```yaml
platforms:
  telegram:
    enabled: true
    allowed_users: ["YOUR_TELEGRAM_ID"]
    admin_users: ["YOUR_TELEGRAM_ID"]
    home_channel: "YOUR_TELEGRAM_ID"
```

4. Pokrenite bota:

```bash
hermes-rs gateway start
```

Da bi bot radio sa drugim modelom, koristite `hermes-rs gateway -m MODEL start`.

`home_channel` je vaš razgovor. Agent tamo piše kada od njega zatražite poruku u Telegramu. Promenljiva `TELEGRAM_HOME_CHANNEL` radi isto.

## Ko sme da koristi bota

Bot odgovara samo korisnicima iz `allowed_users` i `admin_users`. Ovo pravilo važi u privatnim razgovorima, u grupama i za dugmad za odobravanje. Poruke drugih ljudi bot odbacuje, a razlog upisuje u log.

**Postavite `admin_users` kada bota koristi više od jedne osobe.** Bez toga svaki dozvoljeni korisnik može da promeni radni direktorijum za sve razgovore.

Uz `platforms.telegram.unauthorized_dm_behavior: pair` nepoznata osoba dobija uputstvo kako da zatraži pristup. Bot ne obaveštava administratora. Administrator dozvoljava pristup komandom `/approve ID` ili ga odbija komandom `/deny ID`. Ovo odobrenje važi do restarta bota. Za trajni pristup dodajte ID u `allowed_users`.

## Rad u temama

Svaka tema je zaseban razgovor sa svojom istorijom. Možete da vodite više zadataka uporedo.

Da biste uključili teme u privatnom razgovoru, otvorite Mini App bota BotFather: My bots → vaš bot → Bot Settings → Threads Settings → Threaded Mode.

- Obična poruka van teme otvara novu temu. Prva linija postaje njeno ime.
- `/new [NAME]` otvara novu temu sa novom sesijom.
- `/reset` i `/clear` prazne sesiju u istoj temi.
- U grupi tema ima jednu sesiju za sve svoje članove. Van teme svaka osoba ima zasebnu sesiju.
- Niz odgovora u običnoj grupi nije tema.

## Praćenje rada

Dok agent radi, bot u jednoj poruci prikazuje njegovo razmišljanje, pozive alata i tekst i tu poruku ažurira. Posle 3 minuta piše i šta trenutno radi, na primer `⏳ Working — 3 min — running terminal`.

Konačni odgovor stiže kao nova poruka, pa telefon prikazuje obaveštenje. Dugačak odgovor stiže u delovima do 4096 znakova. Linkovi, liste i kod zadržavaju oblik.

`/reasoning` sakriva ili prikazuje razmišljanje u ovom razgovoru.

## Pisanje dok agent radi

| Šta šaljete | Rezultat |
|---|---|
| Obična poruka | Zaustavlja tekući krug i započinje sledeći. Dotadašnji tekst ostaje. |
| `/queue TEXT` | Čeka da se krug završi |
| `/steer TEXT` | Usmerava agenta posle njegovog sledećeg poziva alata |
| `/btw TEXT` | Postavlja zasebno pitanje bez konteksta razgovora |
| `/stop` | Zaustavlja krug i podagente u pozadini, prazni red čekanja |
| `/status`, `/usage`, `/help` | Odgovara odmah |

Obična poruka ne zaustavlja podagente u pozadini.

## Komande u razgovoru

Većina komandi iz terminala radi i u Telegramu, na primer planovi, ciljevi i `/undo`. `/help` ih sve prikazuje. **One se izvršavaju na računaru na kome radi bot**, pa se neke ponašaju drugačije:

| Komanda | U Telegramu |
|---|---|
| `/copy [N]` | Šalje odgovor kao blok koda. Jedan dodir ga kopira. |
| `/paste`, `/image PATH` | Uzima sliku sa računara na kome radi bot |
| `/cd PATH` | Menja direktorijum za sve razgovore. Uz `admin_users` to može samo administrator. |
| `/export NAME` | Upisuje fajl u `<home>/exports` i šalje ga u razgovor. Uz `admin_users` to može samo administrator. |
| `/diff`, `/config` | Šalje fajl ako je izlaz dugačak |
| `/config set` | Odbija se. Koristite `/model`, `/personality` ili konfiguracioni fajl. |
| `/init [NOTES]` | Stavlja zadatak u red čekanja: agent piše `AGENTS.md` |

Botu možete da pošaljete i fotografiju. Model koji može da vidi slike dobija je kao sliku.

## Odobravanje opasnih komandi

Bot prikazuje karticu sa komandom, razlogom i dugmadima. Ako niko ne odgovori za 5 minuta, komanda se ne izvršava. Stranica [Dozvole i rizici](permissions.md) objašnjava svako dugme.

---

[Sadržaj](README.md) · Sledeće: [Telegram: skripte i restart](telegram-operations.md)
