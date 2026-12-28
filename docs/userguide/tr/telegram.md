# Telegram botu

Bu sayfa kendi botunuzu nasıl bağlayacağınızı, onu kimlerin kullanabileceğini nasıl seçeceğinizi ve telefonunuzdan nasıl görev vereceğinizi gösterir.

## Botu kurma

1. [@BotFather](https://t.me/BotFather) ile bir bot oluşturun ve token'ını kopyalayın.
2. Token'ı kaydedin: `hermes-rs auth login telegram`.
3. Sayısal Telegram kimliğinizi `<home>/config.yaml` dosyasına ekleyin:

```yaml
platforms:
  telegram:
    enabled: true
    allowed_users: ["YOUR_TELEGRAM_ID"]
    admin_users: ["YOUR_TELEGRAM_ID"]
    home_channel: "YOUR_TELEGRAM_ID"
```

4. Botu başlatın:

```bash
hermes-rs gateway start
```

Botu başka bir modelle çalıştırmak için `hermes-rs gateway -m MODEL start` kullanın.

`home_channel` sizin sohbetinizdir. Ajandan Telegram'a mesaj göndermesini istediğinizde oraya yazar. `TELEGRAM_HOME_CHANNEL` değişkeni de aynı işi görür.

## Botu kimlerin kullanabileceğini seçme

Bot yalnızca `allowed_users` ve `admin_users` listelerindeki kullanıcılara yanıt verir. Bu kural özel sohbetlerde, gruplarda ve onay düğmelerinde geçerlidir. Bot diğer kişilerin mesajlarını işlemez ve nedenini log dosyasına yazar.

**Botu birden fazla kişi kullanıyorsa `admin_users` ayarını tanımlayın.** Bu ayar yoksa izin verilen her kullanıcı, çalışma klasörünü tüm sohbetler için değiştirebilir.

`platforms.telegram.unauthorized_dm_behavior: pair` ayarıyla, tanınmayan bir kişi erişimi nasıl isteyeceğini anlatan bir açıklama alır. Bot yöneticiye bildirim göndermez. Yönetici kişiye `/approve ID` ile izin verir veya `/deny ID` ile isteği reddeder. Bu onay, bot yeniden başlayana kadar geçerlidir. Kalıcı erişim için kimliği `allowed_users` listesine ekleyin.

## Konularda çalışma

Her konu, kendi geçmişi olan ayrı bir sohbettir. Birkaç görevi yan yana yürütebilirsiniz.

Özel sohbette konuları açmak için BotFather'ın Mini App'ini açın: My bots → botunuz → Bot Settings → Threads Settings → Threaded Mode.

- Konu dışında yazılan normal bir mesaj yeni bir konu açar. İlk satır konunun adı olur.
- `/new [NAME]` yeni bir oturumla yeni bir konu açar.
- `/reset` ve `/clear` aynı konudaki oturumu temizler.
- Grupta bir konunun, tüm üyeleri için ortak tek bir oturumu vardır. Konu dışında ise her kişinin ayrı bir oturumu vardır.
- Sıradan bir gruptaki yanıt dizisi konu değildir.

## Çalışmayı izleme

Ajan çalışırken bot; akıl yürütmeyi, araç çağrılarını ve metni tek bir mesajda gösterir ve bu mesajı günceller. 3 dakika sonra o anda ne yaptığını da yazar, örneğin `⏳ Working — 3 min — running terminal`.

Son yanıt yeni bir mesaj olarak gelir, bu sayede telefonunuz bildirim gösterir. Uzun bir yanıt, en fazla 4096 karakterlik parçalar hâlinde gelir. Bağlantılar, listeler ve kod biçimini korur.

`/reasoning` bu sohbette akıl yürütmeyi gizler veya gösterir.

## Ajan çalışırken yazma

| Gönderdiğiniz | Sonuç |
|---|---|
| Normal bir mesaj | Geçerli turu durdurur ve sonrakini başlatır. O ana kadarki metin kalır. |
| `/queue TEXT` | Tur bitene kadar bekler |
| `/steer TEXT` | Bir sonraki araç çağrısından sonra ajanı yönlendirir |
| `/btw TEXT` | Sohbetin bağlamı olmadan ayrı bir soru sorar |
| `/stop` | Turu ve arka plandaki alt ajanları durdurur, kuyruğu temizler |
| `/status`, `/usage`, `/help` | Hemen yanıt verir |

Normal bir mesaj arka plandaki alt ajanları durdurmaz.

## Sohbetteki komutlar

Terminal komutlarının çoğu Telegram'da da çalışır, örneğin planlar, hedefler ve `/undo`. `/help` hepsini gösterir. **Bu komutlar botun bilgisayarında çalışır**, bu yüzden bazıları farklı davranır:

| Komut | Telegram'da |
|---|---|
| `/copy [N]` | Yanıtı kod bloğu olarak gönderir. Bir dokunuş onu kopyalar. |
| `/paste`, `/image PATH` | Resmi botun bilgisayarından alır |
| `/cd PATH` | Klasörü tüm sohbetler için değiştirir. `admin_users` tanımlıysa bunu yalnızca bir yönetici yapabilir. |
| `/export NAME` | Dosyayı `<home>/exports` klasörüne yazar ve sohbete gönderir. `admin_users` tanımlıysa bunu yalnızca bir yönetici yapabilir. |
| `/diff`, `/config` | Çıktı uzunsa bir dosya gönderir |
| `/config set` | Reddedilir. `/model`, `/personality` komutlarını veya yapılandırma dosyasını kullanın. |
| `/init [NOTES]` | Kuyruğa bir görev ekler: ajan `AGENTS.md` dosyasını yazar |

Bota fotoğraf da gönderebilirsiniz. Görme yeteneği olan bir model onu resim olarak alır.

## Tehlikeli komutları onaylama

Bot; komutu, gerekçeyi ve düğmeleri içeren bir kart gösterir. 5 dakika içinde kimse yanıt vermezse komut çalışmaz. Her düğmenin açıklaması [İzinler ve riskler](permissions.md) sayfasındadır.

---

[İçindekiler](README.md) · Sonraki: [Telegram: betikler ve yeniden başlatma](telegram-operations.md)
