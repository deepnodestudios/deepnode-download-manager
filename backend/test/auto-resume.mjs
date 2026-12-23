// Kendiliğinden devam (hata sonrası, internet dönünce, yeniden açılınca), listeyi
// temizleme, "Tarayıcıyla indir" kanalı ve "tüm indirmeler bitti" duyurusu.
import fs from 'fs';
import http from 'http';
import os from 'os';
import path from 'path';

const home = fs.mkdtempSync(path.join(os.tmpdir(), 'ddm-resume-test-'));
process.env.HOME = home;
process.env.USERPROFILE = home;
process.env.SENTRY_DISABLED = 'true';
process.env.DN_PORT = '5231';

let passed = 0;
let failed = 0;
const check = (name, ok, detail = '') => {
  if (ok) { passed++; console.log(`  ✓ ${name}`); }
  else { failed++; console.log(`  ✗ ${name}${detail ? ' → ' + detail : ''}`); }
};
const wait = (ms) => new Promise((r) => setTimeout(r, ms));
const until = async (fn, ms = 8000) => { const end = Date.now() + ms; while (Date.now() < end) { if (fn()) return true; await wait(25); } return false; };

// Dosya sunucusu: /ok.bin iner, /503 ve /404 hep o kodu döner, /yavas.bin sürer
const slow = new Set();
const handler = (req, res) => {
  const code = /^\/(\d{3})/.exec(req.url);
  if (code) { res.writeHead(Number(code[1])); return res.end(); }
  if (req.url.startsWith('/yavas')) {
    res.writeHead(200, { 'Content-Length': 50 * 1024 * 1024 });
    if (req.method === 'HEAD') return res.end();
    const t = setInterval(() => res.write(Buffer.alloc(4096)), 50);
    slow.add(t);
    return res.on('close', () => clearInterval(t));
  }
  res.writeHead(200, { 'Content-Length': 2000 });
  res.end(req.method === 'HEAD' ? undefined : Buffer.alloc(2000, 65));
};
const files = http.createServer(handler);
await new Promise((r) => files.listen(0, '127.0.0.1', r));
const base = `http://127.0.0.1:${files.address().port}`;

// Önceki oturumdan kalan liste (modüller yüklenmeden önce yazılmalı)
const dir = path.join(home, 'indirilen');
fs.mkdirSync(path.join(home, '.deepnode'), { recursive: true });
fs.mkdirSync(dir, { recursive: true });
fs.writeFileSync(path.join(dir, 'duran.zip'), 'KULLANICI DOSYASI');
const rec = (id, status, extra = {}) => ({ id: `dl_1_${id}`, url: `${base}/ok.bin`, filename: `${id}.zip`, saveDir: dir, status, ...extra });
fs.writeFileSync(path.join(home, '.deepnode', 'downloads.json'), JSON.stringify([
  rec('coken', 'downloading'),
  rec('kapanan', 'paused', { interrupted: true }),
  rec('elle', 'paused'),
  rec('hatali', 'error', { errorMsg: 'ENOSPC: no space left on device, write' }),
  rec('duran', 'completed'),
  rec('silinen', 'completed'),
  rec('surucusuz', 'completed', { saveDir: 'Q:\\yok' })
]));
fs.writeFileSync(path.join(home, '.deepnode', 'settings.json'), JSON.stringify({ downloadDir: dir, maxRetries: 0, autoUpdateYtDlp: false, telemetryEnabled: false, anonymousId: 't' }));

const { serverEvents } = await import('../src/server.js');
const { default: queueManager } = await import('../src/services/QueueManager.js');
const { default: storageService } = await import('../src/services/StorageService.js');
const { classifyError } = await import('../src/utils/errors.js');
await new Promise((r) => serverEvents.once('server-ready', r));
const api = 'http://127.0.0.1:5231';
const post = (p, body, headers = {}) => fetch(api + p, { method: 'POST', headers: { 'Content-Type': 'application/json', ...headers }, body: JSON.stringify(body || {}) })
  .then(async (r) => ({ status: r.status, json: await r.json().catch(() => null) }));
const engine = (id) => queueManager.engines.get(id);
const add = async (p) => (await post('/api/download/add', { url: base + p, confirmedByUser: true })).json.id;

console.log('Kendiliğinden devam testi:');

// --- Yeniden açılış
await until(() => engine('dl_1_coken').status === 'completed' && engine('dl_1_kapanan').status === 'completed');
check('çökme/elektrik kesintisinde yarım kalan indirme açılışta sürer', engine('dl_1_coken').status === 'completed');
check('uygulama kapatılınca yarım kalan indirme açılışta sürer', engine('dl_1_kapanan').status === 'completed');
check('kullanıcının duraklattığı indirme kendiliğinden başlamaz', engine('dl_1_elle').status === 'paused');

check('hatanın sebebi yeniden açılışta da görünür', queueManager.getDownloadById('dl_1_hatali').errorKind === 'disk' && engine('dl_1_hatali').status === 'error');

// --- Listeyi temizle
const counts = await (await fetch(`${api}/api/downloads/clearable`)).json();
check('temizlenebilir kayıtlar doğru sayılır', counts.completed === 5 && counts.missing === 1, JSON.stringify(counts));
const cleared = await post('/api/downloads/clear', { scope: 'missing' });
check('yalnız dosyası silinmiş kayıt kalkar; bağlı olmayan sürücüdeki kalır',
  cleared.json.removed === 1 && !engine('dl_1_silinen') && Boolean(engine('dl_1_surucusuz')) && Boolean(engine('dl_1_duran')));
await post('/api/downloads/clear', { scope: 'completed' });
check('tamamlananlar kalkar, duraklatılmış kalır, dosyaya dokunulmaz',
  !engine('dl_1_duran') && engine('dl_1_elle').status === 'paused' && fs.readFileSync(path.join(dir, 'duran.zip'), 'utf8') === 'KULLANICI DOSYASI');
check('geçersiz temizleme isteği reddedilir', (await post('/api/downloads/clear', { scope: 'hepsi' })).status === 400);
check('eklenti listeyi temizleyemez', (await post('/api/downloads/clear', { scope: 'completed' }, { Origin: 'chrome-extension://abcdefghijklmnopabcdefghijklmnop' })).status === 403);

// --- Hata türleri ve yeniden deneme
check('hata türleri doğru ayrılır', [
  ['unable to download video data: HTTP Error 429: Too Many Requests', 'rate'], ['Server responded with status code 503', 'server'],
  ['getaddrinfo ENOTFOUND site.com', 'network'], ['Timeout (30s no response)', 'network'], ['Link expired (404/403)', 'expired'],
  ['ENOSPC: no space left on device, write', 'disk'], ['EPERM: operation not permitted', 'permission'], ['Invalid video URL', null], ['', null]
].every(([m, kind]) => classifyError(m) === kind));

const busy = await add('/503');
await until(() => engine(busy).status === 'error');
const snap = queueManager.getDownloadById(busy);
check('yoğun sitede yeniden deneme zamanı belirlenir', snap.errorKind === 'server' && snap.retryAt > Date.now() + 30000, JSON.stringify([snap.errorKind, snap.retryAt]));
engine(busy).url = `${base}/ok.bin`;
queueManager._retryNow(engine(busy));
check('süre dolunca indirme kendiliğinden tamamlanır', await until(() => engine(busy).status === 'completed'));

const gone = await add('/404');
await until(() => engine(gone).status === 'error');
check('kalıcı hatada (404) yeniden deneme beklenmez', !engine(gone).retryAt);

const waiting = await add('/503');
await until(() => engine(waiting).status === 'error');
await post(`/api/download/${waiting}/pause`);
check('bekleyen indirme duraklatılınca bir daha denenmez', engine(waiting).status === 'paused' && !engine(waiting).retryAt);

storageService.settings.autoResume = false;
const off = await add('/503');
await until(() => engine(off).status === 'error');
check('ayar kapalıyken yeniden deneme yapılmaz', !engine(off).retryAt);
storageService.settings.autoResume = true;

// --- İnternet kesildi / geri geldi
const probe = http.createServer(handler);
await new Promise((r) => probe.listen(0, '127.0.0.1', r));
const deadPort = probe.address().port;
await new Promise((r) => probe.close(r));
const lost = (await post('/api/download/add', { url: `http://127.0.0.1:${deadPort}/ok.bin`, confirmedByUser: true })).json.id;
await until(() => engine(lost).status === 'error');
check('bağlantı yokken ağ hatası olarak bekler', queueManager.getDownloadById(lost).errorKind === 'network' && Boolean(engine(lost).retryAt), engine(lost).errorMsg);
const back = http.createServer(handler);
await new Promise((r) => back.listen(deadPort, '127.0.0.1', r));
queueManager.retryNetworkErrors();
check('internet dönünce beklemeden sürer', await until(() => engine(lost).status === 'completed'), engine(lost).status);
back.close();

// --- "Tüm indirmeler bitti" duyurusu
let allDone = 0;
serverEvents.on('all-complete', () => allDone++);
const lone = await add('/404?tek');
await until(() => engine(lone).status === 'error');
check('tek başına hata veren link "hepsi bitti" sayılmaz', allDone === 0);
storageService.settings.maxRetries = 1; // kopan hattı bir kez daha dener, orada 404 görür
const long = await add('/yavas.bin');
const short = await add('/ok.bin?a');
await until(() => engine(short).status === 'completed');
const early = allDone;
engine(long).url = `${base}/404`;
engine(long).abortRequests();
await until(() => engine(long).status === 'error');
storageService.settings.maxRetries = 0;
check('son indirme kalıcı hataya düşünce iş bitti sayılır', early === 0 && allDone === 1, `${early}/${allDone}`);

// --- "Tarayıcıyla indir"
const prompts = [];
serverEvents.on('prompt-add', (p) => prompts.push(p));
const ext = { Origin: 'chrome-extension://abcdefghijklmnopabcdefghijklmnop' };
const captured = `${base}/yavas.bin?yakalanan`;
await post('/api/download/add', { url: captured, filename: 'yakalanan.zip', returnable: true }, ext);
check('yakalama penceresi tarayıcıdan geldiğini bilir', prompts.length === 1 && prompts[0].url === captured && prompts[0].fromBrowser === true);
await until(() => [...queueManager.engines.values()].some((e) => e.preflight));
const listen = (urls) => post('/api/capture/decisions', { urls, wait: 10 }, { ...ext, 'X-DDM-Capture': '1' });
const t0 = Date.now();
const pending = listen(['http://baska/x.zip', captured]);
await wait(300);
const sent = await post('/api/download/send-to-browser', { url: captured });
const decision = await pending;
check('karar eklentiye anında ulaşır', sent.json.delivered === true && decision.json.decisions[captured] === 'browser' && Date.now() - t0 < 2500, JSON.stringify([sent.json, decision.json]));
check('gizli ön indirme silinir', ![...queueManager.engines.values()].some((e) => e.preflight));
const undelivered = await post('/api/download/send-to-browser', { url: `${base}/dinleyen-yok.zip` });
check('eklenti dinlemiyorsa "ulaşmadı" bildirilir', undelivered.json.delivered === false);
check('eklenti bu ucu kendisi çağıramaz', (await post('/api/download/send-to-browser', { url: captured }, ext)).status === 403);
check('karar ucu özel başlıksız okunamaz', (await post('/api/capture/decisions', { urls: [captured] }, ext)).status === 403);

// --- Kapanış
storageService.settings.maxConcurrentDownloads = 1;
const running = await add('/yavas.bin?kapanis');
const nextUp = await add('/yavas.bin?sirada');
await until(() => engine(running).status === 'downloading');
queueManager.shutdown();
const saved = JSON.parse(fs.readFileSync(path.join(home, '.deepnode', 'downloads.json'), 'utf8'));
check('kapanışta süren indirme "yarım kaldı" diye kaydedilir', saved.find((d) => d.id === running).interrupted === true && saved.find((d) => d.id === running).status === 'paused');
check('kapanırken sıradaki indirme başlatılmaz', engine(nextUp).status === 'queued');
check('duraklatılmış kayıt "yarım kaldı" sayılmaz', !saved.find((d) => d.id === 'dl_1_elle').interrupted);

console.log(`\n✅ ${passed} geçti, ${failed} kaldı\n`);
slow.forEach(clearInterval);
try { fs.rmSync(home, { recursive: true, force: true }); } catch (e) { /* temp */ }
process.exit(failed ? 1 : 0);
