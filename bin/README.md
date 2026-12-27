# External Binaries

This folder must contain two external tools that DeepNode Download Manager
uses for video downloading and merging. They are **not** included in the
repository because of their size — download them before running or building
the app:

| Platform | `yt-dlp` | `ffmpeg` |
| --- | --- | --- |
| Windows (x64) | `bin/yt-dlp.exe` (`yt-dlp.exe`) | `bin/ffmpeg.exe` (`GyanD/codexffmpeg` essentials zip) |
| Linux (x64) | `bin/yt-dlp` (`yt-dlp_linux`) | `bin/ffmpeg` (`eugeneware/ffmpeg-static` `ffmpeg-linux-x64.gz`) |
| macOS (arm64 / x64) | `bin/yt-dlp` (`yt-dlp_macos`) | `bin/ffmpeg` (`eugeneware/ffmpeg-static` `ffmpeg-darwin-arm64.gz` / `ffmpeg-darwin-x64.gz`) |

Use the versions and SHA-256 values pinned in `.github/workflows/build.yml`, so
local and CI builds ship the same tools. On Linux and macOS, mark both files
executable (`chmod +x bin/yt-dlp bin/ffmpeg`).

Both tools are distributed under their own licenses (yt-dlp: Unlicense,
FFmpeg: GPL/LGPL depending on build) and are independent programs invoked as
external processes — they are not part of this project's MIT-licensed source.
