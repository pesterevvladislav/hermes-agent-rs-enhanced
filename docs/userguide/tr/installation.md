# Kurulum

Bu sayfa Hermes'i nasıl derleyeceğinizi, ilk sohbeti nasıl başlatacağınızı ve ayarları Python Hermes'ten nasıl ayrı tutacağınızı gösterir.

## Tek komutla kurulum

Kurulum programı yönetici izni gerektirmez. Geçerli kullanıcı için `hermes-rs` komutunu ekler ve ayarları `~/.hermes-rs` klasöründe tutar.

**Linux**

```bash
curl -fsSL https://raw.githubusercontent.com/pesterevvladislav/hermes-agent-rs-enhanced/refs/heads/main/scripts/install.sh | sh
```

**macOS**

```bash
curl -fsSL https://raw.githubusercontent.com/pesterevvladislav/hermes-agent-rs-enhanced/refs/heads/main/scripts/install.sh | sh
```

**Windows (PowerShell)**

```powershell
irm https://raw.githubusercontent.com/pesterevvladislav/hermes-agent-rs-enhanced/refs/heads/main/scripts/install.ps1 | iex
```

Yeni bir terminal açın. Ardından bir model bağlayın ve ajanı başlatın:

```bash
hermes-rs setup
hermes-rs
```

Sonraki iki bölüm yalnızca programı kaynak koddan derliyorsanız gerekir.

## Derleme ve başlatma

Git, Rust ve Cargo gerekir. Şu komutları deponun kök klasöründe çalıştırın:

```bash
cargo build -p hermes-cli
scripts/hermes setup
scripts/hermes
```

`setup` sizden bir model ve bir anahtar ister. Yazdığınız anahtar ekranda görünmez.

Sohbette bir model seçin ve görev verin:

```text
/model
CLI'nin giriş noktasını bul ve bir isteğin modele nasıl ulaştığını açıkla.
```

Bir betikten tek bir görev çalıştırmak için `chat -q` kullanın:

```bash
scripts/hermes chat -q "Show which files are changed in Git"
```

## hermes-rs komutunu oluşturma

Diğer sayfalar kısa adı, yani `hermes-rs` komutunu kullanır. `~/.local/bin` klasörünü `PATH` değişkeninize ekleyin, ardından bağlantıyı bir kez oluşturun:

```bash
mkdir -p "$HOME/.local/bin"
ln -s "$PWD/scripts/hermes" "$HOME/.local/bin/hermes-rs"
hermes-rs
```

Betik, `target/debug/hermes` ve `target/release/hermes` derlemelerinden yeni olanı başlatır. Kaynak kodu değiştirdikten sonra yeniden derleyin. `HERMES_USE_CARGO=1 hermes-rs` programı her zaman Cargo üzerinden başlatır.

## Python Hermes ile yan yana kullanma

İki program ayarlarını paylaşmaz:

| Program | Ayar klasörü |
|---|---|
| Python `hermes` | `~/.hermes` |
| `hermes-rs` | `~/.hermes-rs` |

Her klasörün kendi `config.yaml` ve `.env` dosyası vardır. `HERMES_HOME` değişkeni başka bir klasör seçer. Bu kılavuzda `<home>`, kullanılan klasör anlamına gelir.

Programı betik olmadan doğrudan başlatırsanız `~/.hermes` klasörünü kullanır. Ayarları ayrı tutmak için `HERMES_HOME` değişkenini tanımlayın.

## Profil kullanma

Profil, `<home>/profiles/<name>` klasöründe duran ayrı bir ayar kümesidir. Profili `-p` ile seçin:

```bash
hermes-rs -p work
```

Başlatma betiği iki bağlantı adını da tanır. Bu adlar `master-codex` ve `master-opencode` profillerini seçer:

```bash
ln -s "$PWD/scripts/hermes" "$HOME/.local/bin/hermes-rs-codex"
ln -s "$PWD/scripts/hermes" "$HOME/.local/bin/hermes-rs-opencode"
```

Python Hermes'ten bir profil kopyalarsanız giriş bilgilerini, kancaları ve onay kurallarını kontrol edin. Bir OpenCode Console profili Responses API'yi ve erişim token'ını yazdıran bir komut olan `key_cmd` ayarını kullanabilir. Bu durumda Console çalışma alanının kuralları her araç çağrısı için geçerlidir ve çağrıyı engelleyebilir.

## Yayın sürümünü derleme

```bash
cargo build --release -p hermes-cli
```

Dosya `target/release/hermes` konumundadır. Onu aynı sisteme ve işlemci türüne sahip başka bir bilgisayara kopyalayabilirsiniz.

## Docker'da çalıştırma

Bu deponun `Dockerfile` dosyası programı derler ve tüm verileri `/data` klasöründe tutar. Bu klasöre kalıcı bir birim bağlayın. Konteyner root olarak değil, `hermes` kullanıcısıyla çalışır.

## Lumio Research derlemesini kurma

Bu proje, Lumio Research'ün Rust sürümünü temel alır. Onların derlemeleri bu depodan daha eskidir veya farklı özellikler içerir.

Kurulum betiği sisteminizi ve işlemcinizi kendisi belirler:

```bash
curl -fsSL https://raw.githubusercontent.com/Lumio-Research/hermes-agent-rs/main/scripts/install.sh | bash
```

Cargo aynı projeyi Git'ten derleyebilir:

```bash
cargo install --git https://github.com/Lumio-Research/hermes-agent-rs hermes-cli --locked
```

Ayrıca [hazır dosyalar](https://github.com/Lumio-Research/hermes-agent-rs/releases) ve `ghcr.io/lumio-research/hermes-agent-rs` Docker imajı da vardır. Bu imaj verilerini `/root/.hermes` klasöründe tutar.

---

[İçindekiler](README.md) · Sonraki: [Modeller ve hesap girişi](models.md)
