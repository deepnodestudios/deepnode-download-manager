// DeepNode Download Manager - content script (corner download button + grabber)
// (strings.js ve ui.js bu dosyadan önce yüklenir: DN_I18N, dnResolveLang, dnIsSiteBlocked, dnEl, dnIcon)

let showButton = true;

// Eklenti yenilendiğinde/güncellendiğinde, o an açık sekmelerde çalışan bu content
// script "yetim" (orphaned) kalır: chrome.runtime.id undefined olur ve chrome.storage/
// runtime çağrıları "Cannot read properties of undefined" / "Extension context
// invalidated" hatası verir. Bağlam geçersizse API'lere hiç dokunmayalım.
function dnCtxValid() {
  try { return !!(chrome.runtime && chrome.runtime.id); } catch (e) { return false; }
}

// Yetim script'te chrome.runtime.sendMessage SENKRON "Extension context invalidated"
// fırlatır (storage guard'ları bunu kapsamıyordu). Tüm mesajlar bu sarmalayıcıdan
// geçer; bağlam geçersiz/hata varsa callback null alır (lastError burada tüketilir).
function dnSendMessage(msg, cb) {
  if (!dnCtxValid()) { if (cb) cb(null); return; }
  const send = (attempt) => {
    try {
      // Her zaman callback ver: aksi halde SW uykudayken Chrome
      // "Unchecked runtime.lastError: Receiving end does not exist" yazar.
      chrome.runtime.sendMessage(msg, (resp) => {
        const err = chrome.runtime.lastError;
        if (err && attempt < 1 && /Receiving end does not exist/i.test(String(err.message || ''))) {
          setTimeout(() => send(attempt + 1), 150);
          return;
        }
        if (cb) cb(err ? null : (resp || null));
      });
    } catch (e) { if (cb) cb(null); }
  };
  send(0);
}

function dnKeepAlive(name) {
  try {
    const port = chrome.runtime.connect({ name });
    if (port && port.onDisconnect) {
      port.onDisconnect.addListener(() => { void chrome.runtime.lastError; });
    }
    return port;
  } catch (e) { return null; }
}

// ---- Dil: uygulama ayarı ('auto'|'tr'|'en') → yoksa tarayıcı dili ----
function refreshLang() {
  let ui = 'en';
  try { ui = chrome.i18n.getUILanguage(); } catch (e) { /* ignore */ }
  if (!dnCtxValid()) return;
  chrome.storage.local.get({ appLanguage: 'auto' }, (v) => {
    DN_I18N.setLang(dnResolveLang(v.appLanguage, ui));
    applyButtonText();
  });
}

// ---- Site engelleme: kullanıcı "bu sitede çalışma" dediyse tamamen sus ----
let siteBlocked = false;
function refreshSiteBlocked(cb) {
  if (!dnCtxValid()) return;
  chrome.storage.local.get({ disabledSites: [] }, (v) => {
    siteBlocked = dnIsSiteBlocked(location.hostname, v.disabledSites);
    if (siteBlocked) {
      hide();
      closePanel();
      closeQualityMenu();
    }
    if (cb) cb();
  });
}

let customBtnOffset = null;
if (dnCtxValid()) {
  chrome.storage.local.get({ enabled: true, showButton: true, customBtnOffset: null }, (v) => {
    showButton = v.enabled && v.showButton;
    if (v.customBtnOffset && typeof v.customBtnOffset === 'object') {
      if (typeof v.customBtnOffset.offsetX === 'number' && typeof v.customBtnOffset.offsetY === 'number') {
        customBtnOffset = v.customBtnOffset;
      } else {
        // Eski relX/relY formatını temizle (sabit piksel yerine sağ-üst çapa bazlı ofset kullanılır)
        customBtnOffset = null;
        chrome.storage.local.remove('customBtnOffset');
      }
    }
  });
}
refreshLang();
refreshSiteBlocked();
chrome.storage.onChanged.addListener((changes, area) => {
  if (area !== 'local') return;
  if (!dnCtxValid()) return;
  chrome.storage.local.get({ enabled: true, showButton: true }, (v) => {
    const on = v.enabled && v.showButton;
    // Pencereden yeniden açmak, sayfada gizlenmiş düğmeyi de geri getirir
    if (on && !showButton) dismissed = false;
    if (!on) hide();
    showButton = on;
  });
  if (changes.appLanguage) refreshLang();
  if (changes.disabledSites) refreshSiteBlocked();
  if (changes.customBtnOffset) {
    const nv = changes.customBtnOffset.newValue;
    if (nv && typeof nv.offsetX === 'number' && typeof nv.offsetY === 'number') {
      customBtnOffset = nv;
    } else {
      customBtnOffset = null;
    }
    if (current) place(current);
  }
});

// ---- Üzerine gelinen ya da oynayan videonun köşesindeki düğme ----
const btn = dnEl('div', 'dn-ui dn-dl-btn', null, { role: 'button' });
document.documentElement.appendChild(btn);

function applyButtonText() {
  const hideLabel = DN_I18N.t('btn_hide');
  const close = dnEl('span', 'dn-close', dnIcon('x'), { role: 'button', title: hideLabel, 'aria-label': hideLabel });
  close.addEventListener('click', onCloseClick);
  btn.replaceChildren(dnEl('span', 'dn-ic', dnIcon('download')), dnEl('span', 'dn-txt', DN_I18N.t('btn_download')), close);
  btn.title = DN_I18N.t('btn_tip');
  btn.dir = DN_I18N.rtl ? 'rtl' : 'ltr';
  btn.setAttribute('aria-label', DN_I18N.t('ctx_link'));
}
applyButtonText();

// Medya elemanının (video/audio) sayfada gerçekten görünen sınır kutusunu (bounding rect) hesaplar.
// YouTube feed'i, kart önizlemeleri ve kapsayıcı overflow:hidden/clip kırpmalarını hesaplar.
// Ayrıca letterbox/pillarbox durumunda gerçek video içeriğinin sınırlarını tespit eder.
function getVisibleMediaRect(el) {
  if (!el || typeof el.getBoundingClientRect !== 'function') return null;
  const vr = el.getBoundingClientRect();
  let top = vr.top;
  let left = vr.left;
  let bottom = vr.bottom;
  let right = vr.right;

  // Ata elemanları gezerek kırpan kapsayıcıları tespit et ve sınırları daralt
  let p = el.parentElement || (el.parentNode && el.parentNode.host);
  while (p && p !== document.body && p !== document.documentElement) {
    let cs = null;
    try { cs = window.getComputedStyle(p); } catch (e) {}

    const hasOverflowClip = cs && (
      cs.overflow === 'hidden' || cs.overflow === 'clip' ||
      cs.overflowX === 'hidden' || cs.overflowX === 'clip' ||
      cs.overflowY === 'hidden' || cs.overflowY === 'clip' ||
      cs.overflow === 'auto' || cs.overflow === 'scroll' ||
      cs.overflowX === 'auto' || cs.overflowX === 'scroll' ||
      cs.overflowY === 'auto' || cs.overflowY === 'scroll'
    );

    const tag = (p.tagName || '').toUpperCase();
    const pid = p.id || '';
    const isKnownContainer = (
      tag === 'YTD-THUMBNAIL' ||
      tag === 'YTD-INLINE-PREVIEW-RENDERER' ||
      tag === 'YTD-VIDEO-PREVIEW' ||
      tag === 'YTD-PLAYER' ||
      tag === 'YTD-RICH-GRID-MEDIA' ||
      pid === 'inline-preview-player' ||
      pid === 'player-container' ||
      pid === 'movie_player' ||
      (p.classList && (
        p.classList.contains('html5-video-player') ||
        p.classList.contains('video-stream')
      )) ||
      (typeof p.getAttribute === 'function' && /video/i.test(p.getAttribute('data-testid') || ''))
    );

    if (hasOverflowClip || isKnownContainer) {
      const pr = p.getBoundingClientRect();
      if (pr.width > 20 && pr.height > 20) {
        top = Math.max(top, pr.top);
        left = Math.max(left, pr.left);
        bottom = Math.min(bottom, pr.bottom);
        right = Math.min(right, pr.right);
      }
    }
    p = p.parentElement || (p.parentNode && p.parentNode.host);
  }

  // object-fit: contain nedeniyle oluşan letterbox/pillarbox siyah bantlarını hesaba kat
  if (el.tagName === 'VIDEO' && el.videoWidth > 0 && el.videoHeight > 0) {
    let cs = null;
    try { cs = window.getComputedStyle(el); } catch (e) {}
    const fit = cs ? cs.objectFit : 'contain';
    if (fit === 'contain' || !fit || fit === 'scale-down') {
      const boxW = right - left;
      const boxH = bottom - top;
      if (boxW > 40 && boxH > 40) {
        const videoRatio = el.videoWidth / el.videoHeight;
        const boxRatio = boxW / boxH;
        // Kutu videodan belirgin şekilde daha genişse (sağ ve sol siyah bantlar - pillarbox)
        if (boxRatio > videoRatio * 1.08) {
          const contentW = boxH * videoRatio;
          const padX = (boxW - contentW) / 2;
          left += padX;
          right -= padX;
        }
        // Kutu videodan belirgin şekilde daha yüksekse (üst ve alt siyah bantlar - letterbox)
        else if (boxRatio < videoRatio * 0.92) {
          const contentH = boxW / videoRatio;
          const padY = (boxH - contentH) / 2;
          top += padY;
          bottom -= padY;
        }
      }
    }
  }

  const width = right - left;
  const height = bottom - top;
  if (width < 30 || height < 30) return null;

  return { top, left, bottom, right, width, height };
}

// ---- Sürüklenebilir Buton (Draggable Bar) ----
let isDragging = false;
let preventClick = false;
let dragStartX = 0;
let dragStartY = 0;
let initialLeft = 0;
let initialTop = 0;

btn.addEventListener('mousedown', (e) => {
  if (e.button !== 0) return;
  if (e.target.closest('.dn-close')) return;

  dragStartX = e.clientX;
  dragStartY = e.clientY;
  initialLeft = parseFloat(btn.style.left) || 0;
  initialTop = parseFloat(btn.style.top) || 0;
  isDragging = false;

  const onMouseMove = (ev) => {
    const dx = ev.clientX - dragStartX;
    const dy = ev.clientY - dragStartY;
    if (!isDragging && Math.hypot(dx, dy) > 3) {
      isDragging = true;
      btn.classList.add('dn-dragging');
    }
    if (isDragging) {
      ev.preventDefault();
      const btnW = btn.offsetWidth || 120;
      const btnH = btn.offsetHeight || 34;
      let minLeft = window.scrollX + 4;
      let maxLeft = window.scrollX + window.innerWidth - btnW - 4;
      let minTop = window.scrollY + 4;
      let maxTop = window.scrollY + window.innerHeight - btnH - 4;
      if (current) {
        const vr = getVisibleMediaRect(current);
        if (vr) {
          minLeft = window.scrollX + vr.left + 4;
          maxLeft = Math.max(minLeft, window.scrollX + vr.right - btnW - 4);
          minTop = window.scrollY + vr.top + 4;
          maxTop = Math.max(minTop, window.scrollY + vr.bottom - btnH - 4);
        }
      }
      btn.style.left = Math.max(minLeft, Math.min(maxLeft, initialLeft + dx)) + 'px';
      btn.style.top = Math.max(minTop, Math.min(maxTop, initialTop + dy)) + 'px';
    }
  };

  const onMouseUp = () => {
    window.removeEventListener('mousemove', onMouseMove, true);
    window.removeEventListener('mouseup', onMouseUp, true);

    if (isDragging) {
      btn.classList.remove('dn-dragging');
      preventClick = true;
      setTimeout(() => { preventClick = false; isDragging = false; }, 120);

      if (current) {
        const vr = getVisibleMediaRect(current);
        if (vr) {
          const btnW = btn.offsetWidth || 120;
          const defaultLeft = window.scrollX + vr.right - btnW - 8;
          const defaultTop = window.scrollY + vr.top + 8;
          const currentLeft = parseFloat(btn.style.left) || defaultLeft;
          const currentTop = parseFloat(btn.style.top) || defaultTop;
          customBtnOffset = {
            offsetX: Math.round(currentLeft - defaultLeft),
            offsetY: Math.round(currentTop - defaultTop)
          };
          if (dnCtxValid()) {
            chrome.storage.local.set({ customBtnOffset });
          }
        }
      }
    }
  };

  window.addEventListener('mousemove', onMouseMove, true);
  window.addEventListener('mouseup', onMouseUp, true);
});

// Çift tıklayınca konumu varsayılana sıfırla
btn.addEventListener('dblclick', (e) => {
  if (e.target.closest('.dn-close')) return;
  e.preventDefault();
  e.stopPropagation();
  customBtnOffset = null;
  if (dnCtxValid()) {
    chrome.storage.local.remove('customBtnOffset');
  }
  if (current) place(current);
  toast(DN_I18N.t('toast_moved_back'), true);
});

// User can temporarily dismiss the button via the corner X. It stays hidden on
// this page; it comes back on SPA/page navigation or when the popup toggle is
// switched back on.
let dismissed = false;
let dismissedHref = '';
function onCloseClick(e) {
  e.preventDefault();
  e.stopPropagation();
  dismissed = true;
  dismissedHref = location.href;
  hide();
  toast(DN_I18N.t('toast_hidden'), true);
}
function maybeRestoreButton() {
  if (dismissed && location.href !== dismissedHref) dismissed = false;
}

let current = null;
let hideTimer = null;

function isMedia(el) {
  if (!el || !el.tagName) return false;
  const t = el.tagName;
  if (t === 'VIDEO' || t === 'AUDIO') return true;
  return false;
}

// Report modifier-key state so the background can skip capture while the user
// holds the configured "bypass" key (hold-to-not-capture).
function reportMods(e) {
  try {
    dnSendMessage({ type: 'DN_MODS', ev: e.type, mods: { Alt: e.altKey, Control: e.ctrlKey, Shift: e.shiftKey } });
  } catch (err) { /* ignore */ }
}
window.addEventListener('keydown', reportMods, true);
window.addEventListener('keyup', reportMods, true);
window.addEventListener('mousedown', reportMods, true);
window.addEventListener('blur', () => {
  try { dnSendMessage({ type: 'DN_MODS', mods: { Alt: false, Control: false, Shift: false } }); } catch (err) {}
});

// NOT: Atlama (bypass) tuşu kararı arka planda verilir (background.js, DN_MODS);
// bu betik yalnız tuş durumunu bildirir.


// Hover prefetch debounce: feed'de fare gezdirirken üzerinden geçilen HER video
// için anında format sorgusu gitmesin (backend'de her biri bir yt-dlp süreci).
// Yalnızca aynı videoda ~400ms kalınırsa ısıtma yapılır; cache zaten mükerrer
// sorguyu engelliyor, bu sadece "yoldan geçerken" ateşlemeyi keser.
let hoverPrefetchTimer = null;
let hoverPrefetchCtx = null;

function place(el) {
  const r = getVisibleMediaRect(el);
  if (!r || r.bottom < 0 || r.top > window.innerHeight) { hide(); return; }

  const btnW = btn.offsetWidth || 120;
  const btnH = btn.offsetHeight || 34;

  // Varsayılan çapa: görünen video/medya alanının sağ-üst köşesi (8px boşluk)
  let targetLeft = window.scrollX + r.right - btnW - 8;
  let targetTop = window.scrollY + r.top + 8;

  if (customBtnOffset && typeof customBtnOffset.offsetX === 'number' && typeof customBtnOffset.offsetY === 'number') {
    targetLeft += customBtnOffset.offsetX;
    targetTop += customBtnOffset.offsetY;
  }

  // Sürükleme veya özel ofset olsa bile butonun görünen video alanından dışarı taşmasını engelle
  const minLeft = window.scrollX + r.left + 4;
  const maxLeft = Math.max(minLeft, window.scrollX + r.right - btnW - 4);
  const minTop = window.scrollY + r.top + 4;
  const maxTop = Math.max(minTop, window.scrollY + r.bottom - btnH - 4);

  btn.style.top = Math.max(minTop, Math.min(maxTop, targetTop)) + 'px';
  btn.style.left = Math.max(minLeft, Math.min(maxLeft, targetLeft)) + 'px';
  btn.style.display = 'flex';
  current = el;
  // Warm the formats cache for THIS video as soon as the button appears
  // (feed pages like Twitter/X/YouTube have per-item URLs different from location.href)
  const ctx = getVideoContextUrl(el);
  if (!(onVideoSite || (ctx && ctx !== location.href))) return;
  if (ctx === hoverPrefetchCtx) return; // bu video için zaten planlandı/ateşlendi
  clearTimeout(hoverPrefetchTimer);
  hoverPrefetchCtx = ctx;
  hoverPrefetchTimer = setTimeout(() => { fetchFormats(ctx, null); }, 400);
}

function hide() { btn.style.display = 'none'; current = null; }

// ---- Tam ekran: video tam ekrandayken düğme kontrolleri kapatmasın —
// gizle ve tam ekrandan çıkana kadar gösterme.
let inFullscreen = false;
function onFsChange() {
  inFullscreen = !!(document.fullscreenElement || document.webkitFullscreenElement);
  if (inFullscreen) { hide(); closeQualityMenu(); }
}
document.addEventListener('fullscreenchange', onFsChange, true);
document.addEventListener('webkitfullscreenchange', onFsChange, true);

let lastMove = 0;
document.addEventListener('mousemove', (e) => {
  if (!showButton || siteBlocked || inFullscreen || isDragging) return;
  maybeRestoreButton(); // SPA navigation (e.g. YouTube) brings the button back
  if (dismissed) return;
  const now = Date.now();
  if (now - lastMove < 100) return;
  lastMove = now;

  // Don't hide button if mouse is over the download button itself
  if (btn && btn.style.display !== 'none') {
    const br = btn.getBoundingClientRect();
    if (e.clientX >= br.left && e.clientX <= br.right && e.clientY >= br.top && e.clientY <= br.bottom) {
      return;
    }
  }

  // Find video/audio element under cursor using visible bounding box (bypasses pointer-events/overlays)
  const mediaEls = document.querySelectorAll('video, audio');
  let media = null;
  let smallestArea = Infinity;
  for (let i = 0; i < mediaEls.length; i++) {
    const el = mediaEls[i];
    const r = getVisibleMediaRect(el);
    if (!r) continue;
    if (r.width > 40 && r.height > 40 &&
        e.clientX >= r.left && e.clientX <= r.right &&
        e.clientY >= r.top && e.clientY <= r.bottom) {
      const area = r.width * r.height;
      if (area < smallestArea) {
        smallestArea = area;
        media = el;
      }
    }
  }

  if (media) {
    clearTimeout(hideTimer);
    place(media);
  } else if (current) {
    clearTimeout(hideTimer);
    hideTimer = setTimeout(hide, 300);
  }
}, true);

btn.addEventListener('mouseenter', () => clearTimeout(hideTimer));
btn.addEventListener('mouseleave', () => { hideTimer = setTimeout(hide, 400); });
window.addEventListener('scroll', () => { if (current) place(current); }, { passive: true });
window.addEventListener('resize', () => { if (current) place(current); }, { passive: true });

function mediaUrl(el) {
  let url = el.currentSrc || el.src || '';
  if ((!url || url.startsWith('blob:')) && (el.tagName === 'VIDEO' || el.tagName === 'AUDIO')) {
    const s = el.querySelector('source');
    if (s && s.src) url = s.src;
  }
  return url;
}

const VIDEO_SITE_RE = /(^|\.)(youtube\.com|youtu\.be|vimeo\.com|dailymotion\.com|twitch\.tv|tiktok\.com|instagram\.com|facebook\.com|fb\.watch|twitter\.com|x\.com|reddit\.com|soundcloud\.com|bilibili\.com|ok\.ru|vk\.com|pornhub\.com|phncdn\.com|xnxx\.com|xxnx\.com|xnxx-cdn\.com|xvideos\.com|xvideos-cdn\.com|eporner\.com|spankbang\.com|hqporner\.com|beeg\.com|youporn\.com|redtube\.com|tube8\.com|xhamster\.com|txxx\.com|drtuber\.com|rule34video\.com)$/i;
const onVideoSite = VIDEO_SITE_RE.test(location.hostname);

// HLS/DASH/HDS manifestleri (m3u8/mpd/f4m) siteden bağımsız olarak yt-dlp ile indirilir
function isManifestUrl(u) {
  return /\.(m3u8|mpd|f4m)(\?|$)/i.test(u || '');
}

// Otomatik format sorgusu yt-dlp'yi KULLANICI MAKİNESİNDE çalıştırır. Sayfa
// betikleri window.postMessage ile sahte bir `__dnHls` mesajı gönderebildiği
// için, iç ağ/loopback adreslerine istek attırılabilmesini (SSRF) engelle:
// yalnızca genel internete açık http(s) adresleri otomatik sorgulanır.
function isPrivateHost(hostname) {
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
    if (/^f[cd][0-9a-f]{2}:/.test(h)) return true;   // fc00::/7 (unique local)
    if (/^fe[89ab][0-9a-f]:/.test(h)) return true;   // fe80::/10 (link-local)
    const mapped = h.match(/^::ffff:(\d{1,3}(?:\.\d{1,3}){3})$/);
    if (mapped) return isPrivateHost(mapped[1]);
    // URL standardı IPv4-mapped adresi hex biçimine normalize eder:
    // [::ffff:127.0.0.1] -> [::ffff:7f00:1]
    const hexMapped = h.match(/^::ffff:([0-9a-f]{1,4}):([0-9a-f]{1,4})$/i);
    if (hexMapped) {
      const hi = parseInt(hexMapped[1], 16);
      const lo = parseInt(hexMapped[2], 16);
      return isPrivateHost(`${hi >> 8}.${hi & 255}.${lo >> 8}.${lo & 255}`);
    }
    return false;
  }
  return false;
}

function isFetchableUrl(u) {
  try {
    const url = new URL(u, location.href);
    if (!/^https?:$/.test(url.protocol)) return false;
    if (url.username || url.password) return false;
    return !isPrivateHost(url.hostname);
  } catch (e) {
    return false;
  }
}

// inject.js (MAIN world) sayfanın fetch/XHR çağrılarından yakaladığı manifest
// URL'lerini buraya postMessage eder. Bu, cross-origin iframe içinde de çalışır
// ve chrome.webRequest'e (MV3 worker uykusu) bağımlı değildir. inject.js yalnızca
// DOĞRULANMIŞ manifest gönderir (Content-Type mpegurl/dash), .txt gibi uzantısız
// olanlar dahil — bu yüzden dnSniffed girdileri doğrudan manifest kabul edilir.
const dnSniffed = [];
const dnMasters = []; // #EXT-X-STREAM-INF içeren (tüm kaliteleri barındıran) master'lar
window.addEventListener('message', (e) => {
  if (e.source !== window) return;
  const d = e.data;
  if (!(d && d.__dnHls && typeof d.url === 'string')) return;
  if (!isFetchableUrl(d.url)) return;
  if (!dnSniffed.includes(d.url)) {
    dnSniffed.unshift(d.url);
    if (dnSniffed.length > 100) dnSniffed.length = 100; // uzun oturumda sınırsız büyümesin
  }
  // Master tercih edilir: yt-dlp'ye master verirsek oynatıcıdaki tüm kaliteler gelir.
  if (d.master && !dnMasters.includes(d.url)) {
    dnMasters.unshift(d.url);
    if (dnMasters.length > 100) dnMasters.length = 100;
    // Kaliteleri ARKA PLANDA ısıt: kullanıcı düğmeye bastığında menü anında
    // hazır olsun (yt-dlp master+varyant probe gecikmesi tıklamadan ÖNCE yapılır).
    // Yalnızca arka planın ağ katmanında (webRequest) GERÇEKTEN görülen manifestler
    // için: sayfa betiklerinin uydurduğu URL'lerle otomatik istek başlatılamasın.
    dnSendMessage({ type: 'DN_VERIFY_MANIFEST', url: d.url }, (resp) => {
      if (resp && resp.ok && isFetchableUrl(d.url)) {
        try { fetchFormats(d.url, null, location.href); } catch (e) { /* ignore */ }
      }
    });
  }
}, false);

// ---- Format prefetch/cache (so the quality menu opens instantly) ----
const formatsCache = new Map();
function pageKey(u) {
  try {
    const url = new URL(u);
    if (/(^|\.)youtube\.com$/.test(url.hostname)) { const v = url.searchParams.get('v'); if (v) return 'yt:' + v; }
    if (url.hostname === 'youtu.be') return 'yt:' + url.pathname.slice(1);
    return url.origin + url.pathname;
  } catch (e) { return u; }
}
function isThinQualityList(data) {
  if (!data || data.error) return false;
  const hs = (data.heights && data.heights.length)
    ? data.heights
    : ((data.qualities || []).map((q) => q.height));
  const nums = (hs || []).map(Number).filter((n) => n > 0);
  if (!nums.length) return false;
  return Math.max(...nums) <= 360 && nums.length <= 1;
}

function fetchFormats(url, cb, referer) {
  if (!isFetchableUrl(url)) { if (cb) cb({ error: true }); return; }
  const key = pageKey(url);
  const c = formatsCache.get(key);
  const thin = c && c.data && isThinQualityList(c.data);
  if (c && c.data && !c.data.error && !(thin && !c.thinRetried)) { if (cb) cb(c.data); return; }
  if (c && c.pending) { if (cb) c.waiters.push(cb); return; }
  // Failure cooldown: don't hammer the app while it's closed (hover prefetch
  // would otherwise retry every mousemove); retry is allowed after 5s.
  if (c && c.data && c.data.error) {
    if (Date.now() - (c.failedAt || 0) < 5000) { if (cb) cb(c.data); return; }
    formatsCache.delete(key);
  }
  const retryThin = !!(thin && !c.thinRetried);
  if (thin) formatsCache.delete(key);
  const entry = { pending: true, data: null, failedAt: 0, waiters: cb ? [cb] : [], thinRetried: retryThin };
  // Sonsuz kaydırmalı SPA oturumlarında (YouTube) video başına bir girdi
  // birikiyordu — en eskisini atarak sınırla (Map ekleme sırasını korur).
  if (formatsCache.size >= 200) {
    const oldest = formatsCache.keys().next().value;
    if (oldest !== undefined) formatsCache.delete(oldest);
  }
  formatsCache.set(key, entry);
  let keepAlive = dnKeepAlive('dn-formats');
  dnSendMessage({ type: 'DN_GET_FORMATS', url, referer: referer || undefined }, (resp) => {
    try { if (keepAlive) keepAlive.disconnect(); } catch (e) { /* ignore */ }
    const data = resp || { error: true };
    entry.pending = false;
    entry.data = data;
    entry.waiters.forEach(w => w(data));
    entry.waiters = [];
    // Mark failures for retry (e.g. once the app is running)
    if (data.error) { entry.failedAt = Date.now(); lastPrefetchKey = null; hoverPrefetchCtx = null; }
  });
}

// Does this URL look like a dedicated video page? Lets us prefetch formats the
// moment the page loads, without waiting for a <video> element to appear.
function isVideoPageUrl(u) {
  try {
    const url = new URL(u);
    const h = url.hostname, p = url.pathname;
    if (/(^|\.)youtube\.com$/i.test(h)) return url.searchParams.has('v') || /^\/shorts\//.test(p);
    if (/^youtu\.be$/i.test(h)) return p.length > 1;
    if (/(^|\.)vimeo\.com$/i.test(h)) return /\/\d+/.test(p);
    if (/(^|\.)dailymotion\.com$/i.test(h)) return /^\/video\//.test(p);
    if (/(^|\.)twitch\.tv$/i.test(h)) return /^\/videos\//.test(p) || /\/clip\//.test(p);
    if (/(^|\.)tiktok\.com$/i.test(h)) return /\/video\//.test(p);
    if (/(^|\.)instagram\.com$/i.test(h)) return /^\/(reel|p|tv)\//.test(p);
    if (/(^|\.)(twitter\.com|x\.com)$/i.test(h)) return /\/status\/\d+/.test(p);
    if (/(^|\.)(facebook\.com|fb\.watch)$/i.test(h)) return /watch|\/videos\//i.test(u);
    if (/(^|\.)reddit\.com$/i.test(h)) return /\/comments\//.test(p);
    if (/(^|\.)(pornhub\.com|phncdn\.com|xnxx\.com|xxnx\.com|xnxx-cdn\.com|xvideos\.com|xvideos-cdn\.com|eporner\.com|spankbang\.com|hqporner\.com|beeg\.com|youporn\.com|redtube\.com|tube8\.com|xhamster\.com|txxx\.com|drtuber\.com|rule34video\.com)$/i.test(h)) return true;
    return false;
  } catch (e) { return false; }
}

// Warm the cache in the background as soon as the page loads (or a video is
// present/playing), so the download menu is ready before the user clicks.
let lastPrefetchKey = null;
function maybePrefetch() {
  if (!onVideoSite) return;
  if (!isVideoPageUrl(location.href) && !document.querySelector('video')) return;
  const key = pageKey(location.href);
  if (key === lastPrefetchKey) return;
  lastPrefetchKey = key;
  fetchFormats(location.href, null);
}
if (onVideoSite) {
  maybePrefetch();                                          // immediately on load
  window.addEventListener('yt-navigate-finish', maybePrefetch, true); // YouTube SPA nav (instant)
  document.addEventListener('play', (e) => {
    maybePrefetch();
    if (e.target && isMedia(e.target) && showButton && !siteBlocked && !inFullscreen && !dismissed) {
      const r = getVisibleMediaRect(e.target);
      if (r && r.width > 80 && r.height > 60) {
        place(e.target);
      }
    }
  }, true);
  setTimeout(maybePrefetch, 1500);
}

// YouTube watch URL'sini sadeleştir (?v=ID) — &list=/&pp= gibi playlist/izleme
// parametrelerini atar; yt-dlp'nin doğru tek videoyu çekmesini sağlar.
function ytCleanWatch(href) {
  try {
    const u = new URL(href, location.href);
    const v = u.searchParams.get('v');
    if (v) return 'https://www.youtube.com/watch?v=' + v;
    if (/^\/shorts\//.test(u.pathname)) return u.origin + u.pathname;
  } catch (e) { /* ignore */ }
  return href;
}

// Feed/liste/ana sayfa hover önizlemesi: oynayan önizleme <video>'sunun geometrik
// olarak üzerinde durduğu thumbnail linkinin (/watch?v=) URL'sini bul. Önizleme
// oynatıcısı çoğu zaman thumbnail item'ının DIŞINDA (ayrık) olduğundan, ata-arama
// yerine ekran konumu kesişimine bakarız.
function ytWatchUrlFromFeed(el) {
  try {
    const renderer = el.closest('ytd-rich-item-renderer, ytd-video-renderer, ytd-compact-video-renderer, ytd-grid-video-renderer, ytd-playlist-video-renderer, ytd-reel-item-renderer');
    if (renderer) {
      const a = renderer.querySelector('a#thumbnail[href*="watch?v="], a.yt-simple-endpoint[href*="watch?v="], a[href*="/shorts/"], a[href*="watch?v="]');
      if (a && a.href) return ytCleanWatch(a.href);
    }
    const r = getVisibleMediaRect(el) || el.getBoundingClientRect();
    const cx = r.left + r.width / 2, cy = r.top + r.height / 2;
    const links = document.querySelectorAll('a#thumbnail[href*="watch?v="], a[href*="/watch?v="], a[href*="/shorts/"]');
    let best = null, bestArea = Infinity;
    for (const a of links) {
      const ar = a.getBoundingClientRect();
      if (ar.width < 40 || ar.height < 40) continue;
      if (cx >= ar.left && cx <= ar.right && cy >= ar.top && cy <= ar.bottom) {
        const area = ar.width * ar.height;
        if (area < bestArea) { bestArea = area; best = a; }
      }
    }
    if (best && best.href) return ytCleanWatch(best.href);
  } catch (e) { /* ignore */ }
  return null;
}

// Site-bağımsız: video/önizleme başka bir sayfaya giden bir bağlantının (kart /
// thumbnail sarmalayıcısı) İÇİNDEYSE o permalinki kullan. Feed/liste görünümlü
// çoğu site (haber, sosyal, blog, film listeleri) videoyu böyle bir <a> ile sarar.
// Tek videolu sayfalarda oynatıcı böyle bir linkin içinde olmaz → null döner.
function genericContextUrl(el) {
  try {
    const a = el.closest('a[href]');
    if (!a) return null;
    const href = a.href;
    if (!href || !/^https?:/i.test(href)) return null;
    if (href.split('#')[0] === location.href.split('#')[0]) return null; // kendine link
    return href;
  } catch (e) { /* ignore */ }
  return null;
}

function getVideoContextUrl(el) {
  if (!el) return location.href;
  try {
    if (/(twitter\.com|x\.com)/i.test(location.hostname)) {
      const container = el.closest('article') || el.closest('[data-testid="tweet"]');
      if (container) {
        const link = container.querySelector('a[href*="/status/"]');
        if (link && link.href) return link.href;
      }
    }
    // YouTube: watch sayfasında location.href zaten doğru; ana sayfa/feed/abonelik
    // listelerinde hover önizlemesi tıklanınca hangi videonun izlendiğini konumdan bul.
    if (/(^|\.)youtube\.com$/i.test(location.hostname)) {
      const w = ytWatchUrlFromFeed(el);
      if (w) return w;
    }
    // Diğer TÜM siteler: video bir permalink linkinin içindeyse o sayfayı kullan.
    const g = genericContextUrl(el);
    if (g) return g;
  } catch (err) {}
  return location.href;
}

let clickTimer = null;
btn.addEventListener('click', (e) => {
  e.preventDefault();
  e.stopPropagation();
  clearTimeout(clickTimer);
  if (preventClick || isDragging || !current || e.detail > 1) return;
  // Taşınmış düğmeye çift tıklamak onu yerine koyar: indirmeden önce ikinci tıklama beklenir
  const media = current;
  if (customBtnOffset) clickTimer = setTimeout(() => downloadMedia(media), 260);
  else downloadMedia(media);
});

function downloadMedia(media) {
  const url = mediaUrl(media);
  const targetPageUrl = getVideoContextUrl(media);
  const isYouTubePage = /(^|\.)(youtube\.com|youtu\.be)$/i.test(location.hostname);

  // HLS master (tüm kaliteler) varsa onu kullan. Video sitelerinde eskiden
  // doğrudan sayfa URL'si gidiyordu; oynatıcı o an 360p media playlist
  // çektiyse menüde yalnız 360p kalıyordu. YouTube extractor'ı sayfa URL'si
  // ile daha iyi çalışır.
  if (!isYouTubePage && dnMasters[0] &&
      (media.tagName === 'VIDEO' || media.tagName === 'AUDIO' || !url || url.startsWith('blob:'))) {
    openQualityMenu(dnMasters[0], location.href);
    return;
  }

  // Known streaming site (YouTube, Twitter etc.): show a quality menu, then download chosen quality
  if (onVideoSite && (media.tagName === 'VIDEO' || !url || url.startsWith('blob:'))) {
    openQualityMenu(targetPageUrl);
    return;
  }

  // Herhangi bir sitede feed/liste: video başka bir sayfaya (permalink) giden bir
  // linkin içindeyse ve doğrudan dosya değilse, o sayfayı yt-dlp'ye gönder.
  if (targetPageUrl !== location.href &&
      (media.tagName === 'VIDEO' || media.tagName === 'AUDIO') &&
      (!url || url.startsWith('blob:'))) {
    openQualityMenu(targetPageUrl);
    return;
  }

  if (url && !url.startsWith('blob:')) {
    // Doğrudan m3u8/mpd kaynağı: kalite menüsüyle yt-dlp'ye gönder (Referer = sayfa)
    if (isManifestUrl(url)) {
      openQualityMenu(url, location.href);
      return;
    }
    dnRequest({ type: 'DN_DOWNLOAD', url, referer: location.href });
    return;
  }
  // blob/streaming video -> önce bu çerçevede yakalanan manifest (inject.js), sonra
  // arka plandaki sniff edilmiş akışlar (HER sitede çalışır, 16 site sınırı yok)
  const localManifest = dnMasters[0] || dnSniffed[0];
  if (localManifest) {
    openQualityMenu(localManifest, location.href);
    return;
  }
  dnSendMessage({ type: 'DN_GET_STREAMS' }, (resp) => {
    const streams = (resp && resp.streams) || [];
    const manifests = (resp && resp.manifests) || [];
    // Önce master (tüm kaliteler), sonra doğrulanmış manifest, sonra ilk akış
    const manifest = dnMasters[0] || manifests[0] || streams.find(isManifestUrl) || dnSniffed[0];
    if (manifest) {
      openQualityMenu(manifest, location.href);
      return;
    }
    if (streams.length) {
      dnRequest({ type: 'DN_DOWNLOAD', url: streams[0], referer: location.href });
    } else {
      toast(DN_I18N.t('toast_no_video'));
    }
  });
}

// ---- Bildirim ----
let toastTimer = null;
function toast(text, good) {
  document.querySelector('.dn-toast')?.remove();
  const el = dnEl('div', 'dn-ui dn-toast' + (good ? ' dn-ok' : ''), [dnIcon(good ? 'check' : 'alert'), dnEl('span', '', text)], { role: 'status' });
  el.dir = DN_I18N.rtl ? 'rtl' : 'ltr';
  document.documentElement.appendChild(el);
  clearTimeout(toastTimer);
  toastTimer = setTimeout(() => el.remove(), 3500);
}

// İndirme isteğini yollar ve ne olduğunu söyler: uygulama kapalıysa açılması istenmiştir.
function dnRequest(message, then) {
  dnSendMessage(message, (resp) => {
    const ok = !!(resp && resp.ok);
    toast(DN_I18N.t(ok ? 'toast_sent' : 'toast_opening'), ok);
    if (then) then(ok);
  });
}

// ---- Video siteleri ve akışlar için kalite menüsü ----
function qMark(h) {
  return h >= 4320 ? '8K' : h >= 2160 ? '4K' : h >= 1440 ? '2K' : h >= 1080 ? 'Full HD' : h >= 720 ? 'HD' : '';
}

function closeQualityMenu() {
  document.querySelector('.dn-qmenu')?.remove();
  document.removeEventListener('click', onDocClickForMenu, true);
}
function onDocClickForMenu(e) {
  const menu = document.querySelector('.dn-qmenu');
  if (menu && !menu.contains(e.target) && !btn.contains(e.target)) closeQualityMenu();
}

// Sayfa başlığından dosya adı tahmini — HLS/.txt manifestlerinde başlık metadatası yok,
// yt-dlp "master" derdi. Site ekini (" - Site", " | Site", " » Site") at, ilk parçayı al.
function dnPageTitleGuess() {
  let t = '';
  try { t = window.top.document.title; } catch (e) {}
  if (!t) {
    const og = document.querySelector('meta[property="og:title"], meta[name="twitter:title"]');
    if (og && og.content) t = og.content;
  }
  if (!t) t = document.title || '';
  t = String(t).trim();
  t = t.replace(/^\(\d+\+?\)\s*/, ''); // (1), (99+) bildirim sayaçları
  t = t.replace(/[ \t\r\n\u25B6\u25B7]+/g, ' '); // oynat simgeleri (▶, ▷) ve fazla boşluklar
  const parts = t.split(/\s*(?:»|\||::)\s*|\s+[-–—]\s+/);
  if (parts.length > 1 && parts[0].trim().length >= 2) t = parts[0].trim();
  return t.slice(0, 150);
}

// Menü düğmenin altında açılır; sığmıyorsa üstünde. İçerik geldikçe yeniden yerleştirilir.
function placeMenu(menu, anchor) {
  const w = menu.offsetWidth, h = menu.offsetHeight, edge = 8;
  const left = Math.max(edge, Math.min(anchor.right - w, window.innerWidth - w - edge));
  const below = anchor.bottom + 6;
  const above = anchor.top - h - 6;
  const top = below + h <= window.innerHeight - edge ? below
    : above >= edge ? above
    : Math.max(edge, window.innerHeight - h - edge);
  menu.style.left = window.scrollX + left + 'px';
  menu.style.top = window.scrollY + top + 'px';
}

// Sayfadaki en büyük görünür video: { el, rect } ya da null
function biggestVideo() {
  let best = null;
  document.querySelectorAll('video').forEach((el) => {
    const rect = getVisibleMediaRect(el);
    if (rect && rect.width >= 200 && rect.height >= 110 && (!best || rect.width * rect.height > best.rect.width * best.rect.height)) best = { el, rect };
  });
  return best;
}

// Menü düğmeye tutunur; düğme görünmüyorsa (kısayol, pencere) videonun ya da sayfanın sağ üstüne.
function menuAnchor() {
  if (btn.style.display === 'flex') return btn.getBoundingClientRect();
  const video = biggestVideo();
  const right = video ? video.rect.right - 8 : window.innerWidth - 16;
  const top = Math.max(8, Math.min(video ? video.rect.top + 8 : 16, window.innerHeight - 200));
  return { top, bottom: top, right };
}

function openQualityMenu(pageUrl, referer) {
  closeQualityMenu();
  const t = (key) => DN_I18N.t(key);
  const anchor = menuAnchor();
  const base = () => ({ url: pageUrl, referer: referer || undefined, title: dnPageTitleGuess() || undefined });
  const pick = (quality) => {
    closeQualityMenu();
    dnRequest({ type: 'DN_DOWNLOAD_VIDEO', ...base(), quality });
  };
  const row = (className, icon, parts, onClick) => {
    const el = dnEl('button', 'dn-row ' + className, [icon && dnIcon(icon), ...parts], { role: 'menuitem' });
    el.addEventListener('click', onClick);
    return el;
  };

  const best = row('dn-best', 'sparkles', [dnEl('span', 'dn-label', t('q_best'))], () => pick('best'));
  let heights = [];
  // Her çözünürlükten birer tane: ayrı ayrı onay pencereleri açmadan toplu eklenir
  const all = row('', 'layers', [dnEl('span', 'dn-label', t('q_all'))], () => {
    closeQualityMenu();
    dnRequest({ type: 'DN_DOWNLOAD_VIDEO_ALL', ...base(), qualities: heights.map(String) });
  });
  all.hidden = true;
  const close = dnEl('button', 'dn-tool', dnIcon('x'), { title: t('close'), 'aria-label': t('close') });
  close.addEventListener('click', closeQualityMenu);
  const subtitle = dnEl('span', 'dn-sub', dnPageTitleGuess(), { dir: 'auto' });
  const list = dnEl('div', 'dn-scroll', [dnEl('span', 'dn-wait'), dnEl('span', 'dn-wait'), dnEl('span', 'dn-wait')], { 'aria-label': t('q_loading') });

  // "En iyi kalite" ve "Yalnız ses" listeyi beklemeden seçilebilir
  const menu = dnEl('div', 'dn-ui dn-qmenu', [
    dnEl('div', 'dn-head', [dnEl('span', 'dn-titles', [dnEl('span', 'dn-title', t('q_title')), subtitle]), close]),
    best,
    all,
    list,
    dnEl('div', 'dn-foot', row('', 'audio', [dnEl('span', 'dn-label', t('q_audio'))], () => pick('audio')))
  ], { role: 'menu' });
  menu.dir = DN_I18N.rtl ? 'rtl' : 'ltr';
  document.documentElement.appendChild(menu);
  placeMenu(menu, anchor);
  setTimeout(() => { if (menu.isConnected) document.addEventListener('click', onDocClickForMenu, true); }, 0);

  fetchFormats(pageUrl, (data) => {
    if (!menu.isConnected) return;
    const variants = (data && data.variants) || [];
    const qualities = (data && data.qualities) || [];
    heights = data && data.heights && data.heights.length ? data.heights : [...new Set(qualities.map((q) => q.height))];
    const size = (n) => (n > 0 ? dnEl('span', 'dn-size', '~' + dnBytes(n)) : null);

    if (!data || data.error) {
      list.replaceChildren(dnEl('span', 'dn-note', t('q_error')));
    } else {
      // Aynı çözünürlük birden çok biçimde olabilir (ör. küçük AV1, büyük H.264): seçilince tam o iner
      const rows = variants.length
        ? variants.map((v) => ({ id: 'fmt:' + v.formatId, height: v.height, size: v.size, meta: [v.container, v.vcodec].filter(Boolean).join(' · ') }))
        : qualities.map((q) => ({ id: String(q.height), height: q.height, size: q.size, meta: '' }));
      list.replaceChildren(...rows.map((q) => row('', null, [
        dnEl('span', 'dn-label', q.height + 'p'),
        qMark(q.height) && dnEl('span', 'dn-mark', qMark(q.height)),
        dnEl('span', 'dn-meta', q.meta),
        size(q.size)
      ], () => pick(q.id))));
      const top = qualities[0] || rows[0];
      if (top) best.append(dnEl('span', 'dn-mark', qMark(top.height) || top.height + 'p'), size(top.size) || '');
    }
    list.removeAttribute('aria-label');

    all.hidden = !data || !!data.error || heights.length < 2;
    // yt-dlp, HLS manifestlerine dosya adından jenerik başlık verir (master, index…): gösterme
    const generic = /^(master|index|playlist|chunklist|manifest|stream|video|hls)$/i;
    if (data && data.title && !generic.test(String(data.title).trim())) subtitle.textContent = data.title;
    placeMenu(menu, anchor);
  }, referer);
}

document.addEventListener('keydown', (e) => {
  if (e.key !== 'Escape') return;
  closeQualityMenu();
  closePanel();
});

// ---- Sayfadaki dosyalar ----
// Dosya türü grupları — uygulamadaki Medya Yakalayıcı filtresiyle aynı kategoriler
const DN_TYPE_GROUPS = {
  video: ['mp4', 'mkv', 'avi', 'mov', 'webm', 'flv', 'm4v', '3gp', '3gpp', 'wmv', 'asf', 'm3u8', 'mpd', 'f4m'],
  audio: ['mp3', 'wav', 'flac', 'm4a', 'aac', 'ogg', 'opus', 'wma'],
  image: ['jpg', 'jpeg', 'png', 'gif', 'webp', 'svg', 'bmp', 'ico', 'avif'],
  document: ['pdf', 'doc', 'docx', 'xls', 'xlsx', 'ppt', 'pptx', 'epub', 'txt'],
  archive: ['zip', 'rar', '7z', 'tar', 'gz', 'bz2', 'iso'],
  program: ['exe', 'msi', 'apk', 'dmg', 'deb']
};
// Panelde ve süzgeçlerde türlerin sırası
const DN_TYPES = [...Object.keys(DN_TYPE_GROUPS), 'other'];

function typeOfUrl(u) {
  try {
    const p = new URL(u, location.href).pathname;
    const ext = (p.includes('.') ? p.split('.').pop() : '').toLowerCase();
    for (const t in DN_TYPE_GROUPS) { if (DN_TYPE_GROUPS[t].includes(ext)) return t; }
  } catch (e) { /* ignore */ }
  return 'other';
}

function fileName(url) {
  try {
    const u = new URL(url, location.href);
    const name = u.pathname.split('/').filter(Boolean).pop() || u.hostname;
    try { return decodeURIComponent(name); } catch (e) { return name; }
  } catch (e) { return url; }
}
function hostName(url) {
  try { return new URL(url, location.href).hostname.replace(/^www\./, ''); } catch (e) { return ''; }
}

function collectPageMedia(cb) {
  const map = new Map(); // url -> type
  const add = (u, type) => { if (/^https?:/i.test(u || '') && !map.has(u)) map.set(u, type || typeOfUrl(u)); };
  document.querySelectorAll('video, audio, source').forEach((el) => {
    // <picture> içindeki <source> bir resimdir, adresi de srcset'tedir: onu <img> verir
    const parentTag = el.tagName === 'SOURCE' && el.parentElement ? el.parentElement.tagName : el.tagName;
    if (parentTag !== 'PICTURE') add(el.currentSrc || el.src, parentTag === 'AUDIO' ? 'audio' : 'video');
  });
  document.querySelectorAll('img').forEach((el) => {
    const r = el.getBoundingClientRect();
    if (r.width < 200 || r.height < 200) return;
    // Galerilerde küçük resim, büyüğüne bağlantı verir: büyüğü alınır
    const link = el.closest('a[href]');
    add(link && typeOfUrl(link.href) === 'image' ? link.href : el.currentSrc || el.src, 'image');
  });
  document.querySelectorAll('meta[property="og:video"], meta[property="og:video:secure_url"], meta[property="og:audio"]').forEach((m) => {
    if (typeOfUrl(m.content) !== 'other') add(m.content);
  });
  document.querySelectorAll('a[href]').forEach((a) => {
    if (a.hasAttribute('download') || /\.(mp4|mkv|webm|avi|mov|flv|m4v|3gp|wmv|mp3|m4a|flac|wav|ogg|opus|wma|zip|rar|7z|tar|gz|bz2|pdf|doc|docx|xls|xlsx|ppt|pptx|epub|exe|msi|iso|apk|dmg|deb)(\?|$)/i.test(a.href)) add(a.href);
  });
  const entries = () => Array.from(map, ([url, type]) => ({ url, type }));
  if (window !== window.top) { cb(entries()); return; } // sekmenin akışlarını üst çerçeve sorar
  dnSendMessage({ type: 'DN_GET_STREAMS' }, (resp) => {
    // Ağdan yakalanan akışlar (m3u8/googlevideo) uzantısız olabilir -> video say
    if (resp && resp.streams) resp.streams.forEach((u) => add(u, 'video'));
    cb(entries());
  });
}

// Açık panel: { el, add(entries) }. İçteki çerçevelerin dosyaları sonradan eklenir.
let panel = null;
function closePanel() {
  if (panel) panel.el.remove();
  panel = null;
}

// navigator.clipboard yalnız https sayfalarda var
function copyText(text) {
  const area = dnEl('textarea');
  area.value = text;
  area.style.cssText = 'position:fixed;top:0;left:0;opacity:0';
  document.documentElement.appendChild(area);
  area.select();
  document.execCommand('copy');
  area.remove();
}

function dnCheckbox(checked, label) {
  const input = dnEl('input', '', null, { type: 'checkbox', 'aria-label': label });
  input.checked = checked;
  return { input, el: dnEl('span', 'dn-pick', [input, dnEl('span', 'dn-box', dnIcon('check'))]) };
}

function openPanel(first) {
  closePanel();
  const t = (key) => DN_I18N.t(key);
  const files = new Map(); // url -> { url, type, picked, row, input }
  const off = new Set();   // süzgeçte kapatılan türler

  const count = dnEl('span', 'dn-sub');
  const close = dnEl('button', 'dn-tool', dnIcon('x'), { title: t('close'), 'aria-label': t('close') });
  close.addEventListener('click', closePanel);
  const copy = dnEl('button', 'dn-tool', dnIcon('copy'), { title: t('copy_links'), 'aria-label': t('copy_links') });
  const head = dnEl('div', 'dn-head', [
    dnEl('span', 'dn-logo', dnIcon('download')),
    dnEl('span', 'dn-titles', [dnEl('span', 'dn-title', t('g_title')), count]),
    copy,
    close
  ]);
  const query = dnEl('input', '', null, { type: 'text', placeholder: t('search'), 'aria-label': t('search') });
  const finder = dnEl('label', 'dn-find', [dnIcon('search'), query]);
  const types = dnEl('div', 'dn-types');
  const list = dnEl('div', 'dn-scroll');
  const everything = dnCheckbox(true, t('g_all'));
  const go = dnEl('button', 'dn-go');
  const bottom = dnEl('div', 'dn-bottom', [dnEl('label', 'dn-all', [everything.el, t('g_all')]), go]);
  const el = dnEl('div', 'dn-ui dn-panel', [head, finder, types, list, bottom], { role: 'dialog', 'aria-label': t('g_title') });
  el.dir = DN_I18N.rtl ? 'rtl' : 'ltr';

  const matches = (f) => !off.has(f.type) && f.words.includes(query.value.trim().toLowerCase());
  const visible = () => [...files.values()].filter(matches);
  const picked = () => visible().filter((f) => f.picked);

  function refresh() {
    const n = picked().length;
    count.textContent = location.hostname.replace(/^www\./, '');
    files.forEach((f) => { f.row.hidden = !matches(f); f.input.checked = f.picked; });
    go.textContent = DN_I18N.n('g_download', n);
    go.disabled = !n;
    everything.input.checked = n > 0 && n === visible().length;
    bottom.hidden = copy.hidden = !files.size;
    copy.disabled = !n;
    finder.hidden = files.size < 8;
  }

  function drawTypes() {
    const present = DN_TYPES.map((type) => [type, [...files.values()].filter((f) => f.type === type).length]).filter(([, n]) => n);
    types.hidden = present.length < 2;
    types.replaceChildren(...present.map(([type, n]) => {
      const chip = dnEl('button', 'dn-type', [dnIcon(type), `${t('type_' + type)} ${n}`], { 'aria-pressed': String(!off.has(type)) });
      chip.addEventListener('click', () => {
        if (!off.delete(type)) off.add(type);
        chip.setAttribute('aria-pressed', String(!off.has(type)));
        refresh();
      });
      return chip;
    }));
  }

  function fileRow(file) {
    const box = dnCheckbox(true, fileName(file.url));
    box.input.addEventListener('change', () => { file.picked = box.input.checked; refresh(); });
    const thumb = dnEl('span', 'dn-thumb', dnIcon(file.type));
    if (file.type === 'image') {
      const img = dnEl('img', '', null, { alt: '' });
      img.addEventListener('load', () => thumb.replaceChildren(img));
      img.src = file.url;
    }
    const get = dnEl('button', 'dn-tool', dnIcon('download'), { title: t('btn_download'), 'aria-label': t('btn_download') });
    get.addEventListener('click', (e) => {
      e.preventDefault(); // satır bir <label>: seçimi değiştirmesin
      dnRequest({ type: 'DN_DOWNLOAD', url: file.url, referer: location.href }, (ok) => {
        if (!ok) return;
        get.classList.add('dn-done');
        get.replaceChildren(dnIcon('check'));
      });
    });
    file.input = box.input;
    file.row = dnEl('label', 'dn-file', [
      box.el,
      thumb,
      dnEl('span', 'dn-titles', [dnEl('span', 'dn-name', fileName(file.url), { title: file.url, dir: 'auto' }), dnEl('span', 'dn-sub', hostName(file.url))]),
      get
    ]);
  }

  function add(entries) {
    entries.forEach(({ url, type }) => {
      if (files.has(url) || !DN_TYPES.includes(type)) return;
      const file = { url, type, picked: true, words: (fileName(url) + ' ' + url).toLowerCase() };
      fileRow(file);
      files.set(url, file);
    });
    const sorted = [...files.values()].sort((a, b) => DN_TYPES.indexOf(a.type) - DN_TYPES.indexOf(b.type));
    list.replaceChildren(...(sorted.length ? sorted.map((f) => f.row) : [dnEl('div', 'dn-empty', [
      dnIcon('search'), dnEl('span', 'dn-title', t('g_empty')), dnEl('span', 'dn-sub', t('g_empty_note'))
    ])]));
    drawTypes();
    refresh();
  }

  everything.input.addEventListener('change', () => {
    visible().forEach((f) => { f.picked = everything.input.checked; });
    refresh();
  });
  query.addEventListener('input', refresh);
  // Sitenin klavye kısayolları aramaya yazılanı kapmasın
  ['keydown', 'keyup', 'keypress'].forEach((name) => query.addEventListener(name, (e) => { if (e.key !== 'Escape') e.stopPropagation(); }));
  copy.addEventListener('click', () => {
    copyText(picked().map((f) => f.url).join('\n'));
    toast(t('copied'), true);
  });
  go.addEventListener('click', () => {
    const urls = picked().map((f) => f.url);
    go.disabled = true;
    dnRequest({ type: 'DN_DOWNLOAD_MANY', urls }, (ok) => { if (ok) closePanel(); else go.disabled = false; });
  });

  // Başlıktan tutup taşıma
  head.addEventListener('mousedown', (e) => {
    if (e.button !== 0 || e.target.closest('button')) return;
    e.preventDefault();
    const box = el.getBoundingClientRect();
    const move = (ev) => {
      const x = Math.max(0, Math.min(window.innerWidth - box.width, box.left + ev.clientX - e.clientX));
      const y = Math.max(0, Math.min(window.innerHeight - 80, box.top + ev.clientY - e.clientY));
      el.style.cssText = `right:auto;left:${x}px;top:${y}px`;
    };
    const drop = () => {
      window.removeEventListener('mousemove', move, true);
      window.removeEventListener('mouseup', drop, true);
    };
    window.addEventListener('mousemove', move, true);
    window.addEventListener('mouseup', drop, true);
  });

  add(first);
  document.documentElement.appendChild(el);
  panel = { el, add };
}

// Pencereden ya da kısayoldan "bu sayfadaki videoyu indir": videosu olan çerçeve yanıtlar.
const frameTag = Math.random().toString(36).slice(2);
function pageVideo() {
  const video = biggestVideo();
  const stream = dnMasters[0] || dnSniffed[0];
  if (window === window.top && onVideoSite && isVideoPageUrl(location.href)) return { size: Infinity, open: () => openQualityMenu(location.href) };
  if (video) return { size: video.rect.width * video.rect.height, open: () => downloadMedia(video.el) };
  if (stream && window.innerWidth > 200) return { size: 0, open: () => openQualityMenu(stream, location.href) };
  return null;
}

chrome.runtime.onMessage.addListener((msg, sender, sendResponse) => {
  if (!msg) return;
  if (msg.type === 'DN_PAGE_INFO') {
    const found = siteBlocked ? null : pageVideo();
    if (!found) return;
    // İlk yanıt geçerlidir: küçük reklam videoları asıl oynatıcıya yol versin
    setTimeout(() => { try { sendResponse({ tag: frameTag }); } catch (e) { /* pencere kapandı */ } }, found.size >= 90000 ? 0 : 200);
    return true;
  }
  if (msg.type === 'DN_PAGE_VIDEO') {
    if (msg.tag && msg.tag !== frameTag) return;
    const found = msg.tag ? pageVideo() : null;
    if (found) found.open();
    else if (msg.url) openQualityMenu(msg.url, location.href);
    else toast(DN_I18N.t('toast_no_video'));
    return;
  }
  if (msg.type === 'DN_SCAN' && !siteBlocked) {
    // Panel yalnız üst çerçevede açılır; içteki çerçeveler bulduklarını ona yollar
    if (window === window.top) {
      collectPageMedia((entries) => {
        openPanel(entries);
        dnSendMessage({ type: 'DN_SCAN_FRAMES' });
      });
      sendResponse({ ok: true });
    }
    return;
  }
  if (msg.type === 'DN_SCAN_FRAMES' && window !== window.top && !siteBlocked) {
    collectPageMedia((entries) => { if (entries.length) dnSendMessage({ type: 'DN_FRAME_FILES', entries }); });
    return;
  }
  if (msg.type === 'DN_FRAME_FILES' && window === window.top) {
    if (panel) panel.add(msg.entries || []);
    return;
  }
  if (msg.type === 'DN_GET_SELECTION_URLS') {
    const urls = new Set();
    const sel = window.getSelection();
    if (sel && sel.rangeCount > 0) {
      try {
        const range = sel.getRangeAt(0);
        const container = document.createElement('div');
        container.appendChild(range.cloneContents());
        container.querySelectorAll('a[href]').forEach((a) => {
          if (/^https?:/i.test(a.href)) urls.add(a.href);
        });
      } catch (e) {}
      const text = sel.toString();
      const matches = text.match(/https?:\/\/[^\s"'<>]+/gi);
      if (matches) matches.forEach((u) => urls.add(u));
    }
    sendResponse({ urls: Array.from(urls) });
    return true;
  }
});
