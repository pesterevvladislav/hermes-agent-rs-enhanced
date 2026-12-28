# Terminal

Na ovoj stranici je opisan rad u razgovoru u terminalu: kako da napišete poruku, priložite fajlove, čitate ekran i usmerite agenta dok radi.

## Traženje fajla pomoću znaka @

Otkucajte `@` i deo putanje. Hermes u pozadini pretražuje celo stablo direktorijuma i odmah prikazuje rezultate.

Pretraga preskače fajlove iz `.gitignore`. Postavite `display.respect_gitignore: false` da biste videli i njih. Da biste našli skriveni fajl, počnite tačkom, na primer `@.gitignore`.

## Prilaganje slike

| Radnja | Rezultat |
|---|---|
| Ctrl+V ili `/paste` | Prilaže sliku iz klipborda |
| `/image PATH` | Prilaže fajl sa slikom |
| Prevlačenje slike u prozor | Prilaže tu sliku |

Hermes prihvata PNG, JPEG, GIF i WebP. Veliku sliku smanjuje, a kopiju čuva u `<home>/images`.

Slika se u polju za unos vidi kao `[Image #1]`. Jedan pritisak na Backspace briše celu oznaku i slika se ne šalje. Dugačak nalepljen tekst ponaša se na isti način.

Ako model ne može da vidi slike, Hermes koristi alat `vision_analyze`. Bez tog alata vaša poruka ostaje u polju za unos, a Hermes vam kaže zašto.

## Praćenje rada

Razmišljanje, tekst i pozivi alata pojavljuju se redosledom kojim nastaju. Svaki poziv alata je jedna linija:

```text
💻 $ cargo test  12.4s
```

Neuspeli poziv počinje crvenim znakom `✗` i završava se razlogom, na primer `[exit 1]`. Konačni odgovor stoji ispod zaglavlja `☤ Hermes`.

| Šta želite da uradite | Šta da koristite |
|---|---|
| Da otvorite izlaz poslednjeg poziva | Enter u praznom polju za unos tokom rada |
| Da sakrijete ili prikažete razmišljanje | `/reasoning` |
| Da razmišljanje bude skriveno od početka | `display.show_reasoning: false` |
| Da sakrijete ili prikažete linije alata | `/verbose` |
| Da umesto emodžija vidite tačke | `display.tool_icons: false` |
| Da radite u režimu preko celog ekrana | `hermes-rs --fullscreen` |

## Statusna linija

Linija ispod polja za unos prikazuje model, veličinu konteksta i ove znakove:

| Znak | Značenje |
|---|---|
| `◎` | Deo prompta koji je došao iz keša |
| `●` ili `○ cold` | Keš prompta je aktivan (uz broj preostalih minuta) ili je istekao |
| `◷` | Prosečno trajanje zahteva |
| `↑` | Brzina |
| `⏲` | Trajanje poslednjeg kruga |
| `✓` | Vreme od poslednjeg odgovora |

Linija prikazuje i starost razgovora, direktorijum i Git granu. U uskom prozoru vidi se manje stavki.

## Pisanje dok agent radi

Poruka koju pošaljete tokom rada ide u red čekanja.

| Taster | Rezultat |
|---|---|
| Enter | Stavlja poruku na kraj reda čekanja. Tekući krug se nastavlja. |
| ↑ u praznom polju za unos | Otvara poruku iz reda čekanja za izmenu. Enter je vraća na početak reda. |
| Ctrl+X, zatim Ctrl+S | Odmah šalje red čekanja. Ako u njemu čeka obična poruka, tekući krug se zaustavlja. |
| Ctrl+Enter | Radi isto u terminalu sa protokolom tastature kitty |
| Ctrl+X na poruci iz reda čekanja | Briše je. Ctrl+S odmah posle toga prvo šalje obrisani tekst. |
| Esc posle Ctrl+X | Otkazuje čekanje na drugi taster |

Hermes spaja obične poruke u jedan zahtev, sve do prve linije koja je `/command` ili počinje sa `!`. Komande se izvršavaju jedna po jedna.

Zaglavlje reda čekanja pokazuje koji tasteri rade u vašem terminalu. Ako se Ctrl+Enter ponaša kao Enter, koristite Ctrl+X, zatim Ctrl+S. U programu WezTerm postavite `enable_kitty_keyboard = true` u `wezterm.lua`.

Da biste usmerili agenta bez zaustavljanja, otkucajte `/steer TEXT`. Agent čita tekst posle sledećeg poziva alata.

## Zaustavljanje rada

| Komanda | Šta se zaustavlja |
|---|---|
| Ctrl+C | Tekući krug. Podagenti u pozadini nastavljaju rad. |
| `/stop` | Tekući krug i svi podagenti u pozadini |

Hermes prekida zahtev ka modelu i traži od pokrenute komande da se zaustavi. Posle 2 sekunde prekida je prinudno. Završeni deo odgovora ostaje u razgovoru.

## Restart programa

`/restart` ponovo pokreće Hermes u istom terminalu i otvara isti razgovor. Koristite ga posle novog kompajliranja. Model, cilj i red čekanja ostaju isti, a podagenti u pozadini nastavljaju rad.

- Tokom kruga `/restart` prvo zaustavlja krug. Agent dobija napomenu da proveri prekinuti poziv.
- Komanda koju je alat `terminal` pokrenuo u pozadini ostaje aktivna. Proces čiji izlaz Hermes čita zaustavlja se, a agent o tome dobija napomenu.
- Linije iz reda čekanja koje počinju sa `/` ili `!` samo se prikazuju, a ne izvršavaju se.
- Ako fajl programa ne postoji, Hermes odbija restart i ništa se ne zaustavlja.

---

[Sadržaj](README.md) · Sledeće: [Sesije i istorija](sessions.md)
