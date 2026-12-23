import storageService from './StorageService.js';
import { DownloadEngine, withoutCredentials } from './DownloadEngine.js';
import { VideoDownloader, isVideoSiteUrl, isStreamManifestUrl, getVideoInfo, isGenericVideoTitle } from './VideoDownloader.js';
import { LinkSniffer } from './LinkSniffer.js';
import { safeName } from '../utils/paths.js';
import { classifyError } from '../utils/errors.js';
import { sanitizeSettingsForBroadcast } from '../security.js';
import fs from 'fs';
import path from 'path';
import { spawn } from 'child_process';

// Süresi dolan link için sayfada bulunan adaylardan, eski URL ile AYNI dosyayı
// gösterenini seçer (yol sonundaki dosya adı eşleşmeli; token/query farkı serbest).
// Eski URL bir akış manifestiyse (m3u8/mpd/master) taze manifest de kabul edilir.
// Uygun aday yoksa null — yanlış dosyaya geçmektense indirme hatada kalır.
const STREAM_LINK_RE = /\.m3u8|\.mpd|master/i;
function linkBaseName(raw) {
  try {
    const seg = new URL(raw).pathname.split('/').filter(Boolean).pop() || '';
    return decodeURIComponent(seg).toLowerCase();
  } catch (e) {
    return '';
  }
}
export function pickRefreshedLink(oldUrl, links) {
  if (!Array.isArray(links) || links.length === 0) return null;
  const urls = links.map((l) => (l && typeof l.url === 'string' ? l.url : '')).filter(Boolean);
  const oldBase = linkBaseName(oldUrl);
  if (oldBase && /\.[a-z0-9]{1,8}$/i.test(oldBase)) {
    const same = urls.find((u) => u !== oldUrl && linkBaseName(u) === oldBase);
    if (same) return same;
  }
  if (STREAM_LINK_RE.test(String(oldUrl || ''))) {
    const stream = urls.find((u) => u !== oldUrl && STREAM_LINK_RE.test(u));
    if (stream) return stream;
  }
  return null;
}

// Kendiliğinden geçebilecek hatalarda bekleme süreleri. Site "çok fazla istek" (429)
// dediyse ısrar etmek yasağı uzatır: daha seyrek denenir. Diğer hatalar (link süresi
// dolmuş, disk dolu…) beklemekle düzelmez, otomatik denenmez.
const SEC = 1000;
const MIN = 60 * SEC;
const RETRY_DELAYS = {
  network: [30 * SEC, MIN, 2 * MIN, 5 * MIN, 10 * MIN, 15 * MIN, 30 * MIN],
  server: [MIN, 2 * MIN, 5 * MIN, 10 * MIN, 15 * MIN, 30 * MIN],
  rate: [2 * MIN, 5 * MIN, 10 * MIN, 15 * MIN, 30 * MIN]
};
const MAX_AUTO_RETRIES = 12;
const PROGRESS_RESETS_RETRIES = 1024 * 1024; // arada bu kadar indiyse sayaç sıfırlanır

class QueueManager {
  constructor() {
    this.engines = new Map();
    this.interruptedIds = [];
    this.shuttingDown = false;
    this.wsBroadcastCallback = null;
    this.initFromStorage();
  }

  setBroadcastCallback(cb) {
    this.wsBroadcastCallback = cb;
  }

  initFromStorage() {
    const saved = storageService.loadDownloads();
    let purgedPreflight = false;
    let purgedCookies = false;
    saved.forEach((item) => {
      // Onaylanmadan (pencere açıkken) uygulama kapanmış ön indirme kalıntısı:
      // listeye alma, parçalarını ve varsa dosyasını temizle
      if (item.preflight) {
        try {
          const eng = item.kind === 'video' ? new VideoDownloader(item) : new DownloadEngine(item);
          const ownsSavePath = eng._ownsSavePath === true || eng._createdFinal === true;
          eng.cleanup();
          // Yalnız bu motorun sahiplendiği dosyayı sil; kullanıcının önceden
          // var olan dosyası (ör. yt-dlp "zaten indirildi") korunur.
          if (ownsSavePath && eng.savePath && fs.existsSync(eng.savePath)) fs.unlinkSync(eng.savePath);
        } catch (e) { /* ignore */ }
        purgedPreflight = true;
        return;
      }
      // Eski sürümler biten indirmelerin çerezlerini de saklıyordu: temizle
      if (item.status === 'completed' && item.headers) {
        const clean = withoutCredentials(item.headers);
        if (Object.keys(clean).length !== Object.keys(item.headers).length) {
          item.headers = clean;
          purgedCookies = true;
        }
      }
      // If server crashed or restarted during download, mark as paused
      if (item.status === 'downloading' || item.status === 'merging') {
        item.status = 'paused';
        item.interrupted = true;
      }
      if (item.interrupted) this.interruptedIds.push(item.id);
      const engine = item.kind === 'video' ? new VideoDownloader(item) : new DownloadEngine(item);
      this.attachEngineListeners(engine);
      this.engines.set(item.id, engine);
    });
    if (purgedPreflight || purgedCookies) this.saveState();
    if (purgedCookies) this.saveState(); // ikinci yazım .bak yedeğini de temizler
  }

  attachEngineListeners(engine) {
    engine.on('progress', (data) => {
      this.broadcast({ type: 'PROGRESS', payload: data });
    });

    // Metadata change -> push a fresh snapshot
    engine.on('meta', () => {
      this.saveState();
      this.broadcast({ type: 'DOWNLOAD_ADDED', payload: engine.toSnapshot() });
    });

    engine.on('status-change', ({ id, status }) => {
      this._clearRetry(engine);
      this.saveState();
      this.checkQueue();
      this.broadcast({ type: 'STATUS_CHANGE', payload: { id, status } });
    });

    engine.on('completed', ({ id, savePath, checksum }) => {
      this.saveState();
      this.checkQueue();
      this.broadcast({ type: 'COMPLETED', payload: { id, savePath, checksum } });
      if (storageService.settings.virusScanEnabled && savePath && fs.existsSync(savePath)) {
        this.runVirusScan(id, savePath);
      }
    });

    engine.on('error', ({ id, error }) => {
      this._scheduleRetry(engine);
      this.saveState();
      this.checkQueue();
      this.broadcast({
        type: 'ERROR',
        payload: { id, error, errorKind: classifyError(error), retryAt: engine.retryAt || null, preflight: Boolean(engine.preflight) }
      });
    });

    engine.on('link-expired', async ({ id, referer }) => {
      if (!referer) return;
      const eng = this.engines.get(id);
      if (!eng) return;
      // Token süresi dolduğunda 8 segmentin TAMAMI 403 alıp aynı olayı yayıyor.
      // Uçuşta yenileme + kısa bekleme olmadan her olay ayrı sniffPage/start yapıp
      // siteye istek yağmuru ve duraklat/başlat yarışı üretiyordu.
      const now = Date.now();
      if (eng._linkRefreshBusy || (eng._linkRefreshAt && now - eng._linkRefreshAt < 60000)) return;
      eng._linkRefreshBusy = true;
      eng._linkRefreshAt = now;
      console.log(`[QueueManager] Link expired for download #${id}, auto-sniffing referer page: ${referer}`);
      try {
        const sniffed = await LinkSniffer.sniffPage(referer, { depth: 1, maxPages: 2 });
        // Yalnız AYNI dosyayı işaret eden taze linki kabul et. Eskiden eşleşme
        // yoksa sayfadaki ilk link (ör. logo resmi) alınıyor, eski parçalar o
        // dosyanın aralıklarıyla sürüp bozuk bir dosya "tamamlandı" görünüyordu.
        const newLink = pickRefreshedLink(eng.url, sniffed && sniffed.links);
        if (newLink) {
          console.log(`[QueueManager] Auto-refreshed URL for #${id}: ${newLink}`);
          this.updateDownloadUrl(id, newLink, referer);
          this.startDownload(id);
        } else {
          console.warn(`[QueueManager] Auto-refresh for #${id}: no matching link on referer page`);
        }
      } catch (err) {
        console.warn(`[QueueManager] Auto-sniff refresh failed for #${id}:`, err.message);
      } finally {
        eng._linkRefreshBusy = false;
      }
    });
  }

  // Geçici bir hataya düşen indirme bir süre sonra kendiliğinden yeniden denenir.
  _scheduleRetry(engine) {
    this._clearRetry(engine);
    if (this.shuttingDown || engine.preflight || storageService.settings.autoResume === false) return;
    const delays = RETRY_DELAYS[classifyError(engine.errorMsg)];
    if (!delays) return;

    const bytes = engine.downloadedBytes || 0;
    if (bytes - (engine._retryBytes || 0) >= PROGRESS_RESETS_RETRIES) engine._retryCount = 0;
    engine._retryBytes = bytes;
    const count = engine._retryCount || 0;
    if (count >= MAX_AUTO_RETRIES) return;
    engine._retryCount = count + 1;

    const delay = delays[Math.min(count, delays.length - 1)];
    engine.retryAt = Date.now() + delay;
    engine._retryTimer = setTimeout(() => this._retryNow(engine), delay);
    if (engine._retryTimer.unref) engine._retryTimer.unref();
  }

  _clearRetry(engine) {
    if (engine._retryTimer) clearTimeout(engine._retryTimer);
    engine._retryTimer = null;
    engine.retryAt = null;
  }

  _retryNow(engine) {
    const waiting = Boolean(engine.retryAt) && engine.status === 'error' && this.engines.get(engine.id) === engine;
    this._clearRetry(engine);
    if (waiting) this.startDownload(engine.id);
  }

  // İnternet geri geldi / bilgisayar uyandı: ağ hatasıyla bekleyenleri bekletme.
  // (429 ve sunucu hatası internetle ilgili değil, kendi süresini bekler.)
  retryNetworkErrors() {
    for (const engine of [...this.engines.values()]) {
      if (engine.retryAt && classifyError(engine.errorMsg) === 'network') this._retryNow(engine);
    }
  }

  // Uygulama kapanırken/çökerken yarım kalan indirmeleri açılışta sürdürür.
  resumeInterrupted() {
    const ids = this.interruptedIds;
    this.interruptedIds = [];
    if (storageService.settings.autoResume === false) return;
    ids.forEach((id) => this.startDownload(id));
  }

  // Kapanış: sürenleri "yarım kaldı" diye işaretleyip durdurur.
  shutdown() {
    this.shuttingDown = true; // durdurulanların yerine sıradakiler başlamasın
    this.engines.forEach((engine) => {
      if (engine.status !== 'downloading' && engine.status !== 'merging') return;
      engine.interrupted = true;
      try { engine.pause(); } catch (e) { /* diğerlerini durdurmaya devam et */ }
    });
    this.saveState();
  }

  broadcast(message) {
    if (this.wsBroadcastCallback) {
      this.wsBroadcastCallback(message);
    }
  }

  saveState() {
    // `secrets: true` YALNIZ burada: tarayıcı oturum başlıkları (çerezler) diske
    // yazılır ki uygulama yeniden başladığında oturum korumalı indirmeler kaldığı
    // yerden devam edebilsin. API/WebSocket snapshot'ları bunları taşımaz.
    const snapshots = Array.from(this.engines.values()).map(e => e.toSnapshot({ secrets: true }));
    storageService.saveDownloads(snapshots);
  }

  // Geçersiz/silinmiş kuyruk kimliği motoru hiçbir _fillSlots turuna sokmaz ve
  // indirme sonsuza dek "kuyrukta" kalırdı. Bilinmeyen kimlik ana kuyruğa düşer.
  normalizeQueueId(queueId) {
    const id = typeof queueId === 'string' && queueId ? queueId : 'main';
    if (id === 'main') return 'main';
    try {
      return storageService.getQueues().some(q => q.id === id) ? id : 'main';
    } catch (e) {
      return 'main';
    }
  }

  async addDownload(url, customFilename = null, customCategory = null, segmentsCount = 8, forceVideo = false, quality = 'best', customSaveDir = null, headers = null, preflight = false, referer = null, queueId = 'main') {
    // NOTE: file-type filtering (capturedExtensions/ignoredExtensions) is applied
    // only to AUTOMATIC browser captures before prompting (see server /api/download/add).
    // An explicit/confirmed add must never be blocked here.
    const id = 'dl_' + Date.now() + '_' + Math.random().toString(36).substr(2, 5);
    const safeQueueId = this.normalizeQueueId(queueId);

    // Streaming sites (YouTube, etc.) and HLS/DASH manifests -> handled by yt-dlp video engine
    if (forceVideo || isVideoSiteUrl(url) || isStreamManifestUrl(url)) {
      const saveDir = customSaveDir || this.categoryDir('Video');
      const videoReferer = referer || (headers && (headers.Referer || headers.referer)) || null;

      let videoTitle = customFilename;
      const hasCustom = !!(customFilename && !isGenericVideoTitle(customFilename, url));
      // Eklentiden gelen ad "YouTube" gibi jenerik bir site adıysa gerçek başlığı sorgula
      if (!videoTitle || isGenericVideoTitle(videoTitle, url)) {
        try {
          const info = await getVideoInfo(url, videoReferer);
          if (info && info.title) {
            videoTitle = info.title + (quality === 'audio' ? '.mp3' : '.mp4');
          }
        } catch (e) {
          if (!videoTitle) videoTitle = 'Video Download' + (quality === 'audio' ? '.mp3' : '.mp4');
        }
      } else {
        const mediaExt = /\.(mp4|mkv|webm|m4a|mp3|aac|opus|flv|avi|ts|mov|m4v)$/i;
        if (!mediaExt.test(videoTitle)) {
          videoTitle += (quality === 'audio' ? '.mp3' : '.mp4');
        }
      }

      const engine = new VideoDownloader({
        id,
        url,
        filename: (() => {
          const base = videoTitle ? safeName(videoTitle, 'Video Download') : 'Video Download';
          // Ön indirme ASLA mevcut bir kullanıcı dosyasının adını hedeflemez;
          // aksi halde "Vazgeç" mevcut dosyayı siler ve yt-dlp var olan dosyayı
          // "zaten indirildi" sayıp onu sahiplenirdi.
          return preflight ? this.uniqueFilename(saveDir, base) : base;
        })(),
        customFilename: hasCustom,
        quality: quality || 'best',
        referer: videoReferer,
        saveDir,
        status: 'queued',
        queueId: safeQueueId,
        preflight // Arka plan ön indirmesi: onaylanana dek arayüzde gizli
      });
      this.attachEngineListeners(engine);
      this.engines.set(id, engine);
      this.saveState();
      this.broadcast({ type: 'DOWNLOAD_ADDED', payload: engine.toSnapshot() });
      if (storageService.settings.autoStartDownloads !== false) {
        this.checkQueue(safeQueueId);
      }
      return engine.toSnapshot();
    }

    const info = await DownloadEngine.inspectUrl(url, headers || {});
    // Ad üç dış kaynaktan gelebilir (kullanıcı / eklenti / sunucunun
    // Content-Disposition başlığı) — üçü de yol bileşeni taşıyabilir.
    let filename = safeName(customFilename || info.filename, 'downloaded_file');
    if (customFilename && !path.extname(customFilename) && info.filename && path.extname(info.filename)) {
      filename = safeName(customFilename + path.extname(info.filename), 'downloaded_file');
    }
    const category = customCategory || info.category;
    const saveDir = customSaveDir || this.categoryDir(category);

    // Aynı isimde dosya varsa: 'rename' -> "ad (1).ext", 'overwrite' -> üzerine yaz
    if ((storageService.settings.duplicateAction || 'rename') === 'rename') {
      filename = this.uniqueFilename(saveDir, filename);
    }
    // Ön indirme, onaylanmadan önce mevcut bir dosyayı HEDEFLEMEMELİ: kullanıcı
    // vazgeçtiğinde bu yol silinir (eski sürümde kullanıcı dosyası kayboluyordu).
    if (preflight) filename = this.uniqueFilename(saveDir, filename);

    const item = {
      id,
      url,
      filename,
      category,
      saveDir,
      headers: headers || {},
      totalSize: info.totalSize,
      downloadedBytes: 0,
      status: 'queued',
      queueId: safeQueueId,
      segmentsCount: Math.max(1, Math.min(32, parseInt(segmentsCount, 10) || parseInt(storageService.settings.defaultSegments, 10) || 8)),
      preflight // Arka plan ön indirmesi: onaylanana dek arayüzde gizli
    };

    const engine = new DownloadEngine(item);
    this.attachEngineListeners(engine);
    this.engines.set(id, engine);
    this.saveState();

    this.broadcast({ type: 'DOWNLOAD_ADDED', payload: engine.toSnapshot() });

    if (storageService.settings.autoStartDownloads !== false) {
      this.checkQueue(safeQueueId);
    }
    return engine.toSnapshot();
  }

  // Ayara göre kategori alt klasörü kullan ya da hepsini kök klasöre indir
  categoryDir(category) {
    const root = storageService.settings.downloadDir;
    const cat = safeName(category || 'General', 'General');
    if (storageService.settings.useCategoryFolders === false) return root;
    const customDirs = storageService.settings.categoryDirs || {};
    if (customDirs[cat] && typeof customDirs[cat] === 'string' && customDirs[cat].trim()) {
      return customDirs[cat].trim();
    }
    // AI_Guidelines §5: yol birleştirmede string toplama değil path.join
    return path.join(root, cat);
  }

  // "dosya.zip" varsa "dosya (1).zip", "dosya (2).zip" ... döndürür
  uniqueFilename(dir, name, excludeId = null) {
    try {
      if (!name) return name;
      const full = (n) => path.join(dir, n);
      const isTaken = (n) => {
        if (fs.existsSync(full(n))) return true;
        const normDir = path.resolve(dir);
        for (const engine of this.engines.values()) {
          if (engine.id !== excludeId && engine.saveDir && path.resolve(engine.saveDir) === normDir) {
            if (engine.filename && engine.filename.toLowerCase() === n.toLowerCase()) {
              return true;
            }
          }
        }
        return false;
      };

      if (!isTaken(name)) return name;

      const dot = name.lastIndexOf('.');
      const base = dot > 0 ? name.slice(0, dot) : name;
      const ext = dot > 0 ? name.slice(dot) : '';

      for (let i = 1; i < 1000; i++) {
        const candidate = `${base} (${i})${ext}`;
        if (!isTaken(candidate)) return candidate;
      }
      return `${base} (${Date.now()})${ext}`;
    } catch (e) {
      return name;
    }
  }

  async addBatchDownloads(urls, saveDir = null, autoStart = true, queueId = 'main') {
    const results = [];
    for (const url of urls) {
      if (!url || !url.trim()) continue;
      // Tek bir bozuk URL tüm partiyi düşürmemeli; kalanlar eklenmeye devam eder.
      try {
        const item = await this.addDownload(url.trim(), null, null, null, false, null, saveDir || null, null, false, null, queueId || 'main');
        if (!item || !item.id) continue;
        if (autoStart === false) {
          this.pauseDownload(item.id);
        }
        results.push(item);
      } catch (err) {
        console.error('[QueueManager] Batch öğesi eklenemedi:', url, err.message);
      }
    }
    return results;
  }

  // fromUser: iptal edilmiş indirmeyi yalnız kullanıcının açık isteği diriltir;
  // arka plandaki otomatik başlatmalar (link yenileme vb.) iptali ezmemeli.
  startDownload(id, { fromUser = false } = {}) {
    const engine = this.engines.get(id);
    if (!engine) return;
    // Eşzamanlılık sınırı ATLANMAZ: motoru doğrudan başlatmak yerine kuyruğa al
    // ve slot dağıtımını _fillSlots'a bırak. Aksi halde "başlat" çağrıları
    // maxConcurrentDownloads sınırını aşıp bağlantıları boğuyordu.
    if (engine.status === 'downloading' || engine.status === 'merging' ||
        engine.status === 'completed' || (engine.status === 'canceled' && !fromUser)) return;
    this._clearRetry(engine);
    if (fromUser) engine._retryCount = 0;
    engine.status = 'queued';
    this.saveState();
    this.broadcast({ type: 'STATUS_CHANGE', payload: { id, status: 'queued' } });
    this._fillSlots(engine.queueId || 'main');
  }

  pauseDownload(id) {
    const engine = this.engines.get(id);
    if (engine) this._pauseEngine(engine);
  }

  // Yeniden denemeyi bekleyen indirme çalışmıyordur; "duraklat" beklemeyi bitirir.
  _pauseEngine(engine) {
    if (engine.status === 'error' && engine.retryAt) {
      this._clearRetry(engine);
      engine.status = 'paused';
      this.saveState();
      this.broadcast({ type: 'STATUS_CHANGE', payload: { id: engine.id, status: 'paused' } });
      return;
    }
    engine.pause();
  }

  cancelDownload(id) {
    const engine = this.engines.get(id);
    if (!engine) return false;
    if (engine.status === 'completed') return true;

    if (engine.preflight) {
      this.deleteDownload(id, true);
      return true;
    }

    if (typeof engine.cancel === 'function') {
      engine.cancel();
    } else {
      if (engine.status === 'downloading') {
        engine.pause();
      }
      engine.status = 'canceled';
      engine.speed = 0;
      engine.eta = 0;
      this.saveState();
      this.checkQueue();
      this.broadcast({ type: 'STATUS_CHANGE', payload: { id, status: 'canceled' } });
    }
    return true;
  }

  startAll() {
    // "Tümünü Başlat" ve zamanlayıcı da eşzamanlılık sınırına UYMALI. Eskiden
    // burada her motora doğrudan `start()` çağrılıyor, `maxConcurrentDownloads`
    // tamamen atlanıyordu: 50 sıralı indirme varken buton (veya zamanlanmış
    // başlangıç) hepsini AYNI ANDA başlatıp bağlantı/bant genişliğini boğuyordu.
    // Çözüm: uygun indirmeleri 'queued' yapıp slot doldurmayı `_fillSlots`'a
    // bırak — o hem sınırı hem önceliği uygular (checkQueue ile aynı mantık).
    this.engines.forEach((engine) => {
      if (engine.status === 'paused' || engine.status === 'error') {
        this._clearRetry(engine);
        engine.status = 'queued';
        this.broadcast({ type: 'STATUS_CHANGE', payload: { id: engine.id, status: 'queued' } });
      }
    });
    this.saveState();
    this._fillSlots();
  }

  pauseAll() {
    this.engines.forEach((engine) => {
      if (engine.status === 'downloading' || engine.status === 'queued' || engine.status === 'merging' || engine.retryAt) {
        this._pauseEngine(engine);
      }
    });
  }

  updateDownloadUrl(id, newUrl, newReferer) {
    const engine = this.engines.get(id);
    if (!engine) return null;

    if (engine.status === 'downloading' || engine.status === 'merging') {
      engine.pause();
    }

    // Taze link farklı bir host/CDN'e aitse eski host için toplanan çerezler
    // yeni hedefe gönderilmemeli (oturum sızıntısı).
    try {
      const oldHost = new URL(engine.url).hostname.toLowerCase();
      const newHost = new URL(newUrl).hostname.toLowerCase();
      if (oldHost !== newHost && engine.headers) {
        for (const key of Object.keys(engine.headers)) {
          if (/^(cookie|authorization)$/i.test(key)) delete engine.headers[key];
        }
      }
    } catch (e) { /* URL ayrıştırılamadı — başlıklara dokunma */ }

    engine.url = newUrl;
    engine.resolvedUrl = null;
    engine._connLimitAt = 0; // yeni adresin sunucusu farklı olabilir: sınırı yeniden öğren
    if (newReferer !== undefined && newReferer !== null) {
      engine.referer = newReferer;
      if (engine.headers) {
        engine.headers.Referer = newReferer;
      }
    }

    this._clearRetry(engine);
    if (engine.status === 'error' || engine.status === 'paused') {
      engine.status = 'paused';
      engine.errorMsg = null;
    }

    this.saveState();
    this.broadcast({ type: 'DOWNLOAD_ADDED', payload: engine.toSnapshot() });
    return engine.toSnapshot();
  }

  findIncompleteDownloadByContext({ url, referer, filename }) {
    for (const engine of this.engines.values()) {
      if (engine.status !== 'paused' && engine.status !== 'error') continue;

      // 1. Eşleşme 1: Referer ve Dosya Adı birlikte tam eşleşmeli (sadece referer eşleşmesi çok gevşek)
      if (referer && engine.referer && filename && engine.filename) {
        try {
          const r1 = referer.split('?')[0].toLowerCase();
          const r2 = engine.referer.split('?')[0].toLowerCase();
          const clean1 = filename.replace(/\.(mp4|mkv|webm|txt|m3u8)$/i, '').replace(/\s*\[\d+p\]\s*$/i, '').trim().toLowerCase();
          const clean2 = engine.filename.replace(/\.(mp4|mkv|webm|txt|m3u8)$/i, '').replace(/\s*\[\d+p\]\s*$/i, '').trim().toLowerCase();
          if (r1 === r2 && clean1 && clean2 && clean1 === clean2) return engine;
        } catch (e) {}
      }

      // 2. Eşleşme 2: URL origin ve path bileşeni tam aynı mı? (query tokenleri hariç)
      // Oynatıcı sayfalarında path her içerikte aynıdır (YouTube /watch); kimlik
      // query'dedir. Kimlik eşleşmeden bu dal yanlış indirmeyi güncelliyordu.
      if (url && engine.url) {
        try {
          const u1 = new URL(url);
          const u2 = new URL(engine.url);
          if (u1.origin !== u2.origin || u1.pathname !== u2.pathname || u1.pathname === '/') continue;
          const genericPath = /^\/(watch|watch\/|player|video|videos|embed|shorts)(\/|$)/i.test(u1.pathname);
          if (genericPath) {
            const idKeys = ['v', 'video_id', 'videoid', 'vid'];
            const pick = (u) => {
              for (const k of idKeys) {
                const value = u.searchParams.get(k);
                if (value) return value;
              }
              return '';
            };
            const id1 = pick(u1);
            const id2 = pick(u2);
            // Kimlik yoksa eşleştirme YAPMA: yanlış videonun kaydını güncellemek,
            // yeni indirme kaçırmaktan daha kötü.
            if (id1 && id2 && id1 === id2) return engine;
            continue;
          }
          return engine;
        } catch (e) {}
      }
    }
    return null;
  }

  deleteDownload(id, deleteFile = false) {
    const engine = this.engines.get(id);
    if (!engine) {
      // Kayıt sunucuda yok ama arayüzde kalmış olabilir (ör. eski bir yarış
      // durumundan hayalet satır) — yine de silindi yayını yap ki liste temizlensin
      this.broadcast({ type: 'DOWNLOAD_DELETED', payload: { id } });
      return;
    }
    this._clearRetry(engine);
    engine.pause();

    // Cleanup temp directories and unfinished partial download files (.part, .f401.mp4, .f251.webm, .temp.mp4)
    if (typeof engine.cleanup === 'function') {
      engine.cleanup();
    }
    // Dosya silme kararından ÖNCE: yeniden-indirme yedeği bekleyen kayıt varsa
    // eski dosya yerine geri konur (video motoru cleanup'ta 'canceled' yaymaz).
    try { engine.emit('removed', { id }); } catch (e) { /* dinleyici yok */ }

    // If explicit delete file requested OR the engine created this final file itself,
    // remove savePath. ÜZERİNE-YAZ modunda yarım kalan bir indirme, hedef adda zaten
    // var olan kullanıcı dosyasını asla silmemeli (motor onu hiç yazmadı).
    // Ön indirmeler kullanıcıya hiç gösterilmez; onların dosya silme kararı
    // kullanıcının "dosyayı da sil" seçimi DEĞİLDİR → yalnız sahiplik varsa sil.
    const ownsFinal = engine._ownsSavePath === true || engine._createdFinal === true;
    const shouldDelete = engine.preflight === true
      ? ownsFinal
      : (deleteFile || (engine.status !== 'completed' && ownsFinal));
    if (shouldDelete && engine.savePath) {
      try {
        if (fs.existsSync(engine.savePath)) {
          fs.unlinkSync(engine.savePath);
        }
      } catch (e) {
        console.error('Failed to delete file:', e.message);
      }
    }

    this.engines.delete(id);
    this.saveState();
    this.broadcast({ type: 'DOWNLOAD_DELETED', payload: { id } });
  }

  checkQueue(targetQueueId = null) {
    this._fillSlots(targetQueueId);
  }

  canStartMore(queueId = 'main') {
    const qId = queueId || 'main';
    const queues = storageService.getQueues();
    const q = queues.find(x => x.id === qId) || { id: 'main', maxConcurrent: 3 };
    const maxActive = qId === 'main'
      ? (storageService.settings.maxConcurrentDownloads || q.maxConcurrent || 3)
      : (q.maxConcurrent || storageService.settings.maxConcurrentDownloads || 3);
    let activeCount = 0;
    this.engines.forEach((engine) => {
      if ((engine.queueId || 'main') === qId && (engine.status === 'downloading' || engine.status === 'merging')) {
        activeCount++;
      }
    });
    return activeCount < maxActive;
  }

  // Boş slotları önceliğe göre kuyruktakilerle doldurur.
  // Her bağımsız kuyruk kendi eşzamanlı indirme sınırına (maxConcurrent) göre yönetilir.
  _fillSlots(targetQueueId = null) {
    if (this.shuttingDown) return;
    const queues = storageService.getQueues();
    const targetQueues = targetQueueId ? queues.filter(q => q.id === targetQueueId) : queues;

    targetQueues.forEach((q) => {
      const qId = q.id;
      const maxActive = q.id === 'main'
        ? (storageService.settings.maxConcurrentDownloads || q.maxConcurrent || 3)
        : (q.maxConcurrent || storageService.settings.maxConcurrentDownloads || 3);
      let activeCount = 0;

      this.engines.forEach((engine) => {
        if ((engine.queueId || 'main') === qId && (engine.status === 'downloading' || engine.status === 'merging')) {
          activeCount++;
        }
      });

      if (activeCount < maxActive) {
        const rank = { high: 0, normal: 1, low: 2 };
        const queued = Array.from(this.engines.values())
          .filter((e) => (e.queueId || 'main') === qId && e.status === 'queued')
          .sort((a, b) => (rank[a.priority || 'normal'] ?? 1) - (rank[b.priority || 'normal'] ?? 1));

        for (const engine of queued) {
          Promise.resolve(engine.start()).catch((err) => {
            console.error(`[QueueManager] Error starting engine ${engine.id}:`, err);
          });
          activeCount++;
          if (activeCount >= maxActive) break;
        }
      }
    });
  }

  startQueue(queueId) {
    const qId = queueId || 'main';
    this.engines.forEach((engine) => {
      if ((engine.queueId || 'main') === qId && (engine.status === 'paused' || engine.status === 'error')) {
        this._clearRetry(engine);
        engine.status = 'queued';
        this.broadcast({ type: 'STATUS_CHANGE', payload: { id: engine.id, status: 'queued' } });
      }
    });
    this.saveState();
    this._fillSlots(qId);
  }

  pauseQueue(queueId) {
    const qId = queueId || 'main';
    this.engines.forEach((engine) => {
      if ((engine.queueId || 'main') === qId && (engine.status === 'downloading' || engine.status === 'merging' || engine.status === 'queued' || engine.retryAt)) {
        this._pauseEngine(engine);
        this.broadcast({ type: 'STATUS_CHANGE', payload: { id: engine.id, status: engine.status } });
      }
    });
    this.saveState();
  }

  moveDownloadToQueue(id, targetQueueId) {
    const engine = this.engines.get(id);
    if (!engine) return null;
    const targetQ = this.normalizeQueueId(targetQueueId);
    engine.queueId = targetQ;
    // Yalnızca AĞ indirmesini duraklat. 'merging' yerel disk işidir; burada
    // pause() çağrılırsa epoch artar, süren birleştirme iptal edilir ve tüm
    // parçaların yeniden birleştirilmesi gerekirdi.
    if (engine.status === 'downloading' && !this.canStartMore(targetQ)) {
      engine.pause();
      engine.status = 'queued';
    }
    this.saveState();
    const snap = engine.toSnapshot();
    this.broadcast({ type: 'DOWNLOAD_ADDED', payload: snap });
    this.checkQueue(targetQ);
    return snap;
  }

  onQueueDeleted(deletedQueueId) {
    this.engines.forEach((engine) => {
      if (engine.queueId === deletedQueueId) {
        engine.queueId = 'main';
      }
    });
    this.saveState();
    this.broadcast({
      type: 'INIT_STATE',
      payload: {
        downloads: this.getAllDownloads(),
        settings: sanitizeSettingsForBroadcast(storageService.settings),
        queues: storageService.getQueues()
      }
    });
    // Ana kuyruğa taşınan motorlar boş slotlara hemen yerleşsin; aksi halde
    // 'queued' kalıp kullanıcı başka bir eylem yapana dek asılı kalıyorlardı.
    this.checkQueue('main');
  }

  // Listeden kaldırılabilecek tamamlanmış kayıtlar. missingOnly: dosyası silinmiş
  // ya da taşınmış olanlar. Sürücü/ağ klasörü o an bağlı değilse dosya "yok"
  // sayılmaz. (Yavaş ağ sürücüsü arayüzü dondurmasın diye eşzamansız.)
  async findClearable(missingOnly = false) {
    const done = [...this.engines.values()].filter((e) => e.status === 'completed' && !e.preflight);
    if (!missingOnly) return done.map((e) => e.id);
    const exists = (p) => fs.promises.access(p).then(() => true, () => false);
    const roots = new Map();
    const checks = await Promise.all(done.map(async (e) => {
      if (!e.savePath) return false;
      const root = path.parse(e.savePath).root;
      if (!roots.has(root)) roots.set(root, exists(root));
      return (await roots.get(root)) && !(await exists(e.savePath));
    }));
    return done.filter((_, i) => checks[i]).map((e) => e.id);
  }

  // Yalnız KAYITLARI kaldırır; diskteki dosyalara dokunmaz.
  removeRecords(ids) {
    const removed = ids.filter((id) => this.engines.get(id)?.status === 'completed');
    removed.forEach((id) => this.engines.delete(id));
    if (removed.length > 0) {
      this.saveState();
      this.broadcast({ type: 'DOWNLOADS_REMOVED', payload: { ids: removed } });
    }
    return removed.length;
  }

  getAllDownloads() {
    return Array.from(this.engines.values()).map(e => e.toSnapshot());
  }

  getDownloadById(id) {
    const e = this.engines.get(id);
    return e ? e.toSnapshot() : null;
  }

  // Ön indirme onaylandı: kullanıcının seçtiği ad/klasörü uygula ve aynı
  // motorla KALDIĞI YERDEN devam et. Klasör değiştiyse geçici parçalar taşınır
  // (attemptSegment diskteki gerçek bayttan sürdüğü için veri kaybı olmaz).
  async confirmPreflight(id, opts = {}) {
    const engine = this.engines.get(id);
    if (!engine || !engine.preflight) return null;

    // Birleştirme sürüyorsa bitmesini bekle (küçük dosya onay sırasında bitmiş olabilir)
    for (let i = 0; i < 80 && engine.status === 'merging'; i++) {
      await new Promise((r) => setTimeout(r, 250));
    }
    // Beklerken indirme silinmiş olabilir (iptal yarışı) — hayalet motor bırakma
    if (this.engines.get(id) !== engine) { engine.pause(); return null; }

    const newDir = (opts.saveDir && String(opts.saveDir).trim()) || engine.saveDir;
    let newName = opts.filename && String(opts.filename).trim()
      ? safeName(opts.filename, engine.filename)
      : engine.filename;
    if (engine.kind === 'video' || engine.category === 'Video') {
      const mediaExt = /\.(mp4|mkv|webm|m4a|mp3|aac|opus|flv|avi|ts|mov|m4v)$/i;
      if (!mediaExt.test(newName)) {
        const fallbackExt = (engine.savePath && path.extname(engine.savePath)) || (engine.quality === 'audio' ? '.mp3' : '.mp4');
        newName += fallbackExt;
      }
    }
    // Kullanıcı adı uzantısız bıraktıysa kaynağın gerçek uzantısını koru
    // (normal ekleme yolundaki davranışla aynı; dosya uzantısız kalmasın).
    if (!path.extname(newName) && path.extname(engine.filename || '')) {
      newName += path.extname(engine.filename);
    }
    const dirChanged = path.resolve(newDir) !== path.resolve(engine.saveDir);
    const nameChanged = newName !== engine.filename;

    if (dirChanged || nameChanged) {
      if ((storageService.settings.duplicateAction || 'rename') === 'rename') {
        newName = this.uniqueFilename(newDir, newName);
      }
      try { fs.mkdirSync(newDir, { recursive: true }); } catch (e) { /* ignore */ }

      if (engine.status === 'completed') {
        // Dosya onay beklerken tamamlandı: nihai dosyayı istenen yere taşı
        const np = path.join(newDir, newName);
        try { if (fs.existsSync(np) && np !== engine.savePath) fs.unlinkSync(np); } catch (e) { /* ignore */ }
        try {
          fs.renameSync(engine.savePath, np);
        } catch (e) {
          fs.copyFileSync(engine.savePath, np);
          try { fs.unlinkSync(engine.savePath); } catch (e2) { /* ignore */ }
        }
        engine.saveDir = newDir;
        engine.filename = newName;
        engine.savePath = np;
        // Taşınan dosya bu motorun ürünü; yeni yol da sahiplenilmiş sayılır.
        engine._ownsSavePath = true;
      } else {
        // Yalnız ad değiştiyse duraklatmaya gerek yok: parçalar tempDir'e yazar,
        // nihai ad birleştirmede kullanılır — indirme kesintisiz sürer (hızlı onay).
        if (dirChanged) {
          if (engine.status === 'downloading') {
            engine.pause();
            await engine.writersSettled().catch(() => {}); // yazma akışları kapansın
          }
          const newTemp = path.join(newDir, `.tmp_${engine.id}`);
          if (fs.existsSync(engine.tempDir)) {
            let moved = false;
            for (let i = 0; i < 3 && !moved; i++) {
              try { fs.renameSync(engine.tempDir, newTemp); moved = true; }
              catch (e) { await new Promise((r) => setTimeout(r, 250)); } // Windows dosya kilidi
            }
            if (!moved) {
              // farklı sürücü: kopyala + eskiyi sil
              fs.cpSync(engine.tempDir, newTemp, { recursive: true });
              try { fs.rmSync(engine.tempDir, { recursive: true, force: true }); } catch (e) { /* ignore */ }
            }
          }
          engine.tempDir = newTemp;
          engine.segments.forEach((s) => { s.tempFilePath = path.join(newTemp, `part_${s.id}.tmp`); });
        }
        engine.saveDir = newDir;
        engine.filename = newName;
        engine.savePath = path.join(newDir, newName);
        // Yeni hedefte zaten bir dosya varsa (üzerine-yaz modu) ve motor henüz
        // yazmadıysa temizlik onu silmemeli; birleştirme başarıyla bitince
        // DownloadEngine._ownsSavePath'i true yapar.
        engine._ownsSavePath = !fs.existsSync(engine.savePath);
      }
    }

    // Motor henüz bölünmediyse kullanıcının parça sayısı tercihi uygulanabilir
    if (opts.segmentsCount && engine.segments.length === 0) {
      engine.segmentsCount = Number(opts.segmentsCount) || engine.segmentsCount;
    }

    // Taşıma beklemeleri sırasında silinmiş olabilir — hayalet motor başlatma
    if (this.engines.get(id) !== engine) { engine.pause(); return null; }

    engine.preflight = false;
    if (opts.queueId) engine.queueId = this.normalizeQueueId(opts.queueId);

    if (opts.autoStart === false) {
      // "Daha Sonra İndir": inen baytlar korunur, duraklatılmış olarak listelenir
      if (engine.status === 'downloading') engine.pause();
      else if (engine.status === 'queued') engine.status = 'paused';
    } else if (['paused', 'queued', 'error'].includes(engine.status)) {
      this.startDownload(engine.id); // eşzamanlılık sınırına uyar
    }

    this.saveState();
    const snap = engine.toSnapshot();
    this.broadcast({ type: 'DOWNLOAD_ADDED', payload: snap });
    return snap;
  }

  // Video ön indirmesi onaylandı (yt-dlp motoru). Dosya motorundan farklı olarak
  // yt-dlp çıktıyı ÖN İNDİRMENİN BAŞLADIĞI yola yazar ve --continue yalnız o yola
  // bakar. Bu yüzden devam edebilmenin tek koşulu KALİTENİN aynı olmasıdır (kalite
  // hangi akışların indiğini belirler). Kalite değiştiyse kaldığı baytlar geçersiz —
  // null döner, çağıran ön indirmeyi silip (parçalar temizlenir) sıfırdan indirir.
  //
  // Klasör/ad onay penceresinde değiştirilse bile AKTİF ön indirme dosyaları o an
  // yt-dlp tarafından açık olduğundan taşınamaz; bu nedenle motor kendi yolunda
  // devam eder (kullanıcının açık önceliği: sıfırdan başlamasın). Eskiden klasör/ad
  // farkı yanlış "değişti" tespitiyle gereksiz yere sıfırdan indirmeye yol açıyordu.
  confirmVideoPreflight(id, opts = {}) {
    const engine = this.engines.get(id);
    if (!engine || engine.kind !== 'video' || !engine.preflight) return null;

    const newQuality = opts.quality || engine.quality;
    if (String(newQuality) !== String(engine.quality)) return null; // kalite değişti → sıfırdan

    // Klasör değiştiyse yt-dlp'nin açık çıktı dosyaları taşınamaz; sessizce eski
    // klasöre indirmek yerine devralmayı reddet — çağıran seçilen klasöre sıfırdan indirir.
    if (opts.saveDir && String(opts.saveDir).trim() &&
        path.resolve(String(opts.saveDir).trim()) !== path.resolve(engine.saveDir)) {
      return null;
    }

    // Kalite aynı: gizlilikten çıkar, kaldığı yerden devam et.
    engine.preflight = false;
    if (opts.filename && String(opts.filename).trim()) {
      let desired = safeName(opts.filename, engine.filename);
      const mediaExt = /\.(mp4|mkv|webm|m4a|mp3|aac|opus|flv|avi|ts|mov|m4v)$/i;
      if (!mediaExt.test(desired)) {
        const fallbackExt = (engine.savePath && path.extname(engine.savePath)) || (engine.quality === 'audio' ? '.mp3' : '.mp4');
        desired += fallbackExt;
      }
      engine.userNamed = true;
      engine.customFilename = true;
      if (typeof engine.setDesiredFilename === 'function') {
        engine.setDesiredFilename(desired);
      } else {
        engine.filename = desired;
      }
    }
    if (opts.queueId) engine.queueId = this.normalizeQueueId(opts.queueId);
    if (opts.autoStart === false) {
      if (engine.status === 'downloading') engine.pause();
      else if (engine.status === 'queued') engine.status = 'paused';
    } else if (['paused', 'queued', 'error'].includes(engine.status)) {
      this.startDownload(engine.id); // kaldığı baytlardan devam, sınır dahilinde
    }

    this.saveState();
    const snap = engine.toSnapshot();
    this.broadcast({ type: 'DOWNLOAD_ADDED', payload: snap });
    return snap;
  }

  // Sağ tık > Yeniden İndir: dosyayı ve geçici parçaları silip sıfırdan indirir
  async redownload(id) {
    const old = this.engines.get(id);
    if (!old) return null;

    // secrets:true — headers/referer olmadan oturum korumalı yakalamalar 403
    // ya da login HTML'i indirirdi. Dahili çağrı: sırlar süreç dışına çıkmıyor
    // (aşağıdaki broadcast yalnız id taşıyor).
    const snap = old.toSnapshot({ secrets: true });
    // Biten kaydın çerezleri diske yazılmaz ama bellekte durur: aynı oturumda
    // "Yeniden İndir" oturum korumalı dosyada çalışmaya devam etsin.
    if (old.headers) snap.headers = { ...old.headers };
    old.pause();
    if (typeof old.cleanup === 'function') { try { old.cleanup(); } catch (e) {} }

    // Eski dosyayı HEMEN SİLME: yeni indirme başarısız olursa kullanıcı verisiz
    // kalıyordu. Başarılı tamamlanmada silinen, hata/iptalde geri konan yedek oluştur.
    let backupPath = null;
    if (snap.savePath && fs.existsSync(snap.savePath)) {
      const candidate = `${snap.savePath}.redownload-${Date.now()}.bak`;
      try {
        fs.renameSync(snap.savePath, candidate);
        backupPath = candidate;
      } catch (e) {
        // Dosya kilitliyse üzerine yazma riskini alma: eski dosya yerinde kalsın,
        // yeniden indirme başlatılmasın (veri kaybı yerine açık hata).
        console.error('[QueueManager] redownload: eski dosya yedeklenemedi:', e.message);
        throw new Error('Existing file is in use'); // arayüz çevirir: i18n errorText
      }
    }

    const restoreBackup = () => {
      if (!backupPath) return;
      try {
        if (fs.existsSync(backupPath)) {
          if (!fs.existsSync(snap.savePath)) {
            fs.renameSync(backupPath, snap.savePath);
            backupPath = null;
          } else {
            // Yeni (kısmi) dosya oluşmuş: eski dosyayı .bak olarak koru.
            console.warn(`[QueueManager] redownload: eski dosya yedekte tutuldu: ${backupPath}`);
          }
        }
      } catch (e) {
        console.error('[QueueManager] redownload: yedek geri yüklenemedi:', e.message);
      }
    };

    this.engines.delete(id);
    this.broadcast({ type: 'DOWNLOAD_DELETED', payload: { id } });

    let newItem;
    try {
      if (snap.kind === 'video') {
        newItem = await this.addDownload(
          snap.url, snap.filename, 'Video', 1, true, snap.quality || 'best',
          snap.saveDir, null, false, snap.referer || null, snap.queueId || 'main'
        );
      } else {
        newItem = await this.addDownload(
          snap.url, snap.filename, snap.category, snap.segmentsCount,
          false, 'best', snap.saveDir, snap.headers || {}, false, snap.referer || null, snap.queueId || 'main'
        );
      }
    } catch (err) {
      restoreBackup();
      throw err;
    }

    const engine = newItem && this.engines.get(newItem.id);
    if (!engine) {
      restoreBackup();
      return newItem;
    }

    if (backupPath) {
      // Başarı: yedek silinir. Hata / iptal / listeden silme: eski dosya yerine
      // geri konur. (Eskiden yalnız "korunuyor" deniyor, dosya gizli bir
      // .bak adıyla kalıyordu; kullanıcı dosyasını kaybolmuş sanıyordu.)
      // NOT: status-change için `once` kullanılamaz — ilk olay 'downloading'
      // olduğundan dinleyici iptal gelmeden tükeniyordu.
      let settled = false;
      const onCompleted = () => settle(false);
      const onError = () => settle(true);
      const onStatus = ({ status } = {}) => { if (status === 'canceled') settle(true); };
      const settle = (restore) => {
        if (settled) return;
        settled = true;
        engine.off('completed', onCompleted);
        engine.off('error', onError);
        engine.off('status-change', onStatus);
        engine.off('removed', onError);
        if (restore) {
          restoreBackup();
          if (!backupPath) {
            // Yoldaki dosya artık kullanıcının ESKİ dosyası: motorun temizliği
            // (cleanup / deleteDownload) onu "yarım kalmış kendi dosyası" sanıp silmesin.
            engine._ownsSavePath = false;
            engine._createdFinal = false;
          }
        } else {
          try { if (backupPath && fs.existsSync(backupPath)) fs.unlinkSync(backupPath); } catch (e) {}
          backupPath = null;
        }
      };
      engine.on('completed', onCompleted);
      engine.on('error', onError);
      engine.on('status-change', onStatus);
      engine.on('removed', onError);
    }

    if (newItem && snap.speedLimitKbps) {
      this.setSpeedLimit(newItem.id, snap.speedLimitKbps);
    }
    if (newItem && snap.priority) {
      this.setPriority(newItem.id, snap.priority);
    }
    return newItem;
  }

  // Sağ tık > Öncelik (high | normal | low)
  setPriority(id, priority) {
    const engine = this.engines.get(id);
    if (!engine) return null;
    engine.priority = ['high', 'normal', 'low'].includes(priority) ? priority : 'normal';
    this.saveState();
    const snap = engine.toSnapshot();
    this.broadcast({ type: 'DOWNLOAD_ADDED', payload: snap });
    this.checkQueue();
    return snap;
  }

  // Sağ tık > Yeniden Adlandır
  renameDownload(id, newName) {
    const engine = this.engines.get(id);
    if (!engine) return null;

    // Kullanıcı girdisi doğrudan yol olarak kullanılamaz: "../../Startup/x.exe"
    // gibi bir ad dosyayı indirme klasörünün dışına taşırdı.
    let cleanName = safeName(newName, engine.filename);
    const oldExt = path.extname(engine.filename) || (engine.savePath && path.extname(engine.savePath));
    if (!path.extname(cleanName) && oldExt) {
      cleanName += oldExt;
    }
    const dir = engine.saveDir;
    const oldPath = engine.savePath;
    let newPath = path.join(dir, cleanName);

    if (oldPath && path.resolve(oldPath) !== path.resolve(newPath)) {
      // Hedef ada sahip başka bir dosya/indirme varsa üzerine YAZMA; "ad (1).ext"
      // üret. fs.renameSync mevcut hedefi sessizce eziyordu.
      const unique = this.uniqueFilename(dir, cleanName, engine.id);
      if (unique !== cleanName) {
        cleanName = unique;
        newPath = path.join(dir, cleanName);
      }
      if (fs.existsSync(oldPath)) fs.renameSync(oldPath, newPath);
    }
    engine.filename = cleanName;
    engine.savePath = newPath;
    engine.customFilename = true;

    this.saveState();
    const snap = engine.toSnapshot();
    this.broadcast({ type: 'DOWNLOAD_ADDED', payload: snap });
    return snap;
  }

  // Sağ tık > Özel Hız Sınırı (Per-download speed limit)
  setSpeedLimit(id, kbps) {
    const engine = this.engines.get(id);
    if (!engine) return null;
    if (typeof engine.setSpeedLimit === 'function') {
      engine.setSpeedLimit(kbps);
    } else {
      engine.speedLimitKbps = Math.max(0, parseInt(kbps, 10) || 0);
    }
    this.saveState();
    const snap = engine.toSnapshot();
    this.broadcast({ type: 'DOWNLOAD_ADDED', payload: snap });
    return snap;
  }

  // Kuyruk Sıralaması: Tüm listeyi verilen ID sırasına göre yeniden dizer
  reorderDownloads(orderedIds) {
    if (!Array.isArray(orderedIds)) return;
    const newMap = new Map();
    for (const id of orderedIds) {
      if (this.engines.has(id)) {
        newMap.set(id, this.engines.get(id));
      }
    }
    // Listede yer almayan kalanlar varsa sonuna ekle
    for (const [id, eng] of this.engines.entries()) {
      if (!newMap.has(id)) {
        newMap.set(id, eng);
      }
    }
    this.engines = newMap;
    this.saveState();
    this.broadcast({
      type: 'INIT_STATE',
      payload: {
        downloads: this.getAllDownloads(),
        settings: sanitizeSettingsForBroadcast(storageService.settings)
      }
    });
  }

  // Kuyrukta Yukarı / Aşağı / Başa / Sona Taşı
  moveDownload(id, direction) {
    const keys = Array.from(this.engines.keys());
    const idx = keys.indexOf(id);
    if (idx === -1) return null;

    if (direction === 'up' && idx > 0) {
      [keys[idx - 1], keys[idx]] = [keys[idx], keys[idx - 1]];
    } else if (direction === 'down' && idx < keys.length - 1) {
      [keys[idx], keys[idx + 1]] = [keys[idx + 1], keys[idx]];
    } else if (direction === 'top') {
      keys.splice(idx, 1);
      keys.unshift(id);
    } else if (direction === 'bottom') {
      keys.splice(idx, 1);
      keys.push(id);
    }
    this.reorderDownloads(keys);
    return this.getAllDownloads();
  }

  // Otomatik Antivirüs / Güvenlik Taraması
  findDefaultVirusScanner() {
    if (process.platform !== 'win32') return null;
    const std = 'C:\\Program Files\\Windows Defender\\MpCmdRun.exe';
    if (fs.existsSync(std)) return std;
    const plat = 'C:\\ProgramData\\Microsoft\\Windows Defender\\Platform';
    if (fs.existsSync(plat)) {
      try {
        const subdirs = fs.readdirSync(plat).sort().reverse();
        for (const d of subdirs) {
          const c = path.join(plat, d, 'MpCmdRun.exe');
          if (fs.existsSync(c)) return c;
        }
      } catch (e) {}
    }
    return null;
  }

  runVirusScan(id, filePath) {
    const scannerPath = storageService.settings.virusScannerPath || this.findDefaultVirusScanner();
    if (!scannerPath || !fs.existsSync(scannerPath)) {
      console.log(`[QueueManager] Virus scanner path not found: ${scannerPath}`);
      return;
    }
    console.log(`[QueueManager] Scanning completed download with antivirus: ${filePath}`);
    try {
      const isDefender = /mpcmdrun/i.test(scannerPath);
      const args = isDefender
        ? ['-Scan', '-ScanType', '3', '-File', filePath]
        : [filePath];

      const child = spawn(scannerPath, args, { windowsHide: true });
      child.on('close', (code) => {
        if (code === 0) {
          console.log(`[QueueManager] Antivirus scan clean: ${filePath}`);
        } else if (code === 2) {
          console.warn(`[QueueManager] THREAT DETECTED in ${filePath} (exit code 2)`);
          const eng = this.engines.get(id);
          if (eng) {
            eng.virusAlert = true;
            this.saveState();
            this.broadcast({
              type: 'VIRUS_ALERT',
              payload: { id, filename: eng.filename, filePath, threat: 'Malware detected (exit code 2)' }
            });
          }
        } else {
          console.log(`[QueueManager] Antivirus scan exit code: ${code}`);
        }
      });
      child.on('error', (err) => {
        console.warn(`[QueueManager] Antivirus execution error:`, err.message);
      });
    } catch (e) {
      console.error(`[QueueManager] Failed to launch virus scan:`, e.message);
    }
  }
}

export default new QueueManager();
