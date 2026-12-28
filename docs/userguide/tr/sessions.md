# Oturumlar ve geçmiş

Bu sayfa eski bir sohbete nasıl devam edeceğinizi, sohbeti nasıl dosyaya kaydedeceğinizi, değişiklikleri nasıl geri alacağınızı ve uzun bir sohbeti nasıl hızlı tutacağınızı gösterir.

## Sohbete devam etme

Hermes sohbeti her adımdan sonra kaydeder. Bir tur başarısız olursa veya turu durdurursanız tamamlanan adımlar kalır.

| Komut | Sonuç |
|---|---|
| `hermes-rs -c` | En yeni sohbeti açar |
| `hermes-rs --resume ID` | Sohbeti kimliğiyle veya kimliğinin başlangıcıyla açar |
| `/resume`, `/sessions` | Kayıtlı sohbetleri gösterir |
| `/resume ID` | Bunlardan birini açar |

Ajan da `session_search` aracıyla eski sohbetlerin metninde arama yapabilir.

## Geçerli sohbeti yönetme

| Komut | Sonuç |
|---|---|
| `/new` | Yeni bir sohbet başlatır |
| `/reset` | Geçerli sohbeti temizler |
| `/retry` | Son mesajı yeniden gönderir |
| `/title [NAME]` | Başlığı gösterir veya değiştirir |
| `/history` | Mesajları gösterir |
| `/copy [N]` | Bir yanıtı kopyalar |
| `/save`, `/load` | Sohbeti kaydeder veya kayıtlı bir sohbeti yükler |

`/load` etkin bir hedefi duraklatılmış olarak geri yükler.

## Mesajları ve dosya değişikliklerini geri alma

| Komut | Sonuç |
|---|---|
| `/undo` | Son mesajı ve yanıtını kaldırır |
| `/redo` | Onları geri getirir |
| `/rewind` | Seçtiğiniz bir mesaja geri döner |
| `/rollback [N]` | Son turların değiştirdiği dosyaları geri yükler |
| `/diff [staged\|all] [--stat] [PATH]` | Git'teki değişiklikleri gösterir |

`/rollback` yalnızca `write_file` ve `patch` araçlarının yaptığı değişiklikleri bilir. Bir terminal komutunun yaptıklarını geri alamaz.

## Sohbeti dışa aktarma

`/export [PATH]` sohbeti Markdown olarak yazar: metin, akıl yürütme, araç çağrıları ve sonuçlar. Yol belirtmezseniz sohbet `<home>/exports/<session_id>.md` dosyasına yazılır.

Dosyayı paylaşmadan önce okuyun. İçinde parolalar ve özel veriler olabilir.

## Uzun bir sohbeti hızlı tutma

`/context` bağlam penceresinin ne kadar dolu olduğunu gösterir. Bir istek 100.000 token'a veya modelin penceresinin yarısına ulaşınca Hermes sohbeti sıkıştırır. Bu iki sınırdan düşük olanı geçerlidir. İkinci bir model eski mesajların özetini yazar. Bu başarısız olursa geçmiş değişmez.

| `config.yaml` içindeki ayar | Sonuç |
|---|---|
| `session.compression_threshold_tokens: 60000` | Daha erken sıkıştırır |
| `session.compression_threshold_tokens: 0` | Yalnızca pencerenin yarısı olan sınırı kullanır |
| `session.compression_enabled: false` | Otomatik sıkıştırmayı kapatır |

`/compress` sohbeti hemen sıkıştırır.

billion-context vekil sunucusunu da kullanabilirsiniz. `config.yaml` dosyasında `http://127.0.0.1:8787/bili/` adresi varsa sıkıştırmayı vekil sunucu yapar. `bili` çalışmıyorsa başlatma betiği onu başlatır. Hermes'i kapattıktan sonra vekil sunucu çalışmaya devam eder.

## Ajana kalıcı talimatlar verme

Hermes proje kurallarını `AGENTS.md`, `AGENTS.override.md`, `CLAUDE.md` ve `.cursorrules` dosyalarından okur. `/init` komutu `AGENTS.md` dosyasını oluşturur veya günceller.

`/memory` ajanın sohbetler arasında neleri hatırladığını gösterir. `hermes-rs memory setup` harici bir bellek hizmeti bağlar.

## Dosyaların yeri

| Dosya | İçeriği |
|---|---|
| `<home>/sessions/<session_id>.json` | Sohbet |
| `<home>/exports/` | Dışa aktarılan sohbetler |
| `<home>/images/` | Eklenen resimler |
| `<home>/logs/hermes.log` | Log |

**Log her şeyi olduğu gibi tutar**: mesajları, yanıtları, komutları ve çıktılarını. Bir komuttaki parola orada açıkça görünür. Dosyayı yalnızca sahibi okuyabilir. Log dosyasının tamamını asla herkese açık bir issue'ya eklemeyin.

`logging.max_size_mb` log dosyasının boyutunu (varsayılan 5), `logging.backup_count` eski kopyaların sayısını (varsayılan 3) belirler.

---

[İçindekiler](README.md) · Sonraki: [Planlar ve hedefler](plans-and-goals.md)
