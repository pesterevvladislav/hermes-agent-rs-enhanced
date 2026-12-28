# Integracije

Na ovoj stranici je opisano kako da povežete Hermes sa drugim programima: preko HTTP-a, MCP-a, editora, mesindžera ili sopstvenih skripti.

## Pokretanje HTTP API-ja

```bash
hermes-rs serve                         # API, gejtvej i raspored
hermes-rs serve --no-gateway            # API i raspored
hermes-rs serve --no-gateway --no-cron  # samo API
```

Server sluša na adresi `127.0.0.1:3000`. `--host` i `--port` menjaju adresu. Za drugi host potreban je ključ u `HERMES_HTTP_API_KEY`, inače se server ne pokreće. Klijenti šalju taj ključ kao `Authorization: Bearer KEY`.

Ovaj API koriste [veb-panel i klijentske aplikacije](development.md#klijentske-aplikacije).

## Povezivanje alata preko MCP-a

Dodajte server u `config.yaml`:

```yaml
mcp_servers:
  local:
    command: my-mcp-server
  remote:
    url: https://example.com/mcp
```

`/mcp` prikazuje servere i njihove alate. `/reload_mcp` ponovo čita podešavanja.

`hermes-rs mcp serve` radi obrnuto: daje alate Hermesa drugim programima.

## Povezivanje editora

`hermes-rs acp start` pokreće [Agent Client Protocol](https://agentclientprotocol.com) za editore koji ga podržavaju.

## Gde se izvršavaju komande

Komande agenta se podrazumevano izvršavaju na vašem računaru. Možete da ih premestite na drugo mesto:

```yaml
terminal:
  backend: docker
  timeout: 120
```

`backend` može da bude `local`, `docker`, `ssh`, `daytona`, `modal` ili `singularity`. `timeout` je u sekundama.

## Pokretanje sopstvene skripte na događaj

Hermes može da pokrene vašu komandu pre zahteva ka modelu, pre i posle poziva alata, na početku sesije i kada pošaljete poruku:

```yaml
hooks:
  pre_llm_call:
    - command: "/home/user/bin/add-context"
```

`pre_llm_call` se pokreće jednom po krugu, i za podagente, ali ne i za preglede u pozadini. Skripta odgovara u formatu JSON:

| Odgovor | Rezultat |
|---|---|
| `{"context": "TEXT"}` | Dodaje tekst poruci |
| `{"decision": "block", "reason": "TEXT"}` | Zaustavlja krug i prikazuje razlog |

## Povezivanje drugih mesindžera

Program ima adaptere za Telegram, Discord, Slack, WhatsApp, Signal, Matrix, Mattermost, DingTalk, Feishu, WeCom, Weixin, QQ, BlueBubbles, e-poštu, SMS i Home Assistant. `hermes-rs gateway setup` pomaže da ih podesite. U ovom uputstvu je detaljno opisan samo [Telegram](telegram.md).

## Povezivanje servisa za memoriju

`hermes-rs memory setup` povezuje jedan od ovih servisa: Byterover, Hindsight, Holographic, Honcho, Mem0, OpenViking, RetainDB ili Supermemory.

---

[Sadržaj](README.md) · Sledeće: [Razvoj](development.md)
