<div align="center">
  <img src="https://deepnodestudios.net/DDM/assets/deepnode-app-icon.png" width="96" alt="DeepNode Download Manager">
  <h1>DeepNode Download Manager</h1>
  <p><strong>Windows, macOS ve Linux için hızlı, akıllı ve çok kanallı açık kaynak indirme yöneticisi.</strong></p>
  <p><a href="README.md">English</a> · <a href="README.tr.md"><strong>Türkçe</strong></a></p>
  <p>
    <a href="https://github.com/deepnodestudios/deepnode-download-manager/releases/latest"><img src="https://img.shields.io/github/v/release/deepnodestudios/deepnode-download-manager?label=s%C3%BCr%C3%BCm" alt="Sürüm"></a>
    <img src="https://img.shields.io/badge/platform-Windows%20%7C%20macOS%20%7C%20Linux-2979FF" alt="Platform">
    <a href="https://deepnodestudios.net/DDM/"><img src="https://img.shields.io/badge/site-deepnodestudios.net%2FDDM-2DE1C2" alt="Web sitesi"></a>
    <img src="https://img.shields.io/badge/reklam%20%2F%20izleyici-yok-success" alt="Reklam ve izleyici yok">
  </p>
</div>

---

<p align="center">
  <img src="screenshots/v2-main-tr.png" alt="DeepNode Download Manager — ana ekran" width="85%">
</p>

## Özellikler

- **Çok parçalı indirme motoru** — dosyalar 8/16 parçaya bölünüp paralel bağlantılarla indirilir; bağlantınızın tamamı kullanılır.
- **Duraklat / devam ettir / yeniden başlat** — yarım kalan indirmeler veri kaybı olmadan sürdürülür.
- **Video yakalama** — YouTube, Vimeo, TikTok, Twitch ve benzeri platformlardan `yt-dlp` ve `ffmpeg` ile video/ses indirme.
- **Tarayıcı entegrasyonu** — Chrome / Edge / Brave / Firefox için Manifest V3 eklentisi: medya üzerinde yüzen indirme butonu, sağ tık ile "DeepNode ile indir" ve sayfa medya tarayıcısı (Grabber). Bkz. [`browser-extension/`](browser-extension/README.md).
- **Kuyruk ve zamanlayıcı** — eşzamanlı indirme limitleri, toplu indirme listeleri ve gece saatlerine planlanmış indirmeler.
- **Akıllı kategoriler** — indirmeler Video, Müzik, Belgeler, Programlar, Arşiv ve Görseller klasörlerine otomatik ayrılır.
- **Gerçek zamanlı istatistik** — canlı hız grafiği ve parça (chunk) bazında ilerleme göstergesi.
- **Yerel ve hafif** — Rust ile yazıldı: anında açılır, 1.x sürümlerine göre çok daha az bellek kullanır.
- **Görev çubuğunda ilerleme** — dosyalar indikçe görev çubuğundaki simgenin kutusu dolar.
- **Karanlık / aydınlık tema** — sistem tercihinizi izleyen modern arayüz; liste geniş ya da kompakt görünebilir.
- **14 dil** — Türkçe, İngilizce, İspanyolca, Portekizce, Rusça, Almanca, Fransızca, Çince, Arapça, Hintçe, Endonezce, Vietnamca, Japonca ve Korece.
- **Yerleşik güncelleme kontrolü** — yeni sürüm çıktığında haberdar olun.
- **Tasarımı gereği özel** — reklam yok, kişisel veri takibi yok; anonim hata ve çökme telemetrisi Ayarlar'dan dilediğiniz zaman kapatılabilir. Tüm veriler bilgisayarınızda kalır.

## İndirme

En güncel sürümü [**GitHub Releases**](https://github.com/deepnodestudios/deepnode-download-manager/releases/latest) sayfasından veya ürün sayfasından indirin: **[deepnodestudios.net/DDM](https://deepnodestudios.net/DDM/)**

- **Windows 10/11 (64-bit):** NSIS kurulum dosyası (`*Setup*.exe`, ~59 MB). Kurulu sürümler kendini günceller; 1.x'ten 2.0'a geçiş de böyledir.
- **macOS (Apple Silicon ve Intel):** `.dmg` disk kalıbı (`*-macos-arm64.dmg` / `*-macos-x64.dmg`).
  - *İlk açılış (imzasız sürüm):* Ücretli Apple Geliştirici sertifikasıyla imzalanmadığı için uygulamayı bir kez açıp uyarıyı kapatın, ardından **Sistem Ayarları → Gizlilik ve Güvenlik** bölümünden **Yine de Aç** düğmesine tıklayın (veya Terminal'de: `xattr -dr com.apple.quarantine "/Applications/DeepNode Download Manager.app"`).
- **Linux (x86_64):** Taşınabilir `.AppImage` veya Debian/Ubuntu `.deb` paketi.
- `yt-dlp` ve `ffmpeg` tüm paketlerin içindedir; ayrıca bir şey kurmanız gerekmez.

## Teknoloji Altyapısı

| Katman | Teknoloji |
| --- | --- |
| İndirme motoru, kuyruk, yerel sunucu | Rust, tokio, reqwest (`rust/core`, `localhost:5000`) |
| Arayüz | Rust, [Slint](https://slint.dev) (`rust/app`) |
| Video | yt-dlp, ffmpeg |
| Kurulum | NSIS (Windows), DMG (macOS), AppImage ve deb (Linux) (`rust/installer`) |

## Kaynaktan Derleme

Gereksinimler: Windows'ta **Rust** araçları, [`bin/README.md`](bin/README.md) içinde anlatılan iki program ve kurulum dosyası için **NSIS 3**.

```powershell
cd rust
cargo run -p ddm                          # geliştirme
cargo test                                # testler
pwsh installer/package.ps1 -NoSign        # Windows kurulum dosyası → dist_rust/
```

Linux ve macOS için ([`bin/README.md`](bin/README.md) içindeki yardımcı araçları yerleştirdikten sonra):

```bash
bash rust/installer/package-linux.sh          # .AppImage + .deb → dist_rust/
bash rust/installer/package-macos.sh arm64    # veya x64 → .dmg → dist_rust/
```

## Proje Yapısı

```
├── rust/core/          # İndirme motoru, kuyruk, zamanlayıcı, video, güncelleyici, yerel sunucu
├── rust/app/           # Arayüz, işletim sistemi tümleşimi ve 14 dilin metinleri
├── rust/installer/     # Windows (NSIS), Linux (AppImage/deb) ve macOS (DMG) paketleme
├── browser-extension/  # Manifest V3 tarayıcı eklentisi (Chrome/Edge/Brave/Firefox)
├── bin/                # Pakete dahil yardımcı programlar
└── electron/, backend/, frontend/   # Önceki sürüm (1.x)
```

## Bağlantılar

- Web sitesi: [deepnodestudios.net/DDM](https://deepnodestudios.net/DDM/)
- Sürümler: [github.com/deepnodestudios/deepnode-download-manager/releases](https://github.com/deepnodestudios/deepnode-download-manager/releases)
- İletişim: [deepnodestudios@gmail.com](mailto:deepnodestudios@gmail.com)

<div align="center">
  <a href="https://slint.dev"><img src="https://raw.githubusercontent.com/slint-ui/slint/master/logo/MadeWithSlint-logo-whitebg.png" height="60" alt="Made with Slint"></a>
</div>

---

<div align="center"><a href="https://deepnodestudios.net">DeepNode Studios</a> tarafından geliştirildi</div>
