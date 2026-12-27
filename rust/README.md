# DeepNode Download Manager — Rust

- `core/`: arayüzden bağımsız çekirdek (indirme motoru, kuyruk, zamanlayıcı, yt-dlp, güncelleyici, eklenti sunucusu)
- `app/`: Slint arayüzü ve işletim sistemi tümleşimi (`src/win/`); ekranlar `app/ui`, metinler `app/lang`
- `installer/`: Windows (`package.ps1` / NSIS), Linux (`package-linux.sh` / AppImage + deb) ve macOS (`package-macos.sh` / DMG) kurulumları

```powershell
cargo run -p ddm                                   # geliştirme
cargo test                                         # birim + motor testleri
cargo build -p ddm-core --example headless; node tests/smoke.mjs   # uçtan uca
pwsh installer/package.ps1                         # imzalı Windows kurulumu → dist_rust/
pwsh installer/package.ps1 -Test -NoSign           # kurulu uygulamaya dokunmayan deneme paketi
```

```bash
bash installer/package-linux.sh                    # .AppImage + .deb → dist_rust/
bash installer/package-macos.sh arm64              # (veya x64) .dmg → dist_rust/
```

Metinler: `app/lang/<dil>.json`. Çeviri değil, o dilin programlarında kullanılan deyişlerle yazılır; yeni bir anahtar
14 dile de eklenir (eksik, fazla ya da kullanılmayan anahtarı ve çoğul biçimleri testler denetler).

Bir ekrana doğrudan bakmak için (yalnız geliştirme derlemesi): `ddm --goster=settings:2`, `--goster=sniffer`, `--goster=countdown`.

Gerçek listeye dokunmadan denemek için `USERPROFILE` geçici bir klasöre, `DN_PORT` boş bir porta ayarlanır.
