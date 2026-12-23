// Dosya adı / yol güvenliği yardımcıları.
//
// İndirilecek dosyanın adı üç DIŞ kaynaktan gelebilir:
//   1. Sunucunun `Content-Disposition` başlığı (DownloadEngine.inspectUrl)
//   2. Tarayıcı eklentisinin gönderdiği ad (/api/download/add gövdesi)
//   3. Kullanıcının "Yeniden Adlandır" girdisi (/api/download/:id/rename)
// Üçü de yol bileşeni ("../", "..\", "C:\") taşıyabildiğinden, indirme klasörünün
// DIŞINA yazmayı engellemek için adlar tek noktadan temizlenir.
//
// Not: Yalnızca yol/denetim karakterleri ve Windows'un yasakladığı karakterler
// elenir — Türkçe ve diğer Unicode karakterler (ı, ş, ğ, ç, ö, ü) KORUNUR.
import path from 'path';

// Windows'ta uzantıyla bile olsa dosya adı olarak kullanılamayan aygıt adları
const WIN_RESERVED_RE = /^(con|prn|aux|nul|com[0-9]|lpt[0-9])(\.|$)/i;

// Windows'ta dosya adında yasak olan karakterler + C0 denetim karakterleri
const ILLEGAL_CHARS_RE = /[<>:"/\\|?*\u0000-\u001f]/g;

const MAX_NAME_LENGTH = 180; // uzantı payı + uzun yol riskine karşı emniyet payı

/**
 * Bir dosya adını tek bir yol bileşenine indirger ve güvenli hale getirir.
 * "../../evil.exe" -> "evil.exe", "C:\Windows\x.dll" -> "x.dll"
 */
export function safeName(rawName, fallback = 'download') {
  if (rawName === null || rawName === undefined) return fallback;

  let name = String(rawName).trim();
  if (!name) return fallback;

  // Yol bileşenlerini at: hem POSIX (/) hem Windows (\) ayırıcıları
  const lastSep = Math.max(name.lastIndexOf('/'), name.lastIndexOf('\\'));
  if (lastSep >= 0) name = name.slice(lastSep + 1);

  // Sürücü öneki tek başına kalmış olabilir ("C:") — kalan iki nokta da elenir
  name = name.replace(ILLEGAL_CHARS_RE, '_');

  // Baştaki noktalar gizli dosya/".." üretir; sondaki nokta ve boşluklar
  // Windows'ta sessizce kırpıldığı için beklenmedik üzerine yazmaya yol açar
  name = name.replace(/^[.\s]+/, '').replace(/[.\s]+$/, '');

  if (!name) return fallback;

  if (WIN_RESERVED_RE.test(name)) name = '_' + name;

  if (name.length > MAX_NAME_LENGTH) {
    const ext = path.extname(name).slice(0, 12);
    name = name.slice(0, MAX_NAME_LENGTH - ext.length) + ext;
  }

  return name || fallback;
}

/**
 * Content-Disposition başlığından dosya adını çıkarır (RFC 6266 / 5987).
 * Tırnak içindeki kesme işareti ve noktalı virgül adın parçasıdır; `filename*`
 * varsa düz `filename` yerine o kullanılır. Sunucuların çoğu Türkçe adı ham UTF-8
 * gönderir, Node ise başlığı latin1 okur — bayt düzeyinde geri çevrilir.
 */
export function filenameFromContentDisposition(header) {
  if (!header) return '';
  const params = {};
  const re = /(?:^|;)\s*([\w!#$%&'*+.^`|~-]+)\s*=\s*("(?:[^"\\]|\\.)*"|[^;]*)/g;
  for (const m of String(header).matchAll(re)) {
    const key = m[1].toLowerCase();
    if (!(key in params)) params[key] = m[2].trim();
  }

  if (params['filename*']) {
    const m = /^"?([\w!#$%&+^`{}~.-]+)'[^']*'(.*?)"?$/.exec(params['filename*']);
    if (m) {
      try {
        const bytes = Buffer.from(m[2].replace(/%([0-9a-f]{2})/gi, (_, h) => String.fromCharCode(parseInt(h, 16))), 'latin1');
        const name = new TextDecoder(m[1], { fatal: true }).decode(bytes).trim();
        if (name) return name;
      } catch (e) { /* bilinmeyen karakter kümesi / bozuk dizi: düz ada düş */ }
    }
  }

  let name = params.filename || '';
  if (name.length > 1 && name.startsWith('"') && name.endsWith('"')) {
    name = name.slice(1, -1).replace(/\\(["\\])/g, '$1');
  }
  name = name.replace(/^"|"$/g, ''); // kapanmamış tırnak
  if (/[\u0080-\u00ff]/.test(name) && !/[^\u0000-\u00ff]/.test(name)) {
    try {
      name = new TextDecoder('utf-8', { fatal: true }).decode(Buffer.from(name, 'latin1'));
    } catch (e) { /* gerçekten latin1 */ }
  }
  try { name = decodeURIComponent(name); } catch (e) { /* "50% off.zip" gibi düz yüzde işareti */ }
  return name.trim();
}

/** Adresin son yol parçası, %-kodları çözülmüş ("My%20File.zip" -> "My File.zip"). */
export function filenameFromUrl(rawUrl) {
  let segment;
  try { segment = path.posix.basename(new URL(rawUrl).pathname); } catch (err) { return ''; }
  try { return decodeURIComponent(segment); } catch (err) { return segment; }
}

/**
 * `target` gerçekten `dir` içinde mi? (sembolik bağlar çözülmeden, saf yol
 * karşılaştırması — indirme klasörü dışına yazmayı son bir kez doğrular.)
 */
export function isInsideDir(dir, target) {
  try {
    const base = path.resolve(dir);
    const full = path.resolve(target);
    if (full === base) return true;
    return full.startsWith(base.endsWith(path.sep) ? base : base + path.sep);
  } catch (err) {
    return false;
  }
}

/**
 * Klasör + (temizlenmiş) dosya adını birleştirir; sonuç klasörün dışına
 * düşerse yedek adla klasörün içinde kalmaya zorlar.
 */
export function safeJoin(dir, rawName, fallback = 'download') {
  const name = safeName(rawName, fallback);
  const full = path.join(dir, name);
  return isInsideDir(dir, full) ? full : path.join(dir, fallback);
}
