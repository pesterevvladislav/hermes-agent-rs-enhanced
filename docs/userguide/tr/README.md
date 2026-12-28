# Hermes Agent kullanım kılavuzu

Hermes, Rust ile yazılmış bir yapay zekâ ajanıdır. Dosyaları okur ve değiştirir, komut çalıştırır, web'de arama yapar ve tarayıcı kullanır. Ona terminalden, Telegram'dan veya bir HTTP API üzerinden görev verirsiniz.

Hermes'i ilk kez mi kullanıyorsunuz? Önce [Kurulum](installation.md), sonra [Modeller ve hesap girişi](models.md) sayfasını okuyun. Bu iki sayfadan sonra ilk sohbetinizi başlatabilirsiniz.

## İçindekiler

### Başlangıç

| Sayfa | Ne öğrenirsiniz |
|---|---|
| [Kurulum](installation.md) | Programı derleme, Python Hermes ile yan yana çalıştırma, profil kullanma |
| [Modeller ve hesap girişi](models.md) | Abonelik veya anahtarla giriş yapma, model değiştirme, Ollama kullanma |

### Günlük kullanım

| Sayfa | Ne öğrenirsiniz |
|---|---|
| [Terminal](terminal.md) | Mesaj yazma, `@` ile dosya bulma, resim ekleme, mesaj kuyruğunu kullanma |
| [Oturumlar ve geçmiş](sessions.md) | Sohbete devam etme, sohbeti dışa aktarma, değişiklikleri geri alma, bağlamı sıkıştırma |
| [Planlar ve hedefler](plans-and-goals.md) | İş başlamadan planı onaylama, ajanı hedefe ulaşana kadar çalıştırma |
| [Alt ajanlar](subagents.md) | Görevin bölümlerini başka ajanlara verme ve onları canlı izleme |

### Telegram

| Sayfa | Ne öğrenirsiniz |
|---|---|
| [Telegram botu](telegram.md) | Botu oluşturma, kimlerin kullanabileceğini seçme, konularda çalışma |
| [Telegram: betikler ve yeniden başlatma](telegram-operations.md) | Betikten mesaj gönderme, bir konuyu terminale bağlama, botu yeniden başlatma |

### Güvenlik ve denetim

| Sayfa | Ne öğrenirsiniz |
|---|---|
| [İzinler ve riskler](permissions.md) | Hangi komutların onayınızı gerektirdiği ve “Always Allow” düğmesinin neye izin verdiği |
| [İtibar ve dersler](honor.md) | Ajana puan verme ve hatalarından ders almasını sağlama |

### Başvuru

| Sayfa | Ne öğrenirsiniz |
|---|---|
| [Komutlar](commands.md) | Programın ve sohbetin tüm komutları |
| [Entegrasyonlar](integrations.md) | HTTP API, MCP, editörler, kancalar, Docker ve SSH terminalleri |
| [Geliştirme](development.md) | Kaynak kodun yapısı, istemci uygulamaları, testler |

## Bu kılavuzda geçen terimler

| Terim | Anlamı |
|---|---|
| `hermes-rs` | Programı başlatan komut. Nasıl oluşturulduğunu [kurulum sayfasında](installation.md) bulabilirsiniz. |
| `<home>` | Ayarlarınızın bulunduğu klasör, varsayılan olarak `~/.hermes-rs` |
| Tur | Sizin bir mesajınız ve ajanın yanıt verene kadar yaptığı tüm iş |
| Oturum | Geçmişiyle birlikte bir sohbet |
| Ağ geçidi | Ajanı Telegram'a ve diğer mesajlaşma uygulamalarına bağlayan süreç |

## Diğer diller

[English](../en/README.md) · [Русский](../ru/README.md) · [日本語](../ja/README.md) · [简体中文](../zh-CN/README.md) · [繁體中文](../zh-TW/README.md) · [Français](../fr/README.md) · [Deutsch](../de/README.md) · [Srpski](../rs/README.md) · [Italiano](../it/README.md) · [Español](../es/README.md) · [Türkçe](../tr/README.md) · [Português](../pt-BR/README.md) · [العربية](../ar/README.md) · [한국어](../ko/README.md)
