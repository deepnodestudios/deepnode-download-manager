// İndirme hatasının TÜRÜ. İki motorun (kendi motorumuz + yt-dlp) serbest metinli
// hata mesajlarından tek yerde çıkarılır; hem otomatik yeniden deneme kararı hem de
// arayüzdeki anlaşılır açıklama bunu kullanır.
const KINDS = [
  ['rate', /(status code|HTTP Error) 429|too many requests/i],
  ['server', /(status code|HTTP Error) (408|5\d\d)/i],
  // Türkçe metin: eski sürümlerin kayıtlarında kalan mesaj
  ['expired', /Link expired|Bağlantı süresi doldu|(status code|HTTP Error) (401|403|404|410)/i],
  ['disk', /ENOSPC|No space left/i],
  ['permission', /EACCES|EPERM|Permission denied|Access is denied/i],
  ['network', new RegExp([
    'ECONNRESET', 'ECONNREFUSED', 'ECONNABORTED', 'ETIMEDOUT', 'ENOTFOUND', 'EAI_AGAIN', 'ENETUNREACH', 'ENETDOWN',
    'EHOSTUNREACH', 'EPIPE', 'socket hang up', 'socket disconnected', 'Connection lost', 'Connection closed early',
    's no response\\)', 'timed out', 'getaddrinfo', 'Failed to resolve', 'Temporary failure in name resolution',
    'Network is unreachable', 'Network error', 'connection (was )?(reset|aborted|refused)', 'Remote end closed',
    'Download stalled', 'WinError 100\\d\\d'
  ].join('|'), 'i')]
];

/** @returns {'rate'|'server'|'expired'|'disk'|'permission'|'network'|null} */
export function classifyError(message) {
  if (!message) return null;
  const hit = KINDS.find(([, re]) => re.test(message));
  return hit ? hit[0] : null;
}
