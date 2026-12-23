// İndirme motoru dayanıklılığı: hız sınırı, kopan hat, duraklat/devam yarışı,
// dosya adı çözme, zamanlayıcı, iptalden başlatma ve yt-dlp seçimi.
import crypto from 'crypto';
import fs from 'fs';
import http from 'http';
import net from 'net';
import os from 'os';
import path from 'path';

const home = fs.mkdtempSync(path.join(os.tmpdir(), 'ddm-engine-test-'));
process.env.HOME = home;
process.env.USERPROFILE = home;
// Bu bilgisayarda ayrıca kurulu yt-dlp testi etkilemesin (modüller yüklenmeden önce)
for (const key of Object.keys(process.env)) if (/^path$/i.test(key)) process.env[key] = home;

let passed = 0;
let failed = 0;
const check = (name, ok, detail = '') => {
  if (ok) { passed++; console.log(`  ✓ ${name}`); }
  else { failed++; console.log(`  ✗ ${name}${detail ? ' → ' + detail : ''}`); }
};
const wait = (ms) => new Promise((r) => setTimeout(r, ms));
const sha = (b) => crypto.createHash('sha256').update(b).digest('hex');

// onBody(res, buf): aralığın gövdesini senaryoya göre gönderir
async function serve(body, onBody) {
  const srv = http.createServer((req, res) => {
    res.on('error', () => {});
    if (req.method === 'HEAD') { res.writeHead(200, { 'Accept-Ranges': 'bytes', 'Content-Length': body.length }); return res.end(); }
    const m = /bytes=(\d+)-(\d*)/.exec(req.headers.range || '');
    const start = m ? Number(m[1]) : 0;
    const end = m && m[2] ? Number(m[2]) : body.length - 1;
    res.writeHead(206, { 'Accept-Ranges': 'bytes', 'Content-Length': end - start + 1, 'Content-Range': `bytes ${start}-${end}/${body.length}` });
    onBody(res, body.subarray(start, end + 1));
  });
  await new Promise((r) => srv.listen(0, '127.0.0.1', r));
  return { url: `http://127.0.0.1:${srv.address().port}/f.bin`, close: () => { srv.closeAllConnections(); srv.close(); } };
}
const sendAll = (res, buf) => res.end(buf);

const { DownloadEngine } = await import('../src/services/DownloadEngine.js');
const { default: storageService } = await import('../src/services/StorageService.js');
const { filenameFromContentDisposition, filenameFromUrl } = await import('../src/utils/paths.js');
const newEngine = (id, url, extra = {}) => {
  const e = new DownloadEngine({ id, url, filename: `${id}.bin`, saveDir: path.join(home, 'd'), segmentsCount: 8, ...extra });
  e.on('error', () => {});
  return e;
};

async function measureSpeed(id, extra) {
  const srv = await serve(Buffer.alloc(80 * 1024 * 1024, 65), sendAll);
  const e = newEngine(id, srv.url, extra);
  e.start();
  await wait(2500);
  const from = e.downloadedBytes;
  const t = Date.now();
  await wait(5000);
  const kbps = (e.downloadedBytes - from) / 1024 / ((Date.now() - t) / 1000);
  e.pause();
  srv.close();
  return Math.round(kbps);
}
const near = (value, target) => value > target * 0.85 && value < target * 1.15;

async function speedTests() {
  const own = await measureSpeed('hiz-ozel', { speedLimitKbps: 600 });
  check('indirmeye özel hız sınırı uygulanır (600 KB/s)', near(own, 600), `${own} KB/s`);
  storageService.settings.globalSpeedLimitKbps = 400;
  const both = await measureSpeed('hiz-ikisi', { speedLimitKbps: 2000 });
  storageService.settings.globalSpeedLimitKbps = 0;
  check('genel sınır özel sınırdan düşükse o geçerlidir (400 KB/s)', near(both, 400), `${both} KB/s`);
}

async function droppingServerTest() {
  // Her bağlantıyı 300 KB sonra keser: parça başına 6'dan fazla kopma gerekir
  const body = crypto.randomBytes(5 * 1024 * 1024);
  let drops = 0;
  const srv = await serve(body, (res, buf) => {
    if (buf.length <= 300 * 1024) return res.end(buf);
    res.write(buf.subarray(0, 300 * 1024), () => setTimeout(() => { drops++; res.destroy(); }, 40));
  });
  const e = newEngine('kopan', srv.url, { segmentsCount: 2 });
  await e.start();
  srv.close();
  check('bağlantıyı düzenli kesen sunucuda dosya yine de tam iner',
    e.status === 'completed' && drops > 12 && sha(fs.readFileSync(e.savePath)) === sha(body), `${e.status}, ${drops} kopma`);
}

async function noProgressTest() {
  const srv = await serve(Buffer.alloc(2 * 1024 * 1024), (res) => { res.write(Buffer.alloc(100)); setTimeout(() => res.destroy(), 10); });
  storageService.settings.maxRetries = 1;
  const e = newEngine('ilerlemeyen', srv.url, { segmentsCount: 1 });
  const run = e.start();
  await wait(50);
  storageService.settings.maxRetries = 5;
  await run;
  srv.close();
  check('hiç ilerlemeyen bağlantıda sonsuza dek denenmez', e.status === 'error', e.status);
}

async function pauseRaceTest() {
  const body = crypto.randomBytes(24 * 1024 * 1024);
  const srv = await serve(body, (res, buf) => {
    let p = 0;
    const go = () => {
      while (p < buf.length) {
        const ok = res.write(buf.subarray(p, p += 65536));
        if (!ok) { res.once('drain', go); return; }
      }
      res.end();
    };
    go();
  });
  const results = {};
  for (let i = 0; i < 12; i++) {
    const e = newEngine(`yaris${i}`, srv.url);
    let run = e.start();
    for (let k = 0; k < 4 && e.status === 'downloading'; k++) {
      await wait(8 + Math.random() * 25);
      if (e.status !== 'downloading') break;
      e.pause();
      run = e.start(); // link yenileme / kuyruk taşıma: aynı anda duraklat + devam
    }
    await run;
    while (e.status === 'merging') await wait(20);
    const key = e.status === 'completed' ? (sha(fs.readFileSync(e.savePath)) === sha(body) ? 'doğru' : 'BOZUK') : e.status;
    results[key] = (results[key] || 0) + 1;
    try { fs.rmSync(e.savePath); } catch (err) { /* oluşmadı */ }
  }
  srv.close();
  check('art arda anında duraklat/devam dosyayı bozmaz (12 deneme)', results['doğru'] === 12, JSON.stringify(results));
}

async function oversizedPartTest() {
  // Eski sürümden kalan, içine fazla veri karışmış parça: kırpılıp kullanılmamalı
  const body = crypto.randomBytes(2 * 1024 * 1024);
  const srv = await serve(body, sendAll);
  const dir = path.join(home, 'd');
  const temp = path.join(dir, '.tmp_fazla');
  fs.mkdirSync(temp, { recursive: true });
  fs.writeFileSync(path.join(temp, 'part_0.tmp'), crypto.randomBytes(1024 * 1024 + 500));
  const seg = (id, a, b) => ({ id, startByte: a, endByte: b, total: b - a + 1, completed: id === 0, tempFilePath: path.join(temp, `part_${id}.tmp`) });
  const e = newEngine('fazla', srv.url, { status: 'paused', totalSize: body.length, segments: [seg(0, 0, 1048575), seg(1, 1048576, body.length - 1)] });
  await e.start();
  srv.close();
  check('boyutu aşan parça baştan indirilir, dosya doğru tamamlanır', e.status === 'completed' && sha(fs.readFileSync(e.savePath)) === sha(body), `${e.status} ${e.errorMsg || ''}`);
}

async function filenameTests() {
  const latin1 = (s) => Buffer.from(s, 'utf8').toString('latin1'); // Node başlığı böyle okur
  const cases = [
    [latin1('attachment; filename="Türkiye raporu ışık.pdf"'), 'Türkiye raporu ışık.pdf'],
    ['attachment; filename="It\'s a test.pdf"', "It's a test.pdf"],
    ['attachment; filename="a;b (1).zip"', 'a;b (1).zip'],
    ["attachment; filename=\"fallback.zip\"; filename*=UTF-8''%C3%A7al%C4%B1%C5%9Fma.zip", 'çalışma.zip'],
    ["attachment; filename*=iso-8859-1'en'%A3%20rates.txt", '£ rates.txt'],
    ['attachment; filename=duz.zip', 'duz.zip'],
    ['inline; filename="50% off.zip"', '50% off.zip'],
    ['attachment; filename="tirnakli \\"ad\\".zip"', 'tirnakli "ad".zip'],
    ['attachment', '']
  ];
  const bad = cases.filter(([h, want]) => filenameFromContentDisposition(h) !== want);
  check(`Content-Disposition adları doğru çözülür (${cases.length} biçim)`, bad.length === 0, bad.map(([h]) => `${h} = ${filenameFromContentDisposition(h)}`).join(' | '));
  check('adresteki %20 ve Türkçe karakterler çözülür', filenameFromUrl('https://x.test/a/My%20File%20%C3%A7.zip?x=1') === 'My File ç.zip');

  // Uçtan uca: ham UTF-8 başlık + yol kaçışı denemesi
  const srv = net.createServer((c) => {
    c.on('error', () => {});
    c.once('data', (d) => {
      const name = String(d).includes('/kacis') ? '../../../kotu.exe' : 'Özgeçmiş ğüşiöç.pdf';
      c.end(Buffer.from(`HTTP/1.1 200 OK\r\nContent-Length: 5\r\nContent-Disposition: attachment; filename="${name}"\r\nConnection: close\r\n\r\n`, 'utf8'));
    });
  });
  await new Promise((r) => srv.listen(0, '127.0.0.1', r));
  const base = `http://127.0.0.1:${srv.address().port}`;
  check('sunucudan gelen Türkçe ad bozulmaz', (await DownloadEngine.inspectUrl(`${base}/x`)).filename === 'Özgeçmiş ğüşiöç.pdf');
  check('ad ile klasör dışına çıkılamaz', (await DownloadEngine.inspectUrl(`${base}/kacis`)).filename === 'kotu.exe');
  srv.close();
}

async function schedulerTests() {
  const { dueEvents } = await import('../src/services/Scheduler.js');
  const at = (day, h, m = 0) => new Date(2026, 11, day, h, m, 20); // 25 Aralık 2026 = Cuma
  const friday = { startTime: '23:00', stopTime: '06:00', days: [5] };
  check('gece aralığı başlar', Boolean(dueEvents(friday, at(25, 23)).start));
  check('gece aralığı ertesi sabah durur (yalnız Cuma seçili)', Boolean(dueEvents(friday, at(26, 6)).stop));
  check('gece yarısından sonra açılan uygulama aralığı sürdürür', dueEvents(friday, at(26, 2)).start === dueEvents(friday, at(25, 23)).start);
  check('seçili olmayan gecede çalışmaz', !dueEvents(friday, at(26, 23)).start && !dueEvents(friday, at(27, 6)).stop);
  const daily = { startTime: '02:00', stopTime: '08:00', days: [0, 1, 2, 3, 4, 5, 6] };
  check('başlangıç saatinden sonra açılan uygulama kuyruğu başlatır', Boolean(dueEvents(daily, at(27, 3)).start));
  check('aralık bittikten sonra başlatmaz ve geç durdurmaz', Object.keys(dueEvents(daily, at(27, 9))).length === 0);
  check('durdurma saati yoksa başlangıç yalnız kendi saatinde', Boolean(dueEvents({ ...daily, stopTime: '' }, at(27, 2)).start) && !dueEvents({ ...daily, stopTime: '' }, at(27, 3)).start);
}

async function canceledStartTest() {
  const { default: queueManager } = await import('../src/services/QueueManager.js');
  const body = crypto.randomBytes(300 * 1024);
  const srv = await serve(body, sendAll);
  const e = newEngine('iptalli', srv.url, { status: 'canceled' });
  queueManager.attachEngineListeners(e);
  queueManager.engines.set('iptalli', e);
  queueManager.startDownload('iptalli');
  const untouched = e.status === 'canceled';
  queueManager.startDownload('iptalli', { fromUser: true });
  for (let i = 0; i < 100 && e.status !== 'completed'; i++) await wait(50);
  srv.close();
  check('otomatik başlatma iptali ezmez, kullanıcı isteği başlatır', untouched && e.status === 'completed', e.status);
}

async function ytDlpChoiceTest() {
  const { ensureYtDlp, isRecentYtDlp } = await import('../src/services/VideoDownloader.js');
  const today = Date.UTC(2026, 11, 23);
  check('yt-dlp sürüm yaşı doğru değerlendirilir', isRecentYtDlp('2026.12.06', today) && isRecentYtDlp('2026.12.12.232815', today)
    && !isRecentYtDlp('2024.07.25', today) && !isRecentYtDlp('v22.1.0', today) && !isRecentYtDlp('', today));
  const own = path.join(home, '.deepnode', process.platform === 'win32' ? 'yt-dlp.exe' : 'yt-dlp');
  fs.mkdirSync(path.dirname(own), { recursive: true });
  fs.writeFileSync(own, Buffer.alloc(1100000));
  check('bilgisayarda yeni yt-dlp yoksa kendi kopyamız kullanılır', path.resolve(await ensureYtDlp()) === path.resolve(own));
}

console.log('Motor dayanıklılık testi:');
await filenameTests();
await schedulerTests();
await ytDlpChoiceTest();
await Promise.all([droppingServerTest(), oversizedPartTest(), canceledStartTest()]);
await noProgressTest();
await pauseRaceTest();
await speedTests(); // tek başına: hız ölçümü başka yükten etkilenmesin

console.log(`\n✅ ${passed} geçti, ${failed} kaldı\n`);
try { fs.rmSync(home, { recursive: true, force: true }); } catch (e) { /* temp */ }
process.exit(failed ? 1 : 0);
