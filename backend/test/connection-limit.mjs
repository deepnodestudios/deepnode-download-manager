// Bağlantı sayısını sınırlayan sunucular (GitHub #2) + bitince çerez temizliği.
import crypto from 'crypto';
import fs from 'fs';
import http from 'http';
import os from 'os';
import path from 'path';

const home = fs.mkdtempSync(path.join(os.tmpdir(), 'ddm-limit-test-'));
process.env.HOME = home;
process.env.USERPROFILE = home;

let passed = 0;
let failed = 0;
const check = (name, ok, detail = '') => {
  if (ok) { passed++; console.log(`  ✓ ${name}`); }
  else { failed++; console.log(`  ✗ ${name}${detail ? ' → ' + detail : ''}`); }
};

// 4 MB rastgele içerik: parçalar yanlış birleşirse özet tutmaz
const body = crypto.randomBytes(4 * 1024 * 1024);
const sha = (b) => crypto.createHash('sha256').update(b).digest('hex');

// refuse: 'status' -> 429, 'reset' -> bağlantıyı koparır, number -> hep o durum kodu
async function startServer({ maxConn, refuse }) {
  const stat = { active: 0, peak: 0, refused: 0 };
  const srv = http.createServer((req, res) => {
    const base = { 'Accept-Ranges': 'bytes', 'Content-Type': 'application/octet-stream' };
    if (req.method === 'HEAD') { res.writeHead(200, { ...base, 'Content-Length': body.length }); return res.end(); }
    if (typeof refuse === 'number') { stat.refused++; res.writeHead(refuse); return res.end(); }
    if (stat.active >= maxConn) {
      stat.refused++;
      if (refuse === 'reset') return req.socket.destroy();
      res.writeHead(429);
      return res.end();
    }
    stat.active++;
    stat.peak = Math.max(stat.peak, stat.active);
    const m = /bytes=(\d+)-(\d*)/.exec(req.headers.range || '');
    const start = m ? Number(m[1]) : 0;
    const end = m && m[2] ? Number(m[2]) : body.length - 1;
    res.writeHead(206, { ...base, 'Content-Length': end - start + 1, 'Content-Range': `bytes ${start}-${end}/${body.length}` });
    let pos = start;
    const timer = setInterval(() => { // parça ~2 sn sürer: istekler gerçekten çakışır
      const next = Math.min(pos + 32 * 1024, end + 1);
      res.write(body.subarray(pos, next));
      pos = next;
      if (pos > end) { clearInterval(timer); res.end(); }
    }, 120);
    res.on('close', () => { clearInterval(timer); stat.active--; });
  });
  await new Promise((r) => srv.listen(0, '127.0.0.1', r));
  return { stat, url: `http://127.0.0.1:${srv.address().port}/f.bin`, close: () => { srv.closeAllConnections(); srv.close(); } };
}

const { DownloadEngine } = await import('../src/services/DownloadEngine.js');
const { default: storageService } = await import('../src/services/StorageService.js');
storageService.settings.maxRetries = 1;

async function run(id, serverOpts, headers) {
  const s = await startServer(serverOpts);
  const engine = new DownloadEngine({ id, url: s.url, filename: `${id}.bin`, saveDir: path.join(home, 'd'), segmentsCount: 8, headers });
  engine.on('error', () => {});
  await engine.start();
  s.close();
  const ok = engine.status === 'completed' && sha(fs.readFileSync(engine.savePath)) === sha(body);
  return { engine, ok, stat: s.stat, detail: `${engine.status} ${engine.errorMsg || ''}` };
}

console.log('Bağlantı sınırı testi:');
const [r429, one, reset, missing] = await Promise.all([
  run('limit429', { maxConn: 2, refuse: 'status' }, { Cookie: 'oturum=gizli', Referer: 'http://site/' }),
  run('limit1', { maxConn: 1, refuse: 'status' }),
  run('reset', { maxConn: 3, refuse: 'reset' }),
  run('missing', { maxConn: 0, refuse: 404 })
]);
check('429 ile 2 bağlantıya sınırlayan sunucu: dosya tam ve doğru indi', r429.ok, r429.detail);
check('429: sunucu gerçekten reddetti ve sınır aşılmadı', r429.stat.refused > 0 && r429.stat.peak === 2);
check('tek bağlantıya izin veren sunucu: dosya tam ve doğru indi', one.ok, one.detail);
check('fazla bağlantıyı koparan sunucu: dosya tam ve doğru indi', reset.ok, reset.detail);
check('404: indirme eskisi gibi hataya düşer', missing.engine.status === 'error' && /404/.test(missing.engine.errorMsg));

const saved = r429.engine.toSnapshot({ secrets: true });
check('biten indirmede çerez diske yazılmaz, referer kalır', !saved.headers.Cookie && saved.headers.Referer === 'http://site/');
const paused = new DownloadEngine({ id: 'p', url: 'http://x/a.zip', filename: 'a.zip', saveDir: home, status: 'paused', headers: { Cookie: 'a=1' } });
check('yarım indirmede çerez korunur (devam edebilsin)', paused.toSnapshot({ secrets: true }).headers.Cookie === 'a=1');

// Eski sürümden kalan kayıt: açılışta biten indirmenin çerezi (yedek dosyada da) silinir
const listFile = path.join(home, '.deepnode', 'downloads.json');
const rec = (id, status) => ({ id, status, url: 'http://x/a.zip', filename: `${id}.zip`, saveDir: home, headers: { Cookie: `${id}=1`, Referer: 'r' } });
fs.writeFileSync(listFile, JSON.stringify([rec('biten', 'completed'), rec('yarim', 'paused')]));
await import('../src/services/QueueManager.js');
const onDisk = fs.readFileSync(listFile, 'utf8');
check('açılışta eski biten kayıtların çerezi silinir, yarım kalanınki korunur', !onDisk.includes('biten=1') && onDisk.includes('yarim=1') && onDisk.includes('"biten"'));
check('.bak yedeğinde de çerez kalmaz', !fs.readFileSync(`${listFile}.bak`, 'utf8').includes('biten=1'));

// Biten indirmede çerez diskte yok ama aynı oturumda "Yeniden İndir" onu kullanabilmeli
const { default: queueManager } = await import('../src/services/QueueManager.js');
const site = await startServer({ maxConn: 8, refuse: 'status' });
storageService.settings.autoStartDownloads = false;
const oldEngine = new DownloadEngine({ id: 'yeniden', url: site.url, filename: 'y.bin', saveDir: path.join(home, 'y'), status: 'completed', headers: { Cookie: 'oturum=canli' } });
queueManager.engines.set('yeniden', oldEngine);
const again = await queueManager.redownload('yeniden');
check('aynı oturumda yeniden indirme çerezi korur', queueManager.engines.get(again.id).headers.Cookie === 'oturum=canli');
queueManager.engines.get(again.id)._connLimitAt = Date.now();
queueManager.updateDownloadUrl(again.id, 'http://baska.test/f.bin');
check('adres değişince öğrenilen bağlantı sınırı sıfırlanır', queueManager.engines.get(again.id)._connLimitAt === 0);
site.close();

console.log(`\n✅ ${passed} geçti, ${failed} kaldı\n`);
try { fs.rmSync(home, { recursive: true, force: true }); } catch (e) { /* temp */ }
process.exit(failed ? 1 : 0);
