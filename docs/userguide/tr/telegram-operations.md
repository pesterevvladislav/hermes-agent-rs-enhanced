# Telegram: betikler ve yeniden başlatma

Bu sayfa botu işleten kişi içindir. Bir betikten nasıl mesaj göndereceğinizi, bir konuyu terminal sohbetine nasıl bağlayacağınızı ve botu iş kaybı olmadan nasıl yeniden başlatacağınızı gösterir.

## Betikten mesaj gönderme

```bash
hermes-rs send --to telegram:CHAT_ID "Build finished"
hermes-rs send --to telegram:CHAT_ID:THREAD_ID "Build finished"
hermes-rs send --to telegram:CHAT_ID --new-topic "Build" "Build started"
```

`--new-topic` özel sohbette bir konu oluşturur ve adresini yazdırır. `-q` başarı mesajını gizler, ama adres yine yazdırılır. Bunun için botta Threaded Mode açık olmalıdır. Komut metni stdin'den de okur.

Ajanın bu komuta ihtiyacı yoktur. Mesajları `send_message` aracıyla gönderir.

Metin Markdown biçimindedir. `platforms.telegram.parse_markdown: false` düz metin gönderir. Bu ayar botun yanıtları için de geçerlidir.

## Token nereden gelir

Hermes token'ı şu sırayla arar:

1. ortamdaki `TELEGRAM_BOT_TOKEN`;
2. `<home>/.env` dosyasındaki `TELEGRAM_BOT_TOKEN`;
3. `config.yaml` dosyasındaki `platforms.telegram.token`.

`platforms.telegram.base_url: http://HOST:PORT` istekleri kendi Bot API sunucunuza gönderir.

## Terminal sohbetine Telegram'da devam etme

Bir terminal sohbeti bir konuya yazınca bu konu o sohbetin konusu olur.

- Konuya yazdığınız mesaj, açık terminale girdi olarak gelir ve geçerli turu keser.
- Bir alt ajanın mesajına verilen yanıt o alt ajana gider.
- Terminal kapalıysa bot, turu sohbetin klasöründe çalıştırır ve konuda yanıt verir.
- Telegram'dan gelen bir metin, terminalin tehlikeli bir komutunu asla onaylamaz.

| `platforms.telegram` içindeki ayar | Sonuç |
|---|---|
| `autostart: false` | Terminal botu başlatmaz |
| `report_turns: true` | Her terminal turunun yanıtı konuya da gider |

Ajan kendi konusunu `read_topic` aracıyla okur.

## Botu iş kaybı olmadan yeniden başlatma

```bash
hermes-rs gateway restart --detach
```

Ayrı bir süreç tüm turların, alt ajanların, arka plan görevlerinin ve zamanlanmış görevlerin bitmesini bekler. Bekleme için süre sınırı yoktur ve bot bu sırada yanıt vermeye devam eder. Ardından yeni bot aynı argümanlar, klasör ve ortamla başlar.

Hermes yeni botu 15 saniye izler. Bot başlamazsa önceki program `<home>/backup/hermes-gateway-prev` konumundan yeniden başlar. Log, `<home>/logs/gateway-restart.log` dosyasındadır.

Başka bir derlemeyi başlatmak için `--binary PATH` ekleyin.

`--detach` olmadan `gateway restart` işi hemen durdurur ve botu bu terminalde başlatır. Çalışan alt ajanlar kaybolur.

## Yeniden başlatmadan sonra ne kalır

- Sohbetler ve ayarları `<home>/gateway/sessions` klasöründe kalır.
- Yeniden başlatmanın yarıda kestiği tur, sohbetindeki son etkinliğin üzerinden 1 saatten az geçtiyse devam eder.
- `/yolo` modu yeniden başlatmadan sonra kapalıdır.
- `gateway restart` yeniden başlatma sırasında gelen mesajlara yanıt verir. `gateway start` bot kapalıyken gelen mesajlara yanıt vermez.

## Telegram istekleri sınırlarsa

Telegram 429 hatasını döndürünce `send` bekleme süresini yazdırır, bekler ve yeniden dener. En fazla 3 kez bekler. Telegram 300 saniyeden uzun bir süre isterse komut hemen başarısız olur.

`hermes-rs -v send …` her isteği metin ve token olmadan gösterir. Bot için `RUST_LOG=hermes_gateway=debug` değişkenini tanımlayın.

Botu terminal başlattıysa log `<home>/logs/gateway-autostart.log` dosyasındadır.

---

[İçindekiler](README.md) · Sonraki: [İzinler ve riskler](permissions.md)
