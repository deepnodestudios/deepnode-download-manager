//! Motorun zor sunuculara karşı dayanıklılığı; gerçek bağlantılarla, uçtan uca.

use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
use std::sync::Arc;
use std::time::{Duration, Instant};

use ddm_core::item::{Item, Status};
use ddm_core::{AddRequest, Core};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::time::sleep;

/// `DDM_LOG=1` ile motorun günlüğünü gösterir.
struct Log;
impl log::Log for Log {
    fn enabled(&self, _: &log::Metadata) -> bool {
        std::env::var_os("DDM_LOG").is_some()
    }
    fn log(&self, record: &log::Record) {
        if self.enabled(record.metadata()) {
            println!("{} {}", ddm_core::now_ms() % 100_000, record.args());
        }
    }
    fn flush(&self) {}
}

fn random(len: usize) -> Vec<u8> {
    let mut state = 0x9E37_79B9_7F4A_7C15u64 ^ len as u64 ^ ddm_core::now_ms() as u64;
    (0..len)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state as u8
        })
        .collect()
}

fn sha(data: &[u8]) -> String {
    Sha256::digest(data).iter().map(|b| format!("{b:02x}")).collect()
}

#[derive(Default)]
struct Stats {
    active: AtomicUsize,
    peak: AtomicUsize,
    refused: AtomicUsize,
    drops: AtomicUsize,
}

#[derive(Clone, Copy)]
enum Mode {
    Plain,
    /// Her bağlantıyı bu kadar bayttan sonra keser
    Drop(usize),
    /// Aynı anda en çok bu kadar bağlantı; fazlasına durum kodu (0: koparır)
    Limit(usize, u16),
    /// Hep bu durum kodu
    Status(u16),
    /// 100 bayt verip keser
    Stuck,
    /// İstenenden farklı aralık gönderir
    WrongRange,
}

struct Site {
    url: String,
    stats: Arc<Stats>,
}

async fn site(body: Arc<Vec<u8>>, mode: Mode) -> Site {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/f.bin", listener.local_addr().unwrap());
    let stats = Arc::new(Stats::default());
    let shared = stats.clone();
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            tokio::spawn(answer(stream, body.clone(), mode, shared.clone()));
        }
    });
    Site { url, stats }
}

async fn answer(mut stream: TcpStream, body: Arc<Vec<u8>>, mode: Mode, stats: Arc<Stats>) {
    let mut head = vec![];
    while !head.ends_with(b"\r\n\r\n") {
        match stream.read_u8().await {
            Ok(b) => head.push(b),
            Err(_) => return,
        }
    }
    let head = String::from_utf8_lossy(&head).to_lowercase();
    let len = body.len();
    if head.starts_with("head") {
        let _ = stream.write_all(format!("HTTP/1.1 200 OK\r\nAccept-Ranges: bytes\r\nContent-Length: {len}\r\nConnection: close\r\n\r\n").as_bytes()).await;
        return;
    }
    let refuse = |code: u16| format!("HTTP/1.1 {code} X\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
    if let Mode::Status(code) = mode {
        let _ = stream.write_all(refuse(code).as_bytes()).await;
        return;
    }
    let now = stats.active.fetch_add(1, SeqCst) + 1;
    if let Mode::Limit(max, code) = mode {
        if now > max {
            stats.active.fetch_sub(1, SeqCst);
            stats.refused.fetch_add(1, SeqCst);
            if code > 0 {
                let _ = stream.write_all(refuse(code).as_bytes()).await;
            }
            return;
        }
    }
    stats.peak.fetch_max(now, SeqCst);
    let range = head.lines().find_map(|l| l.strip_prefix("range: bytes=")).map(|r| r.trim().to_string());
    let (from, to) = range.as_deref().and_then(|r| r.split_once('-')).map_or((0, len - 1), |(a, b)| (a.parse().unwrap(), b.parse().unwrap_or(len - 1)));
    let shown = if matches!(mode, Mode::WrongRange) && from > 0 { from + 1 } else { from };
    let head = format!(
        "HTTP/1.1 {} OK\r\nAccept-Ranges: bytes\r\nContent-Length: {}\r\n{}Connection: close\r\n\r\n",
        if range.is_some() { 206 } else { 200 },
        to - from + 1,
        if range.is_some() { format!("Content-Range: bytes {shown}-{to}/{len}\r\n") } else { String::new() }
    );
    let _ = stream.write_all(head.as_bytes()).await;
    let part = &body[from..=to];
    let _ = match mode {
        Mode::Drop(n) if part.len() > n => {
            stats.drops.fetch_add(1, SeqCst);
            let _ = stream.write_all(&part[..n]).await;
            stream.flush().await
        }
        Mode::Stuck => stream.write_all(&part[..100]).await,
        Mode::Limit(..) => {
            // İstekler gerçekten çakışsın
            for piece in part.chunks(32 * 1024) {
                if stream.write_all(piece).await.is_err() {
                    break;
                }
                sleep(Duration::from_millis(60)).await;
            }
            Ok(())
        }
        _ => stream.write_all(part).await,
    };
    let _ = stream.shutdown().await;
    stats.active.fetch_sub(1, SeqCst);
}

struct Bench {
    core: Arc<Core>,
    home: tempfile::TempDir,
}

impl Bench {
    fn new(settings: Value) -> Self {
        let _ = log::set_logger(&Log).map(|_| log::set_max_level(log::LevelFilter::Info));
        let home = tempfile::tempdir().unwrap();
        let core = Core::new(home.path(), home.path().join("bin"), tokio::runtime::Handle::current());
        core.change_settings(settings.as_object().unwrap().clone()).unwrap();
        Self { core, home }
    }

    async fn add(&self, url: &str, name: &str, segments: usize) -> Item {
        let request = AddRequest { url: url.into(), filename: Some(name.into()), segments: Some(segments), save_dir: Some(self.dir().to_string_lossy().into()), ..Default::default() };
        self.core.add(request).await.unwrap()
    }

    fn dir(&self) -> PathBuf {
        self.home.path().join("d")
    }

    async fn end(&self, id: &str) -> Item {
        let start = Instant::now();
        loop {
            let item = self.core.download(id).unwrap();
            if matches!(item.status, Status::Completed | Status::Error) {
                return item;
            }
            assert!(start.elapsed() < Duration::from_secs(58), "bitmedi: {item:?}");
            sleep(Duration::from_millis(20)).await;
        }
    }

    fn assert_file(&self, item: &Item, body: &[u8]) {
        assert_eq!(item.status, Status::Completed, "{:?}", item.error_msg);
        assert_eq!(sha(&std::fs::read(item.path().unwrap()).unwrap()), sha(body));
        assert_eq!(item.checksum.as_deref(), Some(sha(body).as_str()));
        let left: Vec<_> = std::fs::read_dir(self.dir()).unwrap().flatten().map(|f| f.file_name()).filter(|n| n.to_string_lossy().contains(".tmp")).collect();
        assert!(left.is_empty(), "artık: {left:?}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn dropping_server() {
    let body = Arc::new(random(5 * 1024 * 1024));
    let site = site(body.clone(), Mode::Drop(700 * 1024)).await;
    let bench = Bench::new(json!({"maxRetries": 1}));
    let item = bench.add(&site.url, "kopan.bin", 2).await;
    let item = bench.end(&item.id).await;
    bench.assert_file(&item, &body);
    assert!(site.stats.drops.load(SeqCst) >= 6);
}

#[tokio::test(flavor = "multi_thread")]
async fn connection_limits() {
    let body = Arc::new(random(4 * 1024 * 1024));
    let bench = Bench::new(json!({"maxRetries": 1, "maxConcurrentDownloads": 5}));
    let run = |max, code| {
        let (bench, body) = (&bench, &body);
        async move {
            let site = site(body.clone(), Mode::Limit(max, code)).await;
            let item = bench.add(&site.url, &format!("limit{max}.bin"), 8).await;
            let item = bench.end(&item.id).await;
            assert!(site.stats.refused.load(SeqCst) > 0);
            assert!(site.stats.peak.load(SeqCst) <= max);
            item
        }
    };
    let (a, b, c) = tokio::join!(run(2, 429), run(1, 429), run(3, 0));
    for item in [a, b, c] {
        bench.assert_file(&item, &body);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn hopeless_servers_end_in_error() {
    let body = Arc::new(random(2 * 1024 * 1024));
    let bench = Bench::new(json!({"maxRetries": 1}));
    let missing = site(body.clone(), Mode::Status(404)).await;
    let item = bench.add(&missing.url, "yok.bin", 4).await;
    let item = bench.end(&item.id).await;
    assert_eq!((item.error_kind(), item.retry_at), (Some("expired"), None));
    let stuck = site(body, Mode::Stuck).await;
    let item = bench.add(&stuck.url, "takilan.bin", 1).await;
    let item = bench.end(&item.id).await;
    assert_eq!(item.error_kind(), Some("network"), "{:?}", item.error_msg);
    assert!(item.retry_at.is_some());
    bench.core.pause(&item.id);
    let item = bench.core.download(&item.id).unwrap();
    assert_eq!((item.status, item.retry_at), (Status::Paused, None));
}

#[tokio::test(flavor = "multi_thread")]
async fn wrong_range_does_not_corrupt() {
    let body = Arc::new(random(3 * 1024 * 1024));
    let site = site(body.clone(), Mode::WrongRange).await;
    let bench = Bench::new(json!({}));
    let item = bench.add(&site.url, "aralik.bin", 4).await;
    let item = bench.end(&item.id).await;
    bench.assert_file(&item, &body);
}

#[tokio::test(flavor = "multi_thread")]
async fn pause_resume_race() {
    let body = Arc::new(random(24 * 1024 * 1024));
    let site = site(body.clone(), Mode::Plain).await;
    let bench = Bench::new(json!({}));
    for round in 0..12u64 {
        let item = bench.add(&site.url, &format!("yaris{round}.bin"), 8).await;
        for step in 0..6 {
            sleep(Duration::from_millis(3 + (round * 7 + step * 5) % 20)).await;
            bench.core.pause(&item.id);
            bench.core.start(&item.id, true);
        }
        let item = bench.end(&item.id).await;
        bench.assert_file(&item, &body);
        std::fs::remove_file(item.path().unwrap()).unwrap();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn restart_continues() {
    let body = Arc::new(random(6 * 1024 * 1024));
    let site = site(body.clone(), Mode::Plain).await;
    let bench = Bench::new(json!({"globalSpeedLimitKbps": 2000}));
    let item = bench.add(&site.url, "surer.bin", 4).await;
    // Yeni derlenmiş programı antivirüs yavaşlatabilir: süre değil ilerleme beklenir
    for _ in 0..200 {
        if bench.core.download(&item.id).unwrap().downloaded_bytes > 1_000_000 {
            break;
        }
        sleep(Duration::from_millis(50)).await;
    }
    bench.core.shutdown();
    let kept = bench.core.download(&item.id).unwrap();
    assert!(kept.downloaded_bytes > 500_000 && kept.status == Status::Paused, "{kept:?}");
    // Birinci parçaya fazladan veri karışmış: kırpılmaz, baştan iner
    let part = std::path::Path::new(&kept.segments[0].temp_file_path);
    std::fs::write(part, vec![7u8; 2 * 1024 * 1024]).unwrap();

    let core = Core::new(bench.home.path(), PathBuf::new(), tokio::runtime::Handle::current());
    core.change_settings(json!({"globalSpeedLimitKbps": 0}).as_object().unwrap().clone()).unwrap();
    core.resume_interrupted();
    let bench = Bench { core, home: bench.home };
    let item = bench.end(&item.id).await;
    bench.assert_file(&item, &body);
}

#[tokio::test(flavor = "multi_thread")]
async fn redownload_keeps_old_file_until_success() {
    let body = Arc::new(random(2 * 1024 * 1024));
    let good = site(body.clone(), Mode::Plain).await;
    let bad = site(body.clone(), Mode::Status(404)).await;
    let bench = Bench::new(json!({"maxRetries": 0}));
    let item = bench.add(&good.url, "eski.bin", 4).await;
    let item = bench.end(&item.id).await;
    let path = item.path().unwrap().to_path_buf();

    let again = bench.core.redownload(&item.id).await.unwrap();
    let again = bench.end(&again.id).await;
    bench.assert_file(&again, &body);
    assert_eq!(again.path().unwrap(), path);

    // Bağlantı ölmüş: eski dosya yerine döner, kayıt silinse de durur
    std::fs::write(&path, "değerli").unwrap();
    let dir = bench.dir();
    let mut dead = again.clone();
    dead.id = "dl_1_olu".into();
    dead.url = bad.url.clone();
    bench.core.remove_records(&[again.id]);
    bench.core.store.save_downloads(|| vec![dead]);
    let core = Core::new(bench.home.path(), PathBuf::new(), tokio::runtime::Handle::current());
    let bench = Bench { core, home: bench.home };
    let failed = bench.core.redownload("dl_1_olu").await.unwrap();
    assert_eq!(bench.end(&failed.id).await.status, Status::Error);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "değerli");
    bench.core.delete(&failed.id, true);
    sleep(Duration::from_millis(300)).await;
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "değerli");
    assert_eq!(std::fs::read_dir(dir).unwrap().count(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn overwrite_mode_never_loses_users_file() {
    let body = Arc::new(random(2 * 1024 * 1024));
    let site = site(body.clone(), Mode::Limit(8, 429)).await;
    let bench = Bench::new(json!({"duplicateAction": "overwrite"}));
    std::fs::create_dir_all(bench.dir()).unwrap();
    let path = bench.dir().join("belge.bin");
    std::fs::write(&path, "benim").unwrap();
    let item = bench.add(&site.url, "belge.bin", 2).await;
    sleep(Duration::from_millis(200)).await;
    bench.core.delete(&item.id, true);
    sleep(Duration::from_millis(500)).await;
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "benim");
    let item = bench.add(&site.url, "belge.bin", 2).await;
    let item = bench.end(&item.id).await;
    bench.assert_file(&item, &body);
}

/// Yalnız başına anlamlı: `cargo test --test engine speed -- --ignored`
#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn speed_limits() {
    let body = Arc::new(vec![65u8; 80 * 1024 * 1024]);
    let site = site(body, Mode::Plain).await;
    for (own, general, want) in [(600, 0, 600.0), (2000, 400, 400.0), (0, 5000, 5000.0)] {
        let bench = Bench::new(json!({"globalSpeedLimitKbps": general}));
        let item = bench.add(&site.url, "hiz.bin", 8).await;
        bench.core.set_speed_limit(&item.id, own);
        sleep(Duration::from_millis(2500)).await;
        let (from, at) = (bench.core.download(&item.id).unwrap().downloaded_bytes, Instant::now());
        sleep(Duration::from_secs(4)).await;
        let kbps = (bench.core.download(&item.id).unwrap().downloaded_bytes - from) as f64 / 1024.0 / at.elapsed().as_secs_f64();
        println!("sınır {want}: {kbps:.0} KB/s");
        assert!((kbps / want - 1.0).abs() < 0.15, "{kbps} / {want}");
        bench.core.shutdown();
    }
}
