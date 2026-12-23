import fs from 'fs';
import path from 'path';
import crypto from 'crypto';
import { EventEmitter } from 'events';
import storageService from './StorageService.js';
import { proxyAgent, authHeaderFor } from './NetworkConfig.js';
import { requestFollowingRedirects } from '../utils/http.js';
import { classifyError } from '../utils/errors.js';
import { safeName, filenameFromContentDisposition, filenameFromUrl } from '../utils/paths.js';

// ---- Akışı duraklatma nedenleri ----
// Bir yanıt akışı aynı anda birden çok nedenle duraklatılabilir: disk yetişemiyor,
// genel hız sınırı, indirmeye/kuyruğa özel hız sınırı. Akış ancak TÜM nedenler
// kalkınca sürer. Eskiden her neden ayrı kümede tutuluyor ve disk boşalınca akış,
// özel hız sınırına bakılmadan devam ettiriliyordu: özel sınır hiç çalışmıyordu.
const HOLDS = new WeakMap(); // res -> Set<neden>

function hold(res, reason) {
  let reasons = HOLDS.get(res);
  if (!reasons) { reasons = new Set(); HOLDS.set(res, reasons); }
  reasons.add(reason);
  try { res.pause(); } catch (e) { /* akış zaten kapanmış */ }
}

function unhold(res, reason) {
  const reasons = HOLDS.get(res);
  if (!reasons || !reasons.delete(reason) || reasons.size > 0) return;
  HOLDS.delete(res);
  try { res.resume(); } catch (e) { /* akış zaten kapanmış */ }
}

const isHeld = (res) => HOLDS.has(res);

// Hız sınırlayıcı: inen her bayt "borç" yazar, borç sınır hızında erir. Borç
// oluşunca sınıra bağlı TÜM akışlar durur, eriyince birlikte sürer. Böylece uzun
// vadeli ortalama, parça sayısından bağımsız olarak ayarlanan hıza eşitlenir.
class RateLimiter {
  constructor(getLimit) {
    this.getLimit = getLimit; // bayt/sn, 0 = sınırsız (ayar canlı okunur)
    this.active = new Set();
    this.held = new Set();
    this.debt = 0;
    this.last = Date.now();
    this.timer = null;
  }

  add(res) { this.active.add(res); }

  remove(res) {
    this.active.delete(res);
    this.held.delete(res);
  }

  consume(bytes, res) {
    const limit = this.getLimit();
    if (!(limit > 0)) { this.debt = 0; return; }
    // Veri alan akış sıranın sonuna geçer; yoksa düşük sınırda hep ilk parça iner,
    // diğer bağlantılar hiç veri okunmadığı için sunucu tarafından kapatılırdı.
    if (this.active.delete(res)) this.active.add(res);
    this._decay(limit);
    this.debt += bytes;
    if (this.debt <= 0) return;
    for (const s of this.active) {
      if (!this.held.has(s)) { this.held.add(s); hold(s, this); }
    }
    this._arm(limit);
  }

  // Borç en çok 100 ms'lik "alacağa" iner: Windows zamanlayıcısının 15 ms'ye varan
  // gecikmesi böyle telafi edilir, yoksa gerçek hız ayarın ~%20 altında kalıyordu.
  _decay(limit) {
    const now = Date.now();
    this.debt = Math.max(-limit * 0.1, this.debt - ((now - this.last) * limit) / 1000);
    this.last = now;
  }

  _arm(limit) {
    if (this.timer) return;
    // En çok 1 sn uyu: kullanıcı bu sırada sınırı değiştirirse hemen etki etsin
    const delay = Math.min(1000, Math.max(5, (this.debt / limit) * 1000));
    this.timer = setTimeout(() => {
      this.timer = null;
      const current = this.getLimit();
      if (current > 0) {
        this._decay(current);
        if ((this.debt / current) * 1000 > 5) return this._arm(current);
      }
      this.release();
    }, delay);
  }

  release() {
    const list = [...this.held];
    this.held.clear();
    list.forEach((s) => unhold(s, this));
  }

  reset() {
    if (this.timer) { clearTimeout(this.timer); this.timer = null; }
    this.debt = 0;
    this.release();
  }
}

// Ayarlardaki genel sınır TOPLAM tavandır: tüm indirmeler tek bütçeyi paylaşır.
const GLOBAL_LIMITER = new RateLimiter(() => {
  const kbps = storageService.settings.globalSpeedLimitKbps || 0;
  return kbps > 0 ? kbps * 1024 : 0;
});

// Retry count / timeout come from Settings (read live so changes apply at once)
function maxSegmentRetries() {
  const n = parseInt(storageService.settings.maxRetries, 10);
  return Number.isFinite(n) && n >= 0 ? n : 5;
}
function connectionTimeoutMs() {
  const n = parseInt(storageService.settings.connectionTimeoutSec, 10);
  return (Number.isFinite(n) && n > 0 ? n : 30) * 1000;
}

// Sunucu "çok fazla bağlantı/istek" diyor olabilir mi? (429/503/5xx ya da ağ
// düzeyinde kopma.) 403/404 gibi kalıcı yanıtlar buraya girmez.
function isOverloadError(err) {
  const s = err && err.statusCode;
  return !s || s === 408 || s === 429 || s >= 500;
}

// Retry-After: saniye ya da HTTP tarihi. Geçersizse 0.
function parseRetryAfterMs(value) {
  if (!value) return 0;
  const sec = Number(value);
  const ms = Number.isFinite(sec) ? sec * 1000 : Date.parse(value) - Date.now();
  return Number.isFinite(ms) && ms > 0 ? ms : 0;
}

// Bundan az ilerleme "veri indi" sayılmaz (birkaç bayt verip kesen sunucuda
// sonsuza dek denememek için).
const MIN_PROGRESS_BYTES = 16 * 1024;

const CONN_LIMIT_TTL = 10 * 60 * 1000;

const DEFAULT_UA = 'Mozilla/5.0 (Windows NT 10.0; Win64; x64) DeepNode/1.0';

export function withoutCredentials(headers) {
  return Object.fromEntries(
    Object.entries(headers || {}).filter(([k]) => !/^(cookie|authorization)$/i.test(k))
  );
}

export class DownloadEngine extends EventEmitter {
  constructor(item, options = {}) {
    super();
    this.id = item.id;
    this.url = item.url;
    // Yönlendirme sonrası çözülen gerçek adres (302 zincirleri). Segment
    // istekleri buradan sürer; kullanıcıya gösterilen `url` değişmez.
    this.resolvedUrl = item.resolvedUrl || null;
    this.filename = item.filename;
    this.saveDir = item.saveDir || path.join(storageService.settings.downloadDir, item.category || 'General');
    this.segmentsCount = Math.max(1, Math.min(32, parseInt(item.segmentsCount, 10) || parseInt(storageService.settings.defaultSegments, 10) || 8));
    this.speedLimitKbps = item.speedLimitKbps || 0;

    this.savePath = path.join(this.saveDir, this.filename);
    // Üzerine-yaz modunda hedef dosya zaten var olabilir; onu bu motor yazmadığı
    // sürece cleanup/iptal ASLA silmemeli.
    this._ownsSavePath = !fs.existsSync(this.savePath);
    this.tempDir = path.join(this.saveDir, `.tmp_${this.id}`);

    this.status = item.status || 'queued'; // queued, downloading, paused, completed, error
    this.totalSize = item.totalSize || 0;
    this.downloadedBytes = item.downloadedBytes || 0;

    // Browser session headers (cookies / referer / UA) so protected links work
    this.headers = item.headers || {};
    this.referer = item.referer || item.headers?.Referer || item.headers?.referer || null;
    this.priority = item.priority || 'normal'; // high | normal | low
    this.queueId = item.queueId || 'main';
    this.preflight = item.preflight || false; // Arka plan ön indirmesi: onaylanana dek gizli

    // Restore segments. Older snapshots (and crashes) may lack tempFilePath, so
    // rebuild it deterministically and trust the bytes actually present on disk.
    this.segments = (item.segments || []).map((s) => ({
      ...s,
      tempFilePath: s.tempFilePath || path.join(this.tempDir, `part_${s.id}.tmp`)
    }));
    this.segments.forEach((s) => {
      let onDisk = 0;
      try { onDisk = fs.statSync(s.tempFilePath).size; } catch (e) { onDisk = 0; }
      // Parça olması gerekenden BÜYÜKSE içine fazladan veri karışmıştır; hangi
      // baytın yanlış olduğu bilinemez. Kırpmak dosyayı sessizce bozuk
      // tamamlıyordu — yalnız bu parçayı baştan indir.
      if (s.total > 0 && onDisk > s.total) {
        try { fs.truncateSync(s.tempFilePath, 0); } catch (e) { /* attemptSegment yeniden dener */ }
        onDisk = 0;
      }
      s.downloaded = onDisk;
      s.completed = s.total > 0 ? onDisk >= s.total : Boolean(s.completed);
    });
    if (this.segments.length > 0) {
      this.downloadedBytes = this.sumSegmentBytes();
    }

    this.speed = 0;
    this.eta = 0;
    this.checksum = item.checksum || null;
    this.errorMsg = item.errorMsg || null; // hata sebebi yeniden açılışta da görünsün
    this.virusAlert = Boolean(item.virusAlert);

    this.activeRequests = [];
    this._writers = new Set(); // henüz kapanmamış parça dosyası yazıcıları
    this._limiter = new RateLimiter(() => this.getEffectiveSpeedLimitKbps() * 1024);
    this.intervalTimer = null;
    this.lastDownloadedBytes = 0;
    this.lastSpeedCheck = Date.now();

    // Çalışma kuşağı: her start() bir sonrakini alır, her pause() bir artırır.
    // Duraklat→devam ettir sırasında ESKİ start()'ın Promise.all'ı geç çözülüp
    // yarım parçaları birleştirmesini engeller (sessiz veri bozulması).
    this._epoch = 0;
  }

  sumSegmentBytes() {
    return this.segments.reduce((total, s) => total + (s.downloaded || 0), 0);
  }

  // Request headers for this download: browser session (cookies/referer/UA) if
  // captured, otherwise a sane default UA.
  buildHeaders(extra = {}) {
    const headers = {
      'User-Agent': DEFAULT_UA,
      ...this.headers,
      ...extra
    };
    if (this.referer && !headers['Referer'] && !headers['referer']) {
      headers['Referer'] = this.referer;
    }
    return headers;
    // NOT: site girişi (Basic auth) artık her yönlendirme hop'unda hedef adrese
    // göre `authFor` ile eklenir — bkz. utils/http.js.
  }

  ensureTempDir() {
    if (!fs.existsSync(this.saveDir)) {
      fs.mkdirSync(this.saveDir, { recursive: true });
    }
    if (!fs.existsSync(this.tempDir)) {
      fs.mkdirSync(this.tempDir, { recursive: true });
    }
  }

  static filenameFromResponse(res, urlStr, fallbackUrl) {
    const filename = filenameFromContentDisposition(res.headers['content-disposition'])
      || filenameFromUrl(urlStr)
      || filenameFromUrl(fallbackUrl);
    // Sunucudan gelen ad yol bileşeni ("../") içerebilir — indirme klasörünün
    // dışına yazılmasını engellemek için daima temizlenir.
    return safeName(filename, 'downloaded_file');
  }

  static async inspectUrl(downloadUrl, extraHeaders = {}) {
    const fallback = () => {
      const filename = safeName(filenameFromUrl(downloadUrl), 'downloaded_file');
      return {
        url: downloadUrl,
        finalUrl: downloadUrl,
        filename,
        totalSize: 0,
        acceptRanges: false,
        contentType: '',
        category: storageService.getCategoryForFilename(filename)
      };
    };

    const describe = (res, finalUrl, { rangeProbe = false } = {}) => {
      const filename = DownloadEngine.filenameFromResponse(res, finalUrl, downloadUrl);
      const contentType = res.headers['content-type'] || '';
      let totalSize = parseInt(res.headers['content-length'] || '0', 10);
      let acceptRanges = res.headers['accept-ranges'] === 'bytes';

      // GET + "Range: bytes=0-0" ile sorulduysa gerçek boyut Content-Range'de gelir
      const contentRange = res.headers['content-range'];
      if (contentRange) {
        const m = /^bytes\s+(\d+)-(\d+)\/(\d+|\*)$/i.exec(String(contentRange).trim());
        if (m) {
          const start = parseInt(m[1], 10);
          const end = parseInt(m[2], 10);
          const total = m[3] === '*' ? 0 : parseInt(m[3], 10);
          acceptRanges = true;
          if (end < start || !Number.isFinite(total) || total <= 0) {
            totalSize = 0; // toplam bilinmiyor — content-length aralık boyutudur
          } else if (rangeProbe && start !== 0) {
            // İstenen 0-0 aralığından farklı bir aralık döndüyse toplam yine de
            // Content-Range'deki değerdir; ancak aralık boyu toplamla karışmasın.
            totalSize = total;
          } else {
            totalSize = total;
          }
        } else {
          totalSize = rangeProbe ? 0 : (Number.isFinite(totalSize) ? totalSize : 0);
          if (rangeProbe) acceptRanges = false;
        }
      } else if (rangeProbe && res.statusCode === 206) {
        // 206 ama Content-Range yok: content-length yalnız 1 baytlık aralığın
        // boyutudur. Bunu toplam sanmak motoru 1 baytlık "tamamlanmış" dosyaya
        // götürüyordu.
        totalSize = 0;
        acceptRanges = false;
      }

      return {
        url: downloadUrl,
        finalUrl,
        filename,
        totalSize: Number.isFinite(totalSize) && totalSize > 0 ? totalSize : 0,
        acceptRanges,
        contentType,
        category: storageService.getCategoryForFilename(filename, contentType)
      };
    };

    const baseHeaders = { 'User-Agent': DEFAULT_UA, ...(extraHeaders || {}) };
    const common = {
      headers: baseHeaders,
      agentFactory: (u) => proxyAgent(u),
      authFor: (u) => authHeaderFor(u),
      timeoutMs: 8000
    };

    // 1) HEAD — en ucuz yol.
    try {
      const { res, finalUrl } = await requestFollowingRedirects(downloadUrl, { ...common, method: 'HEAD' });
      res.on('error', () => {});
      res.resume();
      if (res.statusCode && res.statusCode < 400) return describe(res, finalUrl);
    } catch (err) {
      // HEAD başarısız — aşağıdaki GET denemesine düş
    }

    // 2) Bazı sunucular HEAD'i reddeder (405) veya Content-Length döndürmez.
    //    Tek baytlık Range isteğiyle hem boyut hem Range desteği öğrenilir.
    try {
      const { res, finalUrl } = await requestFollowingRedirects(downloadUrl, {
        ...common,
        method: 'GET',
        headers: { ...baseHeaders, Range: 'bytes=0-0' }
      });
      const info = describe(res, finalUrl, { rangeProbe: true });
      res.on('error', () => {});
      res.destroy(); // gövdeyi indirmeye gerek yok
      if (res.statusCode && res.statusCode < 400) return info;
    } catch (err) {
      // ağ hatası — yedek bilgiyle devam
    }

    return fallback();
  }

  async start() {
    // 'merging' de dahil: birleştirme sürerken yeni bir çalışma başlatılırsa,
    // biten birleştirme geçici klasörü silerken yeni çalışma oraya yazmaya
    // devam ediyor ve "Missing segment file" ile bozuluyordu.
    // 'completed' de dahil: bitmiş bir indirmeyi yeniden başlatmak parçaları
    // silinmiş bir motoru yeniden koşturur; baştan indirme için "Yeniden İndir"
    // (redownload) vardır.
    if (this.status === 'downloading' || this.status === 'merging' || this.status === 'completed') return;
    let epoch = ++this._epoch;
    this.status = 'downloading';
    this.emit('status-change', { id: this.id, status: this.status });

    try {
      // Önceki çalışmanın diske yazması bitmeden parça boyutlarını ölçme: hemen
      // ardından gelen gecikmiş yazma parçayı kaydırıp dosyayı bozuyordu.
      this.abortRequests();
      if (this._writers.size > 0) {
        await this.writersSettled();
        if (epoch !== this._epoch) return;
      }
      this.ensureTempDir();
      // If total size unknown or segments not set up, initialize
      if (this.totalSize === 0 || this.segments.length === 0) {
        const info = await DownloadEngine.inspectUrl(this.url, this.headers);
        if (epoch !== this._epoch) return; // bu arada duraklatıldı/silindi
        this.totalSize = info.totalSize;
        if (info.finalUrl && info.finalUrl !== this.url) this.resolvedUrl = info.finalUrl;

        if (info.filename && !this.filename) {
          this.filename = info.filename;
          this.savePath = path.join(this.saveDir, this.filename);
        }

        const canSplit = info.acceptRanges && this.totalSize > 1024 * 1024; // > 1MB
        const segCount = canSplit ? this.segmentsCount : 1;

        const chunkSize = Math.floor(this.totalSize / segCount);
        this.segments = [];

        for (let i = 0; i < segCount; i++) {
          const start = i * chunkSize;
          const end = i === segCount - 1 ? this.totalSize - 1 : (i + 1) * chunkSize - 1;
          this.segments.push({
            id: i,
            startByte: start,
            endByte: end,
            downloaded: 0,
            total: end - start + 1,
            completed: false,
            tempFilePath: path.join(this.tempDir, `part_${i}.tmp`)
          });
        }
      }

      this.startSpeedTracker();

      // Launch segment downloads concurrently
      try {
        await this.runSegments(epoch);
      } catch (err) {
        // Sunucu Range'i yok sayıyorsa çok parçalı indirme bozuk dosya üretir —
        // tek bağlantıya düşüp baştan indir (yavaş ama DOĞRU sonuç).
        if (err && err.code === 'RANGE_NOT_HONORED' && epoch === this._epoch && this.status === 'downloading') {
          console.warn(`[${this.id}] Sunucu Range desteklemiyor — tek parçaya düşülüyor.`);
          // Kuşağı artır: retry backoff'unda bekleyen ESKİ segment işçileri
          // (activeRequests'te değiller, destroy onlara ulaşmaz) uyanınca
          // epoch kontrolünden dönsün — yoksa silinen temp klasöre yeniden
          // yazar ve downloadedBytes sayacını bozarlardı.
          epoch = ++this._epoch;
          this.abortRequests();
          await this.writersSettled();
          if (epoch !== this._epoch || this.status !== 'downloading') return;
          try { fs.rmSync(this.tempDir, { recursive: true, force: true }); } catch (e) { /* yoktu */ }
          this.ensureTempDir();
          this.segments = [{
            id: 0,
            startByte: 0,
            endByte: this.totalSize > 0 ? this.totalSize - 1 : 0,
            downloaded: 0,
            total: this.totalSize > 0 ? this.totalSize : 0,
            completed: false,
            tempFilePath: path.join(this.tempDir, 'part_0.tmp')
          }];
          this.downloadedBytes = 0;
          await this.downloadSegment(this.segments[0], epoch);
        } else {
          throw err;
        }
      }

      // ESKİ ÇALIŞMA KORUMASI: duraklat→devam ettir yarışında bu Promise.all,
      // kullanıcı yeniden başlattıktan SONRA çözülebilir. Kuşak değiştiyse bu
      // çalışma artık geçersizdir — birleştirmeyi yeni çalışma yapacak.
      if (epoch !== this._epoch || this.status !== 'downloading') return;

      // Tüm parçalar gerçekten tamamlandı mı? (yarım dosya birleştirilmesin)
      const incomplete = this.segments.filter((s) => !s.completed);
      if (incomplete.length > 0) {
        throw new Error(`Download incomplete (${incomplete.length} segment(s) unfinished)`);
      }

      await this.mergeSegments();
    } catch (err) {
      // 'merging' de dahil: birleştirme doğrulaması hata verdiğinde durum
      // 'merging'de takılı kalmamalı (indirme ne duraklatılabilir ne silinebilirdi).
      if (epoch === this._epoch && (this.status === 'downloading' || this.status === 'merging')) {
        this.status = 'error';
        // Birden çok adrese (IPv4+IPv6) bağlanamayınca Node'un hatası boş metinlidir
        this.errorMsg = err.message || err.code || 'Network error';
        this.stopSpeedTracker();
        this.abortRequests(); // diğer parçaların bağlantıları boşa açık kalmasın
        this.emit('error', { id: this.id, error: this.errorMsg });
      }
    }
  }

  abortRequests() {
    const list = this.activeRequests;
    this.activeRequests = [];
    list.forEach((ctl) => { try { ctl.destroy(); } catch (e) { /* istek zaten kapalı */ } });
  }

  // Açık parça yazıcıları kapanana kadar bekler (normalde birkaç ms).
  async writersSettled(timeoutMs = 15000) {
    if (this._writers.size === 0) return;
    let timer;
    const timeout = new Promise((_, reject) => {
      timer = setTimeout(() => reject(new Error('Disk is not responding (previous write still pending)')), timeoutMs);
    });
    try {
      await Promise.race([Promise.all([...this._writers]), timeout]);
    } finally {
      clearTimeout(timer);
    }
  }

  // Parçaları bağlantı havuzuyla indirir. Bazı sunucular IP başına bağlantı sayısını
  // sınırlar (ör. 8 isteğin 6'sına 429). Eskiden reddedilen TEK parça, diğerleri
  // sorunsuz inerken bile tüm indirmeyi ~30 sn'de hataya düşürüyordu (GitHub #2).
  // Artık reddedilen parça kuyruğa döner ve havuz, sunucunun kabul ettiği sayıya
  // küçülür. Her küçülme sınırı azalttığı için döngü sonludur: tek bağlantı da
  // reddedilirse normal yeniden deneme / hata yolu çalışır.
  runSegments(epoch) {
    const queue = this.segments.filter((s) => !s.completed);
    // Öğrenilen sınır kısa süre hatırlanır: geçici bir yoğunluk (503) indirmeyi
    // uygulama kapanana dek tek bağlantıya mahkûm etmesin.
    const known = this._connLimitAt && Date.now() - this._connLimitAt < CONN_LIMIT_TTL ? this._connLimit : 0;
    let limit = Math.max(1, Math.min(queue.length, known || queue.length));
    let active = 0;
    return new Promise((resolve, reject) => {
      let finished = false;
      const finish = (fn, value) => {
        if (finished) return;
        finished = true;
        fn(value);
      };
      const pump = () => {
        if (finished) return;
        if (epoch !== this._epoch || this.status !== 'downloading') return finish(resolve);
        if (queue.length === 0 && active === 0) return finish(resolve);
        while (active < limit && queue.length > 0) {
          const segment = queue.shift();
          active++;
          this.downloadSegment(segment, epoch, () => active > 1).then(() => {
            active--;
            pump();
          }, (err) => {
            active--;
            if (err && err.code === 'CONN_LIMIT') {
              limit = Math.max(1, Math.min(limit, active));
              this._connLimit = limit; // hemen duraklat/devam ettirde yeniden zorlama
              this._connLimitAt = Date.now();
              queue.unshift(segment);
              pump();
            } else {
              finish(reject, err);
            }
          });
        }
      };
      pump();
    });
  }

  // Retries a segment on network errors / premature stream close, resuming from
  // the bytes already written to disk (auto reconnect).
  async downloadSegment(segment, epoch, othersActive = () => false) {
    let lastError = null;
    let limitHits = 0;
    const maxRetries = maxSegmentRetries();
    const sizeOnDisk = () => {
      try { return fs.statSync(segment.tempFilePath).size; } catch (e) { return 0; }
    };
    let best = sizeOnDisk();

    for (let attempt = 0; attempt <= maxRetries; attempt++) {
      if (epoch !== this._epoch || this.status !== 'downloading') return;
      if (segment.completed) return;

      try {
        await this.attemptSegment(segment, epoch);

        // Verify completeness: a stream can end early without an error
        if (segment.total > 0 && segment.downloaded < segment.total) {
          throw new Error('Connection closed early (incomplete data)');
        }
        segment.completed = true;
        return;
      } catch (err) {
        lastError = err;
        if (epoch !== this._epoch || this.status !== 'downloading') return; // paused/cancelled: not an error

        // Yeniden denemenin faydası yok — sunucu aralık desteklemiyor.
        // start() bunu yakalayıp tek parçalı indirmeye düşecek.
        if (err && err.code === 'RANGE_NOT_HONORED') throw err;

        // Bağlantı koptu ama arada veri indi: hat çalışıyor, deneme hakkını yenile.
        // Eskiden hak parçanın TÜM ömrü boyunca sayılıyordu; bağlantıyı belli
        // aralıkla kesen sunucularda büyük dosyalar hiçbir zaman bitemiyordu.
        const size = sizeOnDisk();
        if (size - best >= MIN_PROGRESS_BYTES) {
          best = size;
          attempt = 0;
          limitHits = 0;
        }

        const refused = err && (err.statusCode === 429 || err.statusCode === 503);
        // Diğer bağlantılar çalışırken reddedildik: bir kez kısa bekle (yeni biten
        // parçanın bağlantısı sunucuda henüz kapanmamış olabilir), sonra yeri bırak.
        if (refused && othersActive()) {
          if (++limitHits > 1) throw Object.assign(err, { code: 'CONN_LIMIT' });
          await new Promise((r) => setTimeout(r, 1000));
          attempt--; // deneme hakkından düşme
          continue;
        }

        if (attempt < maxRetries) {
          // 429/503'te sunucunun istediği kadar (yoksa daha uzun) bekle: 5s,10s,20s,40s,60s
          const waitMs = refused
            ? Math.min(120000, Math.max(err.retryAfterMs || 0, Math.min(60000, 5000 * Math.pow(2, attempt))))
            : Math.min(15000, 1000 * Math.pow(2, attempt)); // 1s,2s,4s,8s,15s
          this.emit('retry', { id: this.id, segmentId: segment.id, attempt: attempt + 1, error: err.message });
          await new Promise((r) => setTimeout(r, waitMs));
        }
      }
    }

    // Bu parça tükendi ama diğerleri hâlâ iniyor: fazla bağlantıyı 429 yerine
    // kopararak reddeden sunucular için de tüm indirmeyi düşürme, yeri bırak.
    if (lastError && isOverloadError(lastError) && othersActive()) {
      throw Object.assign(lastError, { code: 'CONN_LIMIT' });
    }
    throw lastError || new Error('Could not download segment');
  }

  async attemptSegment(segment, epoch) {
    // Always resume from what is actually on disk
    let onDisk = 0;
    try { onDisk = fs.statSync(segment.tempFilePath).size; } catch (e) { onDisk = 0; }
    if (segment.total > 0 && onDisk > segment.total) { // bkz. constructor: fazlalık = karışmış veri
      try { fs.truncateSync(segment.tempFilePath, 0); } catch (e) { throw new Error(`Could not reset part file: ${e.message}`); }
      onDisk = 0;
    }
    segment.downloaded = onDisk;

    // Toplam sayacı parçalardan YENİDEN türet. Eskiden `downloadedBytes` yalnız
    // artıyordu; yeniden denemede parça sayacı diskten geri sarılınca toplam
    // şişip ilerleme %100'ü aşıyor, ETA saçmalıyordu.
    this.downloadedBytes = this.sumSegmentBytes();

    const segmentStart = segment.startByte + segment.downloaded;
    const segmentEnd = segment.endByte;

    if (segment.total > 0 && segment.downloaded >= segment.total) {
      segment.completed = true;
      return;
    }
    if (segmentStart > segmentEnd && segment.total > 0) {
      segment.completed = true;
      return;
    }

    const headers = this.buildHeaders();
    if (this.totalSize > 0 && this.segments.length > 1) {
      headers.Range = `bytes=${segmentStart}-${segmentEnd}`;
    } else if (segment.downloaded > 0) {
      headers.Range = `bytes=${segmentStart}-`; // single-segment resume
    }

    const controller = { destroy: () => { /* istek henüz kurulmadı */ } };
    this.activeRequests.push(controller);

    let res;
    let finalUrl;
    try {
      // 302/301 zincirlerini takip eder: eskiden yönlendirilen her link
      // "Server responded with status code 302" ile başarısız oluyordu.
      ({ res, finalUrl } = await requestFollowingRedirects(this.resolvedUrl || this.url, {
        method: 'GET',
        headers,
        agentFactory: (u) => proxyAgent(u),
        authFor: (u) => authHeaderFor(u),
        timeoutMs: connectionTimeoutMs(),
        isPaused: isHeld, // hız sınırı/disk beklerken okunmayan akış "zaman aşımı" değildir
        controller
      }));
    } finally {
      // Bu istek artık ya akıyor ya da başarısız; listeyi büyütmeye devam etme
      const idx = this.activeRequests.indexOf(controller);
      if (idx !== -1 && !res) this.activeRequests.splice(idx, 1);
    }

    if (this.resolvedUrl !== finalUrl && finalUrl !== this.url) this.resolvedUrl = finalUrl;

    if (res.statusCode !== 200 && res.statusCode !== 206) {
      const idx = this.activeRequests.indexOf(controller);
      if (idx !== -1) this.activeRequests.splice(idx, 1);
      res.on('error', () => {});
      res.resume();
      if (res.statusCode === 403 || res.statusCode === 410) {
        this.emit('link-expired', { id: this.id, referer: this.headers?.Referer || this.headers?.referer || this.referer });
      }
      throw Object.assign(new Error(`Server responded with status code ${res.statusCode}`), {
        statusCode: res.statusCode,
        retryAfterMs: parseRetryAfterMs(res.headers['retry-after'])
      });
    }

    // Sunucu Range istediğimiz halde 206 yerine 200 döndüyse aralığı YOK SAYMIŞ
    // ve tüm dosyayı gönderiyor demektir. Çok parçalı indirmede her segment
    // dosyanın tamamını yazar → birleştirme bozuk dosya üretir. (Accept-Ranges
    // başlığı yalan söyleyen sunucular yaygındır.) Tek parçaya düşerek kurtar.
    if (headers.Range && res.statusCode === 200 && this.segments.length > 1) {
      res.destroy();
      const err = new Error('Server ignored Range request');
      err.code = 'RANGE_NOT_HONORED';
      throw err;
    }

    // TEK parçalı devam ettirmede de aynı yalan olur: `bytes=N-` isteğine 200 +
    // tüm gövde dönerse append modu dosyayı [0..N]+[0..total] yapar; kırpma
    // boyutu tutturduğu için indirme "tamamlandı" görünürdü (sessiz bozulma).
    // Diskteki parçayı sıfırla ve baştan yaz.
    if (headers.Range && res.statusCode === 200 && segment.downloaded > 0) {
      try { fs.truncateSync(segment.tempFilePath, 0); } catch (e) { /* dosya yok */ }
      segment.downloaded = 0;
      this.downloadedBytes = this.sumSegmentBytes();
    }

    await new Promise((resolve, reject) => {
      const writeStream = fs.createWriteStream(segment.tempFilePath, {
        flags: segment.downloaded > 0 ? 'a' : 'w'
      });
      let writeError = null;
      const closed = new Promise((done) => writeStream.once('close', done));
      this._writers.add(closed);
      closed.then(() => this._writers.delete(closed));

      GLOBAL_LIMITER.add(res);
      this._limiter.add(res);

      // Sonuç ancak dosya GERÇEKTEN kapanınca bildirilir: yeniden deneme veya
      // yeniden başlatma, kaldığı yeri diskteki boyuttan okuduğu için yarım kalmış
      // bir yazma parçayı kaydırırdı. İnen veri de atılmaz, diske yazılır.
      let settled = false;
      const settle = (err) => {
        if (settled) return;
        settled = true;
        GLOBAL_LIMITER.remove(res);
        this._limiter.remove(res);
        HOLDS.delete(res);
        const idx = this.activeRequests.indexOf(controller);
        if (idx !== -1) this.activeRequests.splice(idx, 1);
        closed.then(() => {
          const failure = err || writeError;
          if (failure) reject(failure); else resolve();
        });
        if (!writeStream.destroyed) writeStream.end();
        if (err) controller.destroy();
      };

      res.on('data', (chunk) => {
        if (settled) return;
        if (epoch !== this._epoch || this.status !== 'downloading') {
          settle(new Error('Download stopped')); // hata değil: downloadSegment kuşak kontrolünden döner
          return;
        }

        // Bazı sunucular `Range: bytes=a-b` isteğinin BİTİŞİNİ yok sayıp dosyanın
        // sonuna kadar gönderir. Fazlasını yazarsak segment taşar ve birleştirme
        // bozuk dosya üretir — istenen bayttan sonrasını kırp ve bağlantıyı kapat.
        let data = chunk;
        let reachedEnd = false;
        if (segment.total > 0 && segment.downloaded + data.length >= segment.total) {
          data = data.subarray(0, segment.total - segment.downloaded);
          reachedEnd = true;
        }

        segment.downloaded += data.length;
        this.downloadedBytes += data.length;

        // GERİ BASINÇ: disk ağdan yavaşsa (USB/ağ sürücüsü, antivirüs taraması,
        // 8 paralel bağlantı) `write()` false döner. Eskiden dönüş değeri yok
        // sayıldığı için yazma kuyruğu bellekte yüzlerce MB'a çıkabiliyordu.
        if (data.length > 0 && !writeStream.write(data)) {
          hold(res, 'disk');
          writeStream.once('drain', () => unhold(res, 'disk'));
        }

        GLOBAL_LIMITER.consume(data.length, res);
        this._limiter.consume(data.length, res);

        // Segment doldu: sunucu göndermeye devam etse de bağlantıyı bırak
        if (reachedEnd) {
          settle();
          controller.destroy();
        }
      });

      res.on('end', () => settle());
      res.on('aborted', () => settle(new Error('Connection lost (aborted)')));
      res.on('error', (err) => settle(err));
      res.on('close', () => settle(new Error('Connection lost (closed)')));
      writeStream.on('error', (err) => { writeError = err; settle(err); });
    });
  }

  async mergeSegments() {
    const epoch = this._epoch;
    this.status = 'merging';
    this.emit('status-change', { id: this.id, status: 'merging' });

    // Önce GEÇİCİ nihai dosyaya yaz, checksum'ı orada hesapla; ancak her şey
    // yolundaysa savePath'e taşı. Eskiden doğrudan savePath'e yazılıyordu:
    // hata/duraklatma yarım dosya bırakıyor, yeniden indirmede eski dosya da
    // kayboluyordu.
    const tmpFinal = `${this.savePath}.ddm-merge-${process.pid}-${Date.now()}.tmp`;
    const finalStream = fs.createWriteStream(tmpFinal);
    let mergedBytes = 0;

    // pipe() yazma tarafı hatalarını iletmez; dinleyici döngüden ÖNCE takılmalı.
    let writeErr = null;
    finalStream.on('error', (e) => { writeErr = e || new Error('Write failed'); });

    const discardTemp = () => {
      try { if (fs.existsSync(tmpFinal)) fs.unlinkSync(tmpFinal); } catch (e) { /* zaten yok */ }
    };

    try {
      // Segmentleri sırayla stream ile birleştir (belleğe tümünü okumadan)
      for (const segment of this.segments) {
        if (epoch !== this._epoch || this.status === 'canceled') {
          throw new Error('Merge canceled');
        }
        if (writeErr) throw writeErr;
        if (!fs.existsSync(segment.tempFilePath)) {
          throw new Error(`Missing segment file (part ${segment.id})`);
        }
        await new Promise((resolve, reject) => {
          const readStream = fs.createReadStream(segment.tempFilePath);
          readStream.on('data', (chunk) => { mergedBytes += chunk.length; });
          readStream.on('error', reject);
          readStream.on('end', () => (writeErr ? reject(writeErr) : resolve()));
          readStream.pipe(finalStream, { end: false });
        });
      }

      // Yazma tamamlanana kadar bekle (hata gelirse 'finish' hiç gelmez — reject şart)
      await new Promise((resolve, reject) => {
        if (writeErr) return reject(writeErr);
        finalStream.once('error', reject);
        finalStream.on('finish', () => (writeErr ? reject(writeErr) : resolve()));
        finalStream.end();
      });
    } catch (err) {
      try { finalStream.destroy(); } catch (e) { /* zaten kapalı */ }
      discardTemp();
      throw err;
    }

    // Boyut doğrulaması: eksik/bozuk birleştirmeyi "tamamlandı" diye işaretleme
    if (this.totalSize > 0 && mergedBytes !== this.totalSize) {
      discardTemp();
      throw new Error(`Merged size mismatch (${mergedBytes}/${this.totalSize})`);
    }

    if (epoch !== this._epoch || this.status !== 'merging') {
      discardTemp();
      return;
    }

    // Checksum geçici dosya üzerinde hesaplanır; nihai dosya henüz değişmedi.
    let checksum = 'N/A';
    try {
      checksum = await this.calculateFileChecksum(tmpFinal);
    } catch (e) {
      checksum = 'N/A';
    }

    // Checksum sürerken duraklatıldı/iptal edildiyse durumu 'completed'a EZME.
    // Geçici nihai dosya atılır; parçalar ve varsa eski gerçek dosya yerinde kalır.
    if (epoch !== this._epoch || this.status !== 'merging') {
      discardTemp();
      return;
    }

    // Nihai dosyayı yerleştir: eski dosya varsa önce yedeğe al (Windows'ta rename
    // mevcut hedefin üzerine yazmaz). Blok tamamen senkrondur; araya pause girmez.
    let backupPath = null;
    try {
      if (fs.existsSync(this.savePath)) {
        backupPath = `${this.savePath}.ddm-old-${Date.now()}`;
        fs.renameSync(this.savePath, backupPath);
      }
      try {
        fs.renameSync(tmpFinal, this.savePath);
      } catch (err) {
        if (backupPath) { try { fs.renameSync(backupPath, this.savePath); } catch (e) {} }
        throw err;
      }
      if (backupPath) { try { fs.unlinkSync(backupPath); } catch (e) {} }
    } catch (err) {
      discardTemp();
      throw new Error(`Could not finalize download: ${err.message}`);
    }

    // Clean up temporary segment files (yalnız başarılı yerleştirmeden sonra).
    try {
      if (fs.existsSync(this.tempDir)) {
        fs.rmSync(this.tempDir, { recursive: true, force: true });
      }
    } catch (e) {
      console.error('Failed to cleanup temp dir:', e.message);
    }

    this.checksum = checksum;
    this.status = 'completed';
    this._ownsSavePath = true;
    this.percent = 100;
    if (this.totalSize > 0) {
      this.downloadedBytes = this.totalSize;
    } else if (this.savePath && fs.existsSync(this.savePath)) {
      const sz = fs.statSync(this.savePath).size;
      this.totalSize = sz;
      this.downloadedBytes = sz;
    }
    this.speed = 0;
    this.eta = 0;
    this.stopSpeedTracker();
    this.emit('progress', {
      id: this.id,
      downloadedBytes: this.downloadedBytes,
      totalSize: this.totalSize,
      speed: 0,
      eta: 0,
      percent: 100,
      segments: this.segments
    });
    this.emit('completed', { id: this.id, savePath: this.savePath, checksum: this.checksum });
  }

  calculateFileChecksum(filePath) {
    return new Promise((resolve) => {
      const hash = crypto.createHash('sha256');
      const stream = fs.createReadStream(filePath);
      stream.on('data', (data) => hash.update(data));
      stream.on('end', () => resolve(hash.digest('hex')));
      stream.on('error', () => resolve('N/A'));
    });
  }

  pause() {
    if (this.status !== 'downloading' && this.status !== 'queued' && this.status !== 'merging') return;
    this._epoch++; // uçuştaki çalışmayı geçersiz kıl (bkz. start())
    this.status = 'paused';
    this.speed = 0;
    this.eta = 0;

    this.abortRequests();
    this.stopSpeedTracker();

    this.emit('status-change', { id: this.id, status: this.status });
  }

  cancel() {
    if (this.status === 'completed') return;
    this._epoch++; // uçuştaki çalışmayı geçersiz kıl (bkz. start())
    this.status = 'canceled';
    this.speed = 0;
    this.eta = 0;

    this.abortRequests();
    this.stopSpeedTracker();

    this.emit('status-change', { id: this.id, status: this.status });
  }

  cleanup() {
    this.cancel();
    if (this.tempDir && fs.existsSync(this.tempDir)) {
      try {
        fs.rmSync(this.tempDir, { recursive: true, force: true });
      } catch (e) {
        console.error('Failed to remove temp dir:', e.message);
      }
    }
    // Kapanmakta olan yazıcılar klasörü geri oluşturmuş/kilitlemiş olabilir
    if (this._writers.size > 0) {
      this.writersSettled().catch(() => {}).then(() => {
        try { fs.rmSync(this.tempDir, { recursive: true, force: true }); } catch (e) { /* bir sonraki temizlikte */ }
      });
    }
    if (this._ownsSavePath && this.status !== 'completed' && this.savePath && fs.existsSync(this.savePath)) {
      try {
        fs.unlinkSync(this.savePath);
      } catch (e) {
        console.error('Failed to remove partial file:', e.message);
      }
    }
  }

  startSpeedTracker() {
    this.lastDownloadedBytes = this.downloadedBytes;
    this.lastSpeedCheck = Date.now();
    this.stopSpeedTracker(); // çift zamanlayıcı bırakma (yeniden başlatmada)

    this.intervalTimer = setInterval(() => {
      if (this.status !== 'downloading') return;

      const now = Date.now();
      const timeDiff = (now - this.lastSpeedCheck) / 1000;
      const bytesDiff = this.downloadedBytes - this.lastDownloadedBytes;

      if (timeDiff > 0) {
        this.speed = Math.max(0, Math.round(bytesDiff / timeDiff)); // Bytes per sec

        const remainingBytes = Math.max(0, this.totalSize - this.downloadedBytes);
        this.eta = this.speed > 0 ? Math.round(remainingBytes / this.speed) : 0;
      }

      this.lastDownloadedBytes = this.downloadedBytes;
      this.lastSpeedCheck = now;

      // Toplam boyut biliniyorsa sayaç onu aşamaz (yeniden deneme sapması)
      const reported = this.totalSize > 0
        ? Math.min(this.downloadedBytes, this.totalSize)
        : this.downloadedBytes;

      this.emit('progress', {
        id: this.id,
        downloadedBytes: reported,
        totalSize: this.totalSize,
        speed: this.speed,
        eta: this.eta,
        segments: this.segments.map((s) => ({
          id: s.id,
          downloaded: s.downloaded,
          total: s.total,
          percent: s.total > 0 ? Math.round((s.downloaded / s.total) * 100) : 0,
          completed: Boolean(s.completed)
        }))
      });
    }, 250);
  }

  stopSpeedTracker() {
    if (this.intervalTimer) {
      clearInterval(this.intervalTimer);
      this.intervalTimer = null;
    }
  }

  getEffectiveSpeedLimitKbps() {
    if (this.speedLimitKbps > 0) return this.speedLimitKbps;
    if (this.queueId) {
      try {
        const q = storageService.getQueues().find((x) => x.id === this.queueId);
        if (q && q.speedLimitKbps > 0) return q.speedLimitKbps;
      } catch (e) {}
    }
    return 0;
  }

  setSpeedLimit(kbps) {
    this.speedLimitKbps = Math.max(0, parseInt(kbps, 10) || 0);
    this._limiter.reset(); // yeni sınır hemen uygulansın
    this.emit('meta');
  }

  /**
   * @param {object} opts
   *   - secrets: true ise tarayıcı oturum başlıkları (çerezler) da eklenir.
   *     YALNIZCA diske kayıt (QueueManager.saveState) için kullanılır; API ve
   *     WebSocket yanıtlarında ASLA gönderilmez — eski davranışta `/api/downloads`
   *     kullanıcının başka sitelerdeki çerezlerini dışarı sızdırıyordu.
   */
  toSnapshot(opts = {}) {
    const snap = {
      id: this.id,
      url: this.url,
      filename: this.filename,
      saveDir: this.saveDir,
      savePath: this.savePath,
      category: storageService.getCategoryForFilename(this.filename),
      referer: this.referer || (this.headers && (this.headers.Referer || this.headers.referer)) || null,
      totalSize: this.totalSize,
      downloadedBytes: this.totalSize > 0 ? Math.min(this.downloadedBytes, this.totalSize) : this.downloadedBytes,
      status: this.status,
      speed: this.speed,
      eta: this.eta,
      segmentsCount: this.segmentsCount,
      checksum: this.checksum,
      priority: this.priority,
      queueId: this.queueId || 'main',
      speedLimitKbps: this.speedLimitKbps || 0,
      // Arayüzdeki "Özellikler" penceresi hata sebebini gösterebilsin
      // (VideoDownloader zaten gönderiyordu, dosya motoru göndermiyordu).
      errorMsg: this.errorMsg || undefined,
      errorKind: this.status === 'error' ? classifyError(this.errorMsg) : null,
      retryAt: this.retryAt || null, // otomatik yeniden deneme zamanı (QueueManager)
      // Alan her zaman boolean gönderilir: onay sonrası yayınlanan tam anlık
      // görüntüde alan hiç yoksa istemci eski `preflight: true` değerini korur
      // ve indirme ana listede kalıcı olarak gizli kalırdı.
      preflight: Boolean(this.preflight),
      virusAlert: Boolean(this.virusAlert),
      segments: this.segments.map((s) => ({
        id: s.id,
        startByte: s.startByte,
        endByte: s.endByte,
        downloaded: s.downloaded,
        total: s.total,
        completed: s.completed,
        tempFilePath: s.tempFilePath // required to resume after an app restart
      }))
    };

    if (opts.secrets) {
      // Kalıcı kayıt: uygulama yeniden başladığında oturum korumalı linkler
      // kaldığı yerden devam edebilsin diye başlıklar ve çözülen adres saklanır.
      // Biten indirmede oturum çerezlerine gerek kalmaz: diskte düz metin tutma.
      snap.headers = this.status === 'completed' ? withoutCredentials(this.headers) : this.headers;
      snap.resolvedUrl = this.resolvedUrl || undefined;
      // Kullanıcı durdurmadan yarım kaldı: sonraki açılışta kendiliğinden sürsün
      snap.interrupted = this.interrupted || Boolean(this.retryAt) || undefined;
    }

    return snap;
  }
}
