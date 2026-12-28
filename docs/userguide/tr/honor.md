# İtibar ve dersler

İtibar (Honor), ajana verdiğiniz bir puandır. Düşük puan ajanı kısıtlar ve her ciddi hata yazılı bir derse dönüşür. İtibar varsayılan olarak kapalıdır.

## İtibarı açma

Sohbette `/honor on` kullanın veya ayarı `config.yaml` dosyasına yazın:

```yaml
honor:
  enabled: true
  mode: observe
  lessons_dir: ~/lessons
```

| Mod | Sonuç |
|---|---|
| `observe` | Hermes yalnızca puanları sayar ve dersleri saklar |
| `enforce` | Bunlara ek olarak düşük puan ajanı kısıtlar. Varsayılan mod budur. |

## Puanı okuma

Puan −25 ile +25 arasındadır. Bir yıldız 5 puandır. Puanı metin alanının üstündeki satır gösterir:

```text
H +4  │  Honor −6 ★⯪
```

`Honor` bu oturumun puanıdır. Yeni bir oturum 0'dan başlar. `H` ise uzun dönemli puandır: proje, ajan ve akıl yürütme düzeyi için ayrı ayrı hesaplanan üç medyanın medyanıdır.

## Puan nasıl değişir

İtibarı yalnızca siz verirsiniz. Ajan onu kendi kontrolleriyle kazanamaz.

| Olay | Puan |
|---|---|
| `/honor +N` gönderirsiniz (N, 1 ile 25 arasında) | +N |
| Önceden başarısız olan `! COMMAND` kontrolünüz, hiçbir testi değiştirmeyen bir düzenlemeden sonra geçer | +2 |
| `/honor -N` gönderirsiniz (N, 1 ile 25 arasında) | −N |
| Ajanın bir düzenlemesi, önceden geçen bir kontrolü bozar | −5 |
| Ajanın yaptığı bir şeyi yasaklarsınız (“bunu bir daha asla yapma”) | −5 |
| Ajan aynı başarısız çağrıyı değiştirmeden tekrarlar | −1 |

Yanlışlıkla verilen `/honor -10` puanını geri almak için `/honor +10` gönderin.

## Düşük puanın etkisi

Bu adımlar yalnızca `enforce` modunda çalışır:

| Puan | Sonuç |
|---|---|
| −5 | Ajan nedenleri görür |
| −10 | Ajan dersleri yazmak zorundadır |
| −15 | Ders yazılana kadar dosya araçları kapanır |
| −20 | Siz puanı da −15'in üstüne çıkarana kadar dosya araçları kapalı kalır |
| −25 | Tur durur ve hedef `/goal resume` komutuna kadar duraklar |

Terminal açık kalır, böylece ajan nedeni aramaya devam edebilir. İtibar, onayları ve koruma kurallarını hiçbir zaman değiştirmez.

## Dersler

3 veya daha fazla puanlık bir cezadan sonra ajan `What:`, `Why:` ve `Right:` bölümlerinden oluşan bir ders yazar. `Match:` satırı isteğe bağlıdır. Hermes dosyayı kontrol eder ve benzer bir çağrıdan önce dersi gösterir.

| Komut | Sonuç |
|---|---|
| `/honor` | Puanları ve nedenleri gösterir |
| `/honor on`, `/honor off` | İtibarı açar veya kapatır ve ayarı kaydeder |
| `/study` | Dersleri gösterir |
| `/study quiz` | Ajana bir ders hakkında soru sorar |

Telegram'da itibarı yalnızca bir yönetici değiştirebilir. Yönetici tanımlı değilse `allowed_users` listesindeki her kullanıcı bunu yapabilir. Telegram'da `on` ve `off` ancak bot yeniden başladıktan sonra etkili olur.

## Verilerin yeri

- Dersler: `honor.lessons_dir` klasörü, varsayılan olarak `<home>/lessons`.
- Puanlar: `<home>/honor.db`.
- Kayıt dosyaları: `/var/log/hermes-rs` klasöründeki `honor-project.jsonl`, `honor-agent.jsonl`, `honor-effort.jsonl` ve `honor-session.jsonl`. Bu klasörü oluşturun ve kullanıcınıza yazma izni verin. Klasör yoksa satırlar veritabanında bekler.

Ajan sizin kullanıcınızla çalışır. İtibar hatalara karşı yardımcı olur, kendini bilerek gizleyen bir programa karşı koruma sağlamaz.

---

[İçindekiler](README.md) · Sonraki: [Komutlar](commands.md)
