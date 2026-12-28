# Alt ajanlar

Alt ajan, işin bir bölümünü yapan ayrı bir ajandır. Bu sayfa alt ajanları nasıl başlatacağınızı, izleyeceğinizi ve yönlendireceğinizi gösterir.

## Alt ajan başlatma

Bunu ajandan gündelik bir dille isteyin, örneğin: “Üç modülü alt ajanlarla paralel olarak kontrol et.” Ajan `delegate_task` aracını kullanır. Tek bir görev veya aynı anda birkaç görev başlatabilir.

Bir arka plan görevini kendiniz başlatmak için `/background TEXT` kullanın.

Her alt ajanın kendi rolü, modeli ve profili olabilir. Profili olan alt ajan, bu profilin `SOUL.md` dosyasını alır. Ana ajanın `SOUL.md` dosyasını hiçbir zaman almaz. Bir alt ajan kendi alt ajanlarını başlatamaz.

## Arka planda çalışma

Arka plan modunda ana ajan beklemez. Bir alt ajan bitince sohbet, onun sonucuyla yeni bir tur başlatır. Sohbet meşgulse sonuç bekler.

Zamanlanmış görevlerde, API'de ve `chat -q` komutunda sonraki bir tur yoktur. Orada çağrı sonucu bekler.

## Alt ajanları izleme

Ctrl+T listeyi açar. Enter bir alt ajanın penceresini açar. Pencerede görev, akıl yürütme, araç çağrıları ve yanıtlar bulunur.

| Penceredeki tuş | Sonuç |
|---|---|
| Ok tuşları, PageUp, PageDown, fare tekerleği | Kaydırır |
| Tab | Sonraki alt ajana geçer |
| `e` | Görevi düzeltir |
| `x` | Alt ajanı durdurur |

`/agents` listeyi sıralama, filtreler, geçmiş ve zaman çizelgesiyle gösterir. Listelerde yalnızca açık sohbetin alt ajanları bulunur. Sohbetten çıkarsanız alt ajanları devam eder ve geri döndüğünüzde onları yeniden görürsünüz.

## Yönlendirme veya durdurma

| Komut | Sonuç |
|---|---|
| `/steer ID TEXT` | Bir alt ajana düzeltme gönderir |
| `/stop ID` | Bir alt ajanı durdurur |
| `/stop` | Geçerli turu ve arka plandaki tüm alt ajanları durdurur |

Ctrl+C yalnızca geçerli turu durdurur. Arka plandaki alt ajanlar devam eder.

## Sınır koyma

Varsayılan olarak sınır yoktur. Sınırları `config.yaml` dosyasında belirleyebilirsiniz:

| Ayar | Sınır |
|---|---|
| `delegation.max_iterations` | Adım sayısı |
| `delegation.child_timeout_seconds` | Etkinlik olmadan geçen süre |

## Alt ajanın izinleri

Bir alt ajan size tehlikeli bir komut hakkında soru soramaz. Böyle bir komut yalnızca bir “Always Allow” kuralının kapsamındaysa çalışır. Bkz. [İzinler ve riskler](permissions.md).

## Sonuçların yeri

Hermes adımları `<home>/subagents/<id>.jsonl` dosyasında tutar. Bu dosyayı yalnızca sahibi okuyabilir. Program yeniden başladıktan sonra ajan, tamamlanmış bir raporu `subagents` aracıyla okuyabilir.

---

[İçindekiler](README.md) · Sonraki: [Telegram botu](telegram.md)
