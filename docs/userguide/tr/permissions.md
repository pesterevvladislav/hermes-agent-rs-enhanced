# İzinler ve riskler

Hermes bilgisayarınızda komut çalıştırır. Bu sayfa, Hermes'in size önceden ne zaman sorduğunu, her düğmenin neye izin verdiğini ve hangi risklerin kaldığını açıklar.

## Hermes ne zaman sorar

Hermes, tehlikeli bir komuttan önce komutu ve gerekçeyi gösterir. Telegram'da soru 5 dakika bekler, sonra komut reddedilir. Bu süreyi saniye cinsinden `approval.timeout` belirler. Terminalde soru için süre sınırı yoktur.

Alt ajanlar, zamanlanmış görevler, `chat -q` ve API soru soramaz. Bu durumlarda tehlikeli bir komut yalnızca bir “Always Allow” kuralının kapsamındaysa çalışır.

> **Bu bir korumalı alan (sandbox) değildir.** Hermes komutu bir desen listesiyle karşılaştırır. Hiçbir desene uymayan bir komut soru sorulmadan çalışır. Ajanı yalıtmak için onu bir konteynerde veya ayrı bir kullanıcı hesabıyla çalıştırın.

## Her seçenek neye izin verir

| Seçenek | Neye izin verir | Ne kadar süreyle |
|---|---|---|
| Allow Session | Yalnızca birebir aynı komuta | Telegram'da `/new` komutuna kadar, terminalde programı kapatana kadar |
| Always Allow | Bu klasörde aynı şekilde başlayan tüm komutlara | Kalıcı olarak, yeniden başlatmadan sonra da |
| `/yolo` | Yasaklı olanlar dışında tüm komutlara, soru sorulmadan | Telegram'da `/new` komutuna veya yeniden başlatmaya kadar, terminalde programı kapatana kadar |

## Always Allow nasıl çalışır

Kural, klasör ile komutun başlangıcından oluşur. Kart, Hermes'in neyi hatırlayacağını gösterir, örneğin `Always Allow: rm in /home/user/work/x`.

| Komutunuz | Hermes'in hatırladığı |
|---|---|
| `git push origin main` | `git push` |
| `docker logs web` | `docker logs` |
| `rm -rf /tmp/build` | `rm` |

- Kural yalnızca bu klasörde geçerlidir, alt klasörlerinde geçerli değildir.
- Hermes sözcükleri bütün olarak karşılaştırır: `rm` kuralı `rm x` komutuna izin verir, ama `rmdir x` komutuna izin vermez.
- Bir satırda birkaç komut varsa bunların her biri için bir kural gerekir.
- Yönlendirme (`>`) veya komut ikamesi (`$(…)`) içeren bir satırda Hermes her zaman sorar.
- Bir `execute_code` betiği için kalıcı kural oluşturulamaz.
- Alt ajanlar, zamanlanmış görevler, `chat -q` ve API aynı kuralları kullanır.

## Kuralı geri alma

Kurallar `<home>/approval_allow.yaml` dosyasındadır. Kuralın satırını silin.

`approval.allow_permanent: false` “Always Allow” düğmesini kaldırır. Dosyadaki kurallar geçerli kalır.

## Komut yasaklama

`config.yaml` dosyasındaki `approval.deny` listesine bir desen ekleyin. `*` herhangi bir metnin, `?` tek bir karakterin yerini tutar:

```yaml
approval:
  deny:
    - "git push --force*"
```

Bu kurallar ve yerleşik yasaklar “Always Allow” ve `/yolo` karşısında önceliklidir.

## Bilinen riskler

1. **Sarmalayıcı bir komutta “Always Allow” çok geniş bir izindir.** `bash -c '…'` için `bash`, `sudo -n …` için `sudo`, `env A=1 …` için `env`, `timeout 60 …` için `timeout 60` kaydedilir. Bundan sonra bu şekilde başlayan her komut o klasörde soru sorulmadan çalışır. Düğmeye basmadan önce kartı okuyun.
2. **`admin_users` yoksa botun izin verilen her kullanıcısı onu herhangi bir klasöre geçirebilir.** `/cd PATH` klasörü tüm sohbetler için değiştirir. Botu birden fazla kişi kullanıyorsa `admin_users` ayarını tanımlayın.
3. **Log dosyasında parolalar bulunur.** `<home>/logs/hermes.log` komutları ve çıktılarını olduğu gibi tutar.
4. **Python Hermes'in `MEDIA:/path` satırları çalışmaz.** Böyle bir satır metin olarak kalır. Ajan dosyaları `send_message` ile gönderir.

Beceri denetimi bir beceriyi reddederse Hermes ret kaydını `<home>/failed-guards` klasörüne yazar ve içindeki gizli bilgileri maskeler. `HERMES_REFUSAL_DIR` başka bir klasör belirler.

---

[İçindekiler](README.md) · Sonraki: [İtibar ve dersler](honor.md)
