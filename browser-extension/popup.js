// Araç çubuğundaki pencere (strings.js ve ui.js önce yüklenir).
const WEBSITE = 'https://deepnodestudios.net/DDM/';
const DEFAULTS = {
  enabled: true, captureDownloads: true, showButton: true, port: 5000,
  disabledSites: [], appLanguage: 'auto', captureBypassKey: 'Shift'
};
const SWITCHES = ['enabled', 'captureDownloads', 'showButton'];

const $ = (id) => document.getElementById(id);
const t = (key, vars) => DN_I18N.t(key, vars);
const own = chrome.runtime.getManifest().version;

let cfg = { ...DEFAULTS };
let tab = null;      // etkin sekme
let host = '';       // yalnız http(s) sayfalarında dolu
let state = 'checking'; // checking | on | off
let newer = '';      // uygulamayla gelen daha yeni eklenti sürümü
let video = false;   // bu sayfada indirilebilir bir video var
let access = true;   // tarayıcı eklentinin sitelerde çalışmasına izin veriyor

// ---- Görünüm ----
function show(el, visible) { el.hidden = !visible; }

function render() {
  const site = !dnIsSiteBlocked(host, cfg.disabledSites);
  const shown = cfg.enabled ? state : 'disabled';

  document.documentElement.lang = DN_I18N.lang;
  document.documentElement.dir = DN_I18N.rtl ? 'rtl' : 'ltr';
  document.querySelectorAll('[data-t]').forEach((el) => { el.textContent = t(el.dataset.t); });

  $('status').dataset.state = shown;
  $('statusTitle').textContent = t('pop_' + shown);
  $('statusNote').textContent = shown === 'checking' ? '' : t('pop_' + shown + '_note');
  show($('statusActions'), shown === 'off');
  $('open').textContent = t('pop_open');
  $('front').title = t('pop_open');
  $('front').setAttribute('aria-label', t('pop_open'));
  show($('front'), shown === 'on' && liveApp);
  $('get').textContent = t('pop_get');

  show($('update'), shown === 'on' && !!newer);
  $('updateText').textContent = t('pop_update', { version: newer });
  show($('access'), cfg.enabled && !access);
  if (shown !== 'on') show($('downloads'), false);

  for (const id of ['main', 'settings']) {
    $(id).classList.toggle('off', !cfg.enabled);
    $(id).inert = !cfg.enabled;
  }
  show($('scan'), !!host && site && access);
  show($('video'), !!host && site && access && video);
  show($('siteRow'), !!host);
  $('siteHost').textContent = host;

  SWITCHES.forEach((name) => { $(name).checked = !!cfg[name]; });
  $('enabled').setAttribute('aria-label', t('pop_switch'));
  $('site').checked = site;
  if (document.activeElement !== $('port')) $('port').value = cfg.port;

  const key = { Control: 'Ctrl' }[cfg.captureBypassKey] || cfg.captureBypassKey;
  show($('tip'), cfg.captureDownloads && !!key && key !== 'None');
  const [before, after] = t('pop_tip').split('{key}');
  $('tip').replaceChildren(before, dnEl('kbd', '', key), after || '');
  $('version').textContent = own;
}

function load(then) {
  chrome.storage.local.get(DEFAULTS, (saved) => {
    cfg = { ...DEFAULTS, ...saved };
    DN_I18N.setLang(dnResolveLang(cfg.appLanguage, chrome.i18n.getUILanguage()));
    render();
    if (then) then();
  });
}

// ---- Süren indirmeler ----
let liveApp = false; // uygulama listeyi verebiliyor (2.1 ve sonrası)

function row(item) {
  const running = item.status === 'downloading';
  const waiting = item.status === 'queued' || running;
  const size = item.size > 0 && item.received > 0 && item.status !== 'merging' ? `${dnBytes(item.received)} / ${dnBytes(item.size)}` : dnBytes(item.size || item.received);
  const detail = running
    ? [item.percent != null && item.percent + '%', item.speed > 0 && t('per_second', { size: dnBytes(item.speed) }), dnTimeLeft(item.eta)]
    : [t('st_' + item.status), size];
  const bar = dnEl('i');
  bar.style.width = (item.status === 'merging' ? 100 : item.percent || 0) + '%';
  const el = dnEl('div', 'item', dnEl('div', 'words', [
    dnEl('span', 'name', item.name, { title: item.name, dir: 'auto' }),
    dnEl('span', 'bar', bar),
    dnEl('span', 'note', detail.filter(Boolean).join('  ·  '))
  ]));
  el.dataset.id = item.id;
  el.dataset.state = item.status;
  if (item.status !== 'merging') {
    const label = t(waiting ? 'pause' : 'resume');
    const button = dnEl('button', 'tool', dnIcon(waiting ? 'pause' : 'play'), { title: label, 'aria-label': label });
    button.addEventListener('click', async () => {
      button.disabled = true;
      await ask({ type: 'DN_APP', post: true, path: `/api/extension/downloads/${encodeURIComponent(item.id)}/${waiting ? 'pause' : 'resume'}` });
      refreshDownloads();
    });
    el.append(button);
  }
  return el;
}

async function refreshDownloads() {
  const answer = await ask({ type: 'DN_APP', path: '/api/extension/downloads' });
  const data = answer && answer.ok && answer.data;
  if (liveApp !== !!data) { liveApp = !!data; render(); }
  if (!data) return !!answer && answer.status === 404; // eski uygulama: bir daha sorma
  const rows = data.items.map(row);
  if (data.count > rows.length) {
    const rest = dnEl('button', 'rest', '+' + (data.count - rows.length), { title: t('pop_open'), dir: 'ltr' });
    rest.addEventListener('click', bringToFront);
    rows.push(rest);
  }
  // Fare bir düğmenin üstündeyken satır yenilenirse tıklama boşa gider: yalnız değişen satır değişir
  const box = $('downloads');
  rows.forEach((el, i) => {
    const old = box.children[i];
    if (!old) box.append(el);
    else if (el.dataset.id && old.dataset.id === el.dataset.id && old.dataset.state === el.dataset.state) {
      old.querySelector('.note').textContent = el.querySelector('.note').textContent;
      old.querySelector('.bar i').style.width = el.querySelector('.bar i').style.width;
    } else old.replaceWith(el);
  });
  while (box.children.length > rows.length) box.lastChild.remove();
  show(box, rows.length > 0 && cfg.enabled);
  return false;
}

async function watchDownloads(mine) {
  while (mine === round && state === 'on') {
    if (await refreshDownloads()) return;
    await new Promise((resolve) => setTimeout(resolve, 1000));
  }
}

async function bringToFront() {
  const answer = await ask({ type: 'DN_APP', post: true, path: '/api/extension/open' });
  if (answer && answer.ok) window.close();
}

// ---- Uygulamayla bağlantı ----
// Firefox'ta arka plan uykudaysa ilk mesaj kaybolabilir: bir kez daha denenir, o da olmazsa
// uygulamaya doğrudan sorulur.
function ask(message) {
  return new Promise((resolve) => {
    const timer = setTimeout(() => resolve(null), 2000);
    const finish = (value) => { clearTimeout(timer); resolve(value); };
    try {
      chrome.runtime.sendMessage(message, (answer) => finish(chrome.runtime.lastError ? null : answer));
    } catch (e) { finish(null); }
  });
}

async function fetchJson(address, path) {
  try {
    const answer = await fetch(`http://${address}${path}`, { cache: 'no-store', signal: AbortSignal.timeout(1500) });
    return answer.ok ? await answer.json() : null;
  } catch (e) { return null; }
}

/** Uygulamanın adresi ya da null. Portta başka bir program olabilir: kimliği doğrulanır. */
async function findApp() {
  for (const wait of [0, 120]) {
    await new Promise((resolve) => setTimeout(resolve, wait));
    const answer = await ask({ type: 'DN_PING' });
    if (answer && answer.ok) return `${answer.host || '127.0.0.1'}:${answer.port || cfg.port}`;
    if (answer) break; // arka plan uyanık ve bulamadı
  }
  for (const name of ['127.0.0.1', 'localhost']) {
    const answer = await fetchJson(`${name}:${cfg.port}`, '/api/handshake');
    if (answer && answer.app === 'deepnode') return `${name}:${cfg.port}`;
  }
  return null;
}

let round = 0;
async function connect(patience = 0) {
  const mine = ++round;
  const until = Date.now() + patience;
  state = 'checking';
  render();
  for (;;) {
    const app = await findApp();
    if (mine !== round) return;
    if (app) {
      state = 'on';
      render();
      watchDownloads(mine);
      const status = await fetchJson(app, '/api/extension/status');
      const expected = String((status && status.expected) || '');
      if (mine === round && isNewer(expected, own) && await canUpdate()) {
        newer = expected;
        render();
      }
      return;
    }
    if (Date.now() >= until) break;
    await new Promise((resolve) => setTimeout(resolve, 700));
  }
  state = 'off';
  render();
}

function isNewer(a, b) {
  const [x, y] = [a, b].map((v) => v.split('.').map((n) => parseInt(n, 10) || 0));
  for (let i = 0; i < Math.max(x.length, y.length); i++) {
    if ((x[i] || 0) !== (y[i] || 0)) return (x[i] || 0) > (y[i] || 0);
  }
  return false;
}

// Uygulamanın klasöründen yüklenen eklenti yenilenince yeni dosyaları alır. Mağazadan kurulanı
// tarayıcı günceller: mağaza yeni sürümü henüz vermiyorsa kullanıcıyı boşuna uyarma.
async function canUpdate() {
  try {
    const self = await chrome.management.getSelf();
    if (self.installType === 'development') return true;
    if (!chrome.runtime.requestUpdateCheck) return false; // Firefox: güncellemeyi kendisi yapar
    const answer = await chrome.runtime.requestUpdateCheck();
    return (answer.status || answer[0] || answer) === 'update_available';
  } catch (e) { return false; }
}

// ---- Eylemler ----
SWITCHES.forEach((name) => $(name).addEventListener('change', () => {
  chrome.storage.local.set({ [name]: $(name).checked });
}));

$('site').addEventListener('change', () => {
  const others = (cfg.disabledSites || []).filter((s) => !dnHostMatches(host, s));
  chrome.storage.local.set({ disabledSites: $('site').checked ? others : [...others, host.toLowerCase()] });
});

$('port').addEventListener('change', () => {
  const port = Math.max(1, Math.min(65535, parseInt($('port').value, 10) || DEFAULTS.port));
  $('port').value = port;
  chrome.storage.local.set({ port }, () => { cfg.port = port; connect(); });
});

$('open').addEventListener('click', () => {
  // Bu sekme yerinde kalır: tarayıcı yalnız "DeepNode açılsın mı?" diye sorar
  chrome.tabs.update({ url: 'deepnode://open' }, () => { void chrome.runtime.lastError; });
  connect(20000);
});

$('front').addEventListener('click', bringToFront);

$('scan').addEventListener('click', () => {
  chrome.tabs.sendMessage(tab.id, { type: 'DN_SCAN' }, { frameId: 0 }, () => {
    if (!chrome.runtime.lastError) { window.close(); return; }
    // Sayfa, eklenti kurulmadan ya da yenilenmeden önce açılmış
    $('scanNote').textContent = t('pop_refresh');
    show($('scanNote'), true);
  });
});

$('video').addEventListener('click', async () => {
  await ask({ type: 'DN_OPEN_VIDEO', tabId: tab.id });
  window.close();
});

$('allow').addEventListener('click', () => {
  chrome.permissions.request({ origins: ['<all_urls>'] }, () => { void chrome.runtime.lastError; checkAccess(); });
});

$('reload').addEventListener('click', () => chrome.runtime.reload());

function checkAccess() {
  chrome.permissions.contains({ origins: ['<all_urls>'] }, (yes) => { access = !!yes; render(); });
}

// Videosu olan çerçeve yanıtlar; yoksa ağdan yakalanmış bir yayın da yeter
function findVideo() {
  chrome.tabs.sendMessage(tab.id, { type: 'DN_PAGE_INFO' }, async (answer) => {
    void chrome.runtime.lastError;
    const streams = answer ? null : await ask({ type: 'DN_GET_STREAMS', tabId: tab.id });
    video = !!answer || !!(streams && streams.manifests && streams.manifests.length);
    render();
  });
}

// Kısayollar tarayıcıda değiştirilebilir: gerçekte atanmış olan gösterilir
function showShortcuts() {
  chrome.commands.getAll((commands) => {
    ['video', 'files'].forEach((name) => {
      const { shortcut } = (commands || []).find((c) => c.name === name) || {};
      const label = { video: 'ctx_video', files: 'pop_scan' }[name];
      if (label && shortcut) $('keys').append(dnEl('p', 'note', [dnEl('span', '', '', { 'data-t': label }), dnEl('kbd', '', shortcut)]));
    });
    render();
  });
}

// ---- Açılış ----
$('get').href = WEBSITE;
$('scan').prepend(dnIcon('search'));
$('video').prepend(dnIcon('video'));
$('front').append(dnIcon('open'));
showShortcuts();
checkAccess();

// Pencere açıkken Firefox arka planı uyutmasın
try {
  chrome.runtime.connect({ name: 'dn-popup' }).onDisconnect.addListener(() => { void chrome.runtime.lastError; });
} catch (e) { /* arka plan yok: bağlantı doğrudan denenir */ }

chrome.storage.onChanged.addListener((changes, area) => { if (area === 'local') load(); });

chrome.tabs.query({ active: true, currentWindow: true }, (tabs) => {
  tab = (tabs && tabs[0]) || null;
  try {
    const url = new URL((tab && tab.url) || '');
    if (/^https?:$/.test(url.protocol)) host = url.hostname;
  } catch (e) { /* tarayıcının kendi sayfası */ }
  if (host) findVideo();
  load(connect);
});
