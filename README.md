<div align="center">
  <img src="https://deepnodestudios.net/DDM/assets/deepnode-app-icon.png" width="96" alt="DeepNode Download Manager">
  <h1>DeepNode Download Manager</h1>
  <p><strong>Fast, smart and organized multi-threaded download manager for Windows, macOS and Linux.</strong></p>
  <p><a href="README.md"><strong>English</strong></a> · <a href="README.tr.md">Türkçe</a></p>
  <p>
    <a href="https://github.com/deepnodestudios/deepnode-download-manager/releases/latest"><img src="https://img.shields.io/github/v/release/deepnodestudios/deepnode-download-manager?label=release" alt="Release"></a>
    <img src="https://img.shields.io/badge/platform-Windows%20%7C%20macOS%20%7C%20Linux-2979FF" alt="Platform">
    <a href="https://deepnodestudios.net/DDM/"><img src="https://img.shields.io/badge/website-deepnodestudios.net%2FDDM-2DE1C2" alt="Website"></a>
    <img src="https://img.shields.io/badge/ads%20%2F%20trackers-none-success" alt="No ads or trackers">
  </p>
</div>

---

<p align="center">
  <img src="screenshots/v2-main.png" alt="DeepNode Download Manager — main screen" width="85%">
</p>

## Features

- **Multi-segment download engine** — files are split into up to 8/16 parts and fetched over parallel connections to max out your bandwidth.
- **Pause / resume / restart** — interrupted downloads continue without data loss.
- **Video capture** — download video and audio from YouTube, Vimeo, TikTok, Twitch and more, powered by `yt-dlp` and `ffmpeg`.
- **Browser integration** — Manifest V3 extension for Chrome / Edge / Brave / Firefox with a floating download button on media, right-click "Download with DeepNode", and a page media grabber. See [`browser-extension/`](browser-extension/README.md).
- **Queue & scheduler** — concurrent download limits, batch lists and scheduled downloads for off-peak hours.
- **Smart categories** — downloads are auto-sorted into Video, Music, Documents, Programs, Archives and Images folders.
- **Real-time statistics** — live speed graph and per-chunk progress indicators.
- **Native and light** — written in Rust: opens instantly and uses a fraction of the memory of the 1.x versions.
- **Taskbar progress** — the box around the taskbar icon fills up as your files download.
- **Dark / light theme** — modern UI that follows your system preference, with a comfortable and a compact list.
- **14 languages** — English, Turkish, Spanish, Portuguese, Russian, German, French, Chinese, Arabic, Hindi, Indonesian, Vietnamese, Japanese and Korean.
- **Built-in update checker** — always know when a new release is out.
- **Private by design** — no ads, no personal data tracking; anonymous error & crash telemetry can be easily disabled in Settings. Everything is stored locally.

## Download

Grab the latest release from [**GitHub Releases**](https://github.com/deepnodestudios/deepnode-download-manager/releases/latest) or from the product page: **[deepnodestudios.net/DDM](https://deepnodestudios.net/DDM/)**

- **Windows 10/11 (64-bit):** NSIS installer (`*Setup*.exe`, ~59 MB). Installed versions update themselves, including the move from 1.x to 2.0.
- **macOS (Apple Silicon & Intel):** `.dmg` disk image (`*-macos-arm64.dmg` / `*-macos-x64.dmg`).
  - *First launch (unsigned build):* Because this build is not notarized with a paid Apple Developer certificate, open it once, close the warning, and click **Open Anyway** in **System Settings → Privacy & Security** (or run `xattr -dr com.apple.quarantine "/Applications/DeepNode Download Manager.app"`).
- **Linux (x86_64):** Portable `.AppImage` or Debian/Ubuntu `.deb` package.
- `yt-dlp` and `ffmpeg` come bundled with every package; nothing else to set up.

## Tech Stack

| Layer | Technology |
| --- | --- |
| Download engine, queue, local server | Rust, tokio, reqwest (`rust/core`, `localhost:5000`) |
| Interface | Rust, [Slint](https://slint.dev) (`rust/app`) |
| Video | yt-dlp, ffmpeg |
| Installer | NSIS (Windows), DMG (macOS), AppImage & deb (Linux) (`rust/installer`) |

## Build from Source

Prerequisites: the **Rust** toolchain on Windows, the two tools described in [`bin/README.md`](bin/README.md), and **NSIS 3** for the installer.

```powershell
cd rust
cargo run -p ddm                          # development
cargo test                                # tests
pwsh installer/package.ps1 -NoSign        # Windows installer in dist_rust/
```

On Linux and macOS (after placing the helper binaries described in [`bin/README.md`](bin/README.md)):

```bash
bash rust/installer/package-linux.sh          # .AppImage + .deb in dist_rust/
bash rust/installer/package-macos.sh arm64    # or x64 → .dmg in dist_rust/
```

## Project Structure

```
├── rust/core/          # Download engine, queue, scheduler, video, updater, local server
├── rust/app/           # Interface, OS integration and texts in 14 languages
├── rust/installer/     # Windows (NSIS), Linux (AppImage/deb) and macOS (DMG) packaging
├── browser-extension/  # Manifest V3 browser extension (Chrome/Edge/Brave/Firefox)
├── bin/                # Bundled helper binaries
└── electron/, backend/, frontend/   # The previous version (1.x)
```

## Links

- Website: [deepnodestudios.net/DDM](https://deepnodestudios.net/DDM/)
- Releases: [github.com/deepnodestudios/deepnode-download-manager/releases](https://github.com/deepnodestudios/deepnode-download-manager/releases)
- Contact: [deepnodestudios@gmail.com](mailto:deepnodestudios@gmail.com)

<div align="center">
  <a href="https://slint.dev"><img src="https://raw.githubusercontent.com/slint-ui/slint/master/logo/MadeWithSlint-logo-whitebg.png" height="60" alt="Made with Slint"></a>
</div>

---

<div align="center">Developed by <a href="https://deepnodestudios.net">DeepNode Studios</a></div>
