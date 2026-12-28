# Geliştirme

Bu sayfa kaynak kodu değiştirenler içindir. Projenin yapısını, istemci uygulamalarını ve pull request öncesindeki kontrolleri gösterir.

## Derleme ve kontrol

Rust ve Cargo gerekir. İstemci uygulamaları için ayrıca Node.js 20 veya daha yeni bir sürüm, npm ve pnpm gerekir.

```bash
cargo build -p hermes-cli
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --all --check
```

## Kaynak kodun yapısı

Rust paketleri `crates/` klasöründedir. Tabloda `hermes-` öneki yazılmamıştır.

| Paketler | Amacı |
|---|---|
| `cli`, `file-search` | Komutlar, terminal arayüzü, `@` ile arama |
| `agent`, `intelligence` | Ajan döngüsü, sağlayıcılar, model seçimi, bağlam, bellek |
| `core`, `config` | Ortak türler, hatalar, trait'ler ve ayarlar |
| `tools`, `environments`, `skills` | Araçlar, onaylar, terminaller ve beceriler |
| `gateway`, `server`, `cron` | Mesajlaşma uygulamaları, HTTP, WebSocket ve zamanlayıcı |
| `mcp`, `acp`, `bus`, `transport` | Protokoller ve mesaj iletimi |
| `eval`, `parity-tests`, `telemetry` | Performans ölçümleri, referans sürümle karşılaştırma, OpenTelemetry ve Prometheus |

Temel trait'ler şunlardır: `LlmProvider`, `ToolHandler`, `PlatformAdapter`, `TerminalBackend`, `MemoryProvider` ve `AgentService`. Araç çağrıları Hermes, Anthropic, OpenAI, Qwen, Llama veya DeepSeek biçiminde olabilir. Hermes biçimi kendisi de belirleyebilir.

Mesajlaşma uygulamalarının bağdaştırıcıları, `hermes-gateway` paketinin Cargo özellikleridir. Birini test etmek için onun özelliğini açın:

```bash
cargo test -p hermes-gateway --features telegram
```

## Web paneli ve istemci uygulamaları

Her blok deponun kök klasöründe başlar. Uygulamalar ve SDK, sunucuyu 8787 portunda arar. Bu yüzden sunucuyu `hermes-rs serve --port 8787` ile başlatın. billion-context vekil sunucusu da aynı portu kullanır: ikisini bu portta birlikte çalıştırmayın.

Web paneli React ve Vite kullanır. Panelin geliştirme sunucusu `/api` isteklerini bu porta gönderir:

```bash
cd apps/dashboard
npm install
npm run dev
```

Web uygulaması ile Linux, macOS ve Windows için Electron uygulaması tek bir projedir. Ayrıca bkz. [Electron kontrol listesi](../../../apps/web-app/electron/TAURI_PARITY.md).

```bash
cd apps/web-app
pnpm install
pnpm dev:web       # web uygulaması
pnpm dev:desktop   # Electron uygulaması
pnpm dist:linux    # Linux paketi, ayrıca dist:mac ve dist:win
```

Mobil uygulama React Native ve Expo kullanır. Oturumları ve yanıtları canlı olarak gösterir:

```bash
cd apps/mobile-app
pnpm install
pnpm ios       # iOS simülatörü
pnpm android   # Android emülatörü
pnpm start     # Expo Go
```

## Protokol SDK'sı

TypeScript SDK'sı bir editörü veya başka bir istemciyi bağlar. Son iki komut için çalışan bir sunucu gerekir:

```bash
cd sdk/typescript
pnpm install
pnpm build
pnpm test
HERMES_E2E_BASE=http://127.0.0.1:8787 pnpm test:e2e
HERMES_SCHEMA_BASE=http://127.0.0.1:8787 pnpm sync:protocol
```

## Pull request öncesinde

1. [Davranış kurallarını](../../../CODE_OF_CONDUCT.md) okuyun. Bu belge nasıl commit yazacağınızı, anahtarları ve kişisel verileri commit'in dışında nasıl tutacağınızı gösterir.
2. Bu sayfanın başındaki dört komutu çalıştırın.
3. Değiştirdiğiniz bölümlerin betiklerini çalıştırın:

| `scripts/ci/` içindeki betik | Neyi kontrol eder |
|---|---|
| `smoke.sh` | Yayın derlemesi |
| `keypath-e2e.sh` | Ana senaryolar |
| `protocol-sdk-check.sh` | Protokol SDK'sı |
| `protocol-e2e-local.sh` | Yerel bir sunucuyla SDK. Betik sunucuyu kendisi başlatır ve durdurur. |
| `protocol-matrix-check.sh` | Rust, TypeScript ve mobil uygulamada aynı protokol |
| `electron-check.sh` | Electron uygulaması |
| `mobile-check.sh` | Mobil uygulama |

Web panelini değiştirdikten sonra `apps/dashboard` klasöründe `npm run build` çalıştırın. İstemcilerin yayımlanmasını [CI/CD notları](../../../CI_CD_RUNBOOK.md) açıklar.

## Köken ve lisans

Proje, [Nous Research](https://nousresearch.com) tarafından geliştirilen [Hermes Agent](https://github.com/NousResearch/hermes-agent) projesini ve Lumio Research'ün [Rust sürümünü](https://github.com/Lumio-Research/hermes-agent-rs) temel alır. Referans sürüm [`v2026.4.13`](https://github.com/NousResearch/hermes-agent/tree/v2026.4.13), commit `1af2e18d408a9dcc2c61d6fc1eef5c6667f8e254`.

Lisans: [Unlicense](../../../LICENSE).

---

[İçindekiler](README.md)
