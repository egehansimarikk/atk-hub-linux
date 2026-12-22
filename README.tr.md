[English](README.md) | **Türkçe**

# ATK Hub Linux

VXE Dragonfly R1 SE+ fare için resmî olmayan, açık kaynaklı Linux kontrol paneli. Rust ve [Slint](https://slint.dev) ile yazıldı.
Fareyi `hidraw` üzerinden okur, ayarları yalnızca siz açıkça izin verdiğinizde değiştirir ve her yazmayı geri okuyarak doğrular.

> [!IMPORTANT]
> **Doğrulanmış donanım: VXE R1 SE+ (2,4 GHz alıcı `373B:1085` ve kablolu `3554:f58f`)**
>
> Diğer ATK / VXE modelleri **henüz doğrulanmadı** ve panel onları kendiliğinden seçmez, onlara komut göndermez. Destek eklenmesine güvenle yardımcı olabilirsiniz:
> **+ Cihaz Ekle**'yi açın, **Rapor Kopyala** (*Copy Report*) düğmesine basın ve sonucu bir
> [cihaz raporu kaydına](https://github.com/egehansimarikk/atk-hub-linux/issues/new?template=device-report.yml) yapıştırın.
> Rapor yalnızca sistem bilgilerinden oluşturulur. Fareye hiçbir şey gönderilmez.

Bu projenin ATK veya VXE ile bir bağlantısı yoktur ve bu şirketlerce onaylanmamıştır.

![Bağlı fareyi, bağlantı türünü ve pil düzeyini gösteren ana sayfa](docs/screenshots/home.png)
*Ana Sayfa: bağlı fare, bağlantı türü ve pil düzeyi.*

## İçindekiler

- [Özellikler](#özellikler)
- [Güvenlik modeli](#güvenlik-modeli)
- [Ekran görüntüleri](#ekran-görüntüleri)
- [Derleme](#derleme)
- [Kurulum](#kurulum)
- [İzinler (udev)](#izinler-udev)
- [Kullanım](#kullanım)
- [Otomatik profil geçişi](#otomatik-profil-geçişi)
- [Yapılandırma](#yapılandırma)
- [Sorun giderme](#sorun-giderme)
- [Cihaz bildirme](#cihaz-bildirme)
- [Proje yapısı](#proje-yapısı)

## Özellikler

**Fare ayarları**
- DPI aşamaları (değer, sayı, aktif aşama, LED rengi) ve DPI ışık efekti
- 1000 Hz'e kadar raporlama hızı, kalkış mesafesi (LOD), debounce, uyku süresi, Hareket Senkronizasyonu, Düz Çizgi Düzeltmesi,
  Dalgalanma Düzeltmesi ve sensör modu
- Tuşları beş fare tuşuna, DPI döngüsü / + / − işlevlerine atama ya da devre dışı bırakma. Tek Sol Tık tuşu korunur: başka bir tuş
  Sol Tık olarak atanmadan değiştirilemez.
- Fare üzerindeki profiller: geçiş, adlandırma, kopyalama, dosyaya aktarma ve dosyadan alma
- Makro yuvaları: okuma ve düzenleme. Makro yazma **deneyseldir**; bkz. [donanımda neler denendi](#donanımda-neler-denendi).
- Klavye kısayolu atamaları gösterilir ama panelden oluşturulamaz. Kodlamaları doğrulanmadı.

**Kablolu ve kablosuz algılama**
- Panel, alıcıyı ve USB kablosunu tanır; bağlantıyı tek renkli bir simgeyle gösterir.
- İkisi birden takılıysa kablo kullanılır ve alıcı açılmaz.
- Takma ve çıkarma, yoklama yapılmadan çekirdeğin netlink `uevent` iletileriyle algılanır.

**Test Merkezi** (*Testing Center*)
- Tuş, tekerlek ve istenmeyen çift tıklama algılama; eşik ayarlanabilir (20–200 ms, varsayılan 80 ms)
- CPS testi: serbest ya da 1, 5 veya 10 saniye süreli
- `evdev` zaman damgalarından hesaplanan, bilgisayarın gördüğü raporlama hızı. Bu, ayarlı değer değil, bilgisayara ulaşan değerdir.
  Fare yalnızca hareket ederken rapor gönderdiği için yavaş harekette değer düşük çıkar.
- Yalnızca sayfa açıkken `evdev` okur ve fareye hiçbir şey göndermez.

**Cam OSD**
- Düşük pil, DPI değişimi, profil geçişi ve otomatik geçiş için küçük kartlar
- Uygulama tarafından sağ altta, bir Wayland `wlr-layer-shell` yüzeyine çizilir. Tıklamalar arkaya geçer ve kart odağı hiç almaz.
- layer-shell olmayan ortamlarda (GNOME, X11) kartlar `org.freedesktop.Notifications` hizmetine gönderilir.

**Görünüm** (*Appearance*)
- Buzlu cam kartlarla duvar kâğıdı arka planı. Varsayılan `04_night_windowsill_left.jpg` uygulamanın içine derlenir.
- Kendi PNG, JPEG veya WebP görselinizi seçebilirsiniz. Duvar kâğıdı yalnızca koyu temada görünür.

**Masaüstü bütünleşmesi**
- Türkçe ve İngilizce arayüz. Sistem dilini izler ya da siz seçersiniz.
- Tepsi simgesi, isteğe bağlı oturumla başlatma ve yalnızca siz istediğinizde ya da açılışta etkinleştirdiğinizde çalışan güncelleme denetimi
- `atk-hub-daemon`, seçtiğiniz oyun veya program çalışırken fare üzerindeki profili değiştirir.

## Güvenlik modeli

**Panel varsayılan olarak farenizde değişiklik yapmaz.** `--enable-writes` olmadan değişiklikler deneme modundadır: komutlar denetlenir ve
günlüğe yazılır ama gönderilmez.

| Mod | Nasıl başlatılır | Değişikliğe ne olur |
|---|---|---|
| Salt okunur (varsayılan) | `atk-hub-linux` | Denetlenir ve günlüğe yazılır, gönderilmez |
| Canlı yazma | `atk-hub-linux --enable-writes` | Gönderilir, sonra geri okunup bayt bayt karşılaştırılır |
| Demo | `atk-hub-linux --demo` | Benzetilmiş cihaz, donanım gerekmez |

Canlı yazma şöyle işler:
1. Farenin çevrimiçi olması gerekir; önce geçerli değer yeniden okunur.
2. Fare istenen değere zaten sahipse hiçbir şey gönderilmez.
3. Yalnızca izin listesindeki bellek blokları ve doğrulanmış değerler yazılabilir.
4. Sonuç geri okunur. Panel, istenen değeri değil, farenin bildirdiği değeri gösterir.

Alıcı, komutlar ve fare hareketi için aynı `hidraw` düğümünü kullandığından HID trafiği düşük tutulur:
- **Aralık:** Komutların başlangıçları arasında en az 25 ms vardır.
- **İşlem başına kapatma:** Cihaz tek bir işlem için açılır ve ardından kapatılır. Boştayken açık bağlantı kalmaz.
- **Arka planda sıfır yoklama:** Panel fareyi açılışta, takma/çıkarma olayından sonra, Yenile'ye bastığınızda, bir makro yuvası açtığınızda ve yazma sırasında okur.
  Bu nedenle pil düzeyi ve diğer değerler son okumaya aittir; son okumanın saati gösterilir.

### Donanımda neler denendi

R1 SE+ üzerinde kayda geçen canlı yazma testleri şu ayarları kapsar:

| Ayar | Alıcı | Kablo |
|---|---|---|
| Aktif DPI aşaması | ✅ | ✅ |
| Profil geçişi (profil 1 ve 2) | ✅ | kayıt yok |

Diğer ayarlar aynı denetimli yazma ve geri okuma yolunu kullanır, ancak kendilerine ait kayıtlı bir donanım testi yoktur. Makro yazma
donanımda doğrulanmadı ve yarıda kalan bir makro yazması yuvayı boş bırakabilir. Yazılan değerlerin güç kesildikten sonra korunduğu ve
profil 3 ile 4'ün var olduğu da doğrulanmadı.

İlk canlı yazmadan önce [WRITE_TEST_PLAN.md](WRITE_TEST_PLAN.md) dosyasını okuyun. Protokol ayrıntıları ve açık sorular
[PROTOCOL.md](PROTOCOL.md) içindedir. Bu belgeler İngilizcedir.

## Ekran görüntüleri

Kırmızı *Canlı Yazma* etiketi, panelin `--enable-writes` ile başlatıldığını gösterir.

![Yazılım sürümü, pil, aktif profil, DPI ve raporlama hızını gösteren Genel Bakış sayfası](docs/screenshots/overview.png)
*Genel Bakış: yazılım sürümü, pil, aktif profil, DPI, raporlama hızı ve son okumanın saati.*

![Sensör, zamanlama, ışık efekti ve raporlama hızı ayarlarını içeren Parametreler sayfası](docs/screenshots/parameters.png)
*Parametreler: sensör düzeltmeleri, uyku süresi, kalkış mesafesi, debounce, ışık efekti ve raporlama hızı.*

![Tuş sayaçları, CPS testi ve raporlama hızı grafiğini içeren Test Merkezi](docs/screenshots/testing.png)
*Test Merkezi: tuş sayaçları, çift tıklama algılama, CPS ve bilgisayarın gördüğü raporlama hızı.*

![Duvar kâğıdı galerisi ve dil ayarını içeren Görünüm sayfası](docs/screenshots/appearance.png)
*Görünüm: duvar kâğıdı, galeri, oturumla başlatma ve dil. Uygulamayla yalnızca varsayılan duvar kâğıdı gelir; diğerleri kullanıcının kendi görselleridir.*

## Derleme

Gerekenler:
- Linux
- Rust 1.95 veya üzeri; örneğin [rustup](https://rustup.rs) ile
- C derleme araçları, `pkg-config` ve Fontconfig geliştirme dosyaları

Debian ve Ubuntu'da:

```bash
sudo apt install build-essential pkg-config libfontconfig-dev
```

Kaynak kodu indirin:

```bash
git clone https://github.com/egehansimarikk/atk-hub-linux.git
```

```bash
cd atk-hub-linux
```

Derleyin:

```bash
cargo build --release
```

İsterseniz testleri çalıştırın. Fare gerekmez:

```bash
cargo test --workspace
```

Programlar `target/release/` klasöründe oluşur: `atk-hub-linux` (panel), `atk-hub-daemon` (profil geçişi) ve `atk-hub-probe`
(komut satırı tanılama aracı).

## Kurulum

Bu komutlar paneli yalnızca kendi kullanıcınız için kurar:

```bash
install -Dm755 target/release/atk-hub-linux ~/.local/bin/atk-hub-linux
```

```bash
install -Dm644 ui/assets/atk-hub-linux.svg ~/.local/share/icons/hicolor/scalable/apps/atk-hub-linux.svg
```

```bash
install -Dm644 ui/assets/atk-hub-linux.desktop ~/.local/share/applications/atk-hub-linux.desktop
```

Menü kaydı paneli salt okunur modda başlatır. İlk açılıştan önce aşağıdaki izinleri ayarlayın.

Kaldırmak için bu üç dosyayı silin. Ayarlar `~/.config/atk-hub-linux/` klasöründedir.

## İzinler (udev)

### Fareyi okuma ve ayarlama

Panelin, farenin `/dev/hidraw*` düğümüne erişmesi gerekir. Alıcı (`373B:1085`) ve kablo (`3554:f58f`) için tek bir kural dosyası oluşturun:

```bash
sudo tee /etc/udev/rules.d/70-atk-hub-linux.rules >/dev/null <<'RULES'
KERNEL=="hidraw*", ATTRS{idVendor}=="373b", ATTRS{idProduct}=="1085", MODE="0660", TAG+="uaccess"
KERNEL=="hidraw*", ATTRS{idVendor}=="3554", ATTRS{idProduct}=="f58f", MODE="0660", TAG+="uaccess"
RULES
```

Kuralları yükleyin, ardından alıcıyı veya kabloyu çıkarıp yeniden takın:

```bash
sudo udevadm control --reload-rules && sudo udevadm trigger
```

### Test Merkezi izni

Test Merkezi ayrıca farenin `/dev/input/event*` düğümünü okuyabilmelidir. Uygulamanın geri kalanı bu izin olmadan çalışır.
Seçeneklerden **birini** kullanın.

**Seçenek A: yalnızca bu fare (önerilen).** İkinci bir kural dosyası ekleyin, yukarıdaki komutla kuralları yükleyin ve cihazı yeniden takın:

```bash
sudo tee /etc/udev/rules.d/70-atk-hub-linux-input.rules >/dev/null <<'RULES'
SUBSYSTEM=="input", KERNEL=="event*", ATTRS{idVendor}=="373b", ATTRS{idProduct}=="1085", TAG+="uaccess"
SUBSYSTEM=="input", KERNEL=="event*", ATTRS{idVendor}=="3554", ATTRS{idProduct}=="f58f", TAG+="uaccess"
RULES
```

**Seçenek B: `input` grubu.** Daha basittir, ancak çalıştırdığınız her programın klavyeniz dahil **tüm** giriş aygıtlarını okumasına izin verir.
Ardından oturumu kapatıp yeniden açın:

```bash
sudo usermod -aG input $USER
```

## Kullanım

Salt okunur modda başlatın:

```bash
atk-hub-linux
```

Canlı yazmayla başlatın:

```bash
atk-hub-linux --enable-writes
```

| Seçenek | Etkisi |
|---|---|
| `--enable-writes` | Fareye gerçek yazmaya izin verir |
| `--demo` | Benzetilmiş cihaz kullanır |
| `--test-osd` | Pencereyi veya fareyi açmadan örnek OSD kartlarını gösterir ve kapanır |
| `--tray`, `--minimized` | Tepside gizli başlar |
| `--no-tray` | Tepsi simgesi oluşturmaz |
| `--device /dev/hidrawN` | Belirli bir `hidraw` düğümünü kullanır. Desteklenen cihaz denetimini atlar; doğrulanmamış bir cihaz için asla kullanmayın. |
| `--page N` | 0 ile 8 arasındaki bir sayfada başlar. Liste için `--help` kullanın. |

Paneli farklı seçeneklerle yeniden başlatmadan önce kapatın.

OSD yalnızca panelin veya daemon'ın bir okuma ya da yazmasından sonra görünür. DPI'ı fare üzerindeki tuşla değiştirirseniz kart bir sonraki
okumada çıkar.

### Profil dosyaları

*Profiller* sayfasındaki *Profil dosyaları ve kopyalama* kartından aktif profili TOML dosyasına aktarabilirsiniz. İçe aktarırken önce tüm değişikliklerin önizlemesi gösterilir, sonra
yalnızca farklı bloklar yazılır. Fareyi Sol Tık tuşu olmadan bırakacak dosyalar reddedilir. Bir tuşunda klavye kısayolu veya makro bulunan
profil dışa aktarılamaz.

## Otomatik profil geçişi

`atk-hub-daemon`, çalışan süreçlerinizi 1,5 saniyede bir denetler. Bağladığınız bir program başlayınca fare üzerindeki profili değiştirir;
sonuncusu kapanınca varsayılan profile döner. Fareyle yalnızca geçiş gerekebileceğinde iletişim kurar.

Bağlamaları panelin *Profiller* sayfasından ekleyin. Daemon'ın **kendi** yazma ayarı vardır ve bu da varsayılan olarak kapalıdır. Profil
değiştirmesine izin vermek için `~/.config/atk-hub-linux/config.toml` dosyasını düzenleyin:

```toml
[[bindings]]
exe = "cs2"
profile = 1            # 0'dan sayılır, yani Profil 2

[daemon]
default_profile = 0    # Profil 1
enable_writes = true   # false (varsayılan) = yalnızca günlük
```

Yazmadan bir kez deneyin:

```bash
./target/release/atk-hub-daemon --dry-run --once
```

Kullanıcı hizmeti olarak kurun:

```bash
install -Dm755 target/release/atk-hub-daemon ~/.local/bin/atk-hub-daemon
```

```bash
install -Dm644 daemon/atk-hub-daemon.service ~/.config/systemd/user/atk-hub-daemon.service
```

```bash
systemctl --user daemon-reload && systemctl --user enable --now atk-hub-daemon
```

Günlüğünü izleyin:

```bash
journalctl --user -u atk-hub-daemon -f
```

Durdurup devre dışı bırakın:

```bash
systemctl --user disable --now atk-hub-daemon
```

## Yapılandırma

Ayarlar `~/.config/atk-hub-linux/config.toml` dosyasında, `$XDG_CONFIG_HOME` tanımlıysa onun altında saklanır. Çoğunu panel yönetir.

| `[ui]` anahtarı | Varsayılan | Anlamı |
|---|---|---|
| `language` | `"system"` | `"system"`, `"tr"` veya `"en"` |
| `osd` | `true` | Panelin ve daemon'ın OSD kartları |
| `osd_low_battery` | `20` | Düşük pil uyarı düzeyi (yüzde), 1–50 |
| `background` | `"builtin"` | `"builtin"` veya `"custom"` |
| `background_path` | boş | `"custom"` ile kullanılan görsel |
| `tray` | `true` | Tepsi simgesini gösterir |
| `close_to_tray` | `false` | Pencere kapatılınca tepside çalışmayı sürdürür |
| `update_check` | `false` | Açılışta bir kez GitHub Releases'i denetler |

## Sorun giderme

**"İzin gerekli" görünüyor.** [udev kurallarını](#izinler-udev) kurun ve cihazı yeniden takın. Erişimi denetlemek için farenin düğümünde
izinlerden sonra `+` işareti arayın:

```bash
ls -l /dev/hidraw*
```

**Fare bulunamıyor.** Listede `373b:1085` veya `3554:f58f` olduğunu denetleyin. Kimliğiniz farklıysa cihaz henüz desteklenmiyordur; lütfen
[bildirin](#cihaz-bildirme).

```bash
lsusb
```

**Fare uykuda veya çevrimdışı.** Fareyi hareket ettirin ya da tıklayın, sonra Yenile'ye basın.

**Değişiklikler fareye kaydedilmiyor.** Salt okunur mod etkindir. Paneli tepsi simgesi dahil kapatın ve `--enable-writes` ile başlatın.

**Pil düzeyi eski görünüyor.** Değerler arka planda güncellenmez. Yenile'ye basın.

**Test Merkezi izin hatası veriyor.** Ayrı bir [`evdev` izni](#test-merkezi-izni) gerekir. `input` grubuna katıldıktan sonra oturumu kapatıp
yeniden açmalısınız.

**Ölçülen raporlama hızı çok düşük.** Fareyi hızlı ve sürekli daireler çizerek hareket ettirin. Yavaş hareket daha az rapor üretir.

**OSD görünmüyor.** Aşağıdaki önizlemeyi çalıştırın ve `osd` ayarının açık olduğunu denetleyin. GNOME ve X11'de kartlar normal masaüstü
bildirimi olarak görünür.

```bash
atk-hub-linux --test-osd
```

**Pencerede genel bir simge var.** [Kurulum](#kurulum) bölümündeki simge ve masaüstü dosyalarını kurun. Wayland masaüstleri simgeyi bunlarla bulur.

**Daemon profil değiştirmiyor.** `[daemon]` altında `enable_writes = true` olduğunu denetleyin, sonra günlüğünü okuyun.

## Cihaz bildirme

1. Fareyi bağlayın ve **+ Cihaz Ekle**'yi (*+ Add Device*) açın.
2. **Rapor Kopyala** (*Copy Report*) düğmesine basın.
3. Bir [cihaz raporu kaydı](https://github.com/egehansimarikk/atk-hub-linux/issues/new?template=device-report.yml) açın, raporu yapıştırın,
   neyin çalışıp neyin çalışmadığını yazın.

Raporda VID:PID, cihaz adı, `hidraw` arayüzleri, bağlantı türü, çekirdek, dağıtım, uygulama sürümü ve son hata bulunur. Kullanıcı adınız ve
ev klasörü yolunuz çıkarılır. Doğrulanmamış cihazlar salt okunur kalır; lütfen onlara yazmayı zorlamayın.

## Proje yapısı

| Yol | İçerik |
|---|---|
| `core/` | `hidraw` erişimi, protokol, doğrulama ve yazma denetimleri |
| `ui/` | `atk-hub-linux`, Slint paneli |
| `daemon/` | `atk-hub-daemon`, otomatik profil geçişi |
| `osd/` | Panelin ve daemon'ın ortak OSD'si |
| `config/` | Ortak `config.toml` biçimi |
| `probe/` | `atk-hub-probe`, komut satırı tanılama aracı |

Protokol bulguları ATK HUB 3.2.37'nin statik incelemesine ve gerçek bir R1 SE+ üzerindeki testlere dayanır. Doğrulanmayan her şey
**UNCONFIRMED** olarak işaretlidir. Bkz. [PROTOCOL.md](PROTOCOL.md) ve [AUDIT_2_31.md](AUDIT_2_31.md).

## Lisans

ATK Hub Linux özgür yazılımdır ve **GNU Genel Kamu Lisansı v3.0 veya sonrası** (GNU GPL v3.0, `GPL-3.0-or-later`) ile lisanslanmıştır.
Tam metin için [LICENSE](LICENSE) dosyasına bakın.

> Not: GPL-3.0-or-later lisansı yalnızca bu deponun kaynak kodunu kapsar. Ürün görselleri (`ui/assets/mouse-*.png`) ve ATK/VXE marka adları ilgili hak sahiplerine aittir.
