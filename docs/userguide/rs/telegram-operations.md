# Telegram: skripte i restart

Ova stranica je za osobu koja održava bota. Opisuje kako da šaljete poruke iz skripte, povežete temu sa razgovorom u terminalu i restartujete bota bez gubitka posla.

## Slanje poruke iz skripte

```bash
hermes-rs send --to telegram:CHAT_ID "Build finished"
hermes-rs send --to telegram:CHAT_ID:THREAD_ID "Build finished"
hermes-rs send --to telegram:CHAT_ID --new-topic "Build" "Build started"
```

`--new-topic` pravi temu u privatnom razgovoru i ispisuje njenu adresu, i kada koristite `-q`, koji sakriva poruku o uspehu. Za ovo je botu potreban Threaded Mode. Komanda čita tekst i sa standardnog ulaza (stdin).

Agentu ova komanda nije potrebna. On šalje poruke svojim alatom `send_message`.

Tekst je u formatu Markdown. `platforms.telegram.parse_markdown: false` šalje običan tekst. Ovo podešavanje važi i za odgovore bota.

## Odakle se uzima token

Hermes traži token ovim redosledom:

1. `TELEGRAM_BOT_TOKEN` u okruženju;
2. `TELEGRAM_BOT_TOKEN` u `<home>/.env`;
3. `platforms.telegram.token` u `config.yaml`.

`platforms.telegram.base_url: http://HOST:PORT` šalje zahteve na vaš sopstveni Bot API server.

## Nastavak razgovora iz terminala u Telegramu

Kada razgovor iz terminala piše u temu, ta tema postaje tema tog razgovora.

- Vaša poruka u temi stiže u otvoreni terminal kao unos i prekida tekući krug.
- Odgovor na poruku podagenta ide tom podagentu.
- Ako je terminal zatvoren, bot izvršava krug u direktorijumu razgovora i odgovara u temi.
- Tekst iz Telegrama nikada ne odobrava opasnu komandu u terminalu.

| Podešavanje u `platforms.telegram` | Rezultat |
|---|---|
| `autostart: false` | Terminal ne pokreće bota |
| `report_turns: true` | Odgovor iz svakog kruga u terminalu ide i u temu |

Agent čita svoju temu alatom `read_topic`.

## Restart bota bez gubitka posla

```bash
hermes-rs gateway restart --detach
```

Zaseban proces čeka da se završe svi krugovi, podagenti, zadaci u pozadini i zakazani zadaci. Čekanje nema vremensko ograničenje, a bot za to vreme i dalje odgovara. Zatim se pokreće novi bot sa istim argumentima, direktorijumom i okruženjem.

Hermes nadgleda novog bota 15 sekundi. Ako se novi bot ne pokrene, prethodni program se ponovo pokreće iz `<home>/backup/hermes-gateway-prev`. Log je `<home>/logs/gateway-restart.log`.

Da biste pokrenuli drugu kompajliranu verziju, dodajte `--binary PATH`.

`gateway restart` bez `--detach` odmah zaustavlja rad i pokreće bota u ovom terminalu. Podagenti koji u tom trenutku rade biće izgubljeni.

## Šta ostaje posle restarta

- Razgovori i njihova podešavanja ostaju u `<home>/gateway/sessions`.
- Krug koji je restart prekinuo nastavlja se ako je od poslednje aktivnosti u njegovom razgovoru prošlo manje od 1 sata.
- Režim `/yolo` je posle restarta isključen.
- `gateway restart` odgovara na poruke koje su stigle tokom restarta. `gateway start` ne odgovara na poruke koje su stigle dok je bot bio isključen.

## Ako Telegram ograniči zahteve

Kada Telegram odgovori greškom 429, `send` ispisuje vreme čekanja, čeka i pokušava ponovo. Čeka najviše 3 puta. Ako Telegram traži više od 300 sekundi, komanda se odmah završava greškom.

`hermes-rs -v send …` prikazuje svaki zahtev bez teksta i bez tokena. Za bota postavite `RUST_LOG=hermes_gateway=debug`.

Ako je bota pokrenuo terminal, njegov log je `<home>/logs/gateway-autostart.log`.

---

[Sadržaj](README.md) · Sledeće: [Dozvole i rizici](permissions.md)
