# Korisničko uputstvo za Hermes Agent

Hermes je AI agent napisan u Rustu. Čita i menja fajlove, pokreće komande, pretražuje veb i radi u pregledaču. Zadatke mu dajete u terminalu, u Telegramu ili preko HTTP API-ja.

Tek počinjete? Pročitajte stranicu [Instalacija](installation.md), a zatim [Modeli i prijava](models.md). Posle te dve stranice možete da započnete prvi razgovor.

## Sadržaj

### Početak

| Stranica | Šta ćete naučiti |
|---|---|
| [Instalacija](installation.md) | Kako da kompajlirate program, koristite ga uporedo sa Python Hermesom i radite sa profilima |
| [Modeli i prijava](models.md) | Kako da se prijavite pomoću pretplate ili ključa, promenite model i koristite Ollama modele |

### Svakodnevni rad

| Stranica | Šta ćete naučiti |
|---|---|
| [Terminal](terminal.md) | Kako da pišete poruke, tražite fajlove pomoću `@`, prilažete slike i koristite red čekanja |
| [Sesije i istorija](sessions.md) | Kako da nastavite razgovor, izvezete ga, poništite izmene i sažmete kontekst |
| [Planovi i ciljevi](plans-and-goals.md) | Kako da odobrite plan pre početka rada i pustite agenta da radi dok ne ispuni cilj |
| [Podagenti](subagents.md) | Kako da delove zadatka date drugim agentima i pratite ih uživo |

### Telegram

| Stranica | Šta ćete naučiti |
|---|---|
| [Telegram bot](telegram.md) | Kako da napravite bota, izaberete ko sme da ga koristi i radite u temama |
| [Telegram: skripte i restart](telegram-operations.md) | Kako da šaljete poruke iz skripte, povežete temu sa terminalom i restartujete bota |

### Bezbednost i kontrola

| Stranica | Šta ćete naučiti |
|---|---|
| [Dozvole i rizici](permissions.md) | Za koje komande je potrebno vaše odobrenje i šta dozvoljava „Always Allow“ |
| [Ugled i pouke](honor.md) | Kako da ocenjujete agenta i naterate ga da uči na greškama |

### Referenca

| Stranica | Šta ćete naučiti |
|---|---|
| [Komande](commands.md) | Sve komande programa i razgovora |
| [Integracije](integrations.md) | HTTP API, MCP, editori, hukovi, Docker i SSH terminali |
| [Razvoj](development.md) | Struktura izvornog koda, klijentske aplikacije, testovi |

## Pojmovi u ovom uputstvu

| Pojam | Značenje |
|---|---|
| `hermes-rs` | Komanda koja pokreće program. Kako da je napravite, piše na [stranici o instalaciji](installation.md). |
| `<home>` | Direktorijum sa vašim podešavanjima, podrazumevano `~/.hermes-rs` |
| Krug | Jedna vaša poruka i sav rad agenta do njegovog odgovora |
| Sesija | Jedan razgovor sa svojom istorijom |
| Gejtvej | Proces koji povezuje agenta sa Telegramom i drugim mesindžerima |

## Drugi jezici

[English](../en/README.md) · [Русский](../ru/README.md) · [日本語](../ja/README.md) · [简体中文](../zh-CN/README.md) · [繁體中文](../zh-TW/README.md) · [Français](../fr/README.md) · [Deutsch](../de/README.md) · [Srpski](../rs/README.md) · [Italiano](../it/README.md) · [Español](../es/README.md) · [Türkçe](../tr/README.md) · [Português](../pt-BR/README.md) · [العربية](../ar/README.md) · [한국어](../ko/README.md)
