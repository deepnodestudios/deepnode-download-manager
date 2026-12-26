// DeepNode Download Manager - browser integration (MV3 service worker)

// Chrome: service worker → sözlük importScripts ile yüklenir.
// Firefox: service_worker yok, manifest background.scripts strings.js'i zaten
// background.js'ten ÖNCE yükler (importScripts tanımlı değildir).
if (typeof importScripts === 'function') {
  importScripts('strings.js');
}

const DEFAULTS = { enabled: true, captureDownloads: true, showButton: true, port: 5000, disabledSites: [], appLanguage: 'auto' };
let cfg = { ...DEFAULTS };
let bypassKey = 'Shift';
let captureEnabled = true;
// Uygulamanın dosya türü filtresinin kopyası (/api/settings ile senkronlanır).
// Boş listeler = bilinmiyor: karar uygulamaya bırakılır.
let captureFilter = { enabled: true, captured: '', ignored: '' };

// Firefox'un `chrome.*` ad alanı GERİ ÇAĞIRMA tabanlıdır; callback verilmeden
// yapılan `await chrome.storage.session.get(...)` undefined döner. Promise
// tabanlı `browser` varsa onu kullan (Chrome MV3'te yok, chrome.* promise verir).
const extApi = (typeof browser !== 'undefined' && browser && browser.runtime) ? browser : chrome;

function applyLanguage() {
  let ui = 'en';
  try { ui = chrome.i18n.getUILanguage(); } catch (e) { /* ignore */ }
  DN_I18N.setLang(dnResolveLang(cfg.appLanguage, ui));
}

let storageReadyResolve;
const storageReady = new Promise((resolve) => { storageReadyResolve = resolve; });

chrome.storage.local.get({
  ...DEFAULTS,
  captureBypassKey: 'Shift',
  captureEnabled: true,
  captureFilter: null
}, (res) => {
  if (res) {
    cfg = {
      enabled: res.enabled !== undefined ? res.enabled : DEFAULTS.enabled,
      captureDownloads: res.captureDownloads !== undefined ? res.captureDownloads : DEFAULTS.captureDownloads,
      showButton: res.showButton !== undefined ? res.showButton : DEFAULTS.showButton,
      port: res.port || DEFAULTS.port,
      disabledSites: res.disabledSites || DEFAULTS.disabledSites,
      appLanguage: res.appLanguage || DEFAULTS.appLanguage
    };
    if (typeof res.captureBypassKey === 'string') bypassKey = res.captureBypassKey;
    if (typeof res.captureEnabled === 'boolean') captureEnabled = res.captureEnabled;
    if (res.captureFilter && typeof res.captureFilter === 'object') {
      captureFilter = { ...captureFilter, ...res.captureFilter };
    }
    applyLanguage();
  }
  if (storageReadyResolve) storageReadyResolve();
});

chrome.storage.onChanged.addListener((changes, area) => {
  if (area !== 'local') return;
  const prevLang = DN_I18N.lang;
  chrome.storage.local.get({
    ...DEFAULTS,
    captureBypassKey: bypassKey,
    captureEnabled: captureEnabled,
    captureFilter: null
  }, (v) => {
    if (v) {
      cfg = {
        enabled: v.enabled !== undefined ? v.enabled : cfg.enabled,
        captureDownloads: v.captureDownloads !== undefined ? v.captureDownloads : cfg.captureDownloads,
        showButton: v.showButton !== undefined ? v.showButton : cfg.showButton,
        port: v.port || cfg.port,
        disabledSites: v.disabledSites || cfg.disabledSites,
        appLanguage: v.appLanguage || cfg.appLanguage
      };
      if (typeof v.captureBypassKey === 'string') bypassKey = v.captureBypassKey;
      if (typeof v.captureEnabled === 'boolean') captureEnabled = v.captureEnabled;
      if (v.captureFilter && typeof v.captureFilter === 'object') {
        captureFilter = { ...captureFilter, ...v.captureFilter };
      }
      applyLanguage();
      if (DN_I18N.lang !== prevLang) buildContextMenus();
    }
  });
});

const MEDIA_RE = /\.(mp4|mkv|webm|avi|mov|flv|m4v|mp3|m4a|aac|flac|wav|ogg|opus|wma|wmv|asf|3gp|3gpp|f4m|f4f|mpd|m4s|ts|tsv|zip|rar|7z|tar|gz|bz2|iso|pdf|exe|msi|apk|dmg|deb|docx|xlsx|pptx|doc|xls|ppt|m3u8)(\?|$)/i;
const VIDEO_SITE_RE = /(^|\.)(youtube\.com|youtu\.be|vimeo\.com|dailymotion\.com|twitch\.tv|tiktok\.com|instagram\.com|facebook\.com|fb\.watch|twitter\.com|x\.com|reddit\.com|soundcloud\.com|bilibili\.com|ok\.ru|vk\.com)$/i;

function isVideoSite(url) {
  try { return VIDEO_SITE_RE.test(new URL(url).hostname); } catch (e) { return false; }
}

// HLS/DASH/HDS manifestleri (m3u8/mpd/f4m) siteden bağımsız olarak yt-dlp ile indirilir
function isManifestUrl(url) {
  return /\.(m3u8|mpd|f4m)(\?|$)/i.test(url || '');
}

// Recently seen media/stream URLs per tab (for blob/streaming fallback)
// MV3 service worker'ı boşta kalınca sonlandırılır ve bu Map silinir; m3u8
// manifesti yalnızca oynatma başında bir kez istendiği için kaybolurdu.
// Bu yüzden storage.session'a da yazıyoruz (oturum boyunca kalıcı).
const streamsByTab = new Map();
// Content-Type ile doğrulanmış manifestler ayrı tutulur: .txt gibi uzantısız
// manifestleri content.js URL'den ayırt edemez, bu liste ile kesin bilir.
const manifestsByTab = new Map();

function rememberStream(tabId, url, isManifest) {
  let arr = streamsByTab.get(tabId) || [];
  if (!arr.includes(url)) {
    // Manifestler (m3u8/mpd/uzantısız) listenin başında korunur — fallback önce onları dener
    if (isManifest) arr.unshift(url); else arr.push(url);
    arr = arr.slice(0, 40);
    streamsByTab.set(tabId, arr);
    try { chrome.storage.session.set({ ['streams_' + tabId]: arr }); } catch (e) { /* ignore */ }
  }
  if (isManifest) {
    let m = manifestsByTab.get(tabId) || [];
    if (!m.includes(url)) {
      m.unshift(url);
      m = m.slice(0, 20);
      manifestsByTab.set(tabId, m);
      try { chrome.storage.session.set({ ['manifests_' + tabId]: m }); } catch (e) { /* ignore */ }
    }
  }
}

async function getStreams(tabId) {
  let streams = streamsByTab.get(tabId) || [];
  let manifests = manifestsByTab.get(tabId) || [];
  if (!streams.length || !manifests.length) {
    try {
      const sk = 'streams_' + tabId, mk = 'manifests_' + tabId;
      const v = await extApi.storage.session.get([sk, mk]);
      if (!streams.length && v[sk]) { streams = v[sk]; streamsByTab.set(tabId, streams); }
      if (!manifests.length && v[mk]) { manifests = v[mk]; manifestsByTab.set(tabId, manifests); }
    } catch (e) { /* ignore */ }
  }
  return { streams, manifests };
}

// Sekme yeni bir sayfaya gidince eski film/manifest önbelleğini temizle — aksi halde
// aynı sekmede filmden filme geçince önceki filmin (bayat/süresi dolmuş) manifesti
// yeniden kullanılır ve indirme yanlış filmle/eksik başlar (0%'da takılır).
function clearTab(tabId) {
  streamsByTab.delete(tabId);
  manifestsByTab.delete(tabId);
  try { chrome.storage.session.remove(['streams_' + tabId, 'manifests_' + tabId]); } catch (e) { /* ignore */ }
}
chrome.tabs.onUpdated.addListener((tabId, changeInfo) => {
  // Üst çerçeve yeni bir URL'ye gidince (changeInfo.url) o sekmenin yakalananları geçersizdir
  if (changeInfo.url) clearTab(tabId);
});
chrome.tabs.onRemoved.addListener((tabId) => clearTab(tabId));

// "Bypass" key: while this modifier is held during a click, the
// download is NOT captured (browser downloads it normally). Configured in the
// app Settings; synced from /api/settings. 'None' disables the feature.

let heldMods = { Alt: false, Control: false, Shift: false };
let lastBypassClickAt = 0; // last mousedown made while the bypass key was held
function isBypassHeld() {
  if (!bypassKey || bypassKey === 'None') return false;
  return heldMods[bypassKey] === true;
}

// downloads.onCreated can fire AFTER the user released the key (redirects,
// server latency) and the MV3 service worker may have restarted in between
// (wiping heldMods). So a recent "bypass click" timestamp — also persisted to
// session storage — counts as an active bypass too.
const BYPASS_GRACE_MS = 5000;
async function isBypassActive() {
  if (!bypassKey || bypassKey === 'None') return false;
  if (isBypassHeld()) return true;
  let ts = lastBypassClickAt;
  if (!ts) {
    try { ts = (await extApi.storage.session.get('bypassClickAt')).bypassClickAt || 0; } catch (e) { ts = 0; }
  }
  if (ts && Date.now() - ts < BYPASS_GRACE_MS) {
    lastBypassClickAt = 0; // single use: only the download triggered by that click is bypassed
    try { chrome.storage.session.remove('bypassClickAt'); } catch (e) { /* ignore */ }
    return true;
  }
  return false;
}
// Uygulama 127.0.0.1 dinler. Chrome `localhost`'u IPv4'e çevirir; Firefox sıkça
// ::1 dener ve (IPv6 dinlenmiyorsa) istek zaman aşımına uğrar — popup "kontrol
// ediliyor"da asılı kalır. 127.0.0.1 önce, kısa zaman aşımı, sonra localhost.
const APP_HOSTS = ['127.0.0.1', 'localhost'];
let resolvedPort = null;
let resolvedHost = '127.0.0.1';

function fetchWithTimeout(url, opts = {}, ms = 1500) {
  const ctrl = new AbortController();
  const timer = setTimeout(() => ctrl.abort(), ms);
  return fetch(url, { cache: 'no-store', ...opts, signal: ctrl.signal })
    .finally(() => clearTimeout(timer));
}

function rememberApp(host, port) {
  resolvedHost = host;
  resolvedPort = port;
}

async function probeApp() {
  const ports = [resolvedPort, cfg.port, 5000, 5001, 5002, 5003, 5004, 5005, 5006, 5007, 5008, 5009, 5010].filter((p, i, a) => p && a.indexOf(p) === i);
  const hosts = [resolvedHost, ...APP_HOSTS].filter((h, i, a) => h && a.indexOf(h) === i);
  for (const port of ports) {
    for (const host of hosts) {
      try {
        const r = await fetchWithTimeout(`http://${host}:${port}/api/handshake`, {}, 800);
        if (!r.ok) continue;
        const ct = String(r.headers.get('content-type') || '').toLowerCase();
        if (!ct.includes('application/json')) continue;
        const data = await r.json().catch(() => null);
        // Herhangi bir 200 yanıtı DDM sayılmaz: portu kullanan başka bir yerel
        // servis SPA fallback ile 200 dönebilir. Kimlik işareti şart.
        if (!data || data.app !== 'deepnode' || data.apiVersion !== 1) continue;
        rememberApp(host, port);
        return true;
      } catch (e) { /* bu host:port'ta uygulama yok */ }
    }
  }
  resolvedPort = null;
  return false;
}

async function fetchApp(path, opts = {}, timeoutMs = 2500) {
  const attempt = () => {
    const host = resolvedHost || '127.0.0.1';
    const port = resolvedPort || cfg.port || 5000;
    return fetchWithTimeout(`http://${host}:${port}${path}`, opts, timeoutMs);
  };
  const hadPort = !!resolvedPort;
  try {
    if (!resolvedPort && !(await probeApp())) throw new Error('app unreachable');
    return await attempt();
  } catch (e) {
    resolvedPort = null;
    if (hadPort && (await probeApp())) {
      return attempt();
    }
    throw e;
  }
}

async function refreshRemoteSettings() {
  try {
    // Report our version so the app can warn when the loaded extension is stale
    // (Chrome doesn't auto-reload unpacked extensions after an app update).
    const ver = chrome.runtime.getManifest().version;
    const r = await fetchApp(`/api/settings?extVersion=${encodeURIComponent(ver)}`, { headers: { 'X-DDM-Ext': '1' } }, 1500);
    if (!r.ok) { resolvedPort = null; return; }
    const s = await r.json();
    if (!s || s.app !== 'deepnode') { resolvedPort = null; return; }
    if (typeof s.captureBypassKey === 'string') {
      bypassKey = s.captureBypassKey;
      chrome.storage.local.set({ captureBypassKey: s.captureBypassKey });
    }
    if (s && typeof s.captureEnabled === 'boolean') {
      captureEnabled = s.captureEnabled;
      chrome.storage.local.set({ captureEnabled: s.captureEnabled });
    }
    // Dosya türü filtresi: tarayıcı indirmesini, uygulamaya sormadan ANINDA
    // iptal edebilmek için eklentide de bilinmeli (bkz. localCaptureDecision).
    if (s && (typeof s.enableFileFiltering === 'boolean' || typeof s.capturedExtensions === 'string' || typeof s.ignoredExtensions === 'string')) {
      captureFilter = {
        enabled: s.enableFileFiltering !== false,
        captured: typeof s.capturedExtensions === 'string' ? s.capturedExtensions : captureFilter.captured,
        ignored: typeof s.ignoredExtensions === 'string' ? s.ignoredExtensions : captureFilter.ignored
      };
      chrome.storage.local.set({ captureFilter });
    }
    // Uygulamanın dil tercihi eklenti UI'ına da yansısın ('auto' ise tarayıcı dili)
    if (s && typeof s.language === 'string' && s.language !== cfg.appLanguage) {
      chrome.storage.local.set({ appLanguage: s.language });
    }
  } catch (e) {
    resolvedPort = null; // uygulama kapandı — sonraki turda yeniden ara
  }
}

// ÖNEMLİ: `setInterval` MV3 servis çalışanında GÜVENİLİR DEĞİL — çalışan ~30 sn
// boşta kaldıktan sonra sonlandırılır ve zamanlayıcı onunla birlikte ölür. Bu
// yüzden bypass tuşu / yakalama anahtarı senkronu bir süre sonra sessizce
// duruyordu. chrome.alarms çalışanı gerektiğinde uyandırır.
chrome.alarms.create('dn-settings-sync', { periodInMinutes: 1 });
chrome.alarms.onAlarm.addListener((alarm) => {
  if (alarm.name === 'dn-settings-sync') refreshRemoteSettings();
});
refreshRemoteSettings();

function guessName(url) {
  try {
    const u = new URL(url);
    const segs = u.pathname.split('/').filter(Boolean);
    if (!segs.length) return undefined;
    let base = decodeURIComponent(segs[segs.length - 1]);
    // SourceForge gibi siteler /dosya_adi.exe/download şeklinde URL üretir
    if (!base.includes('.') && /^download$/i.test(base) && segs.length >= 2) {
      base = decodeURIComponent(segs[segs.length - 2]);
    }
    return base.includes('.') ? base : undefined;
  } catch (e) { return undefined; }
}

function notify(message) {
  try {
    chrome.notifications.create({
      type: 'basic',
      iconUrl: 'icon128.png',
      title: 'DeepNode',
      message: String(message || '').slice(0, 140)
    });
  } catch (e) { /* ignore */ }
}

async function postJson(path, body) {
  try {
    const res = await fetchApp(path, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(body)
    }, 8000);
    if (!res.ok) return null;
    // JSON olmayan bir 200 (ör. başka bir yerel servisin HTML sayfası) başarı
    // sayılmamalı; aksi halde çağıran tarayıcı indirmesini iptal edebiliyordu.
    const ct = String(res.headers.get('content-type') || '').toLowerCase();
    if (!ct.includes('application/json')) return null;
    try { return await res.json(); } catch (e) { return null; }
  } catch (e) {
    return null;
  }
}

// Collect the browser session for a URL (cookies + referer + UA) so the app can
// download links that require a login/session or hotlink protection.
async function sessionHeaders(url, referrer) {
  const headers = {};
  try {
    const cookies = await extApi.cookies.getAll({ url });
    if (cookies && cookies.length) {
      headers.Cookie = cookies.map((c) => `${c.name}=${c.value}`).join('; ');
    }
  } catch (e) { /* cookies permission missing or restricted URL */ }

  try {
    if (referrer && /^https?:/i.test(referrer)) headers.Referer = referrer;
  } catch (e) { /* ignore */ }

  try {
    if (navigator && navigator.userAgent) headers['User-Agent'] = navigator.userAgent;
  } catch (e) { /* ignore */ }

  return headers;
}

// Returns 'accepted' | 'prompted' | 'ignored' (file-type filter) | 'failed' (app unreachable)
// returnable: kullanıcı isterse dosya tarayıcıya geri verilebilir (otomatik yakalama)
async function sendToApp(url, filename, referrer, { explicit = false, verified = false, returnable = false } = {}) {
  // Çerezleri toplamadan ÖNCE uygulamanın kimliğini doğrula: portu ele geçiren
  // yabancı bir servise oturum çerezlerinin gönderilmesini engeller.
  if (!(verified && resolvedPort) && !(await probeApp())) return 'failed';
  const headers = await sessionHeaders(url, referrer);
  const data = await postJson('/api/download/add', { url, filename, headers, explicit, returnable });
  if (!data) return 'failed';
  if (data.status === 'ignored') return 'ignored';
  if (data.status === 'prompted') return 'prompted';
  // Bilinmeyen/bozuk yanıtı ASLA 'accepted' sayma: çağıran bu durumda tarayıcı
  // indirmesini iptal edip dosyayı siliyor.
  return 'failed';
}
async function sendVideoToApp(url, quality, referer, filename) {
  return (await postJson('/api/download/video', { url, quality: quality || 'best', referer: referer || undefined, filename: filename || undefined })) !== null;
}

// "Tümünü indir": tek istekte, her çözünürlükten bir kaliteyi varsayılan Video klasörüne
// ekler (ayrı ayrı onay pencereleri açmadan). Standart "Download all" davranışına denk.
async function sendVideoBatchToApp(url, qualities, referer, filename) {
  return (await postJson('/api/download/video-batch', {
    url,
    qualities: Array.isArray(qualities) ? qualities : [],
    referer: referer || undefined,
    filename: filename || undefined
  })) !== null;
}

async function getVideoFormats(url, referer) {
  try {
    const res = await fetchApp('/api/video/formats', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ url, referer: referer || undefined })
    }, 90000);
    if (!res.ok) return { error: true };
    return await res.json();
  } catch (e) {
    return { error: true };
  }
}

// Uygulamayı açar. Adres etkin sekmeye verilir: sayfa yerinde kalır, tarayıcı "DeepNode açılsın mı?"
// diye sorar. (Arka planda açılan sekmede bu soruyu kimse görmüyordu.)
function wakeApp(url) {
  chrome.tabs.update({ url: 'deepnode://add?url=' + encodeURIComponent(url) }, () => { void chrome.runtime.lastError; });
}

// İndirme eylemleri uygulama isteği aldıysa true döner; kapalıysa uyandırıp false döner.
async function doDownload(url, referrer) {
  if (!url) return false;
  // Streaming sites & HLS/DASH manifests -> let the app grab the real video via yt-dlp
  if (isVideoSite(url) || isManifestUrl(url)) {
    const ok = await sendVideoToApp(url, 'best', isVideoSite(url) ? undefined : referrer);
    if (!ok) wakeApp(url);
    return ok;
  }
  // Explicit user action (context menu / button / grabber): skip the automatic
  // file-type filter — the user asked for this exact file.
  const result = await sendToApp(url, guessName(url), referrer, { explicit: true });
  if (result === 'failed') wakeApp(url);
  return result !== 'failed';
}

// Sayfa başlığından site ekini (" - Site", " | Site", " » Site") atıp temizle
function cleanTitle(t) {
  if (!t) return '';
  t = String(t).trim();
  t = t.replace(/^\(\d+\+?\)\s*/, ''); // bildirim sayıları: (1), (99+)
  t = t.replace(/[ \t\r\n\u25B6\u25B7]+/g, ' '); // oynat simgeleri (▶, ▷) ve fazla boşluklar
  const parts = t.split(/\s*(?:»|\||::)\s*|\s+[-–—]\s+/);
  if (parts.length > 1 && parts[0].trim().length >= 2) t = parts[0].trim();
  return t.slice(0, 150);
}
// URL'nin son yol parçasından okunabilir ad türet (ör. scary-movie-2026 -> Scary Movie 2026)
function nameFromUrl(u) {
  try {
    const url = new URL(u);
    let seg = (url.pathname.split('/').filter(Boolean).pop() || '');
    seg = decodeURIComponent(seg).replace(/\.(html?|php|aspx?)$/i, '');
    seg = seg.replace(/[-_]+/g, ' ').replace(/\s+/g, ' ').trim();
    if (!seg || seg.length < 2) return '';
    return seg.replace(/\b\w/g, (c) => c.toUpperCase()).slice(0, 150);
  } catch (e) { return ''; }
}
// Üst sekmenin (çerçeveden bağımsız) başlığı/URL'sinden en iyi dosya adını bul.
// Video çapraz-köken iframe'de oynadığında bile üst film sayfasını verir.
function bestNameFromTab(tabId) {
  return new Promise((resolve) => {
    try {
      chrome.tabs.get(tabId, (tab) => {
        if (chrome.runtime.lastError || !tab) return resolve('');
        const t = cleanTitle(tab.title);
        if (t) return resolve(t);
        resolve(nameFromUrl(tab.url));
      });
    } catch (e) { resolve(''); }
  });
}

async function doVideo(url, quality, referer, title, tabId) {
  if (!url) return false;
  let name = title || '';
  // Manifest/genel yakalama (referer var): üst sekme başlığı en güvenilir kaynaktır —
  // iframe içinden gelen (embed'e ait) başlığı ez. Bilinen video sitelerinde (referer yok)
  // yt-dlp'nin kendi metadatası daha iyi olduğundan dokunma.
  if (referer && tabId != null) {
    const tabName = await bestNameFromTab(tabId);
    if (tabName) name = tabName;
  }
  if (name && !/\.(mp4|mkv|webm|m4a|mp3|aac|opus|flv|avi|ts|mov|m4v)$/i.test(name)) {
    name += (quality === 'audio' ? '.mp3' : '.mp4');
  }
  const ok = await sendVideoToApp(url, quality, referer, name || undefined);
  if (!ok) wakeApp(url);
  return ok;
}

// "Tümünü indir" akışı: doVideo ile aynı ad çözümlemesini yapar, sonra tüm kaliteleri
// tek toplu istekte gönderir.
async function doVideoAll(url, qualities, referer, title, tabId) {
  if (!url) return false;
  let name = title || '';
  if (referer && tabId != null) {
    const tabName = await bestNameFromTab(tabId);
    if (tabName) name = tabName;
  }
  if (name && !/\.(mp4|mkv|webm|m4a|mp3|aac|opus|flv|avi|ts|mov|m4v)$/i.test(name)) {
    name += '.mp4';
  }
  const ok = await sendVideoBatchToApp(url, qualities, referer, name || undefined);
  if (!ok) wakeApp(url);
  return ok;
}

async function doMany(urls, referer) {
  const ok = !!(await postJson('/api/download/prompt-batch', { urls, referer }));
  if (!ok) wakeApp(urls[0]); // uygulama kapalı: en azından açılsın
  return ok;
}

// ---- Sayfadaki video ----
function askTab(tabId, message, options = {}) {
  return new Promise((resolve) => {
    try {
      chrome.tabs.sendMessage(tabId, message, options, (answer) => { resolve(chrome.runtime.lastError ? null : (answer || null)); });
    } catch (e) { resolve(null); }
  });
}

// Videonun bulunduğu çerçeveyi bulup kalite menüsünü orada açtırır. Hiçbiri yanıtlamazsa ağdan
// yakalanan yayın kullanılır; o da yoksa kullanıcıya ne yapacağı söylenir.
async function openPageVideo(tabId, quiet) {
  const found = await askTab(tabId, { type: 'DN_PAGE_INFO' });
  if (found) { askTab(tabId, { type: 'DN_PAGE_VIDEO', tag: found.tag }); return true; }
  const { manifests } = await getStreams(tabId);
  if (manifests[0]) { askTab(tabId, { type: 'DN_PAGE_VIDEO', url: manifests[0] }, { frameId: 0 }); return true; }
  if (!quiet) askTab(tabId, { type: 'DN_PAGE_VIDEO' }, { frameId: 0 });
  return false;
}

if (chrome.commands && chrome.commands.onCommand) {
  chrome.commands.onCommand.addListener((command) => {
    chrome.tabs.query({ active: true, currentWindow: true }, (tabs) => {
      const tab = tabs && tabs[0];
      if (!tab || !cfg.enabled || dnIsSiteBlocked(tabHost(tab), cfg.disabledSites)) return;
      if (command === 'video') openPageVideo(tab.id);
      if (command === 'files') askTab(tab.id, { type: 'DN_SCAN' }, { frameId: 0 });
    });
  });
}

// ---- Context menu ----
function buildContextMenus() {
  chrome.contextMenus.removeAll(() => {
    chrome.contextMenus.create({
      id: 'dn-link',
      title: DN_I18N.t('ctx_link'),
      contexts: ['link', 'image', 'video', 'audio']
    });
    chrome.contextMenus.create({
      id: 'dn-video',
      title: DN_I18N.t('ctx_video'),
      contexts: ['page', 'video']
    });
    chrome.contextMenus.create({
      id: 'dn-scan',
      title: DN_I18N.t('ctx_scan'),
      contexts: ['page', 'frame']
    });
    chrome.contextMenus.create({
      id: 'dn-selection',
      title: DN_I18N.t('ctx_selection'),
      contexts: ['selection']
    });
  });
}
chrome.runtime.onInstalled.addListener(buildContextMenus);
applyLanguage();
buildContextMenus();

function tabHost(tab) {
  try { return new URL(tab && tab.url ? tab.url : '').hostname; } catch (e) { return ''; }
}

chrome.contextMenus.onClicked.addListener(async (info, tab) => {
  // Site engelleme: kullanıcı bu siteyi kapattıysa menü eylemleri çalışmaz
  if (dnIsSiteBlocked(tabHost(tab), cfg.disabledSites)) {
    notify(DN_I18N.t('notif_site_off'));
    return;
  }
  if (info.menuItemId === 'dn-link') {
    doDownload(info.srcUrl || info.linkUrl, info.pageUrl || (tab && tab.url));
  } else if (info.menuItemId === 'dn-video') {
    const pageUrl = info.pageUrl || (tab && tab.url);
    if (tab && await openPageVideo(tab.id, true)) return; // kaliteyi kullanıcı seçer
    if (isVideoSite(pageUrl)) {
      // yt-dlp'nin kendi çıkarıcısı olan siteler (YouTube vb.): sayfa URL'sini ver
      doVideo(pageUrl, 'best', undefined, undefined, tab && tab.id);
    } else {
      // Desteklenmeyen site (ör. hdfilmcehennemi): sayfa URL'si yt-dlp'de çalışmaz — bu
      // sekmede yakalanan manifesti kullan (Referer = sayfa), yoksa son çare sayfa URL'si.
      const { manifests, streams } = tab ? await getStreams(tab.id) : { manifests: [], streams: [] };
      const manifest = manifests[0] || (streams || []).find(isManifestUrl);
      doVideo(manifest || pageUrl, 'best', pageUrl, undefined, tab && tab.id);
    }
  } else if (info.menuItemId === 'dn-scan' && tab) {
    askTab(tab.id, { type: 'DN_SCAN' }, { frameId: 0 });
  } else if (info.menuItemId === 'dn-selection' && tab) {
    chrome.tabs.sendMessage(tab.id, { type: 'DN_GET_SELECTION_URLS' }, async (response) => {
      let urls = (response && response.urls) || [];
      if (!urls.length && info.selectionText) {
        const matches = info.selectionText.match(/https?:\/\/[^\s"'<>]+/gi);
        if (matches) urls = matches;
      }
      if (urls.length > 0) {
        if (await doMany(urls, tab.url)) notify(DN_I18N.n('notif_links', urls.length));
      }
    });
  }
});

// The real filename (Content-Disposition) is often still empty at onCreated
// time (e.g. torrent sites serving "download.php?id=…"). Poll briefly so the
// file-type filter can see the actual extension. Falls back to the MIME type
// when no filename can be resolved (URL has no extension either).
const MIME_EXT = {
  'application/x-bittorrent': 'torrent',
  'application/torrent': 'torrent',
  'application/zip': 'zip',
  'application/x-zip': 'zip',
  'application/x-zip-compressed': 'zip',
  'application/x-rar': 'rar',
  'application/x-rar-compressed': 'rar',
  'application/vnd.rar': 'rar',
  'application/x-7z-compressed': '7z',
  'application/x-compress-7z': '7z',
  'application/gzip': 'gz',
  'application/x-gzip': 'gz',
  'application/x-tar': 'tar',
  'application/x-gtar': 'tar',
  'application/x-bzip2': 'bz2',
  'application/pdf': 'pdf',
  'application/x-msdownload': 'exe',
  'application/x-msdos-program': 'exe',
  'application/x-dosexec': 'exe',
  'application/x-msi': 'msi',
  'application/x-iso9660-image': 'iso',
  'application/vnd.android.package-archive': 'apk',
  'application/x-apple-diskimage': 'dmg',
  'application/vnd.debian.binary-package': 'deb',
  'application/x-deb': 'deb',
  'application/dash+xml': 'mpd',
  'application/f4m+xml': 'f4m',
  'application/vnd.apple.mpegurl': 'm3u8',
  'application/x-mpegurl': 'm3u8',
  'application/octet-stream-m3u8': 'm3u8',
  'video/vnd.mpeg.dash.mpd': 'mpd',
  'video/mpegurl': 'm3u8',
  'video/x-mpegurl': 'm3u8',
  'video/mp4': 'mp4',
  'video/webm': 'webm',
  'video/x-matroska': 'mkv',
  'video/quicktime': 'mov',
  'video/x-flv': 'flv',
  'video/flv': 'flv',
  'flv-application/octet-stream': 'flv',
  'video/3gpp': '3gp',
  'video/3gpp2': '3gp',
  'video/x-ms-wmv': 'wmv',
  'video/x-ms-asf': 'asf',
  'video/avi': 'avi',
  'video/msvideo': 'avi',
  'video/x-msvideo': 'avi',
  'audio/mpeg': 'mp3',
  'audio/mp3': 'mp3',
  'audio/mp4': 'm4a',
  'audio/mp4a-latm': 'm4a',
  'audio/wav': 'wav',
  'audio/x-wav': 'wav',
  'audio/flac': 'flac',
  'audio/aac': 'aac',
  'audio/ogg': 'ogg',
  'audio/opus': 'opus',
  'audio/x-ms-wma': 'wma',
  'application/msword': 'doc',
  'application/vnd.openxmlformats-officedocument.wordprocessingml.document': 'docx',
  'application/vnd.ms-excel': 'xls',
  'application/vnd.openxmlformats-officedocument.spreadsheetml.sheet': 'xlsx',
  'application/vnd.ms-powerpoint': 'ppt',
  'application/vnd.openxmlformats-officedocument.presentationml.presentation': 'pptx'
};
async function resolveItemFilename(item) {
  let name = item.filename ? item.filename.split(/[\\/]/).pop() : '';
  let mime = item.mime || '';
  for (let i = 0; !name && i < 14; i++) {
    await new Promise((r) => setTimeout(r, 150));
    try {
      const [d] = await extApi.downloads.search({ id: item.id });
      if (!d) break;
      if (d.filename) name = d.filename.split(/[\\/]/).pop();
      if (d.mime) mime = d.mime;
      if (d.state && d.state !== 'in_progress') break;
    } catch (e) { break; }
  }
  if (!name) name = guessName(item.finalUrl || item.url || '');
  // No usable extension anywhere -> derive one from the MIME type so the
  // app's ignored/captured extension filter can do its job (.torrent etc.)
  if ((!name || !/\.[a-z0-9]{1,8}$/i.test(name)) && MIME_EXT[mime]) {
    name = (name || 'download') + '.' + MIME_EXT[mime];
  }
  return name;
}

// ---- Yakalama sonrası DDM kararını bekleme ----
// DDM indirmeyi alınca tarayıcı kopyası hemen iptal edilir. Kullanıcı onay
// penceresinde "Tarayıcıyla indir" derse ya da uygulama kapanırsa dosya tarayıcıda
// yeniden başlatılır. Bekleyenler storage.session'da tutulur: servis çalışanı
// uyursa dakikalık alarm kaldığı yerden sürdürür.
const CAPTURE_PENDING_KEY = 'pendingCaptures';
const CAPTURE_POLL_TTL = 16 * 60 * 1000;

function finalizeBrowserDownload(itemId) {
  try {
    chrome.downloads.search({ id: itemId }, (res) => {
      let _ = chrome.runtime.lastError;
      if (res && res[0] && res[0].state === 'complete') {
        try { chrome.downloads.removeFile(itemId).catch(() => {}); } catch (e) {}
      }
      try { chrome.downloads.erase({ id: itemId }).catch(() => {}); } catch (e) {}
    });
  } catch (e) { }
}

function cancelBrowserDownload(itemId, onCancelled) {
  let done = false;
  const notifyCancelled = () => {
    if (done) return;
    done = true;
    if (typeof onCancelled === 'function') {
      try { onCancelled(); } catch (e) { /* ignore */ }
    }
  };
  try {
    chrome.downloads.cancel(itemId, () => {
      let _ = chrome.runtime.lastError;
      notifyCancelled();
      setTimeout(() => finalizeBrowserDownload(itemId), 100);
    });
  } catch (e) {
    notifyCancelled();
    setTimeout(() => finalizeBrowserDownload(itemId), 100);
  }
}

// Bekleyen listesini sırayla günceller (eşzamanlı yakalamalar birbirini ezmesin)
let pendingLock = Promise.resolve();
function updatePendingCaptures(change) {
  const run = pendingLock.then(async () => {
    const data = await extApi.storage.session.get(CAPTURE_PENDING_KEY);
    const map = (data && data[CAPTURE_PENDING_KEY]) || {};
    change(map);
    await extApi.storage.session.set({ [CAPTURE_PENDING_KEY]: map });
    return map;
  });
  pendingLock = run.catch(() => {});
  return run;
}

// Tüm bekleyenler için TEK uzun istek. Dönüş: { url: karar } | 'aborted' | 'unsupported' | null (ulaşılamadı)
let decisionAbort = null;
async function fetchCaptureDecisions(urls) {
  const ctrl = new AbortController();
  decisionAbort = ctrl;
  const timer = setTimeout(() => ctrl.abort(), 26000);
  try {
    const host = resolvedHost || '127.0.0.1';
    const port = resolvedPort || cfg.port || 5000;
    const res = await fetch(`http://${host}:${port}/api/capture/decisions`, {
      method: 'POST',
      cache: 'no-store',
      headers: { 'Content-Type': 'application/json', 'X-DDM-Capture': '1' },
      body: JSON.stringify({ urls, wait: 20 }),
      signal: ctrl.signal
    });
    if (res.status === 404) return 'unsupported'; // uygulama eski sürüm
    if (!res.ok) return null;
    const data = await res.json();
    return (data && data.decisions) || null;
  } catch (e) {
    return ctrl.signal.aborted ? 'aborted' : null;
  } finally {
    clearTimeout(timer);
    if (decisionAbort === ctrl) decisionAbort = null;
  }
}

async function runCaptureWatch() {
  let failures = 0;
  for (;;) {
    const now = Date.now();
    const map = await updatePendingCaptures((m) => {
      for (const [url, info] of Object.entries(m)) if (!info || !(info.deadline > now)) delete m[url];
    });
    const urls = Object.keys(map);
    if (urls.length === 0) return;

    const decisions = await fetchCaptureDecisions(urls);
    if (decisions === 'aborted') continue; // yeni yakalama eklendi: listeyi yenile
    let finished = [];
    if (decisions === 'unsupported') {
      finished = urls;
    } else if (decisions === null) {
      failures++;
      if (failures >= 3 && !(await probeApp())) {
        // Uygulama kapandı: onaylanmamış dosyalar DDM'de inmeyecek, kaybolmasın
        urls.forEach(restartInBrowser);
        finished = urls;
      }
    } else {
      failures = 0;
      finished = Object.keys(decisions);
      finished.filter((u) => decisions[u] === 'browser').forEach(restartInBrowser);
    }
    if (finished.length > 0) {
      await updatePendingCaptures((m) => { finished.forEach((u) => delete m[u]); });
    } else if (Date.now() - now < 1000) {
      await new Promise((r) => setTimeout(r, 1500)); // sunucu beklemeden döndüyse boş yere dönme
    }
  }
}

let captureWatch = null;
let captureWatchAgain = false;
function watchCaptures() {
  if (captureWatch) {
    captureWatchAgain = true;
    if (decisionAbort) decisionAbort.abort();
    return;
  }
  captureWatch = runCaptureWatch().catch(() => {}).then(() => {
    captureWatch = null;
    if (captureWatchAgain) { captureWatchAgain = false; watchCaptures(); }
  });
}

function trackCapture(url) {
  updatePendingCaptures((m) => { m[url] = { deadline: Date.now() + CAPTURE_POLL_TTL }; })
    .then(watchCaptures, () => { /* storage yoksa yalnız "Tarayıcıyla indir" çalışmaz */ });
}

chrome.alarms.create('dn-capture-decisions', { periodInMinutes: 1 });
chrome.alarms.onAlarm.addListener((alarm) => {
  if (alarm.name === 'dn-capture-decisions' && !captureWatch) watchCaptures();
});
watchCaptures();

// ---- Capture browser-initiated downloads ----
// Otomatik yakalama, sayfa tarafından tetiklenen gizli indirmelerle yerel ağa
// (router/panel/loopback) kullanıcı çerezleriyle istek attırılmasına (SSRF/CSRF)
// yol açmamalı. Bu adresler yakalanmaz; tarayıcı normal indirmesine devam eder.
function isPrivateDownloadHost(hostname) {
  const h = String(hostname || '').toLowerCase().replace(/^\[|\]$/g, '');
  if (!h) return true;
  if (h === 'localhost' || h.endsWith('.localhost') || h.endsWith('.local') ||
      h.endsWith('.internal') || h.endsWith('.home.arpa')) return true;
  if (/^\d{1,3}(\.\d{1,3}){3}$/.test(h)) {
    const p = h.split('.').map(Number);
    if (p.some((n) => n > 255)) return true;
    const [a, b] = p;
    return a === 0 || a === 10 || a === 127 ||
      (a === 169 && b === 254) ||
      (a === 172 && b >= 16 && b <= 31) ||
      (a === 192 && b === 168) || a >= 224;
  }
  if (h.includes(':')) {
    if (h === '::' || h === '::1') return true;
    if (/^f[cd][0-9a-f]{2}:/.test(h)) return true;   // fc00::/7
    if (/^fe[89ab][0-9a-f]:/.test(h)) return true;   // fe80::/10
    const dotted = h.match(/^::ffff:(\d{1,3}(?:\.\d{1,3}){3})$/);
    if (dotted) return isPrivateDownloadHost(dotted[1]);
    const hexMapped = h.match(/^::ffff:([0-9a-f]{1,4}):([0-9a-f]{1,4})$/i);
    if (hexMapped) {
      const hi = parseInt(hexMapped[1], 16);
      const lo = parseInt(hexMapped[2], 16);
      return isPrivateDownloadHost(`${hi >> 8}.${hi & 255}.${lo >> 8}.${lo & 255}`);
    }
  }
  return false;
}

function isPrivateDownloadUrl(raw) {
  try {
    const u = new URL(raw);
    if (!/^https?:$/.test(u.protocol)) return true;
    if (u.username || u.password) return true;
    return isPrivateDownloadHost(u.hostname);
  } catch (e) {
    return true;
  }
}

async function handleDownloadItem(item, suggest) {
  await storageReady;
  if (!cfg.enabled || !cfg.captureDownloads) { if (suggest) suggest(); return; }
  if (!captureEnabled) { if (suggest) suggest(); return; }
  const url = item.finalUrl || item.url || '';
  if (!/^https?:/i.test(url)) { if (suggest) suggest(); return; }
  if (isPrivateDownloadUrl(url)) { if (suggest) suggest(); return; }

  try {
    const u = new URL(url);
    if (u.hostname === 'localhost' || u.hostname === '127.0.0.1') {
      const p = Number(u.port || (u.protocol === 'https:' ? 443 : 80));
      const appPorts = [cfg.port, resolvedPort, 5000, 5001, 5002, 5003, 5004, 5005, 5006, 5007, 5008, 5009, 5010].filter(Boolean);
      if (appPorts.includes(p)) { if (suggest) suggest(); return; }
    }
  } catch (e) { }

  if (item.state && item.state !== 'in_progress') { if (suggest) suggest(); return; }
  if (item.paused) { if (suggest) suggest(); return; }
  try {
    const started = item.startTime ? Date.parse(item.startTime) : 0;
    if (started && Date.now() - started > 60000) { if (suggest) suggest(); return; }
  } catch (e) { }

  if (await isBypassActive()) {
    if (suggest) suggest();
    return;
  }

  try {
    const dlHost = new URL(url).hostname;
    const refHost = item.referrer ? new URL(item.referrer).hostname : '';
    if (dnIsSiteBlocked(dlHost, cfg.disabledSites) || dnIsSiteBlocked(refHost, cfg.disabledSites)) {
      if (suggest) suggest();
      return;
    }
  } catch (e) { }

  // Eklentinin kendisi geri başlattığı indirme (DDM alamadı): tekrar yakalama.
  if ((item.byExtensionId && item.byExtensionId === chrome.runtime.id) || takeBrowserRetry(url)) {
    if (suggest) suggest();
    return;
  }

  // IDM davranışı: DDM indirmeyi alacaksa tarayıcı indirmesi ANINDA iptal edilir
  // ve listeden silinir; tarayıcıda ikinci bir indirme hiç görünmez. Eskiden
  // tarayıcı indirmesi DDM onayına kadar sürüyor, kullanıcı ikisini birden görüyordu.
  let browserCancelled = false;
  let suggested = false;
  const finishSuggest = () => {
    if (suggested || !suggest) return;
    suggested = true;
    try { suggest(); } catch (e) { /* indirme zaten iptal */ }
  };
  const dropBrowserCopy = () => {
    if (browserCancelled) return;
    browserCancelled = true;
    cancelBrowserDownload(item.id, finishSuggest);
  };
  const letBrowserContinue = () => { if (!browserCancelled) finishSuggest(); };

  try {
    let name = item.filename ? item.filename.split(/[\\/]/).pop() : '';
    if (!name) name = guessName(url);
    if ((!name || !/\.[a-z0-9]{1,8}$/i.test(name)) && MIME_EXT[item.mime || '']) {
      name = (name || 'download') + '.' + MIME_EXT[item.mime || ''];
    }

    const local = localCaptureDecision(name);
    if (local === 'ignore') { letBrowserContinue(); return; }

    // Uygulama kapalıysa tarayıcı indirmesine dokunma.
    if (!(await probeApp())) { letBrowserContinue(); return; }

    // Uzantısı bilinen ve yakalama listesinden geçen dosya: uygulamaya sormadan
    // hemen iptal et. Uzantısız (ör. "download.php?id=") dosyada karar uygulamanın
    // içerik türü yoklamasına bağlı — önce sor, alırsa iptal et.
    if (local === 'capture') dropBrowserCopy();

    const result = await sendToApp(url, name, item.referrer, { verified: true, returnable: true });
    if (result === 'accepted' || result === 'prompted') {
      dropBrowserCopy();
      trackCapture(url);
      // Onay penceresi açıldıysa uygulama zaten öndedir; sessizce alındıysa haber ver
      if (result === 'accepted') notify(DN_I18N.t('notif_captured', { name: name || url }));
    } else if (browserCancelled) {
      // DDM alamadı ama tarayıcı kopyası iptal edildi: dosya kaybolmasın,
      // tarayıcıda yeniden başlat (bu indirme tekrar yakalanmaz).
      restartInBrowser(url);
    } else {
      letBrowserContinue();
    }
  } catch (err) {
    if (browserCancelled) restartInBrowser(url); else letBrowserContinue();
  }
}

// ---- Yerel dosya türü filtresi (uygulamadaki shouldCaptureUrl'ün aynısı) ----
// 'capture' | 'ignore' | 'unknown' (uzantı yok ya da filtre henüz bilinmiyor).
function parseExtList(str) {
  return String(str || '').split(/[\s,;]+/).map((s) => s.trim().replace(/^\.+/, '').toUpperCase()).filter(Boolean);
}
const SCRIPT_EXTS = new Set(['PHP', 'ASP', 'ASPX', 'JSP', 'CGI', 'PL', 'DO', 'ACTION']);
function localCaptureDecision(name) {
  const m = /\.([a-z0-9]{1,8})$/i.exec(String(name || ''));
  if (!m) return 'unknown';
  const ext = m[1].toUpperCase();
  // "download.php?id=…" gibi adlar dosyanın gerçek türünü söylemez: uygulama
  // içerik türünü yoklayarak karar versin.
  if (SCRIPT_EXTS.has(ext)) return 'unknown';
  if (!captureFilter.enabled) return 'capture';
  const ignored = parseExtList(captureFilter.ignored);
  const captured = parseExtList(captureFilter.captured);
  if (!ignored.length && !captured.length) return 'unknown'; // ayarlar henüz gelmedi
  if (ignored.includes(ext)) return 'ignore';
  if (captured.length) return captured.includes(ext) ? 'capture' : 'ignore';
  return 'capture';
}

// ---- DDM alamazsa tarayıcıda yeniden başlatma ----
const browserRetries = new Map(); // url -> zaman
function takeBrowserRetry(url) {
  const at = browserRetries.get(url);
  if (!at) return false;
  browserRetries.delete(url);
  return Date.now() - at < 60000;
}
function restartInBrowser(url) {
  try {
    browserRetries.set(url, Date.now());
    chrome.downloads.download({ url }, () => { void chrome.runtime.lastError; });
  } catch (e) { browserRetries.delete(url); }
}

// Chrome: onDeterminingFilename (suggest desteği ile dosya oluşturulmadan yakalar)
// Firefox: onDeterminingFilename yoktur, onCreated kullanılır
if (typeof chrome !== 'undefined' && chrome.downloads) {
  const onDet = chrome.downloads['onDeterminingFilename'];
  if (onDet && typeof onDet.addListener === 'function') {
    onDet.addListener((item, suggest) => {
      handleDownloadItem(item, suggest);
      return true;
    });
  } else if (chrome.downloads.onCreated) {
    chrome.downloads.onCreated.addListener((item) => {
      handleDownloadItem(item, null);
    });
  }
}

// ---- Sniff media stream URLs (for blob/HLS fallback) ----
chrome.webRequest.onCompleted.addListener((d) => {
  if (d.tabId < 0) return;
  const url = d.url || '';
  // .ts, .tsv, .m4s ve .f4f parçaları tek başına işe yaramaz ve m3u8/mpd manifestlerini tampondan iterdi
  if (/\.(ts|tsv|m4s|f4f)(\?|$)/i.test(url)) return;
  // Manifest URL uzantısız/tokenlı olabilir — Content-Type ile de yakala
  const ctHeader = (d.responseHeaders || []).find((h) => h.name && h.name.toLowerCase() === 'content-type');
  const ct = ctHeader && ctHeader.value ? ctHeader.value.toLowerCase() : '';
  const ctManifest = /mpegurl|dash\+xml|f4m\+xml/.test(ct);
  const urlMedia = MEDIA_RE.test(url) || /mime=(video|audio)/i.test(url) || /^(video|audio)\//.test(ct);
  if (!urlMedia && !ctManifest) return;
  rememberStream(d.tabId, url, isManifestUrl(url) || ctManifest);
}, { urls: ['<all_urls>'] }, ['responseHeaders']);

chrome.tabs.onRemoved.addListener((id) => {
  streamsByTab.delete(id);
  manifestsByTab.delete(id);
  try { chrome.storage.session.remove(['streams_' + id, 'manifests_' + id]); } catch (e) { /* ignore */ }
});
chrome.webNavigation && chrome.webNavigation.onCommitted && chrome.webNavigation.onCommitted.addListener((d) => {
  if (d.frameId === 0) {
    streamsByTab.delete(d.tabId);
    manifestsByTab.delete(d.tabId);
    try { chrome.storage.session.remove(['streams_' + d.tabId, 'manifests_' + d.tabId]); } catch (e) { /* ignore */ }
  }
});

// ---- Messaging ----
// Popup açıkken port tutmak Firefox event page'in ping sırasında uyumasını engeller.
chrome.runtime.onConnect.addListener((port) => {
  if (!port || (port.name !== 'dn-popup' && port.name !== 'dn-formats')) return;
  port.onDisconnect.addListener(() => { /* popup/format sorgusu bitti */ });
});

chrome.runtime.onMessage.addListener((msg, sender, sendResponse) => {
  if (!msg) return;
  const reply = (action) => action.catch(() => false).then((ok) => {
    try { sendResponse({ ok }); } catch (e) { /* sayfa kapandı */ }
  });
  if (msg.type === 'DN_MODS') {
    heldMods = { Alt: !!msg.mods.Alt, Control: !!msg.mods.Control, Shift: !!msg.mods.Shift };
    // A click made while the bypass key is held: remember it (with persistence)
    // so the download event can still see it after key release / SW restart.
    if (msg.ev === 'mousedown' && bypassKey && bypassKey !== 'None' && heldMods[bypassKey]) {
      lastBypassClickAt = Date.now();
      try { chrome.storage.session.set({ bypassClickAt: lastBypassClickAt }); } catch (e) { /* ignore */ }
    }
    return;
  }
  if (msg.type === 'DN_DOWNLOAD') {
    reply(doDownload(msg.url, msg.referer || (sender && sender.tab && sender.tab.url) || null));
    return true;
  }
  if (msg.type === 'DN_DOWNLOAD_VIDEO') {
    reply(doVideo(msg.url, msg.quality, msg.referer, msg.title, sender && sender.tab && sender.tab.id));
    return true;
  }
  if (msg.type === 'DN_DOWNLOAD_VIDEO_ALL') {
    reply(doVideoAll(msg.url, msg.qualities, msg.referer, msg.title, sender && sender.tab && sender.tab.id));
    return true;
  }
  if (msg.type === 'DN_GET_FORMATS') {
    getVideoFormats(msg.url, msg.referer).then((data) => sendResponse(data));
    return true;
  }
  if (msg.type === 'DN_VERIFY_MANIFEST') {
    // content.js'in postMessage köprüsünden gelen URL'yi, gerçekten bu sekmeye
    // ait ağ isteklerinde (webRequest) görülen manifestlerle doğrula.
    const id = sender && sender.tab ? sender.tab.id : -1;
    const want = String(msg.url || '');
    if (id < 0 || !want) { sendResponse({ ok: false }); return true; }
    getStreams(id).then(({ streams, manifests }) => {
      try { sendResponse({ ok: manifests.includes(want) || streams.includes(want) }); }
      catch (e) { /* kanal kapandı */ }
    });
    return true;
  }
  if (msg.type === 'DN_DOWNLOAD_MANY') {
    // Birden çok dosya tek pencerede sorulur: uygulama en çok 12 onay penceresi açar
    const urls = (Array.isArray(msg.urls) ? msg.urls : []).filter((u) => typeof u === 'string' && /^https?:/i.test(u));
    const referer = (sender && sender.tab && sender.tab.url) || null;
    reply(urls.length > 1 ? doMany(urls, referer) : doDownload(urls[0], referer));
    return true;
  }
  if ((msg.type === 'DN_SCAN_FRAMES' || msg.type === 'DN_FRAME_FILES') && sender && sender.tab) {
    // Panel üst çerçevede: istek içteki çerçevelere, buldukları üst çerçeveye iletilir
    askTab(sender.tab.id, msg, msg.type === 'DN_FRAME_FILES' ? { frameId: 0 } : {});
    return;
  }
  if (msg.type === 'DN_OPEN_VIDEO') {
    reply(openPageVideo(msg.tabId));
    return true;
  }
  if (msg.type === 'DN_APP' && String(msg.path).startsWith('/api/extension/')) {
    // Pencerenin uygulamaya soruları: süren indirmeler, duraklat/sürdür, uygulamayı öne getir
    fetchApp(msg.path, { method: msg.post ? 'POST' : 'GET', headers: { 'X-DDM-Ext': '1' } }, 1500)
      .then(async (r) => ({ ok: r.ok, status: r.status, data: r.ok ? await r.json().catch(() => null) : null }))
      .catch(() => ({ ok: false }))
      .then((answer) => { try { sendResponse(answer); } catch (e) { /* pencere kapandı */ } });
    return true;
  }
  if (msg.type === 'DN_GET_STREAMS') {
    const id = sender && sender.tab ? sender.tab.id : msg.tabId;
    getStreams(id).then((r) => sendResponse(r));
    return true;
  }
  if (msg.type === 'DN_PING') {
    fetchApp('/api/settings', {}, 1500)
      .then((r) => { try { sendResponse({ ok: !!r.ok, port: resolvedPort || cfg.port, host: resolvedHost }); } catch (e) { /* popup kapandı */ } })
      .catch(() => { try { sendResponse({ ok: false }); } catch (e) { /* popup kapandı */ } });
    return true;
  }
});
