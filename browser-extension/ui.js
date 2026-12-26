// Ortak arayüz parçaları: popup ve sayfadaki düğme, menü, panel aynı simgeleri kullanır.
// Simgeler lucide'dendir (ISC lisansı) ve uygulamadakilerle aynıdır.

const DN_ICONS = {
  download: 'M21 15v4a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2v-4 M7 10L12 15L17 10 M12 15L12 3',
  x: 'M18 6 6 18 M6 6l12 12',
  check: 'M20 6 9 17l-5-5',
  refresh: 'M3 12a9 9 0 0 1 9-9 9.75 9.75 0 0 1 6.74 2.74L21 8 M21 3v5h-5 M21 12a9 9 0 0 1-9 9 9.75 9.75 0 0 1-6.74-2.74L3 16 M8 16H3v5',
  search: 'M3 11a8 8 0 1 0 16 0a8 8 0 1 0 -16 0z M21 21l-4.3-4.3',
  sparkles: 'M9.937 15.5A2 2 0 0 0 8.5 14.063l-6.135-1.582a.5.5 0 0 1 0-.962L8.5 9.936A2 2 0 0 0 9.937 8.5l1.582-6.135a.5.5 0 0 1 .963 0L14.063 8.5A2 2 0 0 0 15.5 9.937l6.135 1.581a.5.5 0 0 1 0 .964L15.5 14.063a2 2 0 0 0-1.437 1.437l-1.582 6.135a.5.5 0 0 1-.963 0z M20 3v4 M22 5h-4 M4 17v2 M5 18H3',
  layers: 'M12.83 2.18a2 2 0 0 0-1.66 0L2.6 6.08a1 1 0 0 0 0 1.83l8.58 3.91a2 2 0 0 0 1.66 0l8.58-3.9a1 1 0 0 0 0-1.83z M2 12a1 1 0 0 0 .58.91l8.6 3.91a2 2 0 0 0 1.65 0l8.58-3.9A1 1 0 0 0 22 12 M2 17a1 1 0 0 0 .58.91l8.6 3.91a2 2 0 0 0 1.65 0l8.58-3.9A1 1 0 0 0 22 17',
  video: 'M16 13l5.223 3.482a.5.5 0 0 0 .777-.416V7.87a.5.5 0 0 0-.752-.432L16 10.5 M4 6h10a2 2 0 0 1 2 2v8a2 2 0 0 1 -2 2h-10a2 2 0 0 1 -2 -2v-8a2 2 0 0 1 2 -2z',
  audio: 'M9 18V5l12-2v13 M3 18a3 3 0 1 0 6 0a3 3 0 1 0 -6 0z M15 16a3 3 0 1 0 6 0a3 3 0 1 0 -6 0z',
  image: 'M5 3h14a2 2 0 0 1 2 2v14a2 2 0 0 1 -2 2h-14a2 2 0 0 1 -2 -2v-14a2 2 0 0 1 2 -2z M7 9a2 2 0 1 0 4 0a2 2 0 1 0 -4 0z M21 15l-3.086-3.086a2 2 0 0 0-2.828 0L6 21',
  document: 'M15 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V7Z M14 2v4a2 2 0 0 0 2 2h4 M10 9H8 M16 13H8 M16 17H8',
  archive: 'M3 3h18a1 1 0 0 1 1 1v3a1 1 0 0 1 -1 1h-18a1 1 0 0 1 -1 -1v-3a1 1 0 0 1 1 -1z M4 8v11a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V8 M10 12h4',
  program: 'M6 4h12a2 2 0 0 1 2 2v12a2 2 0 0 1 -2 2h-12a2 2 0 0 1 -2 -2v-12a2 2 0 0 1 2 -2z M10 9h4a1 1 0 0 1 1 1v4a1 1 0 0 1 -1 1h-4a1 1 0 0 1 -1 -1v-4a1 1 0 0 1 1 -1z M15 2v2 M15 20v2 M2 15h2 M2 9h2 M20 15h2 M20 9h2 M9 2v2 M9 20v2',
  other: 'M20 20a2 2 0 0 0 2-2V8a2 2 0 0 0-2-2h-7.9a2 2 0 0 1-1.69-.9L9.6 3.9A2 2 0 0 0 7.93 3H4a2 2 0 0 0-2 2v13a2 2 0 0 0 2 2Z',
  alert: 'M2 12a10 10 0 1 0 20 0a10 10 0 1 0 -20 0z M12 8L12 12 M12 16L12.01 16',
  right: 'M9 18l6-6-6-6',
  play: 'M6 3L20 12L6 21L6 3z',
  pause: 'M15 4h2a1 1 0 0 1 1 1v14a1 1 0 0 1 -1 1h-2a1 1 0 0 1 -1 -1v-14a1 1 0 0 1 1 -1z M7 4h2a1 1 0 0 1 1 1v14a1 1 0 0 1 -1 1h-2a1 1 0 0 1 -1 -1v-14a1 1 0 0 1 1 -1z',
  copy: 'M10 8h10a2 2 0 0 1 2 2v10a2 2 0 0 1 -2 2h-10a2 2 0 0 1 -2 -2v-10a2 2 0 0 1 2 -2z M4 16c-1.1 0-2-.9-2-2V4c0-1.1.9-2 2-2h10c1.1 0 2 .9 2 2',
  open: 'M15 3h6v6 M10 14 21 3 M18 13v6a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V8a2 2 0 0 1 2-2h6'
};

const DN_SVG = 'http://www.w3.org/2000/svg';

function dnIcon(name) {
  const svg = document.createElementNS(DN_SVG, 'svg');
  const path = document.createElementNS(DN_SVG, 'path');
  svg.setAttribute('class', 'dn-icon');
  svg.setAttribute('viewBox', '0 0 24 24');
  svg.setAttribute('aria-hidden', 'true');
  path.setAttribute('d', DN_ICONS[name] || DN_ICONS.other);
  svg.appendChild(path);
  return svg;
}

// innerHTML hiç kullanılmaz (Firefox mağazasının kuralı): metinler textContent ile yazılır.
// children: metin, öğe ya da bunların listesi; boş olanlar atlanır.
function dnEl(tag, className, children, attrs) {
  const el = document.createElement(tag);
  if (className) el.className = className;
  if (tag === 'button') el.type = 'button';
  for (const child of [].concat(children == null ? [] : children)) {
    if (child) el.append(child);
  }
  for (const [name, value] of Object.entries(attrs || {})) el.setAttribute(name, value);
  return el;
}

/** "3,1 MB": birimler ve ondalık işareti dile göre, uygulamadaki gibi. */
function dnBytes(n) {
  const units = DN_I18N.t('units').split(' ');
  if (!(n > 0)) return '';
  const unit = Math.min(units.length - 1, Math.floor(Math.log2(n) / 10));
  const value = n / 1024 ** unit;
  const text = value.toFixed(unit === 0 || value >= 100 ? 0 : 1).replace(/\.0$/, '');
  return text.replace('.', DN_I18N.t('decimal')) + ' ' + units[unit];
}

/** "4 dk 20 sn kaldı" */
function dnTimeLeft(seconds) {
  if (!(seconds > 0)) return '';
  const s = seconds >= 60 && seconds < 600 ? Math.round(seconds / 5) * 5 : Math.round(seconds);
  const [d, h, m] = [Math.floor(s / 86400), Math.floor(s / 3600) % 24, Math.floor(s / 60) % 60];
  const time = s < 60 ? ['time_s', s]
    : s < 600 && s % 60 ? ['time_ms', m, s % 60]
    : s < 3600 ? ['time_m', m]
    : s < 86400 ? (m ? ['time_hm', h, m] : ['time_h', h])
    : ['time_dh', d, h];
  return DN_I18N.t('time_left', { time: DN_I18N.t(time[0], { a: time[1], b: time[2] }) });
}
