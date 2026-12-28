# Planlar ve hedefler

Bu sayfa, ajan dosyaları değiştirmeden önce bir planı nasıl onaylayacağınızı ve ajanı görev bitene kadar nasıl çalıştıracağınızı gösterir.

## Önce plan yapma

```text
/plan Oturum başlığına göre arama ekle
```

Ajan görevi inceler ve bir kontrol listesiyle yanıt verir. Hermes bu listeyi çalışma klasöründeki `.hermes/plans/<date>_<time>-<task>.md` dosyasına kaydeder. Ardından planı onaylar, geri gönderir veya reddedersiniz. Onaylanan plan bir hedefe dönüşür ve iş başlar.

| Komut | Sonuç |
|---|---|
| `/plan use PATH` | Var olan bir planı yükler |
| `/plan show` | Geçerli planı gösterir |
| `/progress` | Biten maddelerin yüzdesini, geçerli maddeyi, son incelemeyi ve hedefi gösterir |
| `/sync` | Planı Git ile karşılaştırır ve işaretleri düzeltir |
| `/review [PATH]` | Temiz bağlamlı bir alt ajandan işi kontrol etmesini ister |

## Hedef belirleme

Hedef, ajanın siz mesaj yazmadan devam etmesini sağlar. Her turdan sonra bir model sonucu kontrol eder. Hedefe ulaşıldığında, bir engel çıktığında veya tur sınırına gelindiğinde iş biter.

| Komut | Sonuç |
|---|---|
| `/goal TEXT` | Plan olmadan bir hedef belirler |
| `/goal status` | Durumu gösterir |
| `/goal pause`, `/goal resume` | İşi durdurur ve sürdürür |
| `/goal clear` | Hedefi kaldırır |
| `/goal add TEXT`, `/goal remove N` | Hedefe bir koşul ekler veya hedeften bir koşul kaldırır |
| `/goal subgoals` | Koşulları gösterir |

Sınırı `goals.max_turns` belirler: varsayılan 20 tur, en fazla 255 tur. Arka plandaki alt ajanlar çalışırken hedef bekler ve tur harcamaz.

## Otomatik inceleme

Bir plan bitmiş görününce inceleme kendiliğinden başlar. İnceleme `APPROVE` veya `REQUEST_CHANGES` yanıtını verir. Ajan kritik ve önemli bulguları alır ve düzeltir. Üç retten sonra hedef duraklar. `/goal resume` üç deneme hakkı daha verir.

## Plan sırasında ajanın yapamadıkları

`/plan` ve `/sync` sırasında dosya araçları kapalıdır. `/plan` sırasında Linux çekirdeği de (Landlock) dosya oluşturan, değiştiren, yeniden adlandıran veya silen terminal komutlarını engeller. Bu yüzden derlemeler ve `cargo test` o sırada çalışmaz.

Landlock için Linux 6.2 veya daha yeni bir sürüm gerekir. Daha eski bir çekirdekte ve Docker, SSH veya bulut terminalinde Hermes bu tür komutları reddeder.

Koruma şunları **kapsamaz**:

- dosyaların izinleri ve zaman bilgileri;
- ağ;
- Unix soketleri, örneğin `docker.sock`;
- MCP sunucularının araçları;
- plandan önce başlamış arka plan alt ajanları.

`/sync` ve `/review` sırasında terminal komutları dosya yazabilir. Bunu yalnızca modele verilen talimat yasaklar.

## Kota bitmeden durma

Claude veya Codex aboneliğinde Hermes 5 saatlik kotayı izler ve hiçbir adım kaybolmasın diye zamanında durur.

```yaml
limits:
  warn_at: 10
  stop_at: 6
```

| Ayar | Kalan kota bu yüzdeye inince |
|---|---|
| `warn_at` | Yeni alt ajan başlamaz |
| `stop_at` | İş durur ve durum kaydedilir |

`0` değeri bu sınırı kapatır. `stop_at` sınırında şunlar olur:

1. Hermes tüm alt ajanları durdurur ve durumu sohbetin plan dosyasına yazar.
2. Ajan bu dosyadaki notlarını tamamlar. Başka hiçbir şey yapamaz.
3. Hermes dosyanın yolunu terminalde ve Telegram'da gösterir.
4. Siz devam ettirene kadar hedef duraklar. Kota sıfırlanınca kısıtlama kalkar.

Plan dosyası, sohbetin `docs/tasks` veya `docs/plans` klasöründe değiştirdiği son `.md` dosyasıdır. Böyle bir dosya yoksa Hermes `<home>/plans/<chat>.md` dosyasını kullanır.

---

[İçindekiler](README.md) · Sonraki: [Alt ajanlar](subagents.md)
