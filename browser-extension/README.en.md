# DeepNode Download Manager – Browser Integration

**[English](README.en.md) · [Türkçe](README.md)**

Manifest V3 extension for Chrome / Edge / Brave. It captures downloads started in the
browser and forwards them to DeepNode Download Manager, shows a **Download** button in the
corner of media (video/audio/image), and offers a **Grabber** panel that collects every
downloadable link on the page.

## Features
- **Download button on videos** – appears in the corner when you point at a video. Drag it anywhere or hide it for the page. Clicking lists the resolutions with their real sizes.
- **Popup** – shows running downloads, pauses and resumes them, and brings the app to the front (DeepNode 2.1 and later).
- **Download the video / find files on this page** – from the popup, the context menu or a shortcut (Ctrl+Shift+1 and Ctrl+Shift+2, changeable in the browser). Files can be filtered by type, searched, copied as links and downloaded one by one or together.
- **Catching browser downloads** – DeepNode takes over when the browser starts a download (can be turned off). Hold Shift while clicking to let the browser do it.
- **Per-site switch** – one tap keeps it quiet on a site.
- **Stream fallback (HLS/DASH)** – uses the stream seen on the network when a video has no direct address.
- 14 languages, light and dark theme.

## How YouTube / video sites work
The app downloads videos from sites like YouTube with **yt-dlp**. On your first video
download, the app automatically fetches `yt-dlp` (`%USERPROFILE%\.deepnode\yt-dlp.exe`).
For highest-quality audio+video merging, having **ffmpeg** installed on the system is
recommended; otherwise the app picks an mp4 format that doesn't require merging
(usually up to 720p). If ffmpeg is in your PATH, yt-dlp uses it automatically.

## Installation (developer mode)
First, run the **DeepNode Download Manager** app (`localhost:5000` must be running in the background). Then, depending on your browser:

### Chrome / Edge / Brave / Opera
1. Go to `chrome://extensions` (`edge://extensions` on Edge).
2. Enable **Developer mode** (top right).
3. **Load unpacked** → select this `browser-extension` folder.
4. The DeepNode icon appears in the toolbar. Click it to see the status (connected/offline) and change settings.

### Firefox (140+)
1. Drag the `deepnode-extension-firefox.xpi` file from this folder into a Firefox window (or use `about:addons` → gear icon → **Install Add-on From File…**) and confirm with **Add**.
2. In `about:addons` → DeepNode → **Permissions** tab, allow access to all sites.
3. The add-on is signed by Mozilla (AMO); the install is **permanent**. See [SIGNING.md](SIGNING.md) for the release signing process.

> Why not "automatic during setup"? Browsers (Chrome, Firefox) don't allow an application to silently install extensions for security reasons. The Firefox package is Mozilla-signed, so drag-and-drop installs it permanently; for Chrome/Edge, one-click permanent installation requires publishing the extension on the Chrome Web Store / Edge Add-ons.

## Notes
- The extension talks to the app via `http://localhost:5000/api/download/add`. If you change the port in the app, update it from the extension popup.
- When the app is not running, browser downloads are never cancelled — the file is sent to the app first and only cancelled on success, so no data is lost.
- On DRM-protected/segmented streams like YouTube, the video is often a `blob:`; the button tries the best stream URL captured from the network. Some protected content may not be downloadable.
