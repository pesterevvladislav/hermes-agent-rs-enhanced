# Entegrasyonlar

Bu sayfa Hermes'i diğer programlara nasıl bağlayacağınızı gösterir: HTTP, MCP, bir editör, mesajlaşma uygulamaları veya kendi betikleriniz üzerinden.

## HTTP API'yi başlatma

```bash
hermes-rs serve                         # API, ağ geçidi ve zamanlayıcı
hermes-rs serve --no-gateway            # API ve zamanlayıcı
hermes-rs serve --no-gateway --no-cron  # yalnızca API
```

Sunucu `127.0.0.1:3000` adresini dinler. `--host` ve `--port` adresi değiştirir. Başka bir ana makine adresi için `HERMES_HTTP_API_KEY` değişkeninde bir anahtar gerekir, yoksa sunucu başlamaz. İstemciler bu anahtarı `Authorization: Bearer KEY` olarak gönderir.

[Web paneli ve istemci uygulamaları](development.md#web-paneli-ve-istemci-uygulamaları) bu API'yi kullanır.

## MCP ile araç bağlama

Sunucuyu `config.yaml` dosyasına ekleyin:

```yaml
mcp_servers:
  local:
    command: my-mcp-server
  remote:
    url: https://example.com/mcp
```

`/mcp` sunucuları ve araçlarını gösterir. `/reload_mcp` ayarları yeniden okur.

`hermes-rs mcp serve` tersini yapar: Hermes'in araçlarını diğer programlara sunar.

## Editör bağlama

`hermes-rs acp start`, [Agent Client Protocol](https://agentclientprotocol.com) desteği olan editörler için bu protokolü başlatır.

## Komutların nerede çalışacağını seçme

Ajanın komutları varsayılan olarak sizin bilgisayarınızda çalışır. Onları başka bir yere taşıyabilirsiniz:

```yaml
terminal:
  backend: docker
  timeout: 120
```

`backend` şu değerlerden biri olabilir: `local`, `docker`, `ssh`, `daytona`, `modal` veya `singularity`. `timeout` saniye cinsindendir.

## Bir olayda kendi betiğinizi çalıştırma

Hermes komutunuzu modele giden bir istekten önce, bir araç çağrısından önce ve sonra, bir oturumun başında ve mesajınız geldiğinde başlatabilir:

```yaml
hooks:
  pre_llm_call:
    - command: "/home/user/bin/add-context"
```

`pre_llm_call` her turda bir kez çalışır. Alt ajanlar için de çalışır, ama arka plan incelemeleri için çalışmaz. Betik JSON ile yanıt verir:

| Yanıt | Sonuç |
|---|---|
| `{"context": "TEXT"}` | Metni mesaja ekler |
| `{"decision": "block", "reason": "TEXT"}` | Turu durdurur ve nedeni gösterir |

## Diğer mesajlaşma uygulamalarını bağlama

Programda Telegram, Discord, Slack, WhatsApp, Signal, Matrix, Mattermost, DingTalk, Feishu, WeCom, Weixin, QQ, BlueBubbles, e-posta, SMS ve Home Assistant için bağdaştırıcılar vardır. `hermes-rs gateway setup` bunları yapılandırmanıza yardımcı olur. Bu kılavuz yalnızca [Telegram](telegram.md) uygulamasını ayrıntılı olarak anlatır.

## Bellek hizmeti bağlama

`hermes-rs memory setup` şu hizmetlerden birini bağlar: Byterover, Hindsight, Holographic, Honcho, Mem0, OpenViking, RetainDB veya Supermemory.

---

[İçindekiler](README.md) · Sonraki: [Geliştirme](development.md)
