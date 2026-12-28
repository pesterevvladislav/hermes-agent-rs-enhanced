# Komutlar

Bu sayfa programın komutlarını ve sohbetin komutlarını listeler. `hermes-rs --help` ve `/help` aynı bilgileri sizdeki sürüm için gösterir.

## Programın komutları

Bu komutları `hermes-rs` sözcüğünden sonra yazın.

### Sohbet ve görevler

| Komut | Amacı |
|---|---|
| komut yok | Sohbeti açar |
| `chat -q "TEXT"` | Tek bir istek çalıştırır ve biter |
| `send` | Telegram'a mesaj gönderir |
| `cron` | Görevleri zamanlanmış olarak çalıştırır: `list`, `create`, `delete`, `pause`, `resume`, `run`, `history` |
| `sessions` | Kayıtlı sohbetleri listeler, dışa aktarır, yeniden adlandırır ve siler |

### Yapılandırma

| Komut | Amacı |
|---|---|
| `setup` | Kurulum sihirbazını başlatır |
| `auth` | Giriş ve çıkış yapar: `login`, `login-key`, `import`, `logout`, `status` |
| `model` | Modelleri erişim ve fiyat bilgisiyle gösterir |
| `config` | Ayarları gösterir, kontrol eder ve değiştirir |
| `profile` | Profilleri listeler, oluşturur ve değiştirir |
| `memory` | Bir bellek hizmeti bağlar: `setup`, `status`, `off` |

### Araçlar ve uzantılar

| Komut | Amacı |
|---|---|
| `tools` | Araçları açar ve kapatır |
| `skills` | Becerileri bulur, kurar ve kontrol eder |
| `plugins` | Eklentileri kurar ve günceller |
| `mcp` | MCP sunucularını yönetir |

### Sunucular

| Komut | Amacı |
|---|---|
| `gateway` | Mesajlaşma uygulamalarının botunu başlatır, durdurur ve yeniden başlatır |
| `serve` | HTTP API'yi ağ geçidi ve zamanlayıcıyla birlikte başlatır |
| `acp` | Bir editör bağlar |
| `cloud` | Ajanları bulutta çalıştırır |

### Bakım

| Komut | Amacı |
|---|---|
| `doctor` | Kurulumdaki sorunları bulur |
| `status` | Durumu gösterir |
| `logs` | Log dosyasını gösterir, `-f` onu canlı izler |
| `backup`, `import` | Ayarları yedekler ve geri yükler |
| `update`, `version`, `uninstall` | Programı günceller, sürümü gösterir, programı kaldırır |
| `completion` | Kabuğunuz için tamamlama betiğini yazdırır |

### Ortak seçenekler

| Seçenek | Amacı |
|---|---|
| `-c`, `--continue` | En yeni sohbeti açar |
| `--resume ID` | Bir sohbeti kimliğiyle açar |
| `-m MODEL` | Modeli seçer |
| `-p NAME` | Profili seçer |
| `-v` | Daha fazla ayrıntı gösterir |
| `--fullscreen` | Tam ekran modunu kullanır |

## Sohbetin komutları

Listeyi görmek için `/` yazın. Enter işaretli komutu çalıştırır.

### Sohbet ve geçmiş

| Komut | Amacı |
|---|---|
| `/new`, `/clear` | Yeni bir sohbet başlatır. Telegram'da `/clear`, `/reset` gibi geçerli sohbeti temizler |
| `/reset` | Geçerli sohbeti temizler |
| `/retry` | Son mesajı yeniden gönderir |
| `/undo`, `/redo`, `/rewind` | Mesajlarda geri ve ileri gider |
| `/resume [ID]`, `/sessions` | Kayıtlı bir sohbeti açar |
| `/save`, `/load`, `/export [PATH]` | Sohbeti kaydeder, yükler ve dışa aktarır |
| `/title`, `/history`, `/copy [N]` | Başlık, mesajlar, bir yanıtın kopyası |

### Çalışmayı yönetme

| Komut | Amacı |
|---|---|
| `/stop [ID]` | Çalışmayı veya bir alt ajanı durdurur |
| `/steer [ID] TEXT` | Çalışma sırasında ajanı veya bir alt ajanı yönlendirir |
| `/queue TEXT` | Metni geçerli turdan sonra gönderir |
| `/background TEXT` | Bir arka plan görevi başlatır |
| `/agents` | Alt ajanları gösterir |
| `/restart` | Programı aynı sohbetle yeniden başlatır |

### Planlar, hedefler ve itibar

| Komut | Amacı |
|---|---|
| `/plan`, `/sync`, `/review`, `/progress` | Bir [planla](plans-and-goals.md) çalışır |
| `/goal` | Bir [hedefle](plans-and-goals.md#hedef-belirleme) çalışır |
| `/honor`, `/score`, `/study` | [Puanı ve dersleri](honor.md) gösterir ve değiştirir. `/score`, `/honor` ile aynıdır |

### Dosyalar ve resimler

| Komut | Amacı |
|---|---|
| `/cd [PATH]` | Çalışma klasörünü gösterir veya değiştirir |
| `/diff` | Git'teki değişiklikleri gösterir |
| `/rollback [N]` | Son turların dosyalarını geri yükler |
| `/paste`, `/image PATH` | Bir resim ekler |
| `/init [NOTES]` | `AGENTS.md` dosyasını yazar |

### Model ve bağlam

| Komut | Amacı |
|---|---|
| `/model [NAME]` | Modeli gösterir veya değiştirir |
| `/reasoning` | Akıl yürütmeyi gizler veya gösterir |
| `/usage` | Token sayısını, maliyeti ve kotayı gösterir |
| `/context`, `/compress` | Bağlamı gösterir veya sıkıştırır |
| `/memory` | Ajanın belleğini gösterir |
| `/personality` | Kişiliği gösterir veya değiştirir |

### Ayarlar ve araçlar

| Komut | Amacı |
|---|---|
| `/config` | Ayarları gösterir veya değiştirir |
| `/tools`, `/skills`, `/plugins`, `/mcp` | Nelerin bağlı olduğunu gösterir |
| `/reload_mcp` | MCP sunucularını ayarlardan yeniden okur |
| `/verbose` | Araç satırlarını gizler veya gösterir |
| `/yolo` | Tehlikeli komutlarla ilgili soruları kapatır veya açar |
| `/policy` | Politikaları yönetir. `HERMES_POLICY_ADMIN_TOKEN` gerektirir. |
| `/status`, `/help`, `/quit` | Durum, yardım, çıkış |

---

[İçindekiler](README.md) · Sonraki: [Entegrasyonlar](integrations.md)
