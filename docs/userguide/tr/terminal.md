# Terminal

Bu sayfa terminal sohbetinde nasıl çalışacağınızı gösterir: mesaj yazma, dosya ekleme, ekranı okuma ve ajanı çalışırken yönlendirme.

## @ ile dosya bulma

`@` işaretini ve yolun bir bölümünü yazın. Hermes tüm klasör ağacını arka planda arar ve eşleşmeleri hemen gösterir.

Arama, `.gitignore` içindeki dosyaları atlar. Onları da görmek için `display.respect_gitignore: false` ayarını kullanın. Gizli bir dosyayı bulmak için noktayla başlayın, örneğin `@.gitignore`.

## Resim ekleme

| İşlem | Sonuç |
|---|---|
| Ctrl+V veya `/paste` | Panodaki resmi ekler |
| `/image PATH` | Bir resim dosyası ekler |
| Resmi pencereye bırakma | Bu resmi ekler |

Hermes PNG, JPEG, GIF ve WebP biçimlerini kabul eder. Büyük resimleri küçültür ve bir kopyasını `<home>/images` klasöründe saklar.

Resim, metin alanında `[Image #1]` olarak görünür. Backspace tuşuna bir kez basınca işaretin tamamı silinir ve resim gönderilmez. Yapıştırılan uzun bir metin için de aynısı geçerlidir.

Model resimleri göremiyorsa Hermes `vision_analyze` aracını kullanır. Bu araç yoksa mesajınız metin alanında kalır ve Hermes nedenini bildirir.

## Çalışmayı izleme

Akıl yürütme, metin ve araç çağrıları gerçekleştikleri sırayla görünür. Her araç çağrısı bir satırdır:

```text
💻 $ cargo test  12.4s
```

Başarısız bir çağrı kırmızı `✗` ile başlar ve nedeniyle biter, örneğin `[exit 1]`. Son yanıt `☤ Hermes` başlığının altında yer alır.

| Yapmak istediğiniz | Kullanın |
|---|---|
| Son çağrının çıktısını açmak | Çalışma sırasında metin alanı boşken Enter |
| Akıl yürütmeyi gizlemek veya göstermek | `/reasoning` |
| Akıl yürütmeyi baştan gizlemek | `display.show_reasoning: false` |
| Araç satırlarını gizlemek veya göstermek | `/verbose` |
| Emojilerin yerine nokta koymak | `display.tool_icons: false` |
| Tam ekran modunu kullanmak | `hermes-rs --fullscreen` |

## Durum satırını okuma

Metin alanının altındaki satır modeli, bağlam boyutunu ve şu işaretleri gösterir:

| İşaret | Anlamı |
|---|---|
| `◎` | İstemin önbellekten gelen bölümü |
| `●` veya `○ cold` | İstem önbelleği etkin (kalan dakikalarla birlikte) veya sona ermiş |
| `◷` | Ortalama istek süresi |
| `↑` | Hız |
| `⏲` | Son turun süresi |
| `✓` | Son yanıttan bu yana geçen süre |

Satırda ayrıca sohbetin ne kadar önce başladığı, klasör ve Git dalı görünür. Dar bir pencere daha az öğe gösterir.

## Ajan çalışırken yazma

Çalışma sırasında gönderdiğiniz mesaj kuyruğa girer.

| Tuş | Sonuç |
|---|---|
| Enter | Mesajı kuyruğun sonuna koyar. Geçerli tur devam eder. |
| Metin alanı boşken ↑ | Kuyruktaki bir mesajı düzenlemek için açar. Enter onu kuyruğun başına geri koyar. |
| Ctrl+X, ardından Ctrl+S | Kuyruğu hemen gönderir. Bekleyen normal bir mesaj varsa geçerli tur durur. |
| Ctrl+Enter | kitty klavye protokolünü destekleyen terminallerde aynı işi yapar |
| Kuyruktaki bir mesajda Ctrl+X | Mesajı siler. Hemen ardından Ctrl+S'ye basarsanız silinen metin ilk sırada gönderilir. |
| Ctrl+X'ten sonra Esc | İkinci tuşu beklemeyi iptal eder |

Hermes normal mesajları, ilk `/command` veya `!` satırına kadar tek bir istekte birleştirir. Komutlar teker teker çalışır.

Kuyruk başlığı, terminalinizde hangi tuşların çalıştığını gösterir. Ctrl+Enter sizde Enter gibi davranıyorsa Ctrl+X, ardından Ctrl+S kullanın. WezTerm'de `wezterm.lua` dosyasına `enable_kitty_keyboard = true` yazın.

Ajanı durdurmadan yönlendirmek için `/steer TEXT` yazın. Ajan bu metni bir sonraki araç çağrısından sonra okur.

## Çalışmayı durdurma

| Komut | Ne durur |
|---|---|
| Ctrl+C | Geçerli tur. Arka plandaki alt ajanlar devam eder. |
| `/stop` | Geçerli tur ve arka plandaki tüm alt ajanlar |

Hermes modele giden isteği sonlandırır ve çalışan komuttan durmasını ister. 2 saniye sonra komutu zorla sonlandırır. Yanıtın tamamlanan bölümü sohbette kalır.

## Programı yeniden başlatma

`/restart` Hermes'i aynı terminalde yeniden başlatır ve aynı sohbeti açar. Bu komutu yeni bir derlemeden sonra kullanın. Model, hedef, kuyruk ve arka plandaki alt ajanlar devam eder.

- Tur sırasında `/restart` önce turu durdurur. Ajan, yarıda kesilen çağrıyı kontrol etmesi için bir not alır.
- `terminal` aracının arka plan komutu çalışmaya devam eder. Çıktısını Hermes'in okuduğu süreç ise durur ve ajan bununla ilgili bir not alır.
- Kuyrukta `/` veya `!` ile başlayan satırlar yalnızca gösterilir, çalıştırılmaz.
- Program dosyası yoksa Hermes yeniden başlatmayı reddeder ve hiçbir şey durmaz.

---

[İçindekiler](README.md) · Sonraki: [Oturumlar ve geçmiş](sessions.md)
