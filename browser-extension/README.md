# DeepNode Download Manager – Tarayıcı Entegrasyonu

**[English](README.en.md) · [Türkçe](README.md)**

Chrome / Edge / Brave için Manifest V3 eklentisi. Tarayıcıdaki indirmeleri yakalayıp
DeepNode Download Manager'a yönlendirir, medyanın (video/ses/resim) köşesinde bir **İndir**
butonu gösterir ve sayfadaki tüm indirilebilir bağlantıları toplayan bir **Grabber** paneli sunar.

## Özellikler
- **Videolarda İndir düğmesi** – fareyle videonun üstüne gelince köşede çıkar. Sürüklenebilir, sayfa boyunca gizlenebilir. Tıklayınca çözünürlükler gerçek boyutlarıyla listelenir.
- **Pencereden yönetim** – araç çubuğundaki simge; süren indirmeleri gösterir, duraklatır ve sürdürür, uygulamayı öne getirir (DeepNode 2.1 ve sonrası).
- **Bu sayfadaki videoyu indir / dosyaları bul** – pencereden, sağ tık menüsünden ya da kısayolla (Ctrl+Shift+1 ve Ctrl+Shift+2; tarayıcının uzantı kısayollarından değiştirilebilir). Bulunan dosyalar türüne göre süzülür, aranır, bağlantıları kopyalanır, tek tek ya da topluca indirilir.
- **Tarayıcı indirmelerini yakalama** – tarayıcı bir dosya indirmeye başladığında DeepNode devralır (kapatılabilir). Shift'e basılı tutup tıklanan dosyayı tarayıcı indirir.
- **Site bazında kapatma** – istenmeyen sitede tek dokunuşla susar.
- **Akış yedeği (HLS/DASH)** – video doğrudan indirilemiyorsa ağdan yakalanan yayın adresi kullanılır.
- 14 dil, açık ve koyu tema.

## Dosyalar
| Dosya | Ne |
|---|---|
| `strings.js` | Bütün metinler; çoğul biçimleriyle 14 dil |
| `ui.js` | Pencere ile sayfanın ortak simgeleri ve sayı biçimleri |
| `popup.*` | Araç çubuğundaki pencere |
| `content.*` | Sayfadaki düğme, kalite menüsü ve dosya paneli |
| `background.js` | Uygulamayla konuşma, indirme yakalama, menüler |
| `inject.js` | Sayfanın çektiği yayın listelerini bulur |

## YouTube / video siteleri nasıl çalışır
Uygulama, YouTube gibi sitelerin videolarını **yt-dlp** ile indirir. İlk video indirmende
uygulama `yt-dlp`'yi otomatik olarak indirir (`%USERPROFILE%\.deepnode\yt-dlp.exe`). En yüksek kalitede
ses+görüntü birleştirme için sistemde **ffmpeg** kurulu olması önerilir; yoksa uygulama birleştirme gerektirmeyen
(genelde 720p'ye kadar) mp4 formatını indirir. ffmpeg'i PATH'e eklersen yt-dlp otomatik kullanır.

## Kurulum (geliştirici modu)
Önce **DeepNode Download Manager** uygulamasını çalıştır (arka planda `localhost:5000` çalışmalı). Sonra tarayıcına göre:

### Chrome / Edge / Brave / Opera
1. Adres çubuğuna `chrome://extensions` yaz (Edge'de `edge://extensions`).
2. Sağ üstten **Geliştirici modu**'nu (Developer mode) aç.
3. **Paketlenmemiş öğe yükle** (Load unpacked) → bu `browser-extension` klasörünü seç.
4. Araç çubuğunda DeepNode simgesi çıkar. Simgeye tıklayıp durumu (bağlı/kapalı) görebilir, ayarları değiştirebilirsin.

### Firefox (140+)
1. Bu klasördeki `deepnode-extension-firefox.xpi` dosyasını Firefox penceresine sürükle (veya `about:addons` → dişli simgesi → **Eklentiyi dosyadan kur…**) ve **Ekle** ile onayla.
2. `about:addons` → DeepNode → **İzinler** sekmesinden tüm sitelere erişime izin ver.
3. Eklenti Mozilla (AMO) imzalıdır; kurulum **kalıcıdır**. Yeni sürüm imzalatma süreci için bkz. [SIGNING.md](SIGNING.md).

> Neden "kurulum sırasında otomatik" değil? Tarayıcılar (Chrome, Firefox) güvenlik nedeniyle bir uygulamanın kendilerine sessizce eklenti kurmasına izin vermez. Firefox paketi Mozilla imzalı olduğu için sürükle-bırak ile kalıcı kurulur; Chrome/Edge'de tek-tık kalıcı kurulum için eklentiyi Chrome Web Mağazası / Edge Add-ons'ta yayınlamak gerekir.

## Notlar
- Eklenti uygulamayla `http://localhost:5000/api/download/add` üzerinden konuşur. Uygulamada portu değiştirirsen, eklenti açılır penceresinden portu güncelle.
- Uygulama kapalıyken "yakala" seçeneği açık olsa bile tarayıcı indirmesi iptal edilmez (veri kaybı olmaması için önce uygulamaya gönderilir, ancak başarılıysa iptal edilir).
- YouTube gibi DRM/parçalı akışlarda video çoğu zaman `blob:` olur; buton ağdan yakaladığı en iyi akış adresini dener. Bazı korumalı içerikler indirilemeyebilir.
