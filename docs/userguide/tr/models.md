# Modeller ve hesap girişi

Bu sayfa bir modeli nasıl bağlayacağınızı gösterir: abonelikle, API anahtarıyla veya kendi bilgisayarınızda.

## Abonelikle giriş yapma

```bash
hermes-rs auth login anthropic
hermes-rs auth login openai-codex
hermes-rs auth status
```

Anthropic, tarayıcıda bir giriş sayfası açar. Codex ise kendi web sitesinde gireceğiniz bir kod gösterir. Hermes kendi giriş bilgilerini saklar ve token'ları yeniler.

`auth status` giriş bilgilerinin nereden geldiğini ve ne zaman sona ereceğini gösterir. `auth logout` girişi sonlandırır.

## API anahtarı kullanma

Anahtarı `<home>/.env` dosyasına yazın:

```bash
ANTHROPIC_API_KEY=your-key
```

`hermes-rs auth import openrouter` bir OpenRouter anahtarını içe aktarır.

Aynı ayar birkaç yerde varsa şu sıra geçerlidir:

1. sürecin ortam değişkeni;
2. `.env` dosyası;
3. `config.yaml`.

Bir değer başka bir değerin yerine geçtiğinde bu, log dosyasında görünür.

## Model seçme

| Komut | Sonuç |
|---|---|
| `/model` | Kullanabileceğiniz modelleri gösterir |
| `/model gpt-4o` | Modeli kontrol eder ve ona geçer |
| `hermes-rs model` | Aynı listeyi sohbet dışında gösterir |
| `hermes-rs -m MODEL` | Sohbeti bu modelle başlatır |

Liste Anthropic, Codex ve OpenAI'dan canlı olarak gelir. Modelin yanındaki etiket nasıl ödeme yaptığınızı gösterir: abonelikte `[Claude plan]` veya `[Codex plan]`, anahtarda `[Paid $in/$out]`. Fiyat, 1 milyon token başına ABD doları cinsindendir.

## Kullanımı ve kotayı görme

`/usage` token sayısını, oturumun maliyetini ve son isteğin önbellekten gelen bölümünü gösterir. Anthropic, Codex ve OpenRouter için hesabın kullanımını da gösterir.

Claude veya Codex aboneliğinde durum satırı ne kadar kota kaldığını gösterir:

```text
5 saat ▰▰▰▰▰▰▰▱▱▱ %70 kaldı, 2 sa 35 dk sonra sıfırlanır │ hafta ▰▰▱▱▱▱▱▱▱▱ %25 kaldı, 8 sa 35 dk sonra sıfırlanır
```

Renk %50, %25 ve %5'in altında değişir. `~` işareti eski sayıları belirtir. Kısa çizgi, sağlayıcının veri göndermediği anlamına gelir. Dar bir pencerede yalnızca yüzdeler kalır.

Hermes, kota bitmeden işi durdurabilir. Bkz. [Planlar ve hedefler](plans-and-goals.md#kota-bitmeden-durma).

## Ollama ile yerel model kullanma

[Ollama](https://ollama.com) programını başlatın ve kurduğunuz bir modeli seçin: `/model ollama:qwen:latest`. Anahtar gerekmez.

Seçimi kalıcı yapmak için `config.yaml` dosyasına yazın:

```yaml
model: ollama:qwen:latest
llm_providers:
  ollama:
    num_ctx: 32768
```

| Ayar | Hermes'in sırasıyla baktığı yerler |
|---|---|
| Adres | `llm_providers.ollama.base_url`, sonra `OLLAMA_HOST`, sonra `http://127.0.0.1:11434` |
| Bağlam boyutu | `llm_providers.ollama.num_ctx`, sonra modelin `num_ctx` değeri, sonra en fazla 65.536 token olmak üzere modelin penceresi |

Daha büyük bir bağlam daha çok bellek ister.

## İstek başarısız olursa

Akış kesilirse, sunucuda geçici bir hata oluşursa veya istek sınırı aşılırsa Hermes isteği yeniden gönderir. Model yalnızca akıl yürütme döndürdüyse Hermes ondan yanıtı tamamlamasını ister. `<home>/logs/hermes.log` dosyası her hatanın modelini ve istek kimliğini gösterir.

---

[İçindekiler](README.md) · Sonraki: [Terminal](terminal.md)
