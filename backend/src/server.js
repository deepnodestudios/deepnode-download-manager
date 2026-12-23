import express from 'express';
import cors from 'cors';
import { WebSocketServer } from 'ws';
import http from 'http';
import path from 'path';
import { fileURLToPath } from 'url';
import fs from 'fs';
import os from 'os';
import { spawn } from 'child_process';
import { EventEmitter } from 'events';

import storageService from './services/StorageService.js';
import queueManager from './services/QueueManager.js';
import { LinkSniffer } from './services/LinkSniffer.js';
import { DownloadEngine } from './services/DownloadEngine.js';
import { getVideoInfo, autoUpdateYtDlp, isVideoSiteUrl, isValidVideoUrl } from './services/VideoDownloader.js';
import { startScheduler, schedulerStatus } from './services/Scheduler.js';
import { corsOptions, originGuard, appOnly, isExtensionOrigin, isAppOrigin, isAllowedHost, settingsForExtension, sanitizeSettingsForBroadcast } from './security.js';
import { createUpdateRouter } from './routes/update.js';
import { showItemInFolder, openPath } from './utils/shell.js';
import { initSentry, Sentry } from './sentry.js';

const __filename = fileURLToPath(import.meta.url);
const __dirname = path.dirname(__filename);

let appVersionCache = null;
function appVersion() {
  if (appVersionCache !== null) return appVersionCache;
  try {
    appVersionCache = JSON.parse(
      fs.readFileSync(path.join(__dirname, '../../package.json'), 'utf8')
    ).version || '';
  } catch (e) {
    appVersionCache = '';
  }
  return appVersionCache;
}

initSentry({ processName: 'backend', appVersion: appVersion() || '1.7.0', anonymousId: storageService.getAnonymousId() });

process.on('unhandledRejection', (reason, promise) => {
  console.error('[Process] Unhandled Rejection at:', promise, 'reason:', reason);
});
process.on('uncaughtException', (err) => {
  console.error('[Process] Uncaught Exception:', err);
});

export const serverEvents = new EventEmitter();

// Browser session headers (cookie/referer/user-agent) captured by the extension.
// The confirm dialog only carries the URL, so we stash them here and re-attach
// them when the user confirms the download. Entries expire after 10 minutes.
const pendingHeaders = new Map();
const PENDING_TTL = 10 * 60 * 1000;

function stashHeaders(url, headers) {
  if (!url || !headers || Object.keys(headers).length === 0) return;
  pendingHeaders.set(url, { headers, ts: Date.now() });
  if (pendingHeaders.size > 200) {
    const now = Date.now();
    for (const [k, v] of pendingHeaders) {
      if (now - v.ts > PENDING_TTL) pendingHeaders.delete(k);
    }
    // Süresi dolmuş girdi yoksa da sınırı uygula: 200+ TAZE yakalama patlaması
    // çerezleri bellekte tutmaya devam etmesin — en eskiler atılır.
    while (pendingHeaders.size > 200) {
      pendingHeaders.delete(pendingHeaders.keys().next().value);
    }
  }
}

function takeHeaders(url, provided) {
  if (provided && Object.keys(provided).length > 0) return provided;
  const hit = pendingHeaders.get(url);
  if (!hit) return {};
  if (Date.now() - hit.ts > PENDING_TTL) { pendingHeaders.delete(url); return {}; }
  pendingHeaders.delete(url);
  return hit.headers;
}

// Filenames resolved during automatic capture (via a HEAD probe) so the confirm
// dialog / download shows the real name instead of re-probing or "downloaded_file".
const pendingNames = new Map();
function stashName(url, filename) {
  if (!url || !filename) return;
  pendingNames.set(url, { filename, ts: Date.now() });
  if (pendingNames.size > 200) {
    const now = Date.now();
    for (const [k, v] of pendingNames) {
      if (now - v.ts > PENDING_TTL) pendingNames.delete(k);
    }
    while (pendingNames.size > 200) { // taze patlamada da sınırı koru
      pendingNames.delete(pendingNames.keys().next().value);
    }
  }
}
function peekName(url) {
  const hit = pendingNames.get(url);
  if (!hit) return '';
  if (Date.now() - hit.ts > PENDING_TTL) { pendingNames.delete(url); return ''; }
  return hit.filename;
}

// Does a usable file extension exist in the given filename or the URL path?
function hasUsableExt(filename, url) {
  if (filename && /\.[a-z0-9]{1,8}$/i.test(filename)) return true;
  try {
    const segs = new URL(url).pathname.split('/').filter(Boolean);
    if (!segs.length) return false;
    const last = segs[segs.length - 1];
    if (/\.[a-z0-9]{1,8}$/i.test(last)) return true;
    // SourceForge gibi siteler /dosya_adi.exe/download şeklinde URL üretir
    if (/^download$/i.test(last) && segs.length >= 2 && /\.[a-z0-9]{1,8}$/i.test(segs[segs.length - 2])) {
      return true;
    }
  } catch (e) { /* ignore */ }
  return false;
}

// Arka plan ön indirme davranışı: onay penceresi açılır açılmaz arka planda GIZLI bir ön indirme
// (preflight) başlar. Kullanıcı "İndirmeyi Başlat" deyince aynı motor kaldığı
// yerden devam eder (confirm-preflight); pencere kapatılır/vazgeçilirse parçalar
// silinir (cancel-preflight). Videolar (yt-dlp) kalite seçimine bağlı olduğundan
// ön indirme yapılmaz.
const preflights = new Map(); // url -> { id, promise }
const PREFLIGHT_TTL = 15 * 60 * 1000; // onaylanmadan unutulan pencereler için emniyet

// Eklenti, yakaladığı tarayıcı indirmesini hemen iptal eder ve kullanıcının onay
// penceresindeki kararını buradan öğrenir: 'browser' ise dosyayı tarayıcıda yeniden
// başlatır. Kayıt tek kullanımlıktır.
const captureDecisions = new Map(); // url -> { status: 'confirmed'|'cancelled'|'browser', at }
const captureWaiters = new Set(); // karar bekleyen eklenti istekleri: { urls, wake }
const CAPTURE_DECISION_TTL = PREFLIGHT_TTL;

function markCaptureDecision(url, status) {
  if (!url) return;
  captureDecisions.set(url, { status, at: Date.now() });
  for (const waiter of [...captureWaiters]) if (waiter.urls.has(url)) waiter.wake();
  if (captureDecisions.size > 200) {
    const cutoff = Date.now() - CAPTURE_DECISION_TTL;
    for (const [key, value] of captureDecisions) {
      if (value.at < cutoff || captureDecisions.size > 200) captureDecisions.delete(key);
    }
  }
}

function dropPreflight(url, entry) {
  if (preflights.get(url) !== entry) return;
  if (entry.confirming) return; // onay işlemi sürüyor — iptal yarışı hayalet indirme bırakır
  preflights.delete(url);
  if (!entry.id) return;
  const snap = queueManager.getDownloadById(entry.id);
  if (snap && snap.preflight) queueManager.deleteDownload(entry.id, true);
}

// Onaylanan ekleme, bekleyen ön indirmeyi devralır: kullanıcının ad/klasörü
// uygulanıp AYNI motor kaldığı baytlardan sürer. Devralınacak ön indirme yoksa
// null döner ve normal ekleme yapılır. confirming bayrağı, pencere kapanırken
// gönderilen cancel-preflight'ın bu sırada kaydı silmesini engeller.
async function confirmPreflightForUrl(url, opts) {
  const entry = url ? preflights.get(url) : null;
  if (!entry || entry.video || entry.confirming) return null;
  entry.confirming = true;
  try {
    // Ön indirme henüz hazırlanıyorsa (HEAD sürüyor) kurulmasını bekle
    if (!entry.id && entry.promise) { try { await entry.promise; } catch (e) { /* ignore */ } }
    if (!entry.id) { preflights.delete(url); return null; }

    const snap = await queueManager.confirmPreflight(entry.id, opts);
    preflights.delete(url);
    if (snap) {
      if (snap.status === 'completed') {
        if (opts && opts.autoStart !== false) {
          serverEvents.emit('download-completed', snap);
        }
      } else if (opts && opts.autoStart !== false) {
        serverEvents.emit('open-progress', entry.id);
      }
    }
    return snap || null;
  } catch (e) {
    entry.confirming = false;
    dropPreflight(url, entry); // kalıntı bırakma; çağran normal eklemeye düşer
    return null;
  }
}

function startPreflight(url, filename, headers) {
  try {
    if (preflights.has(url)) return;
    if (isVideoSiteUrl(url)) return;

    const entry = { id: null, promise: null };
    preflights.set(url, entry);

    entry.promise = queueManager
      .addDownload(url, filename || peekName(url) || null, null, null, false, 'best', null, headers || {}, true)
      .then((item) => {
        if (preflights.get(url) !== entry) {
          // pencere ön indirme hazırlanırken kapatıldı — kalıntı bırakma
          if (item && item.id) queueManager.deleteDownload(item.id, true);
          return;
        }
        if (!item || !item.id) { preflights.delete(url); return; }
        entry.id = item.id;
        if (storageService.settings.autoStartDownloads !== false && queueManager.canStartMore('main')) {
          queueManager.startDownload(item.id);
        }
        setTimeout(() => dropPreflight(url, entry), PREFLIGHT_TTL);
      })
      .catch(() => { if (preflights.get(url) === entry) preflights.delete(url); });
  } catch (e) { /* ön indirme başlamasa da onay penceresi normal çalışır */ }
}


// Video ön indirmesi (yt-dlp): onay penceresi açılırken eklentide seçilen kaliteyle
// arka planda GIZLI indirmeye başla. Kullanıcı "İndir" derse aynı motor kaldığı
// baytlardan devam eder (confirm-video-preflight); pencere kapanırsa parçalar silinir
// (cancel-preflight, dosya ön indirmesiyle aynı yol). Video siteleri kalite seçimine
// bağlı olduğundan bu yol dosya startPreflight'ından ayrıdır.
function startVideoPreflight(url, quality, referer, filename) {
  try {
    if (!url || preflights.has(url)) return;

    const entry = { id: null, promise: null, video: true };
    preflights.set(url, entry);

    entry.promise = queueManager
      .addDownload(url, filename || null, 'Video', 1, true, quality || 'best', null, null, true, referer || null)
      .then((item) => {
        if (preflights.get(url) !== entry) {
          // pencere ön indirme hazırlanırken kapatıldı — kalıntı bırakma
          if (item && item.id) queueManager.deleteDownload(item.id, true);
          return;
        }
        if (!item || !item.id) { preflights.delete(url); return; }
        entry.id = item.id;
        if (storageService.settings.autoStartDownloads !== false && queueManager.canStartMore('main')) {
          queueManager.startDownload(item.id);
        }
        setTimeout(() => dropPreflight(url, entry), PREFLIGHT_TTL);
      })
      .catch(() => { if (preflights.get(url) === entry) preflights.delete(url); });
  } catch (e) { /* ön indirme başlamasa da onay penceresi normal çalışır */ }
}

// Onaylanan video eklemesi bekleyen video ön indirmesini devralır: kalite/klasör/ad
// tabanı aynıysa aynı motor kaldığı baytlardan sürer. Devralınamıyorsa (değişmiş
// ya da yok) ön indirme silinir ve null döner — çağıran normal eklemeye düşer.
async function confirmVideoPreflightForUrl(url, opts) {
  const entry = url ? preflights.get(url) : null;
  if (!entry || !entry.video || entry.confirming) return null;
  entry.confirming = true;
  try {
    if (!entry.id && entry.promise) { try { await entry.promise; } catch (e) { /* ignore */ } }
    if (!entry.id) { preflights.delete(url); return null; }
    const snap = queueManager.confirmVideoPreflight(entry.id, opts || {});
    if (!snap) {
      // Kalite/klasör/ad değişti: kaldığı yerden devam mümkün değil — parçaları sil,
      // çağıran sıfırdan indirir.
      entry.confirming = false;
      dropPreflight(url, entry);
      return null;
    }
    preflights.delete(url);
    if (snap.status === 'completed') {
      if (opts && opts.autoStart !== false) {
        serverEvents.emit('download-completed', snap);
      }
    } else if (opts && opts.autoStart !== false) {
      serverEvents.emit('open-progress', entry.id);
    }
    return snap;
  } catch (e) {
    entry.confirming = false;
    dropPreflight(url, entry);
    return null;
  }
}


// Dinlenen port: 5000 doluysa çalışma anında bir sonrakine düşülür (bkz. listen).
// Güvenlik katmanı beyaz listeyi bu değerle kurduğu için fonksiyonla okunur.
const DEFAULT_PORT = Number(process.env.DN_PORT) || 5000;
let activePort = DEFAULT_PORT;
const getPort = () => activePort;

const app = express();

// GÜVEN SINIRI (bkz. security.js): yalnız tarayıcı uzantısı ve uygulamanın kendi
// penceresi API'yi kullanabilir. Ziyaret edilen web sayfaları hem yanıtı okuyamaz
// (CORS beyaz listesi) hem de isteği hiç işlenmeden reddedilir (originGuard).
app.use(cors(corsOptions(getPort)));
app.use(express.json({ limit: '1mb' }));
app.use('/api', originGuard(getPort));

// Serve static frontend dist for web and electron
const distPath = path.join(__dirname, '../../frontend/dist');
if (fs.existsSync(distPath)) {
  app.use(express.static(distPath, {
    setHeaders: (res) => {
      // Arayüz başka bir sayfada iframe'lenip tıklama hilesiyle indirme
      // onaylattırılamasın (CSP tam sürümü Vite inline stilleriyle çakışabilir;
      // burada yalnız çerçeveleme engellenir).
      res.setHeader('X-Frame-Options', 'DENY');
      res.setHeader('Content-Security-Policy', "frame-ancestors 'none'");
    }
  }));
}

// WebSocket real-time broadcasting
const clients = new Set();

function attachWebSocket(httpServer) {
  const wss = new WebSocketServer({
    server: httpServer,
    verifyClient: (info) => {
      const origin = info.origin || (info.req && info.req.headers && info.req.headers.origin);
      // Sadece uygulamanın kendi arayüzü (localhost / 127.0.0.1 / [::1]) bağlanabilir!
      if (origin && !isAppOrigin(origin, getPort())) {
        console.warn(`[WebSocket] Unauthorized origin rejected: ${origin}`);
        return false;
      }
      const host = info.req && info.req.headers && info.req.headers.host;
      if (!isAllowedHost(host, getPort())) {
        console.warn(`[WebSocket] Unauthorized host rejected: ${host}`);
        return false;
      }
      const ip = info.req && info.req.socket && info.req.socket.remoteAddress;
      if (ip && !['127.0.0.1', '::1', '::ffff:127.0.0.1'].includes(ip)) {
        console.warn(`[WebSocket] Non-loopback IP rejected: ${ip}`);
        return false;
      }
      return true;
    }
  });
  wss.on('connection', (ws) => {
    clients.add(ws);
    ws.isAlive = true;
    ws.on('pong', () => { ws.isAlive = true; });

    // İşlenmeyen 'error' olayı süreci düşürebilirdi
    ws.on('error', (err) => {
      console.error('WebSocket client error:', err.message);
      clients.delete(ws);
    });

    // Send initial state upon connection (şifreler sanitize edilmiş olarak gönderilir)
    ws.send(JSON.stringify({
      type: 'INIT_STATE',
      payload: {
        downloads: queueManager.getAllDownloads(),
        settings: sanitizeSettingsForBroadcast(storageService.settings),
        queues: storageService.getQueues()
      }
    }));

    ws.on('close', () => {
      clients.delete(ws);
    });
  });
  wss.on('error', (err) => console.error('WebSocket server error:', err.message));
}

const server = http.createServer(app);
attachWebSocket(server);

// Kalp atışı: uyku/ağ kopması sonrası ölü bağlantılar `clients` kümesinde
// birikip her yayında boşa serileştirmeye yol açıyordu.
const wsHeartbeat = setInterval(() => {
  clients.forEach((ws) => {
    if (ws.isAlive === false) {
      clients.delete(ws);
      try { ws.terminate(); } catch (e) { /* zaten kapalı */ }
      return;
    }
    ws.isAlive = false;
    try { ws.ping(); } catch (e) { /* zaten kapalı */ }
  });
}, 30000);
wsHeartbeat.unref();

// "Tüm indirmeler bitti" yalnız en az biri tamamlandıysa duyurulur: tek başına
// eklenip hemen hata veren bir link bilgisayarı kapatmamalı.
let completedSinceIdle = false;
function announceIfAllDone() {
  const busy = queueManager.getAllDownloads().some(
    (d) => (d.status === 'downloading' || d.status === 'merging' || d.status === 'queued' || d.retryAt) && !d.preflight
  );
  if (busy || !completedSinceIdle) return;
  completedSinceIdle = false;
  serverEvents.emit('all-complete');
}

queueManager.setBroadcastCallback((message) => {
  // Let the Electron layer react to finished downloads (notification / sound /
  // "after all downloads" action).
  try {
    if (message && message.type === 'COMPLETED') {
      const snap = queueManager.getDownloadById(message.payload.id);
      const isPreflight = Boolean(
        (snap && snap.preflight) || (message.payload && message.payload.preflight)
      );
      if (!isPreflight) {
        serverEvents.emit('download-completed', snap || message.payload);
        completedSinceIdle = true;
        announceIfAllDone();
      }
    } else if (message && message.type === 'ERROR' && !message.payload.preflight) {
      // Son kalan indirme kalıcı hataya düştüyse iş yine bitmiştir ("bitince
      // bilgisayarı kapat" bütün gece beklemesin). Bekleyen yeniden deneme varsa bitmedi.
      announceIfAllDone();
    } else if (message && message.type === 'DOWNLOAD_ADDED') {
      // Tamamlanmış bir indirmenin adı/yolu değiştiyse (rename) Electron'un
      // sürükleme beyaz listesini güncelle; aksi halde yeniden adlandırılan
      // dosya sürüklenemiyordu (bkz. electron/main.js start-drag).
      const p = message.payload;
      if (p && p.status === 'completed' && typeof p.savePath === 'string' && p.savePath) {
        serverEvents.emit('download-path-updated', p.savePath);
      }
    }
  } catch (e) { /* ignore */ }

  // Görev çubuğu ilerlemesi: aktif indirmelerin toplam ilerlemesini Electron'a bildir
  try { emitTaskbarProgress(message && message.type !== 'PROGRESS'); } catch (e) { /* ignore */ }

  const jsonStr = JSON.stringify(message);
  clients.forEach((client) => {
    if (client.readyState === 1) { // OPEN
      client.send(jsonStr);
    }
  });
});

// Windows görev çubuğu ilerleme çubuğu için birleşik ilerleme (0..1, -1 = gizle).
// PROGRESS mesajları çok sık geldiğinden 400ms'de bir hesaplanır; durum
// değişimleri (tamamlandı/duraklatıldı vb.) throttle'ı atlar ki çubuk anında kalksın.
let lastTaskbarEmit = 0;
function emitTaskbarProgress(force) {
  const now = Date.now();
  if (!force && now - lastTaskbarEmit < 400) return;
  lastTaskbarEmit = now;

  const active = queueManager.getAllDownloads().filter(
    (d) => (d.status === 'downloading' || d.status === 'merging') && !d.preflight
  );
  let value = -1; // aktif indirme yok → çubuğu kaldır
  if (active.length > 0) {
    let total = 0, done = 0;
    for (const d of active) {
      const t = Number(d.totalSize) || 0;
      if (t > 0) { total += t; done += Math.min(Number(d.downloadedBytes) || 0, t); }
    }
    // Boyutu bilinmeyen indirmeler (t=0) toplam dışı; hiçbirinin boyutu yoksa belirsiz mod
    value = total > 0 ? done / total : 2;
  }
  serverEvents.emit('taskbar-progress', value);
}

// REST API Endpoints

// 1. Get all downloads
app.get('/api/downloads', appOnly(getPort), (req, res) => {
  res.json(queueManager.getAllDownloads());
});

// 2. Inspect URL metadata before adding (yalnızca yerel uygulama arayüzü çağırabilir)
app.post('/api/download/inspect', appOnly(getPort), async (req, res) => {
  const { url, headers } = req.body;
  if (!url) return res.status(400).json({ error: 'URL is required' });
  try {
    // Reuse the browser session captured at capture-time so cookie/login
    // protected links (e.g. torrent sites) return the real file metadata.
    // (takeHeaders gibi TTL'e uy; ama girdiyi SİLME — onay anında hâlâ lazım.)
    const hit = pendingHeaders.get(url);
    const fresh = hit && (Date.now() - hit.ts) <= PENDING_TTL;
    const sessionHeaders = (headers && Object.keys(headers).length) ? headers : (fresh ? hit.headers : {});
    const info = await DownloadEngine.inspectUrl(url, sessionHeaders);
    // Prefer a filename already resolved during automatic capture.
    const cached = peekName(url);
    if (cached && (!info.filename || !/\.[a-z0-9]{1,8}$/i.test(info.filename))) {
      info.filename = cached;
      info.category = storageService.getCategoryForFilename(cached, info.contentType || '');
    }
    res.json(info);
  } catch (err) {
    res.status(500).json({ error: err.message });
  }
});

// 3. Inspect video formats / qualities for video sites (YouTube, Vimeo, etc.)
app.post('/api/video/formats', async (req, res) => {
  const { url, referer } = req.body;
  if (!url || typeof url !== 'string') return res.status(400).json({ error: 'URL is required' });
  if (!isValidVideoUrl(url)) return res.status(400).json({ error: 'Invalid video URL' });

  try {
    const info = await getVideoInfo(url, referer || null);
    res.json(info);
  } catch (err) {
    res.status(500).json({ error: 'Could not fetch formats: ' + err.message });
  }
});

// 4. Prompt Download Dialog in UI for captured URL
app.post('/api/download/prompt-add', appOnly(getPort), (req, res) => {
  const { url } = req.body;
  if (!url) return res.status(400).json({ error: 'URL is required' });

  // Opens the dedicated add-window (main.js listens to this event).
  // Note: do NOT also broadcast to the main window, or two dialogs would open.
  serverEvents.emit('prompt-add', url);
  res.json({ success: true });
});

// 4.5. Native Windows Folder Browser Dialog Endpoint
app.post('/api/select-folder', appOnly(getPort), async (req, res) => {
  if (process.platform === 'win32') {
    const tmpPs1 = path.join(os.tmpdir(), `select_folder_${Date.now()}.ps1`);
    const script = `\uFEFF
Add-Type -AssemblyName System.Windows.Forms
$dialog = New-Object System.Windows.Forms.OpenFileDialog
$dialog.Title = "Kaydetme Klasörünü Seçin"
$dialog.Filter = "Klasör Seçin|*.none"
$dialog.CheckFileExists = $false
$dialog.CheckPathExists = $true
$dialog.FileName = "Klasörü Buraya Seçin"

if ($dialog.ShowDialog() -eq [System.Windows.Forms.DialogResult]::OK) {
  $folder = [System.IO.Path]::GetDirectoryName($dialog.FileName)
  [Console]::Out.WriteLine($folder)
}
`;
    try {
      fs.writeFileSync(tmpPs1, script, { encoding: 'utf8' });
      const p = spawn('powershell', ['-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', tmpPs1], { windowsHide: false });
      let output = '';
      let responded = false;
      const sendResult = (folderPath) => {
        if (responded) return;
        responded = true;
        try { fs.unlinkSync(tmpPs1); } catch (e) {}
        res.json({ folderPath: folderPath || null });
      };
      p.stdout.on('data', d => { output += d.toString('utf-8'); });
      p.on('close', () => sendResult(output.trim()));
      p.on('error', () => sendResult(null));
    } catch (e) {
      res.json({ folderPath: null });
    }
  } else {
    res.json({ folderPath: null });
  }
});

// 5. Add single download (STRICT RULE: Requires confirmedByUser: true from Download Dialog)
app.post('/api/download/add', async (req, res) => {
  const { url, filename, category, saveDir, segmentsCount, forceVideo, quality, autoStart, confirmedByUser, headers, explicit, queueId, returnable } = req.body;
  if (!url) return res.status(400).json({ error: 'URL is required' });

  // Tarayıcı eklentisinden gelen istekler kullanıcı onayını atlayamaz ve keyfi saveDir seçemez
  const isExt = isExtensionOrigin(req.headers.origin);
  const effectiveConfirmed = isExt ? false : Boolean(confirmedByUser);
  const effectiveSaveDir = isExt ? null : saveDir;

  // STRICT USER GUARD: If user has not confirmed in the Save Location Dialog, DO NOT add or start download!
  if (!effectiveConfirmed) {
    // Automatic capture: honor the file-type filter BEFORE prompting, so ignored
    // types (css/js/images/…) don't pop a dialog. Explicit adds (context menu,
    // grabber, in-page button) skip the filter — the user asked for that file.
    if (!forceVideo && !explicit) {
      let effectiveName = filename || '';
      let contentType = '';

      // Extensionless URL/filename (torrent sites: "?action=download&tid=…").
      // Probe the server WITH the browser session (cookies/referer/UA) so we get
      // the real Content-Disposition filename and Content-Type behind a login.
      if (!hasUsableExt(effectiveName, url)) {
        try {
          const info = await DownloadEngine.inspectUrl(url, headers || {});
          if (info) {
            contentType = info.contentType || '';
            if (info.filename && /\.[a-z0-9]{1,8}$/i.test(info.filename)) {
              effectiveName = info.filename;
              stashName(url, effectiveName); // confirm dialog reuses the real name
            }
          }
        } catch (e) { /* probe failed — fall through with what we have */ }
      }

      if (!storageService.shouldCaptureUrl(url, effectiveName, contentType)) {
        return res.json({ status: 'ignored', message: 'File type is not in the capture list.' });
      }
    }
    stashHeaders(url, headers); // keep the browser session for the confirmed add
    startPreflight(url, filename, headers); // Onay beklerken arka planda indirmeye başla
    captureDecisions.delete(url); // aynı adresin önceki yakalamasından kalan karar
    // returnable: eklenti dosyayı tarayıcıya geri alabiliyor → "Tarayıcıyla indir" düğmesi
    serverEvents.emit('prompt-add', { url, fromBrowser: returnable === true });
    return res.json({ status: 'prompted', message: 'Folder & download confirmation window opened.' });
  }


  try {
    const sessionHeaders = takeHeaders(url, headers);

    // Onay penceresi açıkken arka planda inen ön indirme varsa
    // yeni kayıt AÇMA — aynı motor, kullanıcının seçtiği ad/klasörle devam eder.
    if (!forceVideo) {
      const pf = await confirmPreflightForUrl(url, { filename, saveDir: effectiveSaveDir, segmentsCount, autoStart, queueId });
      if (pf) {
        // open-progress zaten confirmPreflightForUrl içinde erken emit edildi
        markCaptureDecision(url, 'confirmed');
        return res.json(pf);
      }
    } else {
      // Kullanıcı video moduna geçti: dosya ön indirmesi geçersiz, iptal et
      const entry = preflights.get(url);
      if (entry) dropPreflight(url, entry);
    }

    const item = await queueManager.addDownload(url, filename, category, segmentsCount, forceVideo, quality, effectiveSaveDir, sessionHeaders, false, null, queueId || 'main');
    markCaptureDecision(url, 'confirmed');
    if (autoStart === false && item && item.id) {
      queueManager.pauseDownload(item.id);
    } else if (item && item.id) {
      // İlerleme penceresi: indirme başlatıldıysa Electron'a haber ver
      // (renderer IPC'ye güvenilmez — ana pencerede nodeIntegration kapalı)
      serverEvents.emit('open-progress', item.id);
    }
    res.json(item);
  } catch (err) {
    res.status(500).json({ error: err.message });
  }
});

// 5b. Confirm a background preflight download: apply the user's final choices
// (name/folder) and CONTINUE from the bytes already downloaded.
app.post('/api/download/confirm-preflight', appOnly(getPort), async (req, res) => {
  const { url, filename, saveDir, segmentsCount, autoStart } = req.body || {};
  const snap = await confirmPreflightForUrl(url, { filename, saveDir, segmentsCount, autoStart });
  if (!snap) return res.status(404).json({ notFound: true });
  markCaptureDecision(url, 'confirmed');
  // open-progress zaten confirmPreflightForUrl içinde erken emit edildi
  res.json(snap);
});

// 5c. Cancel a background preflight (confirm window closed without starting).
// Onaylanmış indirmelere dokunmaz (preflight bayrağı kalkmış olur).
app.post('/api/download/cancel-preflight', appOnly(getPort), (req, res) => {
  const { url } = req.body || {};
  const entry = url ? preflights.get(url) : null;
  if (entry) {
    dropPreflight(url, entry);
    // Onay işlemi sürerken gelen kapatma yarışı "iptal" sayılmamalı; aksi halde
    // hemen ardından tamamlanan onay eklentiye ulaşamaz ve tarayıcı kopyası kalır.
    if (!entry.confirming) markCaptureDecision(url, 'cancelled');
  }
  res.json({ ok: true });
});

// 5d. "Tarayıcıyla indir": yakalanan dosyayı eklentiye geri verir. Eklenti kararı
// gerçekten almadan ön indirme silinmez; tarayıcı kapalıysa pencere açık kalır.
// force: pencere hiç açılamadı (sınır doldu) — bekleyen ön indirme her durumda silinir.
app.post('/api/download/send-to-browser', appOnly(getPort), async (req, res) => {
  const { url, force } = req.body || {};
  if (!url) return res.status(400).json({ error: 'URL is required' });
  const entry = preflights.get(url);
  if (entry && entry.confirming) return res.status(409).json({ error: 'Download is already confirmed' });

  markCaptureDecision(url, 'browser');
  for (let i = 0; i < 40 && captureDecisions.has(url); i++) await new Promise((r) => setTimeout(r, 100));
  const delivered = !captureDecisions.has(url);
  if (!delivered) captureDecisions.delete(url);
  if (entry && (delivered || force)) dropPreflight(url, entry);
  res.json({ delivered });
});

// Eklentinin açık pencerelerin TAMAMI için tek istekle karar beklemesi (en çok 25 sn).
// Pencere başına ayrı istek, tarayıcının sunucu başına 6 bağlantı sınırını doldururdu.
app.post('/api/capture/decisions', async (req, res) => {
  if (req.headers['x-ddm-capture'] !== '1') return res.status(403).json({ error: 'Forbidden' });
  const { urls: rawUrls, wait } = req.body || {};
  const urls = (Array.isArray(rawUrls) ? rawUrls : []).filter((u) => typeof u === 'string').slice(0, 200);
  const take = () => {
    const found = {};
    for (const url of urls) {
      const decision = captureDecisions.get(url);
      if (!decision) continue;
      captureDecisions.delete(url);
      found[url] = Date.now() - decision.at > CAPTURE_DECISION_TTL ? 'expired' : decision.status;
    }
    return found;
  };

  let decisions = take();
  const waitMs = Math.min(25, Math.max(0, Number(wait) || 0)) * 1000;
  if (Object.keys(decisions).length === 0 && waitMs > 0) {
    await new Promise((resolve) => {
      const waiter = { urls: new Set(urls) };
      const timer = setTimeout(() => waiter.wake(), waitMs);
      waiter.wake = () => { clearTimeout(timer); captureWaiters.delete(waiter); resolve(); };
      captureWaiters.add(waiter);
      res.on('close', waiter.wake);
    });
    if (res.destroyed) return; // eklenti vazgeçti: kararı boşa tüketme
    decisions = take();
  }
  res.json({ decisions });
});

// Eski eklenti sürümleri (≤1.6.6) kararı tek tek buradan yoklar.
// Kayıt tek kullanımlıktır: ilk okuyan alır (çoklu yoklama yarışı zararsız).
app.get('/api/capture/decision', (req, res) => {
  // Tek kullanımlık kaydı herhangi bir web sayfası <img>/fetch ile tüketememeli.
  // Özel başlık, basit (preflight'sız) isteklerle taklit edilemez; eklenti bu
  // başlığı gönderir, originGuard da yabancı origin'leri zaten reddeder.
  if (req.headers['x-ddm-capture'] !== '1') return res.status(403).json({ error: 'Forbidden' });
  const url = typeof req.query.url === 'string' ? req.query.url : '';
  const decision = url ? captureDecisions.get(url) : null;
  if (!decision) return res.json({ status: 'pending' });
  captureDecisions.delete(url);
  if (Date.now() - decision.at > CAPTURE_DECISION_TTL) return res.json({ status: 'expired' });
  res.json({ status: decision.status });
});

// 6. Add video download (STRICT RULE: Requires confirmedByUser: true from Download Dialog)
app.post('/api/download/video', async (req, res) => {
  const { url, filename, saveDir, quality, referer, autoStart, confirmedByUser, queueId } = req.body;
  if (!url) return res.status(400).json({ error: 'URL is required' });

  // Tarayıcı eklentisinden gelen istekler kullanıcı onayını atlayamaz ve keyfi saveDir seçemez
  const isExt = isExtensionOrigin(req.headers.origin);
  const effectiveConfirmed = isExt ? false : Boolean(confirmedByUser);
  const effectiveSaveDir = isExt ? null : saveDir;

  // STRICT USER GUARD: If user has not confirmed in the Save Location Dialog, DO NOT add or start download!
  if (!effectiveConfirmed) {
    // Eklentide seçilen kaliteyi ve referer'ı onay penceresine taşı (yoksa "en yüksek"e düşerdi)
    // video: true -> onay penceresi bunu daima video/manifest sayar (uzantıya bakmadan).
    // Uzantıdan gelen akış manifesti .txt gibi uzantısız olabilir; URL'den anlaşılmaz.
    // Onay penceresi açılırken arka planda seçilen kaliteyle indirmeye başla.
    startVideoPreflight(url, quality || null, referer || null, filename || null);
    serverEvents.emit('prompt-add', { url, quality: quality || null, referer: referer || null, video: true, filename: filename || null, queueId: queueId || 'main' });
    return res.json({ status: 'prompted', message: 'Folder & download confirmation window opened.' });
  }

  // OTOMATİK SESSİZ REFRESH: Yalnızca kullanıcı onayladığında (dialog/app) duraklatılmış/hatalı aynı video varsa adresi güncelle
  const existing = queueManager.findIncompleteDownloadByContext({ url, referer, filename });
  if (existing) {
    console.log(`[Server] Auto-refresh for #${existing.id}: updating expired stream URL with fresh token`);
    const entry = preflights.get(url);
    if (entry) dropPreflight(url, entry);
    const updated = queueManager.updateDownloadUrl(existing.id, url, referer);
    if (updated) {
      queueManager.startDownload(existing.id);
      serverEvents.emit('open-progress', existing.id);
      markCaptureDecision(url, 'confirmed');
      return res.json({ status: 'auto_refreshed', id: existing.id, download: updated });
    }
    // Motor bu arada silinmiş olabilir: 200 + download:null dönmek yerine
    // normal ekleme yoluna düş (istemci kaydı eklemiş sanıyordu).
  }

  try {
    // Onay penceresi açıkken arka planda inen video ön indirmesi varsa
    // (kalite/klasör/ad aynıysa) yeni kayıt AÇMA — aynı motor kaldığı baytlardan devam eder.
    const pf = await confirmVideoPreflightForUrl(url, { quality, filename, saveDir: effectiveSaveDir, autoStart, queueId });
    if (pf) {
      // open-progress zaten confirmVideoPreflightForUrl içinde emit edildi
      markCaptureDecision(url, 'confirmed');
      return res.json(pf);
    }

    const item = await queueManager.addDownload(url, filename, 'Video', 1, true, quality, effectiveSaveDir, null, false, referer || null, queueId || 'main');
    markCaptureDecision(url, 'confirmed');
    if (autoStart === false && item && item.id) {
      queueManager.pauseDownload(item.id);
    } else if (item && item.id) {
      serverEvents.emit('open-progress', item.id); // İlerleme penceresi
    }
    res.json(item);
  } catch (err) {
    res.status(500).json({ error: err.message });
  }
});

// 5.5. "Download all": tek videonun birden çok kalitesini/varyantını
// varsayılan Video klasörüne toplu ekler. Ayrı ayrı onay pencereleri açmadığı için
// AÇIK bir kullanıcı eylemidir (kullanıcı eklentide "Tümünü indir"e tıkladı) ve
// yalnızca video motoruna (yt-dlp) gider. Kötüye kullanımı sınırlamak için tavan var.
app.post('/api/download/video-batch', async (req, res) => {
  const { url, qualities, referer, filename } = req.body;
  if (!url) return res.status(400).json({ error: 'URL is required' });
  if (!Array.isArray(qualities) || qualities.length === 0) {
    return res.status(400).json({ error: 'qualities array is required' });
  }
  // Tekilleştir + tavan uygula (12): aynı çözünürlük iki kez kuyruğa girmesin.
  const uniq = [...new Set(qualities.map((q) => String(q)))].slice(0, 12);
  try {
    const ids = [];
    for (const q of uniq) {
      const item = await queueManager.addDownload(url, filename || null, 'Video', 1, true, q, null, null, false, referer || null);
      if (item && item.id) ids.push(item.id);
    }
    if (ids.length) serverEvents.emit('open-progress', ids[0]); // ilk indirme için ilerleme penceresi
    res.json({ status: 'ok', count: ids.length, ids });
  } catch (err) {
    res.status(500).json({ error: err.message });
  }
});

// 6. Add batch downloads
app.post('/api/download/batch', appOnly(getPort), async (req, res) => {
  const { urls, saveDir, autoStart, queueId } = req.body;
  if (!Array.isArray(urls) || urls.length === 0) {
    return res.status(400).json({ error: 'URLs array is required' });
  }
  try {
    const safeSaveDir = (saveDir && typeof saveDir === 'string' && path.isAbsolute(saveDir))
      ? path.resolve(saveDir)
      : null;
    const items = await queueManager.addBatchDownloads(urls, safeSaveDir, autoStart, queueId || 'main');
    res.json(items);
  } catch (err) {
    res.status(500).json({ error: err.message });
  }
});

// 7. Start / Resume download
app.post('/api/download/:id/start', appOnly(getPort), (req, res) => {
  const { id } = req.params;
  queueManager.startDownload(id, { fromUser: true });
  res.json({ success: true });
});

// 8. Pause download
app.post('/api/download/:id/pause', appOnly(getPort), (req, res) => {
  const { id } = req.params;
  queueManager.pauseDownload(id);
  res.json({ success: true });
});

app.post('/api/download/:id/cancel', appOnly(getPort), async (req, res) => {
  const ok = await queueManager.cancelDownload(req.params.id);
  res.json({ success: ok });
});

// 9. Delete download
app.delete('/api/download/:id', appOnly(getPort), (req, res) => {
  const { id } = req.params;
  const deleteFile = req.query.deleteFile === 'true';
  queueManager.deleteDownload(id, deleteFile);
  res.json({ success: true });
});

// 10. Open specific download folder / file in File Explorer
// NOT: Kabuk string'i YOK — dosya adı sunucudan/kullanıcıdan geldiği için
// komut enjeksiyonuna açıktı (bkz. utils/shell.js).
const revealInExplorer = async (item) => {
  if (!item) return;
  const savePath = item.savePath;
  const saveDir = item.saveDir || storageService.settings.downloadDir;

  if (savePath && fs.existsSync(savePath)) {
    await showItemInFolder(savePath);
  } else if (saveDir && fs.existsSync(saveDir)) {
    await openPath(saveDir);
  } else if (storageService.settings.downloadDir) {
    await openPath(storageService.settings.downloadDir);
  }
};

app.post('/api/download/:id/reveal', appOnly(getPort), async (req, res) => {
  const item = queueManager.getDownloadById(req.params.id);
  await revealInExplorer(item);
  res.json({ success: true });
});

app.post('/api/download/:id/open-folder', appOnly(getPort), async (req, res) => {
  const item = queueManager.getDownloadById(req.params.id);
  await revealInExplorer(item);
  res.json({ success: true });
});

// Open file directly with default application
app.post('/api/download/:id/open', appOnly(getPort), async (req, res) => {
  const item = queueManager.getDownloadById(req.params.id);
  if (item && item.savePath && fs.existsSync(item.savePath)) {
    await openPath(item.savePath);
  }
  res.json({ success: true });
});

// Open the bundled browser-extension folder (for loading it unpacked)
app.post('/api/open-extension-folder', appOnly(getPort), async (req, res) => {
  const candidates = [
    path.join(__dirname, '../../../../browser-extension'), // packaged: INSTDIR/browser-extension
    path.join(__dirname, '../../../browser-extension'),     // dev: project/browser-extension
    path.join(__dirname, '../../browser-extension')
  ];
  const dir = candidates.find((d) => { try { return fs.existsSync(d); } catch (e) { return false; } });
  if (!dir) return res.status(404).json({ error: 'Extension folder not found' });
  await openPath(dir);
  res.json({ success: true, path: dir });
});

// Open the default download root folder
app.post('/api/open-download-root', appOnly(getPort), async (req, res) => {
  const root = storageService.settings.downloadDir;
  if (!root) return res.status(404).json({ error: 'Download directory not configured' });
  await openPath(root);
  res.json({ success: true, path: root });
});

// Open a specific category folder in file explorer
app.post('/api/open-category-folder', appOnly(getPort), async (req, res) => {
  const { category } = req.body || {};
  const dir = queueManager.categoryDir(category || 'General');
  try {
    if (!fs.existsSync(dir)) fs.mkdirSync(dir, { recursive: true });
    await openPath(dir);
    res.json({ success: true, path: dir });
  } catch (err) {
    res.status(500).json({ error: err.message });
  }
});

// Yeniden indir: dosyayı ve parçaları silip baştan indirir
app.post('/api/download/:id/redownload', appOnly(getPort), async (req, res) => {
  try {
    const item = await queueManager.redownload(req.params.id);
    if (!item) return res.status(404).json({ error: 'Download not found' });
    res.json(item);
  } catch (err) {
    res.status(500).json({ error: err.message });
  }
});

// Dosyayı yeniden adlandır (diskte + listede)
app.post('/api/download/:id/rename', appOnly(getPort), (req, res) => {
  const { filename } = req.body || {};
  if (!filename || !filename.trim()) return res.status(400).json({ error: 'New name required' });
  try {
    const item = queueManager.renameDownload(req.params.id, filename.trim());
    if (!item) return res.status(404).json({ error: 'Download not found' });
    res.json(item);
  } catch (err) {
    res.status(500).json({ error: err.message });
  }
});

app.post('/api/download/:id/update-url', appOnly(getPort), (req, res) => {
  const { url, referer } = req.body || {};
  if (!url || !url.trim()) return res.status(400).json({ error: 'New URL required' });
  try {
    const item = queueManager.updateDownloadUrl(req.params.id, url.trim(), referer);
    if (!item) return res.status(404).json({ error: 'Download not found' });
    res.json(item);
  } catch (err) {
    res.status(500).json({ error: err.message });
  }
});

// Özel Hız Sınırı Belirle (Per-download speed limit)
app.post('/api/download/:id/speed-limit', appOnly(getPort), (req, res) => {
  const { speedLimitKbps } = req.body || {};
  const item = queueManager.setSpeedLimit(req.params.id, speedLimitKbps);
  if (!item) return res.status(404).json({ error: 'Download not found' });
  res.json({ success: true, download: item });
});

// Kuyruk Sıralaması: Yukarı / Aşağı / Başa / Sona Taşı
app.post('/api/download/:id/move', appOnly(getPort), (req, res) => {
  const { direction } = req.body || {};
  const downloads = queueManager.moveDownload(req.params.id, direction);
  if (!downloads) return res.status(404).json({ error: 'Download not found' });
  res.json({ success: true, downloads });
});

// Kuyruk Sıralaması: Tüm listeyi verilen sıraya diz
app.post('/api/downloads/reorder', appOnly(getPort), (req, res) => {
  const { orderedIds } = req.body || {};
  queueManager.reorderDownloads(orderedIds);
  res.json({ success: true });
});

// Listeyi temizle: kaç kayıt kaldırılabilir? / kaldır. Dosyalara dokunulmaz.
app.get('/api/downloads/clearable', appOnly(getPort), async (req, res) => {
  const [completed, missing] = await Promise.all([queueManager.findClearable(false), queueManager.findClearable(true)]);
  res.json({ completed: completed.length, missing: missing.length });
});

app.post('/api/downloads/clear', appOnly(getPort), async (req, res) => {
  const { scope } = req.body || {};
  if (scope !== 'completed' && scope !== 'missing') return res.status(400).json({ error: 'Invalid scope' });
  res.json({ removed: queueManager.removeRecords(await queueManager.findClearable(scope === 'missing')) });
});

// İndirmeleri Dışa Aktar (Export - TXT veya JSON)
app.get('/api/downloads/export', appOnly(getPort), (req, res) => {
  const format = req.query.format || 'txt';
  const all = queueManager.getAllDownloads();
  if (format === 'json') {
    res.setHeader('Content-Type', 'application/json');
    res.setHeader('Content-Disposition', 'attachment; filename="ddm-downloads.json"');
    return res.json(all);
  }
  // TXT: Standart düz URL listesi (her satıra bir link)
  const txt = all.map((d) => d.url).filter(Boolean).join('\r\n');
  res.setHeader('Content-Type', 'text/plain; charset=utf-8');
  res.setHeader('Content-Disposition', 'attachment; filename="ddm-downloads.txt"');
  res.send(txt);
});

// İndirmeleri İçe Aktar (Import - URL dizisi veya öğeler)
app.post('/api/downloads/import', appOnly(getPort), async (req, res) => {
  try {
    const { urls, items } = req.body || {};
    let count = 0;
    let failed = 0;
    // Tek bir geçersiz kayıt tüm içe aktarmayı 500 ile düşürmemeli; diğerleri eklenir.
    const addOne = async (fn) => {
      try {
        const item = await fn();
        if (item && item.id) count++; else failed++;
      } catch (err) {
        failed++;
        console.error('[Import] Öğe eklenemedi:', err.message);
      }
    };
    if (Array.isArray(items) && items.length > 0) {
      for (const item of items) {
        if (item && item.url) {
          const safeSaveDir = (item.saveDir && typeof item.saveDir === 'string' && path.isAbsolute(item.saveDir))
            ? path.resolve(item.saveDir)
            : null;
          await addOne(() => queueManager.addDownload(item.url, item.filename, item.category, item.segmentsCount, false, 'best', safeSaveDir));
        } else {
          failed++;
        }
      }
    } else if (Array.isArray(urls) && urls.length > 0) {
      for (const u of urls) {
        if (typeof u === 'string' && u.trim().startsWith('http')) {
          await addOne(() => queueManager.addDownload(u.trim()));
        } else {
          failed++;
        }
      }
    }
    res.json({ success: true, count, failed });
  } catch (err) {
    res.status(500).json({ error: err.message });
  }
});

// Tarayıcı eklentisinden / uygulamadan toplu ekleme istemi (Prompt Batch)
app.post('/api/download/prompt-batch', (req, res) => {
  const { urls, referer } = req.body || {};
  if (!Array.isArray(urls) || urls.length === 0) {
    return res.status(400).json({ error: 'URLs array is required' });
  }
  const payload = { urls, referer: referer || null };
  serverEvents.emit('prompt-batch', payload);
  try {
    const jsonStr = JSON.stringify({ type: 'PROMPT_BATCH', payload });
    clients.forEach((c) => { if (c.readyState === 1) c.send(jsonStr); });
  } catch (e) {}
  res.json({ status: 'prompted', count: urls.length });
});

// 11. Start All / Pause All
app.post('/api/download/start-all', appOnly(getPort), (req, res) => {
  queueManager.startAll();
  res.json({ success: true });
});

app.post('/api/download/pause-all', appOnly(getPort), (req, res) => {
  queueManager.pauseAll();
  res.json({ success: true });
});

// 12. Sniff web page links
app.post('/api/sniffer', appOnly(getPort), async (req, res) => {
  const { url, depth, sameDomainOnly, extensions, fileTypes, maxPages } = req.body;
  if (!url) return res.status(400).json({ error: 'Page URL is required' });
  try {
    const result = await LinkSniffer.sniffPage(url, { depth, sameDomainOnly, extensions, fileTypes, maxPages });
    res.json(result); // { links, pagesScanned, depth }
  } catch (err) {
    res.status(500).json({ error: err.message });
  }
});

// İndirme önceliği (high | normal | low)
app.post('/api/download/:id/priority', appOnly(getPort), (req, res) => {
  const { priority } = req.body || {};
  const item = queueManager.setPriority(req.params.id, priority);
  if (!item) return res.status(404).json({ error: 'Download not found' });
  res.json(item);
});

// Zamanlayıcı durumu
app.get('/api/scheduler', (req, res) => res.json(schedulerStatus()));

// Kuyruk Yönetimi Uçları (Multiple Named Queues)
app.get('/api/queues', appOnly(getPort), (req, res) => {
  const queues = storageService.getQueues();
  const allDownloads = queueManager.getAllDownloads();
  const queuesWithStats = queues.map(q => {
    const qDownloads = allDownloads.filter(d => (d.queueId || 'main') === q.id);
    return {
      ...q,
      totalCount: qDownloads.length,
      downloadingCount: qDownloads.filter(d => d.status === 'downloading' || d.status === 'merging').length,
      queuedCount: qDownloads.filter(d => d.status === 'queued').length,
      completedCount: qDownloads.filter(d => d.status === 'completed').length,
      pausedCount: qDownloads.filter(d => d.status === 'paused').length
    };
  });
  res.json(queuesWithStats);
});

app.post('/api/queues', appOnly(getPort), (req, res) => {
  const { name, maxConcurrent, schedulerEnabled, startTime, stopTime, days, afterStop, speedLimitKbps } = req.body || {};
  if (!name) return res.status(400).json({ error: 'Queue name is required' });
  try {
    const newQueue = storageService.createQueue(name, {
      maxConcurrent, schedulerEnabled, startTime, stopTime, days, afterStop, speedLimitKbps
    });
    res.json(newQueue);
  } catch (err) {
    res.status(400).json({ error: err.message });
  }
});

app.put('/api/queues/:id', appOnly(getPort), (req, res) => {
  try {
    const updated = storageService.updateQueue(req.params.id, req.body || {});
    if (!updated) return res.status(404).json({ error: 'Queue not found' });
    res.json(updated);
  } catch (err) {
    res.status(400).json({ error: err.message });
  }
});

app.delete('/api/queues/:id', appOnly(getPort), (req, res) => {
  try {
    const id = req.params.id;
    if (id === 'main') return res.status(400).json({ error: 'Cannot delete main queue' });
    storageService.deleteQueue(id);
    queueManager.onQueueDeleted(id);
    res.json({ success: true });
  } catch (err) {
    res.status(400).json({ error: err.message });
  }
});

app.post('/api/queues/:id/start', appOnly(getPort), (req, res) => {
  queueManager.startQueue(req.params.id);
  res.json({ success: true });
});

app.post('/api/queues/:id/pause', appOnly(getPort), (req, res) => {
  queueManager.pauseQueue(req.params.id);
  res.json({ success: true });
});

app.post('/api/download/:id/queue', appOnly(getPort), (req, res) => {
  const { queueId } = req.body || {};
  const updated = queueManager.moveDownloadToQueue(req.params.id, queueId);
  if (!updated) return res.status(404).json({ error: 'Download not found' });
  res.json(updated);
});

// 13. Settings API
// The bundled browser-extension folder is refreshed on every app install, but
// Chrome keeps running the previously loaded copy until the user reloads it
// (chrome://extensions). Track the version the live extension reports on its
// periodic settings poll so the UI can warn when it is stale.
let bundledExtVersionCache = null;
function bundledExtensionVersion() {
  if (bundledExtVersionCache !== null) return bundledExtVersionCache;
  const candidates = [
    path.join(__dirname, '../../../../browser-extension/manifest.json'), // packaged: INSTDIR
    path.join(__dirname, '../../../browser-extension/manifest.json'),    // dev: project root
    path.join(__dirname, '../../browser-extension/manifest.json')
  ];
  for (const p of candidates) {
    try {
      if (fs.existsSync(p)) {
        bundledExtVersionCache = JSON.parse(fs.readFileSync(p, 'utf8')).version || '';
        return bundledExtVersionCache;
      }
    } catch (e) { /* try next */ }
  }
  bundledExtVersionCache = '';
  return bundledExtVersionCache;
}
const extensionSeen = { version: '', lastSeenAt: 0 };

// Eklenti <-> uygulama kimlik doğrulaması. Eklenti, portu DDM sanmadan ve
// özellikle tarayıcı çerezlerini göndermeden önce bu işareti doğrular; böylece
// 5000–5010 aralığına taşınan rastgele bir yerel servis çerezleri toplayamaz.
app.get('/api/handshake', (req, res) => {
  res.json({ app: 'deepnode', apiVersion: 1, version: appVersion() });
});

app.get('/api/settings', (req, res) => {
  // Chrome MV3 service worker basit GET isteklerinde Origin başlığı göndermeyebilir;
  // X-DDM-Ext başlığıyla gelen istekleri de eklenti olarak tanı (yabancı origin'ler
  // zaten originGuard tarafından engellenir, Electron ana süreci ise bu başlığı atmaz).
  const origin = String(req.headers.origin || '');
  const isExt = isExtensionOrigin(origin) || (!origin && req.headers['x-ddm-ext'] === '1');
  if (isExt) {
    if (req.query.extVersion) {
      extensionSeen.version = String(req.query.extVersion);
    }
    extensionSeen.lastSeenAt = Date.now();
    // Eklentiye TÜM ayarlar gönderilmez: proxy şifresi, site giriş şifreleri ve
    // indirme klasörü gibi bilgilere ihtiyacı yok. Yalnız gerçekten okuduğu
    // alanlar döner (captureBypassKey, captureEnabled, language, filtreler...).
    return res.json(settingsForExtension(storageService.settings));
  }
  res.json(sanitizeSettingsForBroadcast(storageService.settings));
});

// Extension freshness status for the UI warning banner
app.get('/api/extension/status', (req, res) => {
  const expected = bundledExtensionVersion();
  const seen = extensionSeen.lastSeenAt > 0;
  res.json({
    expected,
    reported: extensionSeen.version,
    lastSeenAt: extensionSeen.lastSeenAt,
    seen,
    stale: !!(seen && expected && extensionSeen.version !== expected)
  });
});

// 14. App info (About screen)
app.get('/api/app/info', (req, res) => {
  res.json({
    name: 'DeepNode Download Manager',
    version: appVersion(),
    developer: 'DeepNode Studios',
    email: 'deepnodestudios@gmail.com'
  });
});

// 15. Güncelleme uçları (kontrol / indirme / kurulum) ayrı modüle taşındı:
//   - AI_Guidelines §2: server.js 1000 satır sınırına yaklaşmıştı.
//   - Bu üç uç uygulamanın en ayrıcalıklı işlemini yapıyor (indirilen dosyayı
//     ÇALIŞTIRIYOR); sertleştirme tek yerde toplandı: kaynak adres beyaz listesi,
//     dosya adı kısıtı ve yalnız uygulama penceresinden çağrılabilme (appOnly).
app.use('/api/update', createUpdateRouter({
  appVersion,
  broadcast: (message) => {
    const json = JSON.stringify(message);
    clients.forEach((c) => { if (c.readyState === 1) c.send(json); });
  },
  serverEvents,
  appOnly: appOnly(getPort)
}));

app.post('/api/settings', appOnly(getPort), (req, res) => {
  try {
    const updated = storageService.saveSettings(req.body || {});
    // Electron tarafı (açılışta başlat, tepsi davranışı vb.) hemen uygulasın
    serverEvents.emit('settings-changed', updated);
    // Eşzamanlılık artırıldıysa boş slotlar bir sonraki bitişi beklemeden dolsun.
    try { queueManager.checkQueue(); } catch (e) { /* kuyruk yoksa zararsız */ }
    // Proxy/site şifreleri renderer'a düz metin dönmesin (GET yoluyla aynı maske).
    const sanitized = sanitizeSettingsForBroadcast(updated);
    // Tamamlanma penceresi gibi ayrı pencerelerden yapılan ayar değişiklikleri
    // ana pencerenin state'ine de yansısın (aksi halde sonraki kayıt eski değeri geri yazar).
    try {
      const json = JSON.stringify({ type: 'SETTINGS_CHANGED', payload: sanitized });
      clients.forEach((c) => { if (c.readyState === 1) c.send(json); });
    } catch (e) { /* WS yayını başarısızsa HTTP yanıtı yine geçerli */ }
    res.json(sanitized);
  } catch (err) {
    res.status(500).json({ error: 'Settings could not be saved', detail: err.message });
  }
});

// 14. Built-in Local Test File Generator
app.get('/api/test-file', appOnly(getPort), (req, res) => {
  // Sınırsız `mb` değeri bitmeyen bir akış üretiyordu; NaN ise Content-Length de
  // bozuluyordu. 1..500 MB aralığına sabitlenir.
  const requested = parseInt(req.query.mb || '50', 10);
  const megabytes = Number.isFinite(requested) ? Math.min(Math.max(requested, 1), 500) : 50;
  const totalSizeBytes = megabytes * 1024 * 1024;
  const fileName = `Test_Sample_${megabytes}MB.bin`;

  res.setHeader('Accept-Ranges', 'bytes');
  res.setHeader('Content-Type', 'application/octet-stream');
  res.setHeader('Content-Disposition', `attachment; filename="${fileName}"`);

  const range = req.headers.range;
  if (range) {
    const parts = range.replace(/bytes=/, "").split("-");
    const start = parseInt(parts[0], 10);
    let end = parts[1] ? parseInt(parts[1], 10) : totalSizeBytes - 1;
    // İstemci bitişi dosya boyutunu aşarsa Content-Length ve üretilen bayt
    // sayısı dosyadan büyük oluyordu; RFC 7233 gereği son bayta kırp.
    if (!isNaN(end)) end = Math.min(end, totalSizeBytes - 1);

    if (isNaN(start) || isNaN(end) || start < 0 || end < start || start >= totalSizeBytes) {
      res.setHeader('Content-Range', `bytes */${totalSizeBytes}`);
      return res.status(416).end();
    }

    const chunksize = (end - start) + 1;

    res.status(206);
    res.setHeader('Content-Range', `bytes ${start}-${end}/${totalSizeBytes}`);
    res.setHeader('Content-Length', chunksize);

    const dummyBuffer = Buffer.alloc(64 * 1024, 0x41);
    let bytesSent = 0;
    
    function sendChunk() {
      while (bytesSent < chunksize) {
        const toSend = Math.min(dummyBuffer.length, chunksize - bytesSent);
        const canContinue = res.write(dummyBuffer.subarray(0, toSend));
        bytesSent += toSend;
        if (!canContinue) {
          res.once('drain', sendChunk);
          return;
        }
      }
      res.end();
    }
    sendChunk();
  } else {
    res.setHeader('Content-Length', totalSizeBytes);
    res.status(200);
    
    const dummyBuffer = Buffer.alloc(64 * 1024, 0x41);
    let bytesSent = 0;

    function sendChunk() {
      while (bytesSent < totalSizeBytes) {
        const toSend = Math.min(dummyBuffer.length, totalSizeBytes - bytesSent);
        const canContinue = res.write(dummyBuffer.subarray(0, toSend));
        bytesSent += toSend;
        if (!canContinue) {
          res.once('drain', sendChunk);
          return;
        }
      }
      res.end();
    }
    sendChunk();
  }
});

// Fallback index.html for SPA frontend
app.get('*', (req, res) => {
  if (req.path.startsWith('/api/')) {
    return res.status(404).json({ error: 'Endpoint not found' });
  }
  const indexPath = path.join(distPath, 'index.html');
  if (fs.existsSync(indexPath)) {
    res.sendFile(indexPath);
  } else {
    res.send('DeepNode Download Manager Backend Running.');
  }
});

// Sentry Express error handler
Sentry.setupExpressErrorHandler(app);

function onServerReady() {
  console.log(`🚀 DeepNode Download Manager Backend running on http://127.0.0.1:${activePort}`);
  console.log(`⚡ WebSocket stream ready on ws://127.0.0.1:${activePort}`);

  serverEvents.emit('server-ready', activePort);

  // Uygulama açılışında kayıtlı kuyrukta bekleyen (queued) indirmeleri başlat
  if (storageService.settings.autoStartDownloads !== false) {
    try {
      queueManager.checkQueue();
    } catch (err) {
      console.error('[QueueManager] Startup checkQueue error:', err);
    }
  }

  queueManager.resumeInterrupted();

  // Keep yt-dlp fresh automatically (no user action). Check shortly after start,
  // then every 12 hours while the app runs.
  const maybeUpdate = () => {
    if (storageService.settings.autoUpdateYtDlp === false) return;
    autoUpdateYtDlp(true).catch((err) => console.error('yt-dlp update check failed:', err.message));
  };
  setTimeout(maybeUpdate, 8000);
  setInterval(maybeUpdate, 12 * 3600 * 1000);

  // Zamanlayıcı (ayarlardan açılır)
  startScheduler((evt, action) => {
    queueManager.broadcast({ type: 'SCHEDULER', payload: { event: evt, action, at: new Date().toISOString() } });
    if (evt === 'stop' && action && action !== 'nothing') {
      serverEvents.emit('scheduler-stop-action', action);
    }
  });
}

/**
 * Electron veya sistem kapanışında çalışan tüm motorları duraklatır ve
 * arka plandaki alt süreçleri (yt-dlp, ffmpeg) temizler.
 */
export function shutdownAllDownloads() {
  try {
    queueManager.shutdown();
  } catch (err) {
    console.error('Error shutting down downloads:', err);
  }
}

/** Electron: internet geri geldi ya da bilgisayar uykudan uyandı. */
export function retryAfterReconnect() {
  queueManager.retryNetworkErrors();
}

// Port çakışmasında sessizce ölme: eskiden `listen` hata verince işlenmemiş
// 'error' olayı oluşuyor, Electron'daki `uncaughtException` yakalayıcısı onu
// yutuyordu ve kullanıcı BOMBOŞ bir pencereyle kalıyordu (5000 çok yaygın bir port).
// Artık sıradaki portlar denenir; seçilen port ~/.deepnode/port dosyasına yazılır
// ki tarayıcı eklentisi ve arayüz doğru adrese bağlanabilsin.
const MAX_PORT_ATTEMPTS = 10;
let portAttempt = 0;

// GÜVENLİK: yalnız geri döngü. Eskiden 0.0.0.0'a bağlanıyordu ve API LAN'dan
// açılıyordu. Chrome `localhost` → 127.0.0.1 tercih eder; Firefox sıkça ::1
// dener — yalnız IPv4 dinlenirse eklenti "bağlı / kopuk" arasında asılı kalır.
const LISTEN_HOST4 = '127.0.0.1';
const LISTEN_HOST6 = '::1';

function bindIPv6Loopback(port) {
  const server6 = http.createServer(app);
  attachWebSocket(server6);
  server6.on('error', (err) => {
    if (err.code === 'EADDRINUSE' || err.code === 'EADDRNOTAVAIL' || err.code === 'EAFNOSUPPORT' || err.code === 'EINVAL') {
      console.warn(`IPv6 [::1]:${port} dinlenemedi (${err.code}) — IPv4 loopback yeterli.`);
      return;
    }
    console.error('IPv6 loopback hatası:', err.message);
  });
  try {
    server6.listen({ port, host: LISTEN_HOST6, ipv6Only: true });
  } catch (err) {
    console.warn('IPv6 loopback başlatılamadı:', err.message);
  }
}

server.on('error', (err) => {
  if (err.code === 'EADDRINUSE' && portAttempt < MAX_PORT_ATTEMPTS) {
    portAttempt++;
    activePort = DEFAULT_PORT + portAttempt;
    console.warn(`Port ${activePort - 1} kullanımda — ${activePort} deneniyor...`);
    setTimeout(() => server.listen(activePort, LISTEN_HOST4), 150);
    return;
  }
  console.error('Backend sunucusu başlatılamadı:', err.message);
  serverEvents.emit('server-error', err);
});

function persistActivePort(port) {
  try {
    const dir = path.join(os.homedir(), '.deepnode');
    if (!fs.existsSync(dir)) fs.mkdirSync(dir, { recursive: true });
    fs.writeFileSync(path.join(dir, 'port'), String(port), 'utf-8');
  } catch (err) {
    console.error('Aktif port yazılamadı:', err.message);
  }
}

server.listen(activePort, LISTEN_HOST4, () => {
  activePort = server.address().port;
  persistActivePort(activePort);
  bindIPv6Loopback(activePort);
  onServerReady();
});
