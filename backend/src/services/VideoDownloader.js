import fs from 'fs';
import path from 'path';
import os from 'os';
import https from 'https';
import { spawn, spawnSync } from 'child_process';
import { EventEmitter } from 'events';
import { fileURLToPath } from 'url';
import { StringDecoder } from 'string_decoder';
import storageService from './StorageService.js';
import { proxyUrl, siteLoginFor } from './NetworkConfig.js';
import { classifyError } from '../utils/errors.js';

// Proxy / site girişi ayarlarını yt-dlp argümanlarına çevirir
export function isValidVideoUrl(url) {
  if (typeof url !== 'string') return false;
  const trimmed = url.trim();
  if (!trimmed || trimmed.startsWith('-')) return false;
  try {
    const parsed = new URL(trimmed);
    return parsed.protocol === 'http:' || parsed.protocol === 'https:';
  } catch (e) {
    return false;
  }
}

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const DATA_DIR = path.join(os.homedir(), '.deepnode');
const isWin = process.platform === 'win32';

export function createTempConfigFile(url) {
  const lines = [];
  const px = proxyUrl();
  if (px) {
    lines.push('--proxy');
    lines.push(px);
  }
  const login = siteLoginFor(url);
  if (login) {
    lines.push('--username');
    lines.push(login.user);
    if (login.pass) {
      lines.push('--password');
      lines.push(login.pass);
    }
  }
  if (!lines.length) return null;

  try {
    if (!fs.existsSync(DATA_DIR)) fs.mkdirSync(DATA_DIR, { recursive: true });
    const confName = `.ytdlp_${Date.now()}_${Math.random().toString(36).slice(2, 7)}.conf`;
    const confPath = path.join(DATA_DIR, confName);
    fs.writeFileSync(confPath, lines.join('\n') + '\n', { encoding: 'utf8', mode: 0o600 });
    return confPath;
  } catch (err) {
    return null;
  }
}

function networkArgs(url) {
  const args = [];
  const px = proxyUrl();
  if (px) args.push('--proxy', px);
  const login = siteLoginFor(url);
  if (login) {
    args.push('--username', login.user);
    if (login.pass) args.push('--password', login.pass);
  }
  return args;
}

// Oturum/token korumalı CDN'ler (ör. .txt olarak sunulan HLS) manifesti yalnızca
// tarayıcının kurduğu oturuma bağlı verir; çıplak URL+Referer 404 döner. yt-dlp'ye
// tarayıcının çerezlerini okutarak bunu aşarız. DDM_COOKIES_BROWSER boşsa devre dışı.
function cookieBrowserArgs() {
  const b = (process.env.DDM_COOKIES_BROWSER ?? 'chrome').trim();
  return b ? ['--cookies-from-browser', b] : [];
}

// Force yt-dlp to emit UTF-8 so Turkish characters (ı, ş, ğ, ç...) aren't mangled
const YTDLP_ENV = { 
  ...process.env, 
  PYTHONIOENCODING: 'utf-8', 
  PYTHONUTF8: '1',
  LANG: 'en_US.UTF-8',
  LC_ALL: 'en_US.UTF-8'
};

// Binaries shipped inside the app (resources/app/bin)
const BUNDLED_DIR = path.join(__dirname, '..', '..', '..', 'bin');
const BUNDLED_YTDLP = path.join(BUNDLED_DIR, isWin ? 'yt-dlp.exe' : 'yt-dlp');
const BUNDLED_FFMPEG = path.join(BUNDLED_DIR, isWin ? 'ffmpeg.exe' : 'ffmpeg');
const YTDLP_NAME = isWin ? 'yt-dlp.exe' : 'yt-dlp';
const YTDLP_PATH = path.join(DATA_DIR, YTDLP_NAME);
const YTDLP_URL = isWin
  ? 'https://github.com/yt-dlp/yt-dlp/releases/latest/download/yt-dlp.exe'
  : 'https://github.com/yt-dlp/yt-dlp/releases/latest/download/yt-dlp';

// FFmpeg
const FFMPEG_PATH = path.join(DATA_DIR, isWin ? 'ffmpeg.exe' : 'ffmpeg');
const FFMPEG_ZIP_URL = 'https://github.com/BtbN/FFmpeg-Builds/releases/latest/download/ffmpeg-master-latest-win64-gpl.zip';

// Known sites
const VIDEO_HOST_RE = /(^|\.)(youtube\.com|youtu\.be|vimeo\.com|dailymotion\.com|twitch\.tv|tiktok\.com|instagram\.com|facebook\.com|fb\.watch|twitter\.com|x\.com|reddit\.com|soundcloud\.com|bilibili\.com|ok\.ru|vk\.com)$/i;

export function sanitizeFilename(name) {
  if (!name) return 'video.mp4';
  return name
    .replace(/[\/\\?%*:|"<>]/g, '')
    .replace(/\s+/g, ' ')
    .trim();
}

// Eklenti, sekme başlığını dosya adı olarak gönderir; Shorts/SPA sayfalarında bu
// çoğu zaman "YouTube" gibi jenerik site adıdır. Bunu gerçek başlık sanmak
// dosyayı "YouTube [640p].mp4" yapıyordu — jenerik adlar başlık sorgusunu tetikler.
const GENERIC_TITLE_RE = /^(youtube(\s+shorts)?|youtu\.?be|shorts|tiktok|instagram|facebook|fb|twitter|x|vimeo|dailymotion|twitch|reddit|soundcloud|bilibili|video|watch|video download)$/i;
export function isGenericVideoTitle(name, url) {
  if (!name) return true;
  const base = String(name)
    .replace(/\.(mp4|mkv|webm|m4a|mp3|aac|opus)$/i, '')
    .replace(/\s*\[\d+p\]\s*$/i, '')
    .trim();
  if (!base) return true;
  if (GENERIC_TITLE_RE.test(base)) return true;
  try {
    const host = new URL(url).hostname.replace(/^www\./i, '').toLowerCase();
    const b = base.toLowerCase();
    if (b === host || b === host.split('.')[0]) return true;
  } catch (e) { /* url yoksa ad üzerinden karar verildi */ }
  return false;
}

export function isVideoSiteUrl(url) {
  try {
    const u = new URL(url);
    if (!/^https?:$/.test(u.protocol)) return false;
    return VIDEO_HOST_RE.test(u.hostname);
  } catch (e) {
    return false;
  }
}

// HLS/DASH manifestleri (m3u8/mpd) siteden bağımsız olarak yt-dlp ile indirilir
export function isStreamManifestUrl(url) {
  try {
    const u = new URL(url);
    if (!/^https?:$/.test(u.protocol)) return false;
    return /\.(m3u8|mpd)(\?|$)/i.test(u.pathname + u.search);
  } catch (e) {
    return false;
  }
}

export function isYouTubeUrl(url) {
  try {
    return /(^|\.)(youtube\.com|youtu\.be)$/i.test(new URL(url).hostname);
  } catch (e) {
    return false;
  }
}

// YouTube: player_client zorlamak (tv/ios/android_vr) çoğu videoda yalnız
// URL'siz / SABR satırları veya 360p bırakıyor. Varsayılan istemci https DASH verir.
export function youtubeExtractorArgs(clients = null) {
  if (!clients) return [];
  return ['--extractor-args', 'youtube:player_client=' + clients];
}

// Gerçekten indirilebilir mi? (url / fragment). Menüde URL'siz satır gösterme.
export function formatIsDownloadable(f) {
  if (!f) return false;
  const ext = String(f.ext || '').toLowerCase();
  const proto = String(f.protocol || '').toLowerCase();
  const id = String(f.format_id || '');
  const note = String(f.format_note || '').toLowerCase();
  if (ext === 'mhtml' || proto === 'mhtml') return false;
  if (/^sb\d/i.test(id) || /storyboard|preview/i.test(note)) return false;
  if (f.url) return true;
  if (f.fragment_base_url) return true;
  if (Array.isArray(f.fragments) && f.fragments.length > 0) return true;
  return false;
}

function isHlsLikeFormat(f) {
  const proto = String((f && f.protocol) || '').toLowerCase();
  const id = String((f && f.format_id) || '');
  return proto.includes('m3u8') || /^hls-/i.test(id);
}

function stripYoutubeExtractorArgs(args) {
  const out = [];
  for (let i = 0; i < args.length; i++) {
    if (args[i] === '--extractor-args' && typeof args[i + 1] === 'string' && /^youtube:/i.test(args[i + 1])) {
      i++;
      continue;
    }
    out.push(args[i]);
  }
  return out;
}

function inferFormatHeight(f) {
  if (f && f.height) return Number(f.height) || 0;
  const m = ((f && f.resolution) || '').match(/x(\d+)/i) ||
            ((f && f.format_note) || '').match(/(\d+)p/i) ||
            ((f && f.format_id) || '').match(/(\d+)p/i) ||
            ((f && f.format_id) || '').match(/^hls-(\d+)$/i);
  if (m) return parseInt(m[1], 10);
  const str = ((((f && f.format_id) || '') + ' ' + ((f && f.format_note) || ''))).toLowerCase();
  if (str.includes('high') || str.includes('hd')) return 720;
  if (str.includes('low') || str.includes('sd')) return 360;
  return 0;
}

function maxHeightOfJson(j) {
  let m = 0;
  for (const f of (j && j.formats) || []) {
    if (!formatIsDownloadable(f)) continue;
    const h = inferFormatHeight(f);
    if (h > m) m = h;
  }
  return m;
}

function isVideoFormat(f) {
  if (!formatIsDownloadable(f)) return false;
  const h = Number(f.height) || inferFormatHeight(f) || 0;
  if (h <= 0) return false;
  const vNone = !f.vcodec || f.vcodec === 'none';
  const audioOnly = f.acodec && f.acodec !== 'none' && vNone && !f.width;
  return !audioOnly;
}

let ytDlpReady = null;
let ytDlpCacheKey = null;
const MIN_BIN_SIZE = 1000000;

function download(url, dest, redirects = 0) {
  return new Promise((resolve, reject) => {
    if (redirects > 6) return reject(new Error('Too many redirects'));
    const tmp = dest + '.part';
    let file;
    try {
      file = fs.createWriteStream(tmp);
    } catch (err) {
      return reject(err);
    }
    let isCleaned = false;
    const cleanup = () => {
      if (isCleaned) return;
      isCleaned = true;
      try { file.close(); } catch (e) {}
      try { fs.unlinkSync(tmp); } catch (e) {}
    };

    file.on('error', (err) => { cleanup(); reject(err); });

    const req = https.get(url, { headers: { 'User-Agent': 'DeepNode/1.0' } }, (res) => {
      if (res.statusCode >= 300 && res.statusCode < 400 && res.headers.location) {
        cleanup();
        let nextUrl = res.headers.location;
        try { nextUrl = new URL(res.headers.location, url).href; } catch (e) {}
        return resolve(download(nextUrl, dest, redirects + 1));
      }
      if (res.statusCode !== 200) {
        cleanup();
        return reject(new Error('HTTP ' + res.statusCode));
      }
      const totalSize = parseInt(res.headers['content-length'] || '0', 10);
      let downloaded = 0;
      res.on('data', (chunk) => { downloaded += chunk.length; });
      res.on('error', (err) => { cleanup(); reject(err); });

      res.pipe(file);
      file.on('finish', () => {
        file.close(() => {
          if (totalSize > 0 && downloaded < totalSize) {
            cleanup();
            return reject(new Error(`Truncated download (${downloaded}/${totalSize})`));
          }
          try {
            try { fs.unlinkSync(dest); } catch (e) {}
            fs.renameSync(tmp, dest);
            resolve(dest);
          } catch (err) {
            cleanup();
            reject(err);
          }
        });
      });
    });
    req.on('error', (err) => { cleanup(); reject(err); });
  });
}

function isValidBinary(p) {
  try { return fs.statSync(p).size >= MIN_BIN_SIZE; } catch (e) { return false; }
}

let lastUpdateCheck = 0;

// yt-dlp'nin en güncel sürümünü DATA_DIR içine (yazılabilir kopya) indirir.
// Kurulu uygulamada paketlenmiş bin/ klasörü salt-okunurdur (Program Files);
// bu yüzden `-U` kendini güncelleyemez. Bu durumda güncel ikili buraya indirilir
// ve ensureYtDlp önbelleği sıfırlanır ki sonraki tüm işlemler taze sürümü kullansın.
async function downloadLatestYtDlp() {
  if (!fs.existsSync(DATA_DIR)) fs.mkdirSync(DATA_DIR, { recursive: true });
  await download(YTDLP_URL, YTDLP_PATH);
  if (isValidBinary(YTDLP_PATH)) {
    if (!isWin) { try { fs.chmodSync(YTDLP_PATH, 0o755); } catch (e) {} }
    ytDlpReady = null; // sonraki ensureYtDlp() çağrısı taze kopyayı çözümlesin
    return true;
  }
  return false;
}

export async function autoUpdateYtDlp(force = false) {
  const now = Date.now();
  if (!force && now - lastUpdateCheck < 6 * 3600 * 1000) return;
  lastUpdateCheck = now;

  let bin;
  try { bin = await ensureYtDlp(); } catch (e) { return; }

  // Salt-okunur paketli ikili kendini güncelleyemez -> yazılabilir kopya indir.
  // Böylece açılışta hâlâ eski (paketle gelen) sürümde olan kullanıcılar da
  // güncel sürüme otomatik geçer.
  // Bilgisayarda ayrıca kurulu yt-dlp kullanıcınındır: ona dokunma. Buraya ancak
  // yeterince yeniyse gelinir; eskidiğinde ensureYtDlp kendi kopyamıza geçer.
  if (bin === YTDLP_NAME) {
    ytDlpReady = null; // uzun süre açık kalan uygulamada yaşı yeniden değerlendir
    return;
  }
  if (path.resolve(bin) === path.resolve(BUNDLED_YTDLP)) {
    try {
      if (await downloadLatestYtDlp()) console.log('yt-dlp güncel sürümü indirildi (yazılabilir kopya).');
    } catch (e) { console.error('yt-dlp indirilemedi:', e.message); }
    return;
  }

  // Yazılabilir ikiliyi yerinde güncelle (-U). Başarısız olursa GitHub'dan taze indir.
  await new Promise((resolve) => {
    let done = false;
    let killTimer = null;
    const finish = () => {
      if (killTimer) { clearTimeout(killTimer); killTimer = null; }
      if (!done) { done = true; resolve(); }
    };
    try {
      const p = spawn(bin, ['-U'], { windowsHide: true, env: YTDLP_ENV });
      const decoder = new StringDecoder('utf-8');
      let out = '';
      p.stdout.on('data', (d) => { out += decoder.write(d); });
      p.stderr.on('data', (d) => { out += decoder.write(d); });
      p.on('error', finish);
      p.on('close', async (code) => {
        if (/Updated yt-dlp|Updating to|has been updated/i.test(out)) {
          console.log('yt-dlp güncellendi.');
        } else if (/up to date/i.test(out)) {
          // Zaten güncel — yapılacak bir şey yok.
        } else if (path.resolve(bin) !== path.resolve(YTDLP_PATH)) {
          // Ayarlardan seçilmiş özel dosya: indirilecek yedek zaten kullanılmazdı.
          console.warn('Özel yt-dlp güncellenemedi:', out.trim().slice(-200));
        } else if (code !== 0 || /ERROR|failed|cannot|permission|read-only/i.test(out)) {
          // -U başarısız (ör. salt-okunur konum / ağ) -> güncel sürümü yazılabilir kopyaya indir.
          try {
            if (await downloadLatestYtDlp()) console.log('yt-dlp -U başarısız; güncel sürüm indirildi.');
          } catch (e) { console.error('yt-dlp yedek indirmesi başarısız:', e.message); }
        }
        finish();
      });
      killTimer = setTimeout(() => { try { p.kill(); } catch (e) {} finish(); }, 90000);
      if (killTimer.unref) killTimer.unref();
    } catch (e) { finish(); }
  });
}

// Sürüm adı yayın tarihidir: "2026.12.06". Video siteleri sık değiştiği için
// bir aydan eski sürümde indirmeler bozulmaya başlar.
const YTDLP_FRESH_DAYS = 30;
export function isRecentYtDlp(version, now = Date.now()) {
  const m = /^(\d{4})\.(\d{1,2})\.(\d{1,2})/.exec(String(version || ''));
  if (!m) return false;
  const age = now - Date.UTC(Number(m[1]), Number(m[2]) - 1, Number(m[3]));
  return age <= YTDLP_FRESH_DAYS * 24 * 3600 * 1000;
}

export async function ensureYtDlp() {
  const configured = storageService.settings.ytDlpPath;
  // Ayar değişince (veya özel dosya silinince) önbelleği tazele; eskiden uygulama
  // yeniden başlatılana kadar eski/silinmiş yol kullanılmaya devam ediyordu.
  const cacheKey = `${configured || ''}|${configured ? (fs.existsSync(configured) ? '1' : '0') : '-'}`;
  if (ytDlpReady && ytDlpCacheKey === cacheKey) return ytDlpReady;
  ytDlpCacheKey = cacheKey;
  ytDlpReady = (async () => {
    if (configured && fs.existsSync(configured)) return configured;

    // Bilgisayarda ayrıca kurulu yt-dlp (pip/winget) yeniyse o kullanılır: tek
    // dosyalık kopyamızdan ~2 kat hızlı açılır. Eskiden sürümüne bakılmıyordu; yıllar
    // önce kurulmuş bir sürüm hep kullanılıyor, indirdiğimiz güncel kopya boşa gidiyordu.
    // Kullanıcı otomatik güncellemeyi kapattıysa kendi kurulumuna karışılmaz.
    let onPath = '';
    try {
      const probe = spawnSync(YTDLP_NAME, ['--version'], { encoding: 'utf-8', env: YTDLP_ENV });
      if (probe.status === 0) onPath = String(probe.stdout || '').trim();
    } catch (e) {}
    if (onPath && (isRecentYtDlp(onPath) || storageService.settings.autoUpdateYtDlp === false)) return YTDLP_NAME;

    if (isValidBinary(YTDLP_PATH)) return YTDLP_PATH;

    try { fs.unlinkSync(YTDLP_PATH); } catch (e) {}
    if (!fs.existsSync(DATA_DIR)) fs.mkdirSync(DATA_DIR, { recursive: true });
    try {
      await download(YTDLP_URL, YTDLP_PATH);
      if (isValidBinary(YTDLP_PATH)) {
        if (!isWin) { try { fs.chmodSync(YTDLP_PATH, 0o755); } catch (e) {} }
        return YTDLP_PATH;
      }
    } catch (e) {}

    if (onPath) return YTDLP_NAME; // eski ama indirilemedi: hiç yoktan iyidir
    if (isValidBinary(BUNDLED_YTDLP)) return BUNDLED_YTDLP;

    throw new Error('yt-dlp not found. Check your internet connection or antivirus.');
  })().catch((err) => {
    ytDlpReady = null;
    throw err;
  });
  return ytDlpReady;
}

// yt-dlp -J çıktısı için üst sınır. Normal bir videonun bilgisi birkaç MB'tır;
// çok uzun canlı yayın / binlerce parçalı DASH-HLS kayıtlarında (ya da sayfanın
// bir oynatma listesi olarak çözüldüğü durumda) çıktı yüzlerce MB'a çıkabiliyor.
// Eskiden hepsi tek bir string'e ekleniyordu: V8'in ~512 MB string sınırı aşılınca
// "Cannot create a string longer than 0x1fffffe8 characters" ile ana süreçte
// yakalanmamış hata oluşuyor, öncesinde de yüzlerce MB bellek harcanıyordu (FLUTTER-V).
export const MAX_YTDLP_JSON_BYTES = 64 * 1024 * 1024;
const MAX_YTDLP_STDERR_BYTES = 64 * 1024;

/**
 * Bayt sınırlı akış toplayıcı. Parçaları Buffer olarak tutar (her parçada dev
 * string kopyası oluşmaz); sınır aşılırsa `overflow` true olur ve daha fazla
 * veri kabul etmez. `keepTail` ise sınırda baştakileri değil SON baytları tutar
 * (stderr'de hata satırı sondadır).
 */
export function createBoundedCollector(maxBytes, { keepTail = false } = {}) {
  let chunks = [];
  let size = 0;
  let overflow = false;
  return {
    push(chunk) {
      if (!chunk || !chunk.length) return !overflow;
      if (keepTail) {
        chunks.push(chunk);
        size += chunk.length;
        while (size > maxBytes && chunks.length > 1) {
          size -= chunks[0].length;
          chunks.shift();
        }
        return true;
      }
      if (overflow) return false;
      if (size + chunk.length > maxBytes) {
        overflow = true;
        chunks = []; // artık işe yaramaz — belleği hemen bırak
        size = 0;
        return false;
      }
      chunks.push(chunk);
      size += chunk.length;
      return true;
    },
    get overflow() { return overflow; },
    get size() { return size; },
    text() { return Buffer.concat(chunks).toString('utf-8'); }
  };
}

function killTree(p) {
  try {
    if (isWin && p && p.pid) spawnSync('taskkill', ['/F', '/T', '/PID', String(p.pid)], { windowsHide: true });
    else if (p) p.kill('SIGKILL');
  } catch (e) { /* zaten kapalı */ }
}

function runYtDlpJson(bin, url, extraArgs, timeoutMs) {
  return new Promise((resolve, reject) => {
    if (!isValidVideoUrl(url)) {
      return reject(new Error('Invalid video URL'));
    }
    const cleanUrl = url.trim();
    const confPath = createTempConfigFile(cleanUrl);
    const netArgs = confPath ? ['--config-locations', confPath] : networkArgs(cleanUrl);
    // --flat-playlist: URL bir oynatma listesine/kanala çözülürse her girdinin tam
    // format listesini (devasa JSON) üretme. Tek videoda etkisi yoktur.
    const args = ['-J', '--no-playlist', '--flat-playlist', '--no-warnings', '--encoding', 'utf-8', '--socket-timeout', '20', ...netArgs, ...extraArgs, '--', cleanUrl];
    const p = spawn(bin, args, { windowsHide: true, env: YTDLP_ENV });
    const cleanupConf = () => {
      if (confPath) {
        try { if (fs.existsSync(confPath)) fs.unlinkSync(confPath); } catch (e) {}
      }
    };
    let settled = false;
    const finish = (fn, value) => {
      if (settled) return;
      settled = true;
      clearTimeout(timer);
      cleanupConf();
      fn(value);
    };
    const out = createBoundedCollector(MAX_YTDLP_JSON_BYTES);
    const err = createBoundedCollector(MAX_YTDLP_STDERR_BYTES, { keepTail: true });
    p.stdout.on('data', (d) => {
      if (!out.push(d)) {
        // Sınır aşıldı: süreci (ve alt süreçlerini) durdur, anlaşılır hata dön.
        killTree(p);
        finish(reject, new Error('Video info too large (stream has too many fragments or the page is a playlist)'));
      }
    });
    p.stderr.on('data', (d) => { err.push(d); });
    p.stdout.on('error', () => {});
    p.stderr.on('error', () => {});
    const timer = setTimeout(() => { killTree(p); }, timeoutMs);
    p.on('close', (code) => {
      if (settled) return;
      if (code !== 0) {
        const line = err.text().split('\n').find((l) => /ERROR/i.test(l));
        return finish(reject, new Error(line || ('yt-dlp exit code ' + code)));
      }
      try { finish(resolve, JSON.parse(out.text())); } catch (e) { finish(reject, new Error('Could not parse yt-dlp output')); }
    });
    p.on('error', (e) => finish(reject, e));
  });
}

// Hover-prefetch fırtınası koruması: her benzersiz video bir yt-dlp süreci
// doğurur; feed'de fare gezdirmek 10-30 eşzamanlı süreç başlatabilirdi
// (CPU/RAM sıçraması + siteden IP rate-limit riski). Aynı anahtar için uçuştaki
// sorgu paylaşılır, toplam eşzamanlı sorgu sayısı sınırlanır.
const MAX_INFO_PROBES = 3;
let activeInfoProbes = 0;
const infoProbeWaiters = [];
function acquireInfoSlot() {
  if (activeInfoProbes < MAX_INFO_PROBES) { activeInfoProbes++; return Promise.resolve(); }
  return new Promise((r) => infoProbeWaiters.push(r));
}
function releaseInfoSlot() {
  const next = infoProbeWaiters.shift();
  if (next) next(); else activeInfoProbes--;
}
const inflightInfo = new Map();

function cacheFresh(cached) {
  if (!cached) return false;
  const ttl = cached.ttl || INFO_TTL;
  return (Date.now() - cached.ts) < ttl;
}

export function getVideoInfo(url, referer = null) {
  if (!isValidVideoUrl(url)) return Promise.reject(new Error('Invalid video URL'));
  const cacheKey = url + '|' + (referer || '') + '|q2';
  const cached = infoCache.get(cacheKey);
  if (cacheFresh(cached)) return Promise.resolve(cached.info);

  const running = inflightInfo.get(cacheKey);
  if (running) return running;

  const p = (async () => {
    await acquireInfoSlot();
    try {
      return await probeVideoInfo(url, referer, cacheKey);
    } finally {
      releaseInfoSlot();
    }
  })();
  inflightInfo.set(cacheKey, p);
  p.catch(() => {}).finally(() => inflightInfo.delete(cacheKey));
  return p;
}

async function probeVideoInfo(url, referer, cacheKey) {
  // Semafor beklerken başka bir sorgu cache'i doldurmuş olabilir
  const cached = infoCache.get(cacheKey);
  if (cacheFresh(cached)) return cached.info;

  const bin = await ensureYtDlp();

  // Film/dizi sitelerinin CDN'leri Referer başlıksız manifest isteklerine 403 döner
  const refArgs = referer ? ['--referer', referer] : [];
  // Sniff edilmiş akış (referer var) oturum korumalı olabilir -> tarayıcı çerezleri
  const ckArgs = referer ? cookieBrowserArgs() : [];

  // Deneme SIRASI hız için kritik: `--cookies-from-browser chrome`, Chrome AÇIKKEN
  // (Chrome 127+ App-Bound şifreleme) çerez DB'sini okumak çok yavaştır / askıda kalır.
  // Bu yüzden önce ÇEREZSİZ (hızlı) deneriz; yalnızca o başarısız olursa (oturum korumalı
  // CDN) çerezlerle tekrar deneriz. Çoğu film-sitesi HLS'i sadece Referer ile çalışır.
  //
  // YouTube: varsayılan istemci https DASH verir. tv/ios/android_vr zorlamak
  // URL'siz yüksek kalite satırları üretip menüyü şişiriyor, indirme ise düşüyor.
  const yt = isYouTubeUrl(url);
  const attempts = [];
  if (yt) {
    attempts.push(refArgs.length ? refArgs : []);
  } else if (referer) {
    attempts.push(refArgs);
    attempts.push([...refArgs, ...ckArgs]);
  } else {
    attempts.push([]);
  }

  let best = null;
  let bestH = -1;
  let lastErr = null;
  for (const extra of attempts) {
    try {
      const cand = await runYtDlpJson(bin, url, extra, 30000);
      const h = maxHeightOfJson(cand);
      if (!best || h > bestH) {
        best = cand;
        bestH = h;
      }
      if (h >= 720) break;
    } catch (e) {
      lastErr = e;
    }
  }
  if (!best) throw lastErr || new Error('Could not fetch video formats');

  const info = summarizeVideoInfo(best);
  // Tek 360p çoğu zaman eksik listedir (HLS media playlist / YouTube web).
  // Önbelleğe alma — sonraki tıklama master veya daha iyi istemciyle yeniden sorar.
  const maxH = Math.max(0, ...(info.heights || []));
  if (maxH > 360) {
    infoCache.set(cacheKey, { info, ts: Date.now() });
  }
  return info;
}

export function summarizeVideoInfo(j) {
  const duration = j.duration || 0;
  const formats = (j.formats || []).map((f, idx) => ({ ...f, _i: idx }));
  const fsize = (f) => f.filesize || f.filesize_approx || (f.tbr && duration ? Math.round((f.tbr * 1000 / 8) * duration) : 0);

  const audioOnly = formats.filter((f) => f.acodec && f.acodec !== 'none' && (!f.vcodec || f.vcodec === 'none'));
  const bestAudioFmt = audioOnly.slice().sort((a, b) => a._i - b._i).pop();
  const bestAudio = bestAudioFmt ? fsize(bestAudioFmt) : 0;

  formats.forEach((f) => {
    const h = inferFormatHeight(f);
    if (h) f.height = h;
  });

  let videoFormats = formats.filter(isVideoFormat);
  const fromYt = /youtube/i.test(String(j.extractor_key || j.extractor || '')) ||
    /youtube\.com|youtu\.be/i.test(String(j.webpage_url || j.original_url || ''));
  // YouTube: aynı yükseklikte hem https DASH hem m3u8 varsa yalnız https göster
  // (HLS menüde “iniyor gibi” görünüp indirmede düşebiliyor).
  if (fromYt) {
    const dashHeights = new Set(videoFormats.filter((f) => !isHlsLikeFormat(f)).map((f) => f.height));
    videoFormats = videoFormats.filter((f) => !isHlsLikeFormat(f) || !dashHeights.has(f.height));
  }
  const heightsSet = [...new Set(videoFormats.map((f) => f.height))].sort((a, b) => b - a);

  const qualities = heightsSet.map((h) => {
    const fmts = videoFormats.filter((f) => f.height === h);
    const best = fmts.slice().sort((a, b) => a._i - b._i).pop();
    let size = 0;
    if (best) {
      const hasAudio = best.acodec && best.acodec !== 'none';
      size = fsize(best) + (hasAudio ? 0 : bestAudio);
    }
    return { height: h, size };
  });

  // Format Çeşitliliği: aynı çözünürlükte hem düşük boyutlu (ör. AV1/mp4) hem yüksek
  // boyutlu (ör. H.264/mp4 veya VP9/webm) varyantı ayrı satır olarak sun. Her (kapsayıcı,
  // codec) ailesinden en yüksek bit hızlı formatı seçip dedup ederiz; kullanıcı hangi
  // format_id'yi seçerse indirme tam onu (+ en iyi ses) getirir.
  const codecName = (v) => {
    const c = (v || '').toLowerCase();
    if (!c || c === 'none') return '';
    if (c.startsWith('avc1') || c.startsWith('h264')) return 'H.264';
    if (c.startsWith('av01') || c.startsWith('av1')) return 'AV1';
    if (c.startsWith('vp9') || c.startsWith('vp09')) return 'VP9';
    if (c.startsWith('vp8') || c.startsWith('vp08')) return 'VP8';
    if (c.startsWith('hev1') || c.startsWith('hvc1') || c.startsWith('h265')) return 'H.265';
    return ((v || '').split('.')[0] || '').toUpperCase();
  };
  const containerName = (f) => {
    const e = (f.ext || '').toLowerCase();
    if (e === 'mp4' || e === 'm4v') return 'MP4';
    if (e === 'webm') return 'WebM';
    if (e === 'mkv') return 'MKV';
    return (e || '').toUpperCase();
  };

  const variants = [];
  for (const h of heightsSet) {
    const fmts = videoFormats.filter((f) => f.height === h);
    const groups = new Map(); // anahtar: "KAPSAYICI|CODEC" -> o ailenin en iyi bit hızlısı
    for (const f of fmts) {
      const key = containerName(f) + '|' + codecName(f.vcodec);
      const prev = groups.get(key);
      if (!prev || (fsize(f) || 0) > (fsize(prev) || 0)) groups.set(key, f);
    }
    for (const f of groups.values()) {
      const hasAudio = f.acodec && f.acodec !== 'none';
      const size = fsize(f) + (hasAudio ? 0 : bestAudio);
      variants.push({
        height: h,
        formatId: String(f.format_id),
        container: containerName(f),
        vcodec: codecName(f.vcodec),
        hasAudio: !!hasAudio,
        size
      });
    }
  }
  // Yükseklik azalan, sonra boyut azalan sırada düzenle (menüde derli toplu görünsün).
  variants.sort((a, b) => b.height - a.height || (b.size || 0) - (a.size || 0));

  return {
    title: j.title || null,
    thumbnail: j.thumbnail || null,
    duration,
    heights: heightsSet,
    qualities,
    variants,
    audioSize: bestAudio
  };
}

const infoCache = new Map();
const INFO_TTL = 10 * 60 * 1000;
// Süresi dolan girdiler yalnız okunurken atlanıyordu, hiç silinmiyordu —
// yoğun prefetch'te bellek uygulama ömrü boyunca büyürdü. Periyodik süpür.
setInterval(() => {
  const now = Date.now();
  for (const [k, v] of infoCache) {
    const ttl = v.ttl || INFO_TTL;
    if ((now - v.ts) >= ttl) infoCache.delete(k);
  }
}, INFO_TTL).unref();

function ffmpegOnPath() {
  try {
    const p = spawnSync(isWin ? 'ffmpeg.exe' : 'ffmpeg', ['-version'], { encoding: 'utf-8', env: YTDLP_ENV });
    return p.status === 0;
  } catch (e) { return false; }
}

function findFileRecursive(dir, name) {
  let entries;
  try { entries = fs.readdirSync(dir, { withFileTypes: true }); } catch (e) { return null; }
  for (const e of entries) {
    const full = path.join(dir, e.name);
    if (e.isDirectory()) {
      const found = findFileRecursive(full, name);
      if (found) return found;
    } else if (e.name.toLowerCase() === name.toLowerCase()) {
      return full;
    }
  }
  return null;
}

function extractZip(zipPath, destDir) {
  try {
    const t = spawnSync('tar', ['-xf', zipPath, '-C', destDir], { encoding: 'utf-8', env: YTDLP_ENV });
    if (t.status === 0) return true;
  } catch (e) {}
  try {
    const ps = spawnSync('powershell', ['-NoProfile', '-NonInteractive', '-Command',
      `Expand-Archive -LiteralPath '${zipPath}' -DestinationPath '${destDir}' -Force`], { encoding: 'utf-8', env: YTDLP_ENV });
    return ps.status === 0;
  } catch (e) { return false; }
}

let ffmpegReady = undefined;
let ffmpegPromise = null;

export async function ensureFfmpeg(onProgress) {
  if (ffmpegReady !== undefined) return ffmpegReady;
  // Paralel ilk video indirmeleri aynı zip/tmp üzerinde yarışıp bozuk ffmpeg
  // bırakıyordu; uçuştaki kurulum tek promise olarak paylaşılır.
  if (!ffmpegPromise) {
    ffmpegPromise = _ensureFfmpegInner(onProgress).finally(() => { ffmpegPromise = null; });
  }
  return ffmpegPromise;
}

async function _ensureFfmpegInner(onProgress) {
  try {
    if (fs.statSync(BUNDLED_FFMPEG).size > 1000000) { ffmpegReady = BUNDLED_DIR; return ffmpegReady; }
  } catch (e) {}

  if (ffmpegOnPath()) { ffmpegReady = ''; return ffmpegReady; }
  if (fs.existsSync(FFMPEG_PATH) && (() => { try { return fs.statSync(FFMPEG_PATH).size > 1000000; } catch (e) { return false; } })()) {
    ffmpegReady = DATA_DIR;
    return ffmpegReady;
  }
  if (!isWin) { ffmpegReady = null; return ffmpegReady; }

  try {
    if (onProgress) onProgress();
    if (!fs.existsSync(DATA_DIR)) fs.mkdirSync(DATA_DIR, { recursive: true });
    const zip = path.join(DATA_DIR, 'ffmpeg_dl.zip');
    const tmpDir = path.join(DATA_DIR, 'ffmpeg_tmp');
    try { fs.rmSync(tmpDir, { recursive: true, force: true }); } catch (e) {}
    fs.mkdirSync(tmpDir, { recursive: true });

    await download(FFMPEG_ZIP_URL, zip);
    if (!extractZip(zip, tmpDir)) throw new Error('Could not extract zip');

    const ff = findFileRecursive(tmpDir, 'ffmpeg.exe');
    if (!ff) throw new Error('ffmpeg.exe not found');
    fs.copyFileSync(ff, FFMPEG_PATH);
    const fp = findFileRecursive(tmpDir, 'ffprobe.exe');
    if (fp) { try { fs.copyFileSync(fp, path.join(DATA_DIR, 'ffprobe.exe')); } catch (e) {} }

    try { fs.rmSync(tmpDir, { recursive: true, force: true }); } catch (e) {}
    try { fs.unlinkSync(zip); } catch (e) {}

    ffmpegReady = DATA_DIR;
    return ffmpegReady;
  } catch (err) {
    ffmpegReady = undefined;
    return null;
  }
}

const MEDIA_EXT_REGEX = /\.(mp4|mkv|webm|m4a|mp3|aac|opus|flv|avi|ts|mov|m4v)$/i;
// Takılma bekçisi sınırları (bkz. _stallLimitMs) ve süresi dolmuş link eşiği.
const DOWNLOAD_STALL_MS = 120000;
const POSTPROCESS_STALL_MS = 45 * 60 * 1000;
// yt-dlp'nin ffmpeg/son işlem aşamasına geçtiğini gösteren satır önekleri.
const POSTPROCESS_LINE_RE = /^\[(Merger|ExtractAudio|VideoConvertor|VideoRemuxer|Fixup\w*|Metadata|EmbedSubtitle|EmbedThumbnail|ThumbnailsConvertor|ffmpeg|MoveFiles)\]/i;
// Arada HİÇ ilerleme olmadan bu kadar 403/404/410 görülürse link ölmüştür:
// `--fragment-retries infinite` yüzünden indirme sonsuza dek "indiriliyor" kalırdı.
const MAX_EXPIRED_HITS = 20;
const UNIT = { B: 1, KiB: 1024, MiB: 1024 ** 2, GiB: 1024 ** 3, TiB: 1024 ** 4 };
function toBytes(num, unit) { return Math.round(parseFloat(num) * (UNIT[unit] || 1)); }
function etaToSec(str) {
  const parts = str.split(':').map(Number);
  return parts.reduce((acc, v) => acc * 60 + v, 0);
}

export class VideoDownloader extends EventEmitter {
  constructor(item) {
    super();
    this.kind = 'video';
    this.id = item.id;
    this.url = item.url;
    this.filename = item.filename || null;
    if (this.filename && !this.filename.includes('…') &&
        !/^(Fetching video info|Preparing|Error:|Video Download)/.test(this.filename) &&
        !MEDIA_EXT_REGEX.test(this.filename)) {
      this.filename += (item.quality === 'audio' ? '.mp3' : '.mp4');
    }
    this.customFilename = Boolean(item.customFilename);
    this._confPath = null;
    this.quality = item.quality || 'best';
    this.referer = item.referer || null; // akış yakalama: CDN Referer isteyebilir
    this.priority = item.priority || 'normal';
    this.queueId = item.queueId || 'main';
    this.saveDir = item.saveDir || path.join(storageService.settings.downloadDir, 'Video');
    this.savePath = item.savePath || null;
    this.status = item.status || 'queued';
    this.totalSize = item.totalSize || 0;
    this.downloadedBytes = item.downloadedBytes || 0;
    this.speed = 0;
    this.eta = 0;
    this.percent = item.percent || 0;
    this.checksum = null;
    this.segmentsCount = 1;
    this.preflight = item.preflight || false; // Arka plan ön indirmesi: onaylanana dek arayüzde gizli
    this.virusAlert = Boolean(item.virusAlert);
    this.proc = null;
    this.errorMsg = item.errorMsg || null;
    this.createdFiles = new Set();
    // Kullanıcının onay penceresinde seçtiği nihai ad; yt-dlp çıktısı bittikten
    // sonra uygulanır (süreç çalışırken çıktı yolu değiştirilemez).
    this._desiredFilename = null;
    this.userNamed = Boolean(item.userNamed);
    // savePath'in bu motor tarafından mı oluşturulduğu (var olan dosyayı silme koruması)
    // Yeniden başlatmada da korunur: aksi halde kapanma öncesi tamamlanan ön
    // indirme "sahipsiz" sanılıp kullanıcı dosyasıyla karıştırılabilirdi.
    this._createdFinal = Boolean(item.createdFinal);
    // Çok akışlı (video+ses) indirmede kümülatif boyut takibi
    this._doneStreamsBytes = 0;
    this._curStreamPath = null;
    this._curStreamTotal = 0;
    this.speedLimitKbps = item.speedLimitKbps || 0;
    // İndirme ekranında baştan gösterilecek SABİT toplam boyut (video+ses birlikte)
    this.plannedTotal = 0;
    // start() içindeki uzun hazırlık await'leri sırasında pause/cancel gelirse
    // eski çalışmanın süreç başlatmasını engelleyen nesil sayacı.
    this._startToken = 0;
  }

  setSpeedLimit(kbps) {
    this.speedLimitKbps = Math.max(0, parseInt(kbps, 10) || 0);
    this.emit('meta');
  }

  // Kullanıcının onay penceresinde seçtiği ad. yt-dlp çalışırken çıktı şablonu
  // değiştirilemediği için indirme bitince dosya bu ada taşınır.
  setDesiredFilename(name) {
    let desired = sanitizeFilename(String(name || '')).trim();
    if (!desired) return;
    if (!MEDIA_EXT_REGEX.test(desired)) {
      const fallbackExt = (this.savePath && path.extname(this.savePath)) || (this.quality === 'audio' ? '.mp3' : '.mp4');
      desired += fallbackExt;
    }
    this._desiredFilename = desired;
    this.userNamed = true;
    this.customFilename = true;
    this.filename = desired;
    if (this.status === 'completed') this.applyDesiredFilename();
    else this.emit('meta', { id: this.id });
  }

  applyDesiredFilename() {
    let desired = this._desiredFilename;
    this._desiredFilename = null;
    if (!desired || !this.savePath || !fs.existsSync(this.savePath)) return;
    if (!MEDIA_EXT_REGEX.test(desired)) {
      const existingExt = path.extname(this.savePath) || (this.quality === 'audio' ? '.mp3' : '.mp4');
      desired += existingExt;
    }
    const dir = path.dirname(this.savePath);
    let target = path.join(dir, desired);
    if (path.resolve(target) === path.resolve(this.savePath)) {
      this.filename = path.basename(this.savePath);
      return;
    }
    try {
      if (fs.existsSync(target)) {
        if ((storageService.settings.duplicateAction || 'rename') === 'overwrite') {
          fs.unlinkSync(target);
        } else {
          const dot = desired.lastIndexOf('.');
          const base = dot > 0 ? desired.slice(0, dot) : desired;
          const ext = dot > 0 ? desired.slice(dot) : '';
          let picked = null;
          for (let i = 1; i < 1000; i++) {
            const candidate = `${base} (${i})${ext}`;
            if (!fs.existsSync(path.join(dir, candidate))) { picked = candidate; break; }
          }
          target = path.join(dir, picked || `${base} (${Date.now()})${ext}`);
        }
      }
      fs.renameSync(this.savePath, target);
      this.savePath = target;
      this.filename = path.basename(target);
      this.emit('meta', { id: this.id });
    } catch (e) {
      console.warn('[VideoDownloader] Could not apply chosen filename:', e.message);
      try { this.filename = path.basename(this.savePath); } catch (e2) {}
    }
  }

  // Seçilen kaliteye göre indirmenin TOPLAM boyutunu (video+ses birleşik) döndürür.
  // getVideoInfo, her yükseklik için `qualities[].size` içinde bu birleşik boyutu verir.
  _plannedTotalFrom(info) {
    if (!info) return 0;
    if (this.quality === 'audio') return info.audioSize || 0;
    // Belirli bir format_id seçildiyse (eklenti varyant listesi), boyutu variants'tan al.
    if (this.quality && /^fmt:/.test(this.quality)) {
      const fid = this.quality.slice(4);
      const v = (info.variants || []).find((x) => String(x.formatId) === fid);
      if (v) return v.size || 0;
    }
    const qs = info.qualities || [];
    if (!qs.length) return 0;
    if (this.quality && this.quality !== 'best') {
      const h = parseInt(this.quality, 10);
      const eq = qs.find((q) => q.height === h && q.size);
      if (eq) return eq.size;
      // Format seçici `height<=` kullandığı için istenen yüksekliğe kadarki en iyiyi al.
      const le = qs.filter((q) => q.height <= h && q.size).sort((a, b) => b.height - a.height)[0];
      if (le) return le.size;
    }
    // 'best' ya da eşleşme yok: en yüksek kalite (qualities zaten yükseklik azalan sırada).
    const top = qs.find((q) => q.size);
    return top ? top.size || 0 : 0;
  }

  async start() {
    if (this.status === 'downloading' || this.status === 'completed') return;
    if (!isValidVideoUrl(this.url)) {
      this.status = 'error';
      this.errorMsg = 'Invalid video URL';
      this.emit('error', { id: this.id, error: this.errorMsg });
      return;
    }
    const token = ++this._startToken;
    this._ytRetried = false;
    this._cookieRetried = false;
    this.status = 'downloading';
    this.emit('status-change', { id: this.id, status: this.status });

    let bin;
    try {
      if (!this.filename || this.filename.includes('…')) {
        this.filename = 'Fetching video info…';
        this.emit('meta', { id: this.id });
      }
      bin = await ensureYtDlp();
      if (token !== this._startToken) return; // bu sırada pause/start/cancel geldi

      // Video bilgisini bir kez al (cache'li, ucuz): hem başlık hem de indirme
      // ekranında gösterilecek TOPLAM boyut (video+ses birlikte) için kullanılır.
      let vinfo = null;
      try { vinfo = await getVideoInfo(this.url, this.referer); } catch (e) {}
      if (token !== this._startToken) return;

      // Resolve real video title if missing, placeholder or a generic site name
      if (!this.customFilename && vinfo && vinfo.title && (!this.filename || this.filename === 'Fetching video info…' ||
          this.filename === 'Video Download' || this.filename.includes('…') ||
          isGenericVideoTitle(this.filename, this.url))) {
        const hStr = this.quality && this.quality !== 'best' && this.quality !== 'audio' ? ` [${this.quality}p]` : '';
        const ext = this.quality === 'audio' ? '.mp3' : '.mp4';
        this.filename = sanitizeFilename(`${vinfo.title}${hStr}${ext}`);
        this.emit('meta', { id: this.id });
      } else if (this.filename && !MEDIA_EXT_REGEX.test(this.filename)) {
        this.filename += (this.quality === 'audio' ? '.mp3' : '.mp4');
        this.emit('meta', { id: this.id });
      }

      // İndirme ekranında EN BAŞTAN sabit toplam boyut göster. Aksi hâlde çok akışlı
      // (önce video, sonra ses) indirmede önce yalnız video boyutu görünüp ses akışı
      // başlayınca boyut aniden büyüyordu. Planlı toplam = seçilen kalitenin video+ses
      // birleşik boyutu.
      const planned = this._plannedTotalFrom(vinfo);
      if (planned) {
        this.plannedTotal = planned;
        if (!this.totalSize || this.totalSize < planned) {
          this.totalSize = planned;
          this.percent = this.totalSize ? Math.min(100, ((this.downloadedBytes || 0) / this.totalSize) * 100) : (this.percent || 0);
          this.emit('progress', {
            id: this.id,
            downloadedBytes: this.downloadedBytes || 0,
            totalSize: this.totalSize,
            speed: 0,
            eta: 0,
            percent: Math.round(this.percent || 0),
            segments: []
          });
        }
      }
    } catch (err) {
      // Duraklatma/iptal sonrası gecikmeli gelen hazırlık hatası durumu ezmesin.
      if (token !== this._startToken) return;
      this.status = 'error';
      this.errorMsg = 'Could not download yt-dlp: ' + err.message;
      this.filename = 'Error: yt-dlp missing';
      this.emit('error', { id: this.id, error: this.errorMsg });
      return;
    }

    try {
      if (!fs.existsSync(this.saveDir)) fs.mkdirSync(this.saveDir, { recursive: true });
    } catch (err) {
      if (token !== this._startToken) return;
      this.status = 'error';
      this.errorMsg = `Could not create save directory: ${err.message}`;
      this.emit('error', { id: this.id, error: this.errorMsg });
      return;
    }

    const ffmpegLoc = await ensureFfmpeg();
    if (token !== this._startToken) return; // hazırlık sırasında duraklatıldı/iptal edildi
    const merge = ffmpegLoc !== null;

    const q = this.quality;
    let format;
    if (q === 'audio') {
      format = 'ba/b';
    } else if (q && /^fmt:/.test(q)) {
      // Eklenti varyant listesinden gelen BELİRLİ video format_id'si. Kullanıcı aynı
      // çözünürlüğün küçük (AV1) ya da büyük (H.264/VP9) varyantını seçebilir; tam
      // seçtiği format + en iyi ses inip tek dosyaya birleşir (kapsayıcıyı yt-dlp seçer).
      // Güvenlik: format_id yalnızca güvenli karakterlere sınırlanır, aksi halde 'best'.
      const fid = q.slice(4);
      if (/^[a-zA-Z0-9_\-]+$/.test(fid)) {
        // Progressive (sesli) itag'a +ba ekleme — 18+ba "format yok" hatası verir.
        format = merge ? `${fid}+ba/${fid}` : `${fid}`;
      } else {
        format = merge ? 'bv*[ext=mp4]+ba[ext=m4a]/bv*+ba/b' : 'b[ext=mp4]/b';
      }
    } else if (q && q !== 'best') {
      const h = parseInt(q, 10);
      // mp4(avc1) video + m4a(AAC) ses tercih edilir: bu ikisi HERHANGİ bir ffmpeg
      // ile transcode gerektirmeden temiz mp4'e birleşir. webm/opus ses ise eski
      // ffmpeg'de "Postprocessing: Stream copy" hatası verip 3 ayrı dosya bırakıyordu.
      // Uygun mp4/m4a yoksa genel bv*+ba'ya, o da yoksa tek parça 'b'ye düşülür.
      format = merge
        ? `bv*[height<=${h}][ext=mp4]+ba[ext=m4a]/bv*[height<=${h}]+ba/b[height<=${h}]/b`
        : `b[ext=mp4][height<=${h}]/b[height<=${h}]/b`;
    } else {
      format = merge
        ? 'bv*[ext=mp4]+ba[ext=m4a]/bv*+ba/b'
        : 'b[ext=mp4]/b';
    }
    // Eklenti/kullanıcı gerçek bir ad verdiyse (ör. sayfa başlığı) yt-dlp'nin %(title)s'i
    // yerine onu kullan — HLS master.txt gibi metadatasız kaynaklarda dosya "master" olmasın.
    let providedBase = null;
    if (this.filename && !this.filename.includes('…') &&
        !/^(Fetching video info|Preparing|Error:|Video Download)/.test(this.filename) &&
        !isGenericVideoTitle(this.filename, this.url)) {
      providedBase = sanitizeFilename(this.filename)
        .replace(/\.(mp4|mkv|webm|m4a|mp3|aac|opus)$/i, '')
        .replace(/(\.fgroup_closedual-[^.\s]+)+/gi, '')
        .replace(/(\s*\[\d+p\])+/gi, '')
        .trim();
      if (!providedBase) providedBase = null;
    }
    const outName = q === 'audio'
      ? (providedBase ? `${providedBase}.%(ext)s` : '%(title)s.%(ext)s')
      : (this.customFilename && providedBase
          ? `${providedBase}.%(ext)s`
          : (providedBase ? `${providedBase} [%(height)sp].%(ext)s` : '%(title)s [%(height)sp].%(ext)s'));
    const outTemplate = path.join(this.saveDir, outName);

    const args = [
      '--encoding', 'utf-8',
      '-f', format,
      '-o', outTemplate,
      '--no-playlist',
      '--newline',
      '--no-color',
      '--continue',
      '--no-mtime',
      // %100'de takılma ve Ses/Görüntü Senkronizasyonu (Lip-Sync) düzeltmesi:
      '--socket-timeout', '30',
      '--retries', '20',
      '--fragment-retries', 'infinite',
      '--retry-sleep', '3',
      '--fixup', 'warn',
      '--hls-split-discontinuity',
      '--skip-unavailable-fragments',
      // Hız & CDN Uyumluğu: HLS/DASH parçalarını 2 paralel kanalla indir. 4 paralel bağlantı
      // hassas CDN sunucularında (srv13 vb.) IP bazlı oran limitini tetikleyip indirmeyi kesiyordu;
      // 2 kanal yüksek hızı (~3MB/s) korurken CDN koruma duvarının altında kalır.
      '--concurrent-fragments', '2',
      '--progress-template', 'download:OMNI|%(progress.downloaded_bytes)s|%(progress.total_bytes)s|%(progress.total_bytes_estimate)s|%(progress.speed)s|%(progress.eta)s'
    ];
    const confPath = createTempConfigFile(this.url);
    if (confPath) {
      this._confPath = confPath;
      args.push('--config-locations', confPath);
    } else {
      args.push(...networkArgs(this.url)); // proxy / site girişi fallback
    }
    let effectiveLimit = this.speedLimitKbps > 0 ? this.speedLimitKbps : 0;
    if (effectiveLimit <= 0 && this.queueId) {
      try {
        const q = storageService.getQueues().find((x) => x.id === this.queueId);
        if (q && q.speedLimitKbps > 0) effectiveLimit = q.speedLimitKbps;
      } catch (e) {}
    }
    if (effectiveLimit <= 0) {
      effectiveLimit = storageService.settings.globalSpeedLimitKbps || 0;
    }
    if (effectiveLimit > 0) {
      args.push('--limit-rate', `${effectiveLimit}K`);
    }
    if (this.referer) args.push('--referer', this.referer);
    // YouTube'da Chrome UA + zorlanmış player_client indirmeyi bozuyor; varsayılan istemci kalsın.
    if (!this._isYouTube()) {
      args.push('--user-agent', 'Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/125.0.0.0 Safari/537.36');
    }
    // NOT: `--merge-output-format mp4` ZORLAMIYORUZ. mp4'e zorlamak, akışlar
    // vp9/opus (webm) olduğunda eski bundled ffmpeg'de "Postprocessing: Stream
    // copy" hatası verip indirmeyi 3 parça (video+ses+0KB temp) hâlinde bırakıyordu.
    // Bayrak olmadan yt-dlp uyumlu konteyneri kendi seçer: mp4+m4a -> .mp4,
    // vp9+opus -> .webm, uyumsuz karışım -> .mkv. Her durumda TEK dosya, hata yok.
    // Format seçici zaten önce mp4+m4a tercih ettiği için yaygın durum yine .mp4.
    if (q === 'audio' && merge) args.push('-x', '--audio-format', 'mp3');
    if (ffmpegLoc) args.push('--ffmpeg-location', ffmpegLoc);

    // Oturum/token korumalı CDN'ler için tarayıcı çerezleri (sniff edilmiş akış = referer var).
    // YouTube'da çerez + player çakışması indirmeyi bozar — kullanma.
    this._baseArgs = args;
    this._cookieArgs = (this.referer && !this._isYouTube()) ? cookieBrowserArgs() : [];
    this._cookieRetried = false;
    this._launch(bin, [...this._cookieArgs, ...args]);
  }

  _launch(bin, optionsArgs) {
    // Her indirme denemesi (ilk deneme + yeniden denemeler) sıfırdan başlar; çok
    // akışlı (bv*+ba) boyut birikimini sıfırla ki toplam yanlış hesaplanmasın.
    this._doneStreamsBytes = 0;
    this._curStreamPath = null;
    this._curStreamTotal = 0;
    // Bu süreç hangi start() nesline ait? pause()/start() sonrası eski sürecin
    // close/error olayları yeni çalışmanın proc/timer/config alanlarını ezmemeli.
    const launchToken = this._startToken;
    const fullArgs = [...optionsArgs, '--', this.url.trim()];
    let child;
    try {
      child = spawn(bin, fullArgs, { windowsHide: true, env: YTDLP_ENV });
      this.proc = child;
    } catch (err) {
      this.status = 'error';
      this.errorMsg = err.message;
      this.emit('error', { id: this.id, error: err.message });
      return;
    }

    // Takılma bekçisi: yt-dlp bazen %100'den sonra hiç çıktı vermeden asılı
    // kalıyor (ör. SABR/403 ses akışı). 120 sn sessizlikte süreç öldürülür;
    // close işleyicisi bunu hata/yeniden deneme akışına sokar.
    this._lastOutputTs = Date.now();
    this._stalled = false;
    this._postProcessing = false;
    this._expiredHits = 0;
    this._linkDead = false;
    if (this._stallTimer) clearInterval(this._stallTimer);
    this._stallTimer = setInterval(() => {
      if (launchToken !== this._startToken || child !== this.proc) return;
      if (this.status !== 'downloading' || !this.proc) return;
      if (Date.now() - this._lastOutputTs > this._stallLimitMs()) {
        this._stalled = true;
        this._killProc(child);
      }
    }, 15000);
    if (this._stallTimer.unref) this._stallTimer.unref();

    child.on('error', (err) => {
      if (launchToken !== this._startToken || child !== this.proc) return;
      this.proc = null;
      if (this.status === 'paused' || this.status === 'canceled') return;
      this.status = 'error';
      this.errorMsg = 'Could not run yt-dlp (' + (err.code || '') + '). Your antivirus may be blocking it.';
      this.emit('error', { id: this.id, error: this.errorMsg });
    });

    const stdoutDecoder = new StringDecoder('utf-8');
    const stderrDecoder = new StringDecoder('utf-8');

    let buffer = '';
    const handleStdout = (chunk) => {
      this._lastOutputTs = Date.now();
      buffer += stdoutDecoder.write(chunk);
      const lines = buffer.split(/\r|\n/);
      buffer = lines.pop();
      for (const line of lines) this.parseLine(line);
    };

    let errBuffer = '';
    const handleStderr = (chunk) => {
      this._lastOutputTs = Date.now();
      errBuffer += stderrDecoder.write(chunk);
      const lines = errBuffer.split(/\r|\n/);
      errBuffer = lines.pop();
      for (const line of lines) this.parseLine(line);
    };

    child.stdout.on('data', handleStdout);
    child.stderr.on('data', handleStderr);

    child.on('close', (code) => {
      // Eski neslin kapanışı: yeni süreç varsa hiçbir alanı değiştirme; yeni süreç
      // yoksa (pause/cancel) yalnız bu sürece ait kaynakları bırak.
      if (launchToken !== this._startToken) {
        if (child === this.proc) {
          this.proc = null;
          if (this._confPath) {
            try { if (fs.existsSync(this._confPath)) fs.unlinkSync(this._confPath); } catch (e) {}
            this._confPath = null;
          }
          if (this._stallTimer) { clearInterval(this._stallTimer); this._stallTimer = null; }
        }
        return;
      }
      if (child !== this.proc) return;
      this.proc = null;
      if (this._stallTimer) { clearInterval(this._stallTimer); this._stallTimer = null; }

      const dropConf = () => {
        if (this._confPath) {
          try { if (fs.existsSync(this._confPath)) fs.unlinkSync(this._confPath); } catch (e) {}
          this._confPath = null;
        }
      };

      if (this.status === 'paused' || this.status === 'canceled') { dropConf(); return; }
      if (code === 0) {
        dropConf();
        this.applyDesiredFilename();
        this.status = 'completed';
        this.errorMsg = null;
        this.percent = 100;
        this.speed = 0;
        this.eta = 0;
        if (this.savePath && fs.existsSync(this.savePath)) {
          const currentExt = path.extname(this.savePath);
          if (!MEDIA_EXT_REGEX.test(currentExt)) {
            const desiredExt = this.quality === 'audio' ? '.mp3' : '.mp4';
            const fixedPath = this.savePath + desiredExt;
            try {
              if (fs.existsSync(fixedPath)) fs.unlinkSync(fixedPath);
              fs.renameSync(this.savePath, fixedPath);
              this.savePath = fixedPath;
              this.filename = path.basename(fixedPath);
            } catch (e) {
              console.warn('[VideoDownloader] Could not append extension to savePath:', e.message);
            }
          }
        }
        if (this.savePath && fs.existsSync(this.savePath)) {
          try {
            const sz = fs.statSync(this.savePath).size;
            if (sz) { this.totalSize = sz; this.downloadedBytes = sz; }
          } catch (e) {}
        }
        if (this.totalSize && !this.downloadedBytes) this.downloadedBytes = this.totalSize;
        this.emit('meta', { id: this.id });
        this.emit('status-change', { id: this.id, status: 'completed' });
        this.emit('completed', { id: this.id, savePath: this.savePath, checksum: null });
      } else if (this.status !== 'error') {
        // Çerez okuma hatası (ör. Chrome App-Bound / DPAPI) -> çerezsiz bir kez daha dene
        if (this._cookieArgs && this._cookieArgs.length && !this._cookieRetried &&
            /cookie|decrypt|dpapi/i.test(this.errorMsg || '')) {
          this._cookieRetried = true;
          this.errorMsg = null;
          // NOT: config dosyası SİLİNMEZ — _baseArgs hâlâ ona işaret ediyor.
          this._launch(bin, this._baseArgs);
          return;
        }
        // YouTube: bozuk player_client yedeği KULLANMA (tv/ios/android URL'siz kalite
        // bırakıp "format yok" üretir). Aynı varsayılan istemciyle yükseklik seçicine düş.
        if (!this._ytRetried && this._baseArgs && this._isYouTube()) {
          this._ytRetried = true;
          this._stalled = false;
          this.errorMsg = null;
          let h = 0;
          if (this.quality && /^fmt:/.test(this.quality)) {
            // itag başarısız → aynı/alt yükseklikte indirilebilir en iyisi
            h = parseInt(String(this.filename || '').match(/\[(\d+)p\]/)?.[1] || '0', 10) || 1080;
          } else if (this.quality && this.quality !== 'best' && this.quality !== 'audio') {
            h = parseInt(this.quality, 10) || 0;
          }
          const sel = h
            ? `bv*[height<=${h}]+ba/b[height<=${h}]/b`
            : 'bv*+ba/b';
          console.log(`[VideoDownloader] YouTube format retry -> ${sel}`);
          const args = this._baseArgs.slice();
          const fi = args.indexOf('-f');
          if (fi >= 0 && fi + 1 < args.length) args[fi + 1] = sel;
          // Config dosyası korunur (aynı token, aynı argümanlar).
          this._launch(bin, args);
          return;
        }
        dropConf();
        this.status = 'error';
        this.errorMsg = this._stalled
          ? 'Download stalled (no data received)'
          : (this.errorMsg || ('yt-dlp exit code ' + code));
        this.emit('error', { id: this.id, error: this.errorMsg });
      } else {
        dropConf();
      }
    });
  }

  _isYouTube() {
    return isYouTubeUrl(this.url);
  }

  // Sessizlik sınırı. İndirme bitip ffmpeg birleştirme / MP3'e çevirme / onarım
  // yaparken yt-dlp DOĞAL olarak çıktı vermez; büyük dosyada bu dakikalar sürer.
  // Eskiden tek sınır (120 sn) bu aşamadaki sağlam indirmeyi "takıldı" diye öldürüyordu.
  _stallLimitMs() {
    return this._postProcessing ? POSTPROCESS_STALL_MS : DOWNLOAD_STALL_MS;
  }

  _killProc(child = this.proc) {
    if (!child) return;
    try {
      if (isWin && child.pid) {
        spawnSync('taskkill', ['/F', '/T', '/PID', child.pid.toString()]);
      } else {
        child.kill('SIGKILL');
      }
    } catch (e) {}
  }

  cleanup() {
    if (this._confPath) {
      try { if (fs.existsSync(this._confPath)) fs.unlinkSync(this._confPath); } catch (e) {}
      this._confPath = null;
    }

    // 1. Force kill yt-dlp & child processes (ffmpeg) on Windows
    if (this.proc) {
      try {
        if (isWin && this.proc.pid) {
          spawnSync('taskkill', ['/F', '/T', '/PID', this.proc.pid.toString()]);
        } else {
          this.proc.kill('SIGKILL');
        }
      } catch (e) {}
      this.proc = null;
    }

    // 2. Delete all intermediate split stream files (.f401.mp4, .f251.webm, .temp.mp4, .part, .ytdl)
    if (this.status !== 'completed') {
      const deleteTargetFile = (filePath) => {
        if (!filePath) return;
        try {
          if (fs.existsSync(filePath)) {
            fs.unlinkSync(filePath);
          }
        } catch (e) {
          setTimeout(() => {
            try { if (fs.existsSync(filePath)) fs.unlinkSync(filePath); } catch (err) {}
          }, 300);
        }
      };

      // Delete explicitly recorded file paths
      this.createdFiles.forEach(fPath => deleteTargetFile(fPath));

      // Delete main savePath only if this engine created it. Ön indirme olması
      // tek başına sahiplik saymaz: yt-dlp "zaten indirildi" dediyse dosya
      // bizden önce vardı ve asla silinmemeli.
      if (this.savePath && this._createdFinal) deleteTargetFile(this.savePath);

      // Scan saveDir for any remaining partial files matching this download
      if (this.saveDir && fs.existsSync(this.saveDir)) {
        try {
          const files = fs.readdirSync(this.saveDir);
          
          let titlePrefix = '';
          if (this.filename && !this.filename.startsWith('Preparing') && !this.filename.startsWith('Fetching video info')) {
            titlePrefix = this.filename.replace(/\[\d+p\]|\.mp4|\.mkv|\.webm|\.f\d+.*$/g, '').trim();
          }

          // ÖNEMLİ: Eskiden `!titlePrefix` durumunda klasördeki TÜM yarım
          // dosyalar siliniyordu — aynı klasöre inen BAŞKA bir videonun
          // parçalarını da yok ediyordu. Artık ad öneki bilinmiyorsa yalnızca
          // bu indirmenin kendi kaydettiği dosyalar (createdFiles/savePath)
          // temizlenir; klasör taraması yapılmaz.
          if (titlePrefix && titlePrefix.length >= 4) {
            const escaped = titlePrefix.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
            const prefixRe = new RegExp(`^${escaped}(\\s*\\[|\\s*-|\\.|$)`, 'i');
            files.forEach(f => {
              const fullPath = path.join(this.saveDir, f);
              const isPartialFile = f.endsWith('.part') || f.endsWith('.ytdl') || f.endsWith('.tmp') || f.includes('.temp.') || /\.f\d+\./.test(f);

              if (isPartialFile && prefixRe.test(f)) {
                deleteTargetFile(fullPath);
              }
            });
          }
        } catch (e) {
          console.error('Error scanning saveDir during cleanup:', e.message);
        }
      }
    }
  }

  parseLine(line) {
    if (!line) return;

    // Çok akışlı indirmede her yeni akış "[download] Destination:" ile başlar.
    // Yeni akışa geçildiğinde önceki akışın toplam boyutunu tabana taşı ki
    // OMNI ilerlemesinde toplam/indirilen düşmesin (boyut hesabı doğru kalsın).
    // Son işlem (ffmpeg) aşaması: bekçi uzun sessizliğe izin versin.
    if (POSTPROCESS_LINE_RE.test(line)) this._postProcessing = true;

    const destStart = line.match(/\[download\]\s+Destination:\s+(.+)$/);
    if (destStart) {
      this._postProcessing = false; // yeni akış inmeye başladı
      const d = destStart[1].trim().replace(/^"|"$/g, '');
      if (this._curStreamPath && this._curStreamPath !== d) {
        this._doneStreamsBytes = (this._doneStreamsBytes || 0) + (this._curStreamTotal || 0);
        this._curStreamTotal = 0;
      }
      this._curStreamPath = d;
    }

    // Track output file paths
    let m = line.match(/\[download\]\s+Destination:\s+(.+)$/)
         || line.match(/Merging formats into\s+"(.+)"/)
         || line.match(/\[download\]\s+(.+?)\s+has already been downloaded/);
    if (m) {
      const rawPath = m[1].trim().replace(/^"|"$/g, '');
      const alreadyDownloaded = /has already been downloaded/i.test(line);
      if (rawPath) {
        // Bu motordan önce var olan dosyayı "sahiplenme": iptal/temizlikte silinmesin.
        if (!alreadyDownloaded) this.createdFiles.add(rawPath);

        const baseName = path.basename(rawPath);
        let cleanName = baseName.replace(/\.f\d+\.[^/.]+$/, '').replace(/\.temp\.[^/.]+$/, '');
        if (!cleanName.endsWith('.mp4') && !cleanName.endsWith('.webm') && !cleanName.endsWith('.mkv') && !cleanName.endsWith('.mp3')) {
          cleanName += '.mp4';
        }
        cleanName = sanitizeFilename(cleanName);

        if (!rawPath.endsWith('.tmp') && !rawPath.endsWith('.part') && !rawPath.endsWith('.ytdl')) {
          this.savePath = rawPath.endsWith('.mp4') || rawPath.endsWith('.webm') || rawPath.endsWith('.mkv') ? rawPath : (this.savePath || rawPath);
          // "zaten indirildi" ise dosya bizden ÖNCE vardı — temizlikte silinmez.
          this._createdFinal = !alreadyDownloaded;
          if (!this.userNamed) this.filename = cleanName;
          this.emit('meta', { id: this.id });
        }
      }
    }

    // Catch secondary partial files (e.g. .f401.mp4, .f251.webm, .temp.mp4)
    let partMatch = line.match(/\[(?:download|ffmpeg|Merger|VideoConvertor)\]\s+(?:Destination:\s+|Merging formats into\s+"?)([^"\r\n]+)/i);
    if (partMatch && partMatch[1]) {
      const p = partMatch[1].trim().replace(/^"|"$/g, '');
      if (p.includes('.')) {
        this.createdFiles.add(p);
      }
    }

    // Machine-readable progress: OMNI|downloaded|total|total_estimate|speed|eta
    const oi = line.indexOf('OMNI|');
    if (oi !== -1) {
      const p = line.slice(oi + 5).split('|');
      const num = (v) => { const n = parseFloat(v); return Number.isFinite(n) ? n : 0; };
      const downloaded = num(p[0]);
      const total = num(p[1]) || num(p[2]);
      // Çok akışlı indirmede (video sonra ses) her akışın total'ı ayrı raporlanır;
      // önceki akışların toplamını tabana ekleyerek boyutun düşmesini engelle.
      const base = this._doneStreamsBytes || 0;
      if (total) this._curStreamTotal = total;
      // Gerçek ilerleme varsa link yaşıyor demektir — ölü link sayacını sıfırla.
      if (Math.round(base + downloaded) > (this.downloadedBytes || 0)) this._expiredHits = 0;
      this.downloadedBytes = Math.round(base + downloaded);
      const combinedTotal = base + (this._curStreamTotal || total || 0);
      // Toplam boyut ASLA küçülmesin: baştan hesaplanan planlı toplamı ve o ana dek
      // görülen en büyük değeri taban al. Çok akışlıda tek akışın total'ı gerçek
      // birleşik boyuttan küçük olduğu için ekranda boyut düşmesin.
      const bestTotal = Math.max(combinedTotal || 0, this.plannedTotal || 0, this.totalSize || 0);
      if (bestTotal) this.totalSize = Math.round(bestTotal);
      this.speed = Math.round(num(p[3]));
      this.eta = Math.round(num(p[4]));
      this.percent = this.totalSize ? Math.min(100, (this.downloadedBytes / this.totalSize) * 100) : this.percent;
      this.emit('progress', {
        id: this.id,
        downloadedBytes: this.downloadedBytes,
        totalSize: this.totalSize,
        speed: this.speed,
        eta: this.eta,
        percent: Math.round(this.percent),
        segments: []
      });
      return;
    }

    // Fallback progress parser
    m = line.match(/\[download\]\s+([\d.]+)%\s+of\s+~?\s*([\d.]+)(B|KiB|MiB|GiB|TiB)(?:\s+at\s+([\d.]+)(B|KiB|MiB|GiB|TiB)\/s)?(?:\s+ETA\s+([\d:]+))?/);
    if (m) {
      this.percent = parseFloat(m[1]);
      this.totalSize = toBytes(m[2], m[3]);
      this.downloadedBytes = Math.round(this.totalSize * this.percent / 100);
      this.speed = m[4] ? toBytes(m[4], m[5]) : 0;
      this.eta = m[6] ? etaToSec(m[6]) : 0;
      this.emit('progress', {
        id: this.id,
        downloadedBytes: this.downloadedBytes,
        totalSize: this.totalSize,
        speed: this.speed,
        eta: this.eta,
        percent: Math.round(this.percent),
        segments: []
      });
    }

    if (/^ERROR:/i.test(line) || /HTTP Error (404|403)/i.test(line)) {
      if (/cookie|decrypt|dpapi/i.test(line)) {
        this.errorMsg = line.replace(/^ERROR:\s*/, '').slice(0, 300);
      } else if (/404|403|Forbidden|Not Found|Expired/i.test(line)) {
        this.errorMsg = 'Link expired (404/403)'; // arayüz çevirir: i18n errorText
        if (this.referer) {
          this.emit('link-expired', { id: this.id, referer: this.referer });
        }
        // Otomatik yenileme taze link bulursa süreç zaten yeniden başlar ve sayaç
        // sıfırlanır. Bulamazsa sonsuz denemede asılı kalmak yerine hataya düş.
        this._expiredHits = (this._expiredHits || 0) + 1;
        if (this._expiredHits >= MAX_EXPIRED_HITS && !this._linkDead && this.proc) {
          this._linkDead = true;
          this._killProc();
        }
      } else {
        this.errorMsg = line.replace(/^ERROR:\s*/, '').slice(0, 300);
      }
    }
  }

  pause() {
    if (this.status !== 'downloading' && this.status !== 'queued') return;
    this._startToken++; // hazırlık await'lerindeki eski start() süreç başlatmasın
    this.status = 'paused';
    this.speed = 0;
    this.eta = 0;
    if (this.proc) {
      try {
        if (isWin && this.proc.pid) {
          spawnSync('taskkill', ['/F', '/T', '/PID', this.proc.pid.toString()]);
        } else {
          this.proc.kill('SIGTERM');
        }
      } catch (e) {}
    }
    this.emit('status-change', { id: this.id, status: this.status });
  }

  cancel() {
    if (this.status === 'completed') return;
    this._startToken++;
    this.status = 'canceled';
    this.speed = 0;
    this.eta = 0;
    if (this._stallTimer) {
      clearInterval(this._stallTimer);
      this._stallTimer = null;
    }
    if (this.proc) {
      try {
        if (isWin && this.proc.pid) {
          spawnSync('taskkill', ['/F', '/T', '/PID', this.proc.pid.toString()]);
        } else {
          this.proc.kill('SIGTERM');
        }
      } catch (e) {}
      this.proc = null;
    }
    this.emit('status-change', { id: this.id, status: this.status });
  }

  toSnapshot(opts = {}) {
    return {
      id: this.id,
      kind: 'video',
      url: this.url,
      filename: this.filename,
      customFilename: this.customFilename || undefined,
      quality: this.quality,
      referer: this.referer,
      priority: this.priority,
      queueId: this.queueId || 'main',
      speedLimitKbps: this.speedLimitKbps || 0,
      saveDir: this.saveDir,
      savePath: this.savePath,
      category: 'Video',
      totalSize: this.totalSize,
      downloadedBytes: this.downloadedBytes,
      status: this.status,
      speed: this.speed,
      eta: this.eta,
      percent: Math.round(this.percent),
      segmentsCount: 1,
      checksum: null,
      errorMsg: this.errorMsg,
      errorKind: this.status === 'error' ? classifyError(this.errorMsg) : null,
      retryAt: this.retryAt || null,
      interrupted: opts.secrets && (this.interrupted || this.retryAt) ? true : undefined, // bkz. DownloadEngine
      // Boş bırakılmaz: onay sonrası tam anlık görüntüde alan yoksa istemci
      // eski `preflight: true` değerini koruyup indirmeyi gizli tutuyordu.
      preflight: Boolean(this.preflight),
      createdFinal: this._createdFinal ? true : undefined,
      virusAlert: Boolean(this.virusAlert),
      segments: []
    };
  }
}
