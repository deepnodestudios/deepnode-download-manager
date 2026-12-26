//! Çok bağlantılı dosya indirme motoru.
//!
//! Her çalışmanın bir numarası ve iptal anahtarı vardır; duraklatma ikisini de geçersiz kılar.
//! Çalışmalar `run_lock` ile sıraya girer: yenisi, eskisinin diske son yazması bitmeden başlamaz.
//! Bu yüzden indirme kodu iptalde hiçbir zaman yarıda düşürülmez, kendisi döner.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures_util::stream::{FuturesUnordered, StreamExt};
use reqwest::Method;
use sha2::{Digest, Sha256};
use tokio::io::AsyncWriteExt;
use tokio_util::sync::CancellationToken;

use crate::errors::{io_text, request_text};
use crate::http::{timeout_text, USER_AGENT};
use crate::item::{header, Headers, Item, Segment, Status};
use crate::queue::{Core, Entry};

/// Bundan az ilerleme "veri indi" sayılmaz: birkaç bayt verip kesen sunucuda sonsuza dek denenmez.
const MIN_PROGRESS: i64 = 16 * 1024;
/// Öğrenilen bağlantı sınırı kısa süre hatırlanır: geçici yoğunluk kalıcı yavaşlığa dönüşmesin.
const CONN_LIMIT_TTL: Duration = Duration::from_secs(600);
const SPLIT_MIN: i64 = 1024 * 1024;

#[derive(Debug, PartialEq)]
enum Why {
    Failed,
    /// Sunucu aralık isteğini yok saydı: tek parçaya düşülmeli
    RangeIgnored,
    /// Sunucu bu kadar bağlantıyı kabul etmiyor: parça kuyruğa döner
    TooMany,
}

#[derive(Debug)]
struct Failure {
    text: String,
    why: Why,
    status: u16,
    retry_after: Duration,
}

impl From<String> for Failure {
    fn from(text: String) -> Self {
        Self { text, why: Why::Failed, status: 0, retry_after: Duration::ZERO }
    }
}

impl Failure {
    fn refused(&self) -> bool {
        matches!(self.status, 429 | 503)
    }
    /// Dosya yok: beklemekle düzelmez, bir kez daha denemek yeter. 403 ve 410 burada değil: o sırada
    /// sayfadan taze bağlantı aranır (`link_expired`).
    fn permanent(&self) -> bool {
        self.status == 404
    }
    /// 403/404 gibi kalıcı yanıtlar buraya girmez.
    fn overload(&self) -> bool {
        matches!(self.status, 0 | 408 | 429 | 500..)
    }
}

fn parse_retry_after(value: &str) -> Duration {
    match value.trim().parse::<u64>() {
        Ok(seconds) => Duration::from_secs(seconds),
        Err(_) => httpdate::parse_http_date(value).ok().and_then(|t| t.duration_since(std::time::SystemTime::now()).ok()).unwrap_or_default(),
    }
}

fn size_on_disk(path: &str) -> i64 {
    std::fs::metadata(path).map(|m| m.len() as i64).unwrap_or(0)
}

/// Parçaların ilerlemesini diskteki gerçek boyuttan okur.
pub(crate) fn sync_with_disk(item: &mut Item) {
    let dir = item.temp_dir();
    for segment in &mut item.segments {
        if segment.temp_file_path.is_empty() {
            segment.temp_file_path = dir.join(format!("part_{}.tmp", segment.id)).to_string_lossy().into_owned();
        }
        let mut on_disk = size_on_disk(&segment.temp_file_path);
        // Olması gerekenden büyük parçaya fazladan veri karışmıştır; hangi baytın yanlış olduğu
        // bilinemez: kırpılmaz, baştan indirilir
        if segment.total > 0 && on_disk > segment.total {
            let _ = std::fs::remove_file(&segment.temp_file_path);
            on_disk = 0;
        }
        segment.downloaded = on_disk;
        segment.completed = if segment.total > 0 { on_disk >= segment.total } else { segment.completed };
    }
    if !item.segments.is_empty() {
        item.downloaded_bytes = item.segment_bytes();
    }
}

fn split(item: &mut Item, count: usize) {
    let dir = item.temp_dir();
    let chunk = item.total_size / count as i64;
    item.segments = (0..count)
        .map(|i| {
            let start = i as i64 * chunk;
            let end = if i == count - 1 { item.total_size - 1 } else { start + chunk - 1 };
            Segment {
                id: i,
                start_byte: start,
                end_byte: end,
                total: end - start + 1,
                temp_file_path: dir.join(format!("part_{i}.tmp")).to_string_lossy().into_owned(),
                ..Segment::default()
            }
        })
        .collect();
}

struct AbortOnDrop(tokio::task::JoinHandle<()>);
impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

async fn sleep_unless(stop: &CancellationToken, time: Duration) {
    tokio::select! {
        _ = stop.cancelled() => {}
        _ = tokio::time::sleep(time) => {}
    }
}

/// Tek bir çalışma boyunca değişmeyenler.
struct Job {
    core: Arc<Core>,
    entry: Arc<Entry>,
    run: u64,
    cancel: CancellationToken,
    /// O an açık bağlantı sayısı
    active: AtomicUsize,
    /// O an veri alan bağlantılar ve görülen en yüksek sayıları: sunucunun gerçekten taşıdığı
    receiving: AtomicUsize,
    carried: AtomicUsize,
}

impl Core {
    pub(crate) async fn run_file(self: Arc<Self>, entry: Arc<Entry>, run: u64, cancel: CancellationToken) {
        let _turn = entry.run_lock.lock().await;
        let job = Job { core: self.clone(), entry: entry.clone(), run, cancel, active: AtomicUsize::new(0), receiving: AtomicUsize::new(0), carried: AtomicUsize::new(0) };
        match job.download().await {
            Ok(()) => {}
            Err(text) => self.fail(&entry, run, text),
        }
    }
}

impl Job {
    /// Kayıt üzerinde değişiklik; çalışma artık geçerli değilse hiçbir şey yapmaz.
    fn edit<R>(&self, change: impl FnOnce(&mut Item) -> R) -> Option<R> {
        let mut st = self.entry.st.lock();
        (st.run == self.run).then(|| change(&mut st.item))
    }

    fn stopped(&self) -> bool {
        self.cancel.is_cancelled()
    }

    async fn download(&self) -> Result<(), String> {
        if self.stopped() {
            return Ok(());
        }
        let Some((save_dir, temp_dir)) = self.edit(|i| {
            sync_with_disk(i);
            (i.save_dir.clone(), i.temp_dir())
        }) else {
            return Ok(());
        };
        std::fs::create_dir_all(&save_dir).and_then(|_| std::fs::create_dir_all(&temp_dir)).map_err(|e| io_text(&e))?;

        let Some((url, headers, unknown)) =
            self.edit(|i| (i.url.clone(), i.headers.clone(), i.total_size == 0 || i.segments.is_empty()))
        else {
            return Ok(());
        };
        if unknown {
            let info = tokio::select! {
                _ = self.cancel.cancelled() => return Ok(()),
                info = self.core.http.inspect(&self.core.store, &url, &headers) => info,
            };
            self.edit(|i| {
                i.total_size = info.total_size;
                if info.final_url != i.url {
                    i.resolved_url = Some(info.final_url.clone());
                }
                let count = if info.accept_ranges && i.total_size > SPLIT_MIN { i.segments_count.max(1) } else { 1 };
                split(i, count);
                sync_with_disk(i); // boyutu bilinmeyen indirme kaldığı yerden sürsün
            });
        }

        let ticker = AbortOnDrop(tokio::spawn(track_speed(self.core.clone(), self.entry.clone(), self.run)));
        let mut result = self.run_segments().await;
        if matches!(&result, Err(f) if f.why == Why::RangeIgnored) && !self.stopped() {
            log::warn!("[{}] sunucu parçalı indirmeyi desteklemiyor, tek bağlantıya düşülüyor", self.entry.id);
            let _ = std::fs::remove_dir_all(&temp_dir);
            std::fs::create_dir_all(&temp_dir).map_err(|e| io_text(&e))?;
            self.edit(|i| {
                split(i, 1);
                i.downloaded_bytes = 0;
            });
            result = self.run_segments().await;
        }
        drop(ticker);
        if self.stopped() {
            return Ok(());
        }
        result.map_err(|f| f.text)?;

        let left = self.edit(|i| i.segments.iter().filter(|s| !s.completed).count()).unwrap_or(0);
        if left > 0 {
            return Err(format!("Download incomplete ({left} segment(s) unfinished)"));
        }
        self.merge().await
    }

    /// Parçaları bağlantı havuzuyla indirir. Bazı sunucular bağlantı sayısını sınırlar (ör. 8
    /// isteğin 6'sına 429): reddedilen parça kuyruğa döner, havuz kabul edilen sayıya küçülür.
    /// Her küçülme sınırı azalttığı için döngü sonludur.
    async fn run_segments(&self) -> Result<(), Failure> {
        let Some(mut queue) = self.edit(|i| {
            i.segments.iter().enumerate().filter(|(_, s)| !s.completed).map(|(n, _)| n).collect::<std::collections::VecDeque<_>>()
        }) else {
            return Ok(());
        };
        let token = self.cancel.child_token(); // `running`den önce: ondan uzun yaşamalı
        let stop = &token;
        let known = self.entry.st.lock().conn_limit.filter(|(_, at)| at.elapsed() < CONN_LIMIT_TTL).map(|(n, _)| n);
        let mut limit = known.unwrap_or(queue.len()).clamp(1, queue.len().max(1));
        let mut running = FuturesUnordered::new();
        let mut first_error: Option<Failure> = None;
        loop {
            while first_error.is_none() && !self.stopped() && running.len() < limit {
                let Some(index) = queue.pop_front() else { break };
                self.active.fetch_add(1, Ordering::SeqCst);
                running.push(async move {
                    let result = self.segment(index, stop).await;
                    self.active.fetch_sub(1, Ordering::SeqCst);
                    (index, result)
                });
            }
            let Some((index, result)) = running.next().await else { break };
            match result {
                Ok(()) => {}
                Err(f) if f.why == Why::TooMany => {
                    limit = running.len().max(self.carried.load(Ordering::SeqCst)).min(limit - 1).max(1);
                    self.entry.st.lock().conn_limit = Some((limit, Instant::now()));
                    queue.push_front(index);
                }
                Err(f) => {
                    first_error.get_or_insert(f);
                    break;
                }
            }
        }
        if first_error.is_some() {
            // Diğer bağlantılar da kapansın. Düşürülmez, beklenir: süren yazma arka planda bitebilirdi
            stop.cancel();
            while running.next().await.is_some() {}
        }
        match first_error {
            Some(f) => Err(f),
            None => Ok(()),
        }
    }

    /// Bir parçayı, koptukça diskteki yerden sürdürerek indirir.
    async fn segment(&self, index: usize, stop: &CancellationToken) -> Result<(), Failure> {
        let Some(path) = self.edit(|i| i.segments[index].temp_file_path.clone()) else { return Ok(()) };
        let max = self.core.store.with_settings(|s| s.max_retries);
        let mut best = size_on_disk(&path);
        let mut refusals = 0;
        let mut attempt = 0;
        loop {
            if stop.is_cancelled() {
                return Ok(());
            }
            let crowd = self.active.load(Ordering::SeqCst);
            let failure = match self.attempt(index, stop).await {
                Ok(()) => return Ok(()),
                Err(f) => f,
            };
            if stop.is_cancelled() {
                return Ok(());
            }
            if failure.why == Why::RangeIgnored {
                return Err(failure);
            }
            // Sunucu çalışıyor ama bu bağlantıyı almıyor: daha azıyla sürdürülebilir. Diğerleri tam
            // bu anda bitmiş olabilir; bu yüzden denemenin başındaki sayıya bakılır
            let crowded = crowd > 1 && (self.active.load(Ordering::SeqCst) > 1 || self.carried.load(Ordering::SeqCst) > 0);
            // Koptu ama arada veri indi: hat çalışıyor, deneme hakkı yenilenir
            let size = size_on_disk(&path);
            if size - best >= MIN_PROGRESS {
                best = size;
                attempt = 0;
                refusals = 0;
            }
            if failure.refused() && crowded {
                // Yeni biten parçanın bağlantısı sunucuda henüz kapanmamış olabilir: bir kez bekle
                refusals += 1;
                if refusals > 1 {
                    return Err(Failure { why: Why::TooMany, ..failure });
                }
                sleep_unless(stop, Duration::from_secs(1)).await;
                continue;
            }
            if attempt >= if failure.permanent() { max.min(1) } else { max } {
                // Fazla bağlantıyı 429 yerine kopararak reddeden sunucu: diğerleri sürsün
                let why = if failure.overload() && crowded { Why::TooMany } else { Why::Failed };
                return Err(Failure { why, ..failure });
            }
            let wait = if failure.refused() {
                failure.retry_after.max(Duration::from_secs((5u64 << attempt.min(6)).min(60))).min(Duration::from_secs(120))
            } else {
                Duration::from_secs((1u64 << attempt.min(6)).min(15))
            };
            log::info!("[{}] parça {index}: {} — {wait:?} sonra yeniden", self.entry.id, failure.text);
            attempt += 1;
            sleep_unless(stop, wait).await;
        }
    }

    async fn attempt(&self, index: usize, stop: &CancellationToken) -> Result<(), Failure> {
        let Some((segment, many, known_size, url, original, headers)) = self.edit(|i| {
            sync_one(i, index);
            (
                i.segments[index].clone(),
                i.segments.len() > 1,
                i.total_size > 0,
                i.resolved_url.clone().unwrap_or_else(|| i.url.clone()),
                i.url.clone(),
                request_headers(i),
            )
        }) else {
            return Ok(());
        };
        if segment.completed {
            return Ok(());
        }
        let mut headers = headers;
        let mut have = segment.downloaded;
        let from = segment.start_byte + have;
        let ranged = if known_size && many {
            headers.insert("Range".into(), format!("bytes={from}-{}", segment.end_byte));
            true
        } else if have > 0 {
            headers.insert("Range".into(), format!("bytes={from}-"));
            true
        } else {
            false
        };

        let timeout = Duration::from_secs(self.core.store.with_settings(|s| s.connection_timeout_sec).max(1));
        let (mut response, last) = tokio::select! {
            _ = stop.cancelled() => return Ok(()),
            r = self.core.http.request(&self.core.store, Method::GET, &url, &headers, timeout) => r?,
        };
        if last != original {
            self.edit(|i| i.resolved_url = Some(last));
        }

        let status = response.status().as_u16();
        if status != 200 && status != 206 {
            if matches!(status, 403 | 410) {
                self.core.link_expired(&self.entry);
            }
            let retry_after = response.headers().get("retry-after").and_then(|v| v.to_str().ok()).map(parse_retry_after).unwrap_or_default();
            return Err(Failure { text: format!("Server responded with status code {status}"), why: Why::Failed, status, retry_after });
        }
        if ranged && status == 200 {
            // Aralık yok sayılmış, dosyanın tamamı geliyor
            if many {
                return Err(Failure { why: Why::RangeIgnored, ..Failure::from("Server ignored Range request".to_string()) });
            }
            have = 0;
        }
        // Yanlış aralık gönderen sunucu dosyayı sessizce bozardı
        if ranged && status == 206 {
            let start = response
                .headers()
                .get("content-range")
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.trim().strip_prefix("bytes ")?.split('-').next()?.trim().parse::<i64>().ok());
            if start.is_some_and(|s| s != from) {
                return Err(Failure { why: Why::RangeIgnored, ..Failure::from("Server sent a different range".to_string()) });
            }
        }

        let file = tokio::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .append(have > 0)
            .truncate(have == 0)
            .open(&segment.temp_file_path)
            .await
            .map_err(|e| io_text(&e))?;
        let mut file = tokio::io::BufWriter::with_capacity(256 * 1024, file);
        if have != segment.downloaded {
            self.edit(|i| {
                i.segments[index].downloaded = have;
                i.downloaded_bytes = i.segment_bytes();
            });
        }

        self.carried.fetch_max(self.receiving.fetch_add(1, Ordering::SeqCst) + 1, Ordering::SeqCst);
        let received = self.receive(&mut response, &mut file, index, segment.total, have, timeout, stop).await;
        self.receiving.fetch_sub(1, Ordering::SeqCst);
        // İnen veri atılmaz; yazma bitmeden de dönülmez (kaldığı yer diskteki boyuttan okunur)
        let flushed = file.flush().await.map_err(|e| Failure::from(io_text(&e)));
        let have = received?;
        flushed?;
        if stop.is_cancelled() {
            return Ok(());
        }
        if segment.total > 0 && have < segment.total {
            return Err("Connection closed early (incomplete data)".to_string().into());
        }
        self.edit(|i| i.segments[index].completed = true);
        Ok(())
    }

    async fn receive(
        &self,
        response: &mut reqwest::Response,
        file: &mut (impl AsyncWriteExt + Unpin),
        index: usize,
        total: i64,
        mut have: i64,
        timeout: Duration,
        stop: &CancellationToken,
    ) -> Result<i64, Failure> {
        loop {
            let (own, general) = self.core.speed_limits(&self.entry);
            let delay = self.core.limiter.delay(general).max(self.entry.limiter.delay(own));
            if let Some(delay) = delay {
                sleep_unless(stop, delay).await;
                if stop.is_cancelled() {
                    return Ok(have);
                }
                continue;
            }
            let chunk = tokio::select! {
                _ = stop.cancelled() => return Ok(have),
                chunk = tokio::time::timeout(timeout, response.chunk()) => chunk,
            };
            let chunk = chunk.map_err(|_| timeout_text(timeout))?.map_err(|e| match request_text(&e) {
                // Sunucu gövdeyi yarıda kesti
                text if e.is_body() || e.is_decode() => format!("Connection lost ({text})"),
                text => text,
            })?;
            let Some(mut chunk) = chunk else { return Ok(have) };
            // Bazı sunucular aralığın bitişini yok sayıp dosyanın sonuna kadar gönderir: fazlası kırpılır
            let mut full = false;
            if total > 0 && have + chunk.len() as i64 >= total {
                chunk.truncate((total - have) as usize);
                full = true;
            }
            file.write_all(&chunk).await.map_err(|e| io_text(&e))?;
            let n = chunk.len();
            have += n as i64;
            self.edit(|i| {
                i.segments[index].downloaded = have;
                i.downloaded_bytes += n as i64;
            });
            self.core.limiter.consume(n, general);
            self.entry.limiter.consume(n, own);
            if full {
                return Ok(have);
            }
        }
    }

    /// Parçaları geçici bir dosyada birleştirir; ancak her şey yolundaysa asıl ada taşır.
    async fn merge(&self) -> Result<(), String> {
        let Some((parts, target, total)) = self.edit(|i| {
            i.status = Status::Merging;
            i.percent = Some(0);
            i.speed = 0;
            i.eta = 0;
            let parts: Vec<PathBuf> = i.segments.iter().map(|s| PathBuf::from(&s.temp_file_path)).collect();
            (parts, Path::new(&i.save_dir).join(&i.filename), i.total_size)
        }) else {
            return Ok(());
        };
        self.core.changed();
        let tmp = with_suffix(&target, &format!(".ddm-merge-{}.tmp", crate::random_tag(8)));
        let (out, cancel) = (tmp.clone(), self.cancel.clone());
        let (core, entry, run) = (self.core.clone(), self.entry.clone(), self.run);
        let progress = move |percent| {
            let mut st = entry.st.lock();
            if st.run == run {
                st.item.percent = Some(percent);
                drop(st);
                core.changed();
            }
        };
        let merged = tokio::task::spawn_blocking(move || join_parts(&parts, &out, total, &cancel, progress)).await;
        let checksum = match merged.map_err(|e| e.to_string()).and_then(|r| r) {
            Ok(Some(checksum)) => checksum,
            other => {
                let _ = std::fs::remove_file(&tmp);
                return other.map(|_| ()); // durduruldu ya da hata
            }
        };

        // Kilit altında: araya duraklatma, silme ya da yeniden adlandırma girmesin
        let mut st = self.entry.st.lock();
        if st.run != self.run {
            drop(st);
            let _ = std::fs::remove_file(&tmp);
            return Ok(());
        }
        let target = Path::new(&st.item.save_dir).join(&st.item.filename);
        if let Err(e) = put_in_place(&tmp, &target) {
            drop(st);
            let _ = std::fs::remove_file(&tmp);
            return Err(format!("Could not finalize download: {}", io_text(&e)));
        }
        let _ = std::fs::remove_dir_all(st.item.temp_dir());
        let item = &mut st.item;
        item.total_size = size_on_disk(&target.to_string_lossy());
        item.downloaded_bytes = item.total_size;
        item.save_path = Some(target.to_string_lossy().into_owned());
        item.checksum = Some(checksum);
        item.status = Status::Completed;
        st.owns_final = true;
        drop(st);
        self.core.completed(&self.entry);
        Ok(())
    }
}

fn sync_one(item: &mut Item, index: usize) {
    let segment = &mut item.segments[index];
    let on_disk = size_on_disk(&segment.temp_file_path);
    if segment.total > 0 && on_disk > segment.total {
        let _ = std::fs::remove_file(&segment.temp_file_path);
        segment.downloaded = 0;
    } else {
        segment.downloaded = on_disk;
        segment.completed = segment.total > 0 && on_disk == segment.total;
    }
    // Toplam, parçalardan yeniden türetilir: yoksa yeniden denemelerde %100'ü aşardı
    item.downloaded_bytes = item.segment_bytes();
}

fn request_headers(item: &Item) -> Headers {
    let mut headers = item.headers.clone();
    if header(&headers, "user-agent").is_none() {
        headers.insert("User-Agent".into(), USER_AGENT.into());
    }
    if let Some(referer) = item.referer.as_ref().filter(|_| header(&headers, "referer").is_none()) {
        headers.insert("Referer".into(), referer.clone());
    }
    headers
}

pub(crate) fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(suffix);
    PathBuf::from(name)
}

/// Var olan hedefi önce kenara alır; taşıma başarısız olursa geri koyar.
fn put_in_place(from: &Path, to: &Path) -> std::io::Result<()> {
    if !to.exists() {
        return std::fs::rename(from, to);
    }
    let old = with_suffix(to, &format!(".ddm-old-{}", crate::random_tag(8)));
    std::fs::rename(to, &old)?;
    if let Err(e) = std::fs::rename(from, to) {
        let _ = std::fs::rename(&old, to);
        return Err(e);
    }
    let _ = std::fs::remove_file(&old);
    Ok(())
}

/// Sıralı kopya; SHA-256 aynı geçişte hesaplanır (dosya ikinci kez okunmaz). `None`: durduruldu.
fn join_parts(
    parts: &[PathBuf],
    out: &Path,
    total: i64,
    cancel: &CancellationToken,
    progress: impl Fn(i64),
) -> Result<Option<String>, String> {
    use std::io::{Read, Write};
    let mut target = std::fs::File::create(out).map_err(|e| io_text(&e))?;
    let mut hash = Sha256::new();
    let mut buffer = vec![0u8; 1024 * 1024];
    let mut written = 0i64;
    let mut shown = 0;
    for (n, part) in parts.iter().enumerate() {
        let mut source = std::fs::File::open(part).map_err(|e| format!("Missing segment file (part {n}): {}", io_text(&e)))?;
        loop {
            if cancel.is_cancelled() {
                return Ok(None);
            }
            let n = source.read(&mut buffer).map_err(|e| io_text(&e))?;
            if n == 0 {
                break;
            }
            target.write_all(&buffer[..n]).map_err(|e| io_text(&e))?;
            hash.update(&buffer[..n]);
            written += n as i64;
            let percent = (written * 100).checked_div(total).unwrap_or(0).min(99);
            if percent != shown {
                shown = percent;
                progress(percent);
            }
        }
    }
    if total > 0 && written != total {
        return Err(format!("Merged size mismatch ({written}/{total})"));
    }
    Ok(Some(hash.finalize().iter().map(|b| format!("{b:02x}")).collect()))
}

async fn track_speed(core: Arc<Core>, entry: Arc<Entry>, run: u64) {
    let mut last = (entry.st.lock().item.downloaded_bytes, Instant::now());
    let mut smooth: Option<f64> = None;
    let mut tick = tokio::time::interval(Duration::from_millis(250));
    tick.tick().await;
    loop {
        tick.tick().await;
        {
            let mut st = entry.st.lock();
            if st.run != run || st.item.status != Status::Downloading {
                return;
            }
            let item = &mut st.item;
            let now = (item.downloaded_bytes, Instant::now());
            let current = (now.0 - last.0).max(0) as f64 / now.1.duration_since(last.1).as_secs_f64().max(0.001);
            last = now;
            // Yumuşatma: rakam ve kalan süre her çeyrek saniyede zıplamasın
            let speed = smooth.map_or(current, |s| s + (current - s) * 0.25);
            smooth = Some(speed);
            item.speed = speed.round() as i64;
            let left = (item.total_size - item.downloaded_bytes).max(0);
            item.eta = if speed >= 1.0 { (left as f64 / speed).round() as i64 } else { 0 };
        }
        core.changed();
    }
}
