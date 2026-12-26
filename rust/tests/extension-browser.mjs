// Eklentiyi gerçek bir tarayıcıda dener: düğme, kalite menüsü, pencere, dosya paneli, kapalı uygulama.
//
//   node rust/tests/extension-browser.mjs [chrome|edge]
//
// Tarayıcı ayrı ve geçici bir profille görünmeden açılır. Eklentinin kopyasında bağlantı noktası
// değiştirilir: bilgisayarda çalışan DDM'ye (5000) hiçbir istek gitmez, yerine buradaki taklit yanıtlar.
import fs from 'node:fs';
import http from 'node:http';
import os from 'node:os';
import path from 'node:path';
import { spawn, execFileSync } from 'node:child_process';
import { fileURLToPath } from 'node:url';

const ROOT = path.join(path.dirname(fileURLToPath(import.meta.url)), '..', '..');
const WHICH = process.argv[2] || 'chrome';
const APP = 5960;
const WEB = 5961;
const SITE = 'http://video.example';
const PROGRAMS = [process.env.ProgramFiles, process.env['ProgramFiles(x86)'], process.env.LOCALAPPDATA].filter(Boolean);
const EXE = { chrome: 'Google/Chrome/Application/chrome.exe', edge: 'Microsoft/Edge/Application/msedge.exe' }[WHICH];
const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));

let failed = 0;
function check(name, ok, detail = '') {
  if (!ok) failed++;
  console.log(`  ${ok ? '✓' : '✗'} ${name}${ok || !detail ? '' : ' — ' + detail}`);
}

// ---- Taklit uygulama ----
const app = { up: true, live: [], calls: [] };
const variant = (height, container, vcodec, size) => ({ formatId: `${height}-${vcodec}`, height, container, vcodec, size });
const formats = {
  title: 'Karadeniz yaylalarında bir gün', heights: [2160, 1080, 720], qualities: [{ height: 2160, size: 1.9e9 }],
  variants: [variant(2160, 'WebM', 'VP9', 1.9e9), variant(1080, 'MP4', 'H.264', 4.1e8), variant(720, 'MP4', 'H.264', 1.9e8)]
};
const answers = {
  '/api/handshake': () => ({ app: 'deepnode', apiVersion: 1 }),
  '/api/settings': () => ({ app: 'deepnode', language: 'tr', captureBypassKey: 'Shift', captureEnabled: true }),
  '/api/extension/status': () => ({ expected: '' }),
  '/api/extension/downloads': () => ({ items: app.live, count: app.live.length }),
  '/api/video/formats': async () => { await sleep(700); return formats; },
  '/api/download/add': () => ({ status: 'prompted' })
};
const server = http.createServer(async (request, response) => {
  if (!app.up) return request.socket.destroy();
  let body = '';
  for await (const chunk of request) body += chunk;
  const { pathname } = new URL(request.url, 'http://x');
  if (request.method === 'POST') app.calls.push({ path: pathname, body: body ? JSON.parse(body) : null });
  const answer = answers[pathname] ? await answers[pathname]() : { success: true };
  response.writeHead(request.method === 'OPTIONS' ? 204 : 200, {
    'content-type': 'application/json', 'access-control-allow-origin': request.headers.origin || '*', 'access-control-allow-headers': '*'
  });
  response.end(request.method === 'OPTIONS' ? '' : JSON.stringify(answer));
});

// ---- Taklit site ----
const temp = fs.mkdtempSync(path.join(os.tmpdir(), 'ddm-eklenti-'));
execFileSync(path.join(ROOT, 'bin', 'ffmpeg.exe'), ['-v', 'error', '-f', 'lavfi', '-i', 'testsrc2=s=1280x720:d=3', '-pix_fmt', 'yuv420p', path.join(temp, 'v.mp4')]);
execFileSync(path.join(ROOT, 'bin', 'ffmpeg.exe'), ['-v', 'error', '-f', 'lavfi', '-i', 'color=teal:s=300x300:d=1', '-frames:v', '1', path.join(temp, 'r.png')]);
const files = { '/v.mp4': ['video/mp4', fs.readFileSync(path.join(temp, 'v.mp4'))], '/r.png': ['image/png', fs.readFileSync(path.join(temp, 'r.png'))] };
// Sitenin genel kuralları eklentinin görünümünü bozmamalı
const hostile = '*{box-sizing:content-box}button{background:red;border:9px solid;padding:20px}span{font-size:30px}svg{width:90px}div{line-height:3}label{display:block}';
const links = ['albüm.zip', 'kılavuz.pdf', 'şarkı.mp3', 'kurulum.exe'].map((n) => `<a href="/dosya/${encodeURIComponent(n)}">x</a>`).join(' ');
const page = (video) => `<!doctype html><meta charset="utf-8"><title>Dağların Sesi - Örnek Site</title><style>${hostile} body{margin:0}video{width:860px;display:block}</style>
${video}<img src="/r.png"><a href="/dosya/buyuk.jpg"><img src="/r.png?2"></a>${links}<iframe src="/ic"></iframe>`;
const pages = {
  '/': page('<video src="/v.mp4" muted loop autoplay></video>'),
  '/akis': page('<a href="/watch/123"><video id="v" muted loop autoplay></video></a><script>fetch("/v.mp4").then(r=>r.blob()).then(b=>v.src=URL.createObjectURL(b))</script>'),
  '/ic': '<!doctype html><meta charset="utf-8"><a href="/dosya/cerceve.zip">x</a>'
};
const site = http.createServer((request, response) => {
  const name = request.url.split('?')[0];
  const [type, data] = files[name] || (pages[name] ? ['text/html; charset=utf-8', pages[name]] : ['text/plain', '']);
  response.writeHead(data ? 200 : 404, { 'content-type': type });
  response.end(data);
});

// ---- Eklentinin kopyası ----
const extension = path.join(temp, 'eklenti');
fs.cpSync(path.join(ROOT, 'browser-extension'), extension, { recursive: true, filter: (f) => !/\.(xpi|md)$|amo-upload/.test(f) });
for (const name of ['background.js', 'popup.js']) {
  const file = path.join(extension, name);
  const text = fs.readFileSync(file, 'utf8')
    .replace(/port: 5000/g, `port: ${APP}`).replace(/\|\| 5000/g, `|| ${APP}`).replace(/5000, 5001[ ,\d]*5010/g, String(APP));
  const left = (text.match(/.*\b50(0\d|10)\b.*/g) || []).filter((line) => !line.includes('GRACE_MS'));
  if (left.length) throw new Error(`${name}: gerçek uygulamanın bağlantı noktası kaldı: ${left[0]}`);
  fs.writeFileSync(file, text);
}

// ---- Tarayıcı (DevTools protokolü, boru üzerinden) ----
const exe = PROGRAMS.map((dir) => path.join(dir, EXE)).find((f) => fs.existsSync(f));
if (!exe) throw new Error(`${WHICH} bulunamadı`);
await Promise.all([[server, APP], [site, WEB]].map(([s, port]) => new Promise((resolve) => s.listen(port, '127.0.0.1', resolve))));
const browser = spawn(exe, [
  '--headless=new', '--remote-debugging-pipe', '--enable-unsafe-extension-debugging', `--user-data-dir=${path.join(temp, 'profil')}`,
  '--no-first-run', '--no-default-browser-check', '--disable-sync', '--mute-audio', '--disable-background-networking',
  '--autoplay-policy=no-user-gesture-required', '--lang=tr', `--host-resolver-rules=MAP *.example 127.0.0.1:${WEB}`, 'about:blank'
], { stdio: ['ignore', 'ignore', 'ignore', 'pipe', 'pipe'] });

const waiting = new Map();
const errors = [];
let buffer = '';
let lastId = 0;
browser.stdio[4].on('data', (data) => {
  buffer += data;
  for (let end; (end = buffer.indexOf('\0')) >= 0; buffer = buffer.slice(end + 1)) {
    const message = JSON.parse(buffer.slice(0, end));
    if (message.method === 'Runtime.exceptionThrown') errors.push(message.params.exceptionDetails.exception?.description || message.params.exceptionDetails.text);
    const call = waiting.get(message.id);
    if (!call) continue;
    waiting.delete(message.id);
    if (message.error) call.reject(new Error(`${call.method}: ${message.error.message}`)); else call.resolve(message.result);
  }
});
function send(method, params = {}, sessionId) {
  return new Promise((resolve, reject) => {
    const id = ++lastId;
    waiting.set(id, { method, resolve, reject });
    browser.stdio[3].write(JSON.stringify({ id, method, params, sessionId }) + '\0');
    setTimeout(() => { if (waiting.delete(id)) reject(new Error(`${method}: yanıt yok`)); }, 20000);
  });
}

async function open(url, before = '') {
  const { targetId } = await send('Target.createTarget', { url: 'about:blank' });
  const { sessionId } = await send('Target.attachToTarget', { targetId, flatten: true });
  const call = (method, params) => send(method, params, sessionId);
  await call('Page.enable');
  await call('Runtime.enable');
  await call('Emulation.setDeviceMetricsOverride', url.startsWith('http') ? { width: 1280, height: 860, deviceScaleFactor: 1, mobile: false } : { width: 340, height: 600, deviceScaleFactor: 1, mobile: false });
  if (before) await call('Page.addScriptToEvaluateOnNewDocument', { source: before });
  await call('Page.navigate', { url });
  const run = async (expression) => {
    const { result, exceptionDetails } = await call('Runtime.evaluate', { expression, awaitPromise: true, returnByValue: true });
    if (exceptionDetails) throw new Error(`${expression.slice(0, 90)}: ${exceptionDetails.exception?.description}`);
    return result.value;
  };
  const until = async (expression, ms = 12000) => {
    for (const start = Date.now(); ; await sleep(60)) {
      const value = await run(expression).catch(() => null);
      if (value) return value;
      if (Date.now() - start > ms) throw new Error(`gelmedi: ${expression}`);
    }
  };
  const move = (x, y) => call('Input.dispatchMouseEvent', { type: 'mouseMoved', x, y });
  const box = (find) => run(`(()=>{const r=(${find.startsWith('[') ? find : `document.querySelector(${JSON.stringify(find)})`})?.getBoundingClientRect();return r&&{x:r.x,y:r.y,w:r.width,h:r.height}})()`);
  const click = async (find) => {
    const b = await box(find);
    if (!b?.w) throw new Error(`görünmüyor: ${find}`);
    const at = { x: b.x + b.w / 2, y: b.y + b.h / 2, button: 'left', clickCount: 1 };
    await move(at.x, at.y);
    for (const type of ['mousePressed', 'mouseReleased']) await call('Input.dispatchMouseEvent', { type, ...at });
  };
  const text = (selector) => run(`document.querySelector(${JSON.stringify(selector)})?.innerText`);
  return { call, run, until, move, box, click, text };
}

// ---- Senaryolar ----
const BUTTON = "getComputedStyle(document.querySelector('.dn-dl-btn')).display==='flex'";
async function hover(tab) {
  await tab.until("document.querySelector('.dn-dl-btn') && document.querySelector('video').readyState > 2");
  await sleep(300);
  for (const x of [300, 330, 360]) { await tab.move(x, 300); await sleep(130); }
  await tab.until(BUTTON);
}

async function scenarios() {
  const { id } = await send('Extensions.loadUnpacked', { path: extension });
  app.live = [
    { id: 'a', name: 'Film.mp4', status: 'downloading', percent: 42, received: 1.7e8, size: 4.1e8, speed: 6.4e6, eta: 37 },
    { id: 'b', name: 'albüm.zip', status: 'paused', percent: 60, received: 3e7, size: 5e7, speed: 0, eta: 0 }
  ];

  console.log('\nKalite menüsü');
  const tab = await open(`${SITE}/akis`);
  await hover(tab);
  const button = await tab.box('.dn-dl-btn');
  check('düğme sitenin kurallarından etkilenmez', button.h === 34 && button.w < 160, JSON.stringify(button));
  await tab.click('.dn-dl-btn .dn-txt');
  await tab.until("document.querySelector('.dn-qmenu .dn-best')");
  check('en iyi kalite liste beklenmeden seçilebilir', await tab.run("!!document.querySelector('.dn-qmenu .dn-wait')"));
  await tab.until("document.querySelectorAll('.dn-qmenu .dn-scroll .dn-row').length === 3");
  check('en iyi kalitenin çözünürlüğü ve boyutu yazar', /4K[\s\S]*1,8 GB/.test(await tab.text('.dn-qmenu .dn-best')));
  const menu = await tab.box('.dn-qmenu');
  check('menü ekrana sığar', menu.x >= 0 && menu.y >= 0 && menu.x + menu.w <= 1280 && menu.y + menu.h <= 860, JSON.stringify(menu));
  await tab.click("[...document.querySelectorAll('.dn-qmenu .dn-scroll .dn-row')][1]");
  await tab.until("document.querySelector('.dn-toast.dn-ok')");
  const video = app.calls.find((c) => c.path === '/api/download/video')?.body;
  check('seçilen biçim ve videonun kendi sayfası gider', video?.quality === 'fmt:1080-H.264' && video.url === `${SITE}/watch/123`, JSON.stringify(video));
  check('tıklama videonun bağlantısını açmaz', await tab.run('location.pathname') === '/akis');

  console.log('\nPencere');
  const popup = await open(`chrome-extension://${id}/popup.html`,
    "const q=chrome.tabs.query.bind(chrome.tabs);chrome.tabs.query=(o,cb)=>q({},(t)=>cb(t.filter((x)=>/video\\.example/.test(x.url||''))));window.close=()=>{window.closed_=true;}");
  await popup.until("document.querySelector('#status').dataset.state === 'on' && document.querySelectorAll('#downloads .item').length === 2");
  check('süren indirmenin yüzdesi, hızı ve kalan süresi yazar', /42%.*6,1 MB\/sn.*37 sn kaldı/.test(await popup.text('#downloads .note')), await popup.text('#downloads .note'));
  await popup.click('#downloads .item .tool');
  await sleep(300);
  check('duraklat uygulamaya gider', app.calls.some((c) => c.path === '/api/extension/downloads/a/pause'));
  await popup.until("!document.querySelector('#video').hidden");
  const size = await popup.run('[document.documentElement.scrollWidth, document.body.offsetHeight]');
  check('pencere tarayıcının sınırına sığar', size[0] <= 340 && size[1] <= 600, size.join('x'));
  await tab.move(1200, 850);
  await tab.until(`!(${BUTTON})`);
  await popup.click('#video');
  await tab.until("document.querySelectorAll('.dn-qmenu .dn-scroll .dn-row').length === 3");
  check('sayfadaki video pencereden indirilebilir', true);
  await tab.call('Input.dispatchKeyEvent', { type: 'keyDown', key: 'Escape', code: 'Escape', windowsVirtualKeyCode: 27 });
  await tab.until("!document.querySelector('.dn-qmenu')");

  console.log('\nSayfadaki dosyalar');
  await popup.click('#scan');
  await tab.until("document.querySelectorAll('.dn-panel .dn-file').length >= 7");
  const names = await tab.text('.dn-panel');
  check('iç çerçevedeki dosya da bulunur', names.includes('cerceve.zip'));
  check('küçük resmin yerine büyüğü alınır', names.includes('buyuk.jpg'));
  const before = await tab.text('.dn-go');
  await tab.click('.dn-panel .dn-type');
  await sleep(100);
  check('tür süzgeci seçimi değiştirir', await tab.text('.dn-go') !== before);
  await tab.click('.dn-go');
  await tab.until("!document.querySelector('.dn-panel')");
  check('seçilenler tek istekte gider', app.calls.find((c) => c.path === '/api/download/prompt-batch')?.body.urls.length >= 5);

  console.log('\nKapalı eklenti ve kapalı uygulama');
  await popup.click('header .switch');
  await popup.until("document.querySelector('#status').dataset.state === 'disabled'");
  await tab.move(300, 300);
  await sleep(200);
  await tab.move(340, 330);
  await sleep(300);
  check('eklenti kapalıyken düğme çıkmaz', !(await tab.run(BUTTON)));
  await popup.click('header .switch');
  app.up = false;
  const plain = await open(`${SITE}/`);
  await hover(plain);
  await plain.click('.dn-dl-btn .dn-txt');
  await plain.until("document.querySelector('.dn-toast')", 20000);
  check('uygulamanın açılacağı söylenir', /açılıyor/.test(await plain.text('.dn-toast')), await plain.text('.dn-toast'));
  await sleep(500);
  check('sayfa yerinde kalır', await plain.run('location.href') === `${SITE}/`);
  check('betik hatası yok', !errors.length, errors.join(' | '));
}

try {
  await scenarios();
} catch (error) {
  check(error.message, false);
} finally {
  await send('Browser.close').catch(() => {});
  await sleep(800);
  if (browser.exitCode === null) browser.kill();
  for (const s of [server, site]) { s.closeAllConnections(); s.close(); }
  await sleep(400);
  try { fs.rmSync(temp, { recursive: true, force: true, maxRetries: 5, retryDelay: 200 }); } catch { /* tarayıcı hâlâ kapanıyor */ }
}
console.log(failed ? `\n❌ ${failed} başarısız` : '\n✅ Hepsi geçti');
process.exit(failed ? 1 : 0);
