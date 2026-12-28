# Modeli i prijava

Na ovoj stranici je opisano kako da povežete model: pomoću pretplate, pomoću API ključa ili na sopstvenom računaru.

## Prijava pomoću pretplate

```bash
hermes-rs auth login anthropic
hermes-rs auth login openai-codex
hermes-rs auth status
```

Anthropic otvara stranicu za prijavu u pregledaču. Codex prikazuje kod koji unosite na njegovom sajtu. Hermes čuva sopstvene podatke za prijavu i obnavlja tokene.

`auth status` prikazuje odakle potiče prijava i kada ističe. `auth logout` je prekida.

## Korišćenje API ključa

Upišite ključ u `<home>/.env`:

```bash
ANTHROPIC_API_KEY=your-key
```

`hermes-rs auth import openrouter` uvozi OpenRouter ključ.

Ako se isto podešavanje nalazi na više mesta, važi ovaj redosled:

1. promenljiva procesa;
2. fajl `.env`;
3. `config.yaml`.

Log prikazuje kada jedna vrednost zameni drugu.

## Izbor modela

| Komanda | Rezultat |
|---|---|
| `/model` | Prikazuje modele koje možete da koristite |
| `/model gpt-4o` | Proverava model i prelazi na njega |
| `hermes-rs model` | Prikazuje istu listu van razgovora |
| `hermes-rs -m MODEL` | Započinje razgovor sa ovim modelom |

Lista stiže uživo od provajdera Anthropic, Codex i OpenAI. Oznaka pokazuje kako plaćate: `[Claude plan]` ili `[Codex plan]` za pretplatu, `[Paid $in/$out]` za ključ. Cena je u američkim dolarima za milion tokena.

## Potrošnja i kvota

`/usage` prikazuje tokene, cenu sesije i deo poslednjeg zahteva koji je došao iz keša. Za Anthropic, Codex i OpenRouter prikazuje i potrošnju na nalogu.

Uz pretplatu na Claude ili Codex, statusna linija pokazuje koliko je preostalo:

```text
5 sati ▰▰▰▰▰▰▰▱▱▱ preostalo 70%, reset za 2h 35m │ nedelja ▰▰▱▱▱▱▱▱▱▱ preostalo 25%, reset za 8h 35m
```

Boja se menja ispod 50%, 25% i 5%. Znak `~` označava zastarele brojeve. Crtica znači da provajder nije poslao podatke. U uskom prozoru ostaju samo procenti.

Hermes može da zaustavi rad pre nego što se kvota potroši. Pogledajte [Planove i ciljeve](plans-and-goals.md#zaustavljanje-pre-nego-što-se-kvota-potroši).

## Lokalni model uz Ollama

Pokrenite [Ollama](https://ollama.com) i izaberite model koji ste instalirali: `/model ollama:qwen:latest`. Ključ nije potreban.

Da bi izbor ostao sačuvan, upišite ga u `config.yaml`:

```yaml
model: ollama:qwen:latest
llm_providers:
  ollama:
    num_ctx: 32768
```

| Podešavanje | Gde Hermes traži vrednost, ovim redosledom |
|---|---|
| Adresa | `llm_providers.ollama.base_url`, zatim `OLLAMA_HOST`, zatim `http://127.0.0.1:11434` |
| Veličina konteksta | `llm_providers.ollama.num_ctx`, zatim `num_ctx` modela, zatim prozor modela do 65.536 tokena |

Za veći kontekst potrebno je više memorije.

## Ako zahtev ne uspe

Hermes ponovo šalje zahtev posle prekinutog toka, privremene greške servera ili ograničenja broja zahteva. Ako je model vratio samo razmišljanje, Hermes traži od njega da dovrši odgovor. Log `<home>/logs/hermes.log` prikazuje model i ID zahteva za svaku grešku.

---

[Sadržaj](README.md) · Sledeće: [Terminal](terminal.md)
