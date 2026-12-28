# Razvoj

Ova stranica je za one koji menjaju izvorni kod. Na njoj su opisani struktura projekta, klijentske aplikacije i provere pre pull requesta.

## Kompajliranje i provera

Potrebni su vam Rust i Cargo. Za klijentske aplikacije potrebni su i Node.js 20 ili noviji, npm i pnpm.

```bash
cargo build -p hermes-cli
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --all --check
```

## Struktura izvornog koda

Rust paketi se nalaze u `crates/`. U tabeli je izostavljen prefiks `hermes-`.

| Paketi | Namena |
|---|---|
| `cli`, `file-search` | Komande, interfejs u terminalu, pretraga pomoću `@` |
| `agent`, `intelligence` | Petlja agenta, provajderi, izbor modela, kontekst, memorija |
| `core`, `config` | Zajednički tipovi, greške, trejtovi i podešavanja |
| `tools`, `environments`, `skills` | Alati, odobrenja, terminali i veštine |
| `gateway`, `server`, `cron` | Mesindžeri, HTTP, WebSocket i raspored |
| `mcp`, `acp`, `bus`, `transport` | Protokoli i prenos poruka |
| `eval`, `parity-tests`, `telemetry` | Benčmark testovi, poređenje sa referencom, OpenTelemetry i Prometheus |

Glavni trejtovi su `LlmProvider`, `ToolHandler`, `PlatformAdapter`, `TerminalBackend`, `MemoryProvider` i `AgentService`. Pozivi alata mogu da budu u formatu Hermes, Anthropic, OpenAI, Qwen, Llama ili DeepSeek. Hermes može i sam da prepozna format.

Adapteri za mesindžere su Cargo opcije (features) paketa `hermes-gateway`. Da biste testirali neki od njih, uključite njegovu opciju:

```bash
cargo test -p hermes-gateway --features telegram
```

## Klijentske aplikacije

Svaki blok počinje u korenskom direktorijumu repozitorijuma. Aplikacije i SDK traže server na portu 8787, zato ga pokrenite komandom `hermes-rs serve --port 8787`. Isti port koristi i proksi billion-context: nemojte da pokrećete oba na njemu.

Veb-panel koristi React i Vite. Njegov razvojni server šalje zahteve `/api` na taj port:

```bash
cd apps/dashboard
npm install
npm run dev
```

Veb-aplikacija i Electron aplikacija za Linux, macOS i Windows su jedan projekat. Pogledajte i [kontrolnu listu za Electron](../../../apps/web-app/electron/TAURI_PARITY.md).

```bash
cd apps/web-app
pnpm install
pnpm dev:web       # veb-aplikacija
pnpm dev:desktop   # Electron aplikacija
pnpm dist:linux    # paket za Linux, postoje i dist:mac i dist:win
```

Mobilna aplikacija koristi React Native i Expo. Uživo prikazuje sesije i odgovore:

```bash
cd apps/mobile-app
pnpm install
pnpm ios       # iOS simulator
pnpm android   # Android emulator
pnpm start     # Expo Go
```

## SDK za protokol

TypeScript SDK povezuje editor ili drugi klijent. Za poslednje dve komande server mora da bude pokrenut:

```bash
cd sdk/typescript
pnpm install
pnpm build
pnpm test
HERMES_E2E_BASE=http://127.0.0.1:8787 pnpm test:e2e
HERMES_SCHEMA_BASE=http://127.0.0.1:8787 pnpm sync:protocol
```

## Pre pull requesta

1. Pročitajte [pravila ponašanja](../../../CODE_OF_CONDUCT.md). Ona objašnjavaju kako se piše komit i kako da ključevi i lični podaci ne dospeju u njega.
2. Pokrenite četiri komande sa početka ove stranice.
3. Pokrenite skripte za delove koje ste izmenili:

| Skripta u `scripts/ci/` | Šta proverava |
|---|---|
| `smoke.sh` | Kompajliranje release verzije |
| `keypath-e2e.sh` | Glavne scenarije |
| `protocol-sdk-check.sh` | SDK za protokol |
| `protocol-e2e-local.sh` | SDK sa lokalnim serverom. Skripta sama pokreće i zaustavlja server. |
| `protocol-matrix-check.sh` | Isti protokol u jezicima Rust i TypeScript i u mobilnoj aplikaciji |
| `electron-check.sh` | Electron aplikaciju |
| `mobile-check.sh` | Mobilnu aplikaciju |

Posle izmene veb-panela pokrenite `npm run build` u `apps/dashboard`. [CI/CD beleške](../../../CI_CD_RUNBOOK.md) opisuju objavljivanje klijenata.

## Poreklo i licenca

Projekat je zasnovan na programu [Hermes Agent](https://github.com/NousResearch/hermes-agent), koji je napravio [Nous Research](https://nousresearch.com), i na [Rust portu](https://github.com/Lumio-Research/hermes-agent-rs), koji je napravio Lumio Research. Referentna verzija je [`v2026.4.13`](https://github.com/NousResearch/hermes-agent/tree/v2026.4.13), komit `1af2e18d408a9dcc2c61d6fc1eef5c6667f8e254`.

Licenca: [Unlicense](../../../LICENSE).

---

[Sadržaj](README.md)
