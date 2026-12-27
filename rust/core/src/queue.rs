//! İndirme listesi ve kuyruk: uygulamanın bütün durumu burada toplanır.
//!
//! Kilit sırası: `slots` → `entries` → `Entry::st`. Bir kaydın kilidi tutulurken liste ya da başka
//! bir kayıt kilitlenmez.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use tokio::runtime::Handle;
use tokio::sync::broadcast;
use tokio_util::sync::CancellationToken;
use url::Url;

use crate::engine::with_suffix;
use crate::errors::{classify, io_text};
use crate::item::{is_credential, Headers, Item, Kind, Priority, Status};
use crate::limiter::Limiter;
use crate::paths::{extname, numbered_name, safe_name, same_path};
use crate::storage::{category_for, Storage};
use crate::{capture, http, now_ms, random_tag, scheduler, server, sniffer, update, video, ytdlp};

/// Uygulama katmanının tepki vereceği olaylar. Liste değişiklikleri buradan değil,
/// `Core::revision` üzerinden izlenir.
#[derive(Clone, Debug)]
pub enum AppEvent {
    PromptAdd(capture::Prompt),
    PromptBatch(Vec<String>),
    OpenProgress(String),
    Completed(Box<Item>),
    /// Kuyruk boşaldı; en az bir indirme tamamlandı
    AllComplete,
    SchedulerAction(String),
    VirusFound { filename: String },
    SettingsChanged,
    QuitForUpdate,
    /// Eklentiden "DeepNode'u aç"
    ShowWindow,
    ServerReady(u16),
    ServerFailed(String),
}

pub struct Entry {
    pub id: String,
    pub(crate) st: Mutex<State>,
    pub(crate) limiter: Limiter,
    /// Aynı kaydın iki çalışması üst üste binmesin
    pub(crate) run_lock: tokio::sync::Mutex<()>,
}

pub(crate) struct State {
    pub item: Item,
    pub run: u64,
    pub cancel: CancellationToken,
    /// Hedefteki dosya bu indirmenin ürünü mü? Değilse temizlikte ASLA silinmez
    pub owns_final: bool,
    pub conn_limit: Option<(usize, Instant)>,
    /// Video bittiğinde verilecek ad (yt-dlp çalışırken çıktı adı değiştirilemez)
    pub wanted_name: Option<String>,
    retries: usize,
    retry_bytes: i64,
    link_refreshed: Option<Instant>,
}

impl Entry {
    fn new(item: Item) -> Self {
        let owns_final = if item.is_video() { item.created_final } else { !item.path().is_some_and(Path::exists) };
        Self {
            id: item.id.clone(),
            st: Mutex::new(State {
                item,
                run: 0,
                cancel: CancellationToken::new(),
                owns_final,
                conn_limit: None,
                wanted_name: None,
                retries: 0,
                retry_bytes: 0,
                link_refreshed: None,
            }),
            limiter: Limiter::default(),
            run_lock: tokio::sync::Mutex::new(()),
        }
    }

    pub fn item(&self) -> Item {
        self.st.lock().item.clone()
    }

    pub fn status(&self) -> Status {
        self.st.lock().item.status
    }
}

impl State {
    /// Süren çalışmayı geçersiz kılar ve kaydı yeni duruma alır.
    fn halt(&mut self, status: Status) {
        self.run += 1;
        self.cancel.cancel();
        self.item.status = status;
        self.item.speed = 0;
        self.item.eta = 0;
        self.item.retry_at = None;
    }

    /// Yeniden indirme olmadı: kullanıcının eski dosyası yerine döner.
    fn restore_backup(&mut self) {
        let Some(backup) = self.item.backup_path.take() else { return };
        // "ad.zip.redownload-123.bak" -> "ad.zip"
        let Some((original, _)) = backup.rsplit_once(".redownload-") else { return };
        if Path::new(original).exists() {
            log::warn!("eski dosya yedekte bırakıldı: {backup}");
        } else if let Err(e) = std::fs::rename(&backup, original) {
            log::error!("eski dosya geri konamadı: {}", io_text(&e));
        } else {
            // Hedefte artık kullanıcının eski dosyası var: temizlik onu silmesin
            self.owns_final = false;
            self.item.created_final = false;
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct AddRequest {
    pub url: String,
    pub filename: Option<String>,
    pub category: Option<String>,
    pub segments: Option<usize>,
    pub video: bool,
    pub quality: Option<String>,
    pub save_dir: Option<String>,
    pub headers: Headers,
    pub referer: Option<String>,
    pub queue_id: Option<String>,
    pub preflight: bool,
    /// Eklensin ama başlamasın
    pub paused: bool,
    /// "Yeniden İndir": kenara alınan eski dosya
    #[doc(hidden)]
    pub backup: Option<String>,
}

/// Onay penceresinde kullanıcının son seçimleri
#[derive(Clone, Debug, Default)]
pub struct Confirm {
    pub filename: Option<String>,
    pub save_dir: Option<String>,
    pub segments: Option<usize>,
    pub quality: Option<String>,
    pub queue_id: Option<String>,
    pub paused: bool,
}

const MAX_AUTO_RETRIES: usize = 12;
const PROGRESS_RESETS_RETRIES: i64 = 1024 * 1024;

/// Kendiliğinden geçebilecek hatalarda bekleme süreleri (sn). Site "çok fazla istek" dediyse ısrar
/// etmek yasağı uzatır: daha seyrek denenir. Diğer hatalar beklemekle düzelmez.
fn retry_delays(kind: Option<&str>) -> &'static [i64] {
    match kind {
        Some("network") => &[30, 60, 120, 300, 600, 900, 1800],
        Some("server") => &[60, 120, 300, 600, 900, 1800],
        Some("rate") => &[120, 300, 600, 900, 1800],
        _ => &[],
    }
}

pub struct Core {
    pub store: Storage,
    pub http: http::Http,
    pub rt: Handle,
    pub(crate) limiter: Limiter,
    pub(crate) tools: ytdlp::Tools,
    pub capture: capture::Capture,
    pub update: update::Updater,
    pub(crate) server: server::ServerState,
    pub(crate) scheduler: scheduler::Fired,
    entries: Mutex<Vec<Arc<Entry>>>,
    slots: Mutex<()>,
    events: broadcast::Sender<AppEvent>,
    revision: AtomicU64,
    shutting_down: AtomicBool,
    completed_since_idle: AtomicBool,
    interrupted: Mutex<Vec<String>>,
    /// Dosyayı Geri Dönüşüm Kutusu'na taşır; uygulama katmanı verir
    recycle: std::sync::OnceLock<fn(&Path) -> bool>,
}

impl Core {
    /// `bin_dir`: uygulamayla gelen yt-dlp ve ffmpeg'in klasörü.
    pub fn new(home: &Path, bin_dir: PathBuf, rt: Handle) -> Arc<Self> {
        let store = Storage::open(home);
        let core = Arc::new(Self {
            tools: ytdlp::Tools::new(store.data_dir.clone(), bin_dir),
            store,
            http: http::Http::default(),
            rt,
            limiter: Limiter::default(),
            capture: capture::Capture::default(),
            update: update::Updater::default(),
            server: server::ServerState::default(),
            scheduler: scheduler::Fired::default(),
            entries: Mutex::default(),
            slots: Mutex::default(),
            events: broadcast::channel(256).0,
            revision: AtomicU64::new(1),
            shutting_down: AtomicBool::new(false),
            completed_since_idle: AtomicBool::new(false),
            interrupted: Mutex::default(),
            recycle: std::sync::OnceLock::new(),
        });
        core.load();
        core
    }

    pub fn set_recycler(&self, recycle: fn(&Path) -> bool) {
        let _ = self.recycle.set(recycle);
    }

    fn load(self: &Arc<Self>) {
        let saved = self.store.load_downloads();
        let mut clean_twice = false;
        let mut entries = vec![];
        let mut dropped = vec![];
        for mut item in saved {
            if item.queue_id.is_empty() {
                item.queue_id = "main".into();
            }
            if item.is_video() && item.quality.is_none() {
                item.quality = Some("best".into());
            }
            // Eski sürümler biten indirmelerin çerezlerini de saklıyordu
            clean_twice |= item.status == Status::Completed && item.headers.keys().any(|k| is_credential(k));
            if item.status.is_active() {
                item.status = Status::Paused;
                item.interrupted = true;
            }
            item.retry_at = None;
            item.speed = 0;
            item.eta = 0;
            if item.status != Status::Completed && !item.is_video() {
                crate::engine::sync_with_disk(&mut item);
            }
            if std::mem::take(&mut item.interrupted) {
                self.interrupted.lock().push(item.id.clone());
            }
            let entry = Arc::new(Entry::new(item));
            // Onaylanmadan uygulama kapanmış: kullanıcı bu indirmeyi hiç görmedi
            if entry.st.lock().item.preflight {
                dropped.push(entry);
            } else {
                entries.push(entry);
            }
        }
        *self.entries.lock() = entries;
        if clean_twice || !dropped.is_empty() {
            self.save();
        }
        if clean_twice {
            self.save(); // ikinci yazım .bak yedeğini de temizler
        }
        for entry in dropped {
            self.clean_up(entry, false);
        }
    }

    // ---- Bildirim ve kayıt ----

    pub fn subscribe(&self) -> broadcast::Receiver<AppEvent> {
        self.events.subscribe()
    }

    pub fn emit(&self, event: AppEvent) {
        let _ = self.events.send(event);
    }

    /// Listede ya da ilerlemede bir şey değiştikçe artar.
    pub fn revision(&self) -> u64 {
        self.revision.load(Ordering::Relaxed)
    }

    pub(crate) fn changed(&self) {
        self.revision.fetch_add(1, Ordering::Relaxed);
    }

    fn entries(&self) -> Vec<Arc<Entry>> {
        self.entries.lock().clone()
    }

    pub(crate) fn save(&self) {
        self.changed();
        self.store.save_downloads(|| self.entries().iter().map(|e| e.st.lock().item.stored()).collect());
    }

    /// Bir kaydın durumu değişti: kaydet ve boşalan yeri doldur.
    fn settle(self: &Arc<Self>) {
        self.save();
        self.fill_slots(None);
    }

    pub fn downloads(&self) -> Vec<Item> {
        self.entries().iter().map(|e| e.item()).collect()
    }

    pub fn entry(&self, id: &str) -> Option<Arc<Entry>> {
        self.entries.lock().iter().find(|e| e.id == id).cloned()
    }

    pub fn download(&self, id: &str) -> Option<Item> {
        self.entry(id).map(|e| e.item())
    }

    /// (indirmeye ya da kuyruğa özel, genel) hız sınırı, bayt/sn; 0 = yok
    pub(crate) fn speed_limits(&self, entry: &Entry) -> (f64, f64) {
        let (own, queue) = {
            let st = entry.st.lock();
            (st.item.speed_limit_kbps, st.item.queue_id.clone())
        };
        let own = if own > 0 { own } else { self.store.queue_speed_limit(&queue) };
        let general = self.store.with_settings(|s| s.global_speed_limit_kbps);
        (own.max(0) as f64 * 1024.0, general.max(0) as f64 * 1024.0)
    }

    // ---- Çalıştırma ----

    fn active_in(entries: &[Arc<Entry>], queue: &str) -> usize {
        entries.iter().filter(|e| {
            let st = e.st.lock();
            st.item.queue_id == queue && st.item.status.is_active()
        }).count()
    }

    pub(crate) fn has_free_slot(&self, queue: &str) -> bool {
        Self::active_in(&self.entries(), queue) < self.store.queue_slots(queue)
    }

    /// Boş yerleri önceliğe göre bekleyenlerle doldurur.
    pub fn fill_slots(self: &Arc<Self>, only: Option<&str>) {
        if self.shutting_down.load(Ordering::SeqCst) {
            return;
        }
        let mut started = false;
        {
            let _slots = self.slots.lock();
            let entries = self.entries();
            for queue in self.store.queues().iter().filter(|q| only.is_none_or(|id| id == q.id)) {
                let free = self.store.queue_slots(&queue.id).saturating_sub(Self::active_in(&entries, &queue.id));
                let mut waiting: Vec<_> = entries
                    .iter()
                    .filter_map(|e| {
                        let st = e.st.lock();
                        (st.item.queue_id == queue.id && st.item.status == Status::Queued).then_some((st.item.priority, e))
                    })
                    .collect();
                waiting.sort_by_key(|(priority, _)| *priority); // eşitlikte liste sırası korunur
                for (_, entry) in waiting.into_iter().take(free) {
                    self.launch(entry);
                    started = true;
                }
            }
        }
        if started {
            self.save();
        }
    }

    fn launch(self: &Arc<Self>, entry: &Arc<Entry>) {
        let mut st = entry.st.lock();
        if st.item.status != Status::Queued {
            return;
        }
        st.run += 1;
        st.cancel = CancellationToken::new();
        st.item.status = Status::Downloading;
        st.item.error_msg = None;
        st.item.retry_at = None;
        let (core, run, cancel, video) = (self.clone(), st.run, st.cancel.clone(), st.item.is_video());
        let entry = entry.clone();
        if video {
            self.rt.spawn(core.run_video(entry.clone(), run, cancel));
        } else {
            self.rt.spawn(core.run_file(entry.clone(), run, cancel));
        }
    }

    pub(crate) fn fail(self: &Arc<Self>, entry: &Arc<Entry>, run: u64, text: String) {
        {
            let mut st = entry.st.lock();
            if st.run != run || !st.item.status.is_active() {
                return;
            }
            log::warn!("[{}] {text}", entry.id);
            st.restore_backup();
            st.halt(Status::Error);
            st.item.error_msg = Some(text);
        }
        self.schedule_retry(entry);
        self.settle();
        self.announce_if_done();
    }

    pub(crate) fn completed(self: &Arc<Self>, entry: &Arc<Entry>) {
        let item = {
            let mut st = entry.st.lock();
            st.item.speed = 0;
            st.item.eta = 0;
            st.item.error_msg = None;
            st.item.percent = Some(100);
            st.retries = 0;
            if let Some(backup) = st.item.backup_path.take() {
                let _ = std::fs::remove_file(backup);
            }
            st.item.clone()
        };
        self.settle();
        if self.store.with_settings(|s| s.virus_scan_enabled) {
            self.rt.spawn(self.clone().scan_for_viruses(entry.clone()));
        }
        if !item.preflight {
            self.emit(AppEvent::Completed(Box::new(item)));
            self.completed_since_idle.store(true, Ordering::SeqCst);
            self.announce_if_done();
        }
    }

    /// Tek başına eklenip hemen hata veren bir bağlantı bilgisayarı kapatmamalı: en az bir indirme
    /// tamamlanmışsa duyurulur.
    fn announce_if_done(&self) {
        let busy = self.entries().iter().any(|e| {
            let st = e.st.lock();
            !st.item.preflight && (st.item.status.is_active() || st.item.status == Status::Queued || st.item.retry_at.is_some())
        });
        if !busy && self.completed_since_idle.swap(false, Ordering::SeqCst) {
            self.emit(AppEvent::AllComplete);
        }
    }

    /// Geçici bir hataya düşen indirme bir süre sonra kendiliğinden yeniden denenir.
    fn schedule_retry(self: &Arc<Self>, entry: &Arc<Entry>) {
        if self.shutting_down.load(Ordering::SeqCst) || !self.store.with_settings(|s| s.auto_resume) {
            return;
        }
        let mut st = entry.st.lock();
        let delays = retry_delays(st.item.error_kind());
        if st.item.preflight || delays.is_empty() {
            return;
        }
        if st.item.downloaded_bytes - st.retry_bytes >= PROGRESS_RESETS_RETRIES {
            st.retries = 0;
        }
        st.retry_bytes = st.item.downloaded_bytes;
        if st.retries >= MAX_AUTO_RETRIES {
            return;
        }
        let delay = delays[st.retries.min(delays.len() - 1)];
        st.retries += 1;
        let at = now_ms() + delay * 1000;
        st.item.retry_at = Some(at);
        let (core, entry) = (self.clone(), entry.clone());
        self.rt.spawn(async move {
            tokio::time::sleep(Duration::from_secs(delay as u64)).await;
            core.retry_now(&entry, Some(at));
        });
    }

    /// `at`: yalnız hâlâ bu zamanı bekliyorsa
    fn retry_now(self: &Arc<Self>, entry: &Arc<Entry>, at: Option<i64>) {
        {
            let st = entry.st.lock();
            if st.item.status != Status::Error || st.item.retry_at.is_none() || at.is_some_and(|at| st.item.retry_at != Some(at)) {
                return;
            }
        }
        self.start(&entry.id, false);
    }

    /// İnternet geri geldi ya da bilgisayar uyandı: ağ hatasıyla bekleyenler hemen denensin.
    pub fn retry_network_errors(self: &Arc<Self>) {
        for entry in self.entries() {
            let network = entry.st.lock().item.error_kind() == Some("network");
            if network {
                self.retry_now(&entry, None);
            }
        }
    }

    /// Uygulama kapanırken ya da çökerken yarım kalanları açılışta sürdürür.
    pub fn resume_interrupted(self: &Arc<Self>) {
        let ids = std::mem::take(&mut *self.interrupted.lock());
        if self.store.with_settings(|s| s.auto_resume) {
            ids.iter().for_each(|id| self.start(id, false));
        }
    }

    /// Sürenleri "yarım kaldı" diye işaretleyip durdurur; diske yazmaları bitene dek bekler.
    pub fn shutdown(self: &Arc<Self>) {
        self.shutting_down.store(true, Ordering::SeqCst);
        let entries = self.entries();
        for entry in &entries {
            let mut st = entry.st.lock();
            if st.item.status.is_active() {
                st.halt(Status::Paused);
                st.item.interrupted = true;
            }
        }
        self.save();
        let core = self.clone();
        let (done, wait) = std::sync::mpsc::channel();
        self.rt.spawn(async move {
            for entry in entries {
                drop(entry.run_lock.lock().await);
            }
            let _ = done.send(());
            drop(core);
        });
        let _ = wait.recv_timeout(Duration::from_secs(5));
    }

    // ---- Kullanıcı eylemleri ----

    /// `from_user`: iptal edilmiş indirmeyi yalnız kullanıcının açık isteği diriltir.
    pub fn start(self: &Arc<Self>, id: &str, from_user: bool) {
        let Some(entry) = self.entry(id) else { return };
        let queue = {
            let mut st = entry.st.lock();
            match st.item.status {
                Status::Downloading | Status::Merging | Status::Completed => return,
                Status::Canceled if !from_user => return,
                _ => {}
            }
            st.item.status = Status::Queued;
            st.item.retry_at = None;
            if from_user {
                st.retries = 0;
            }
            st.item.queue_id.clone()
        };
        self.save();
        self.fill_slots(Some(&queue));
    }

    fn pause_entry(entry: &Entry) {
        let mut st = entry.st.lock();
        let waiting = st.item.status == Status::Error && st.item.retry_at.is_some();
        if waiting || st.item.status.is_active() || st.item.status == Status::Queued {
            st.halt(Status::Paused);
        }
    }

    pub fn pause(self: &Arc<Self>, id: &str) {
        if let Some(entry) = self.entry(id) {
            Self::pause_entry(&entry);
            self.settle();
        }
    }

    pub fn cancel(self: &Arc<Self>, id: &str) -> bool {
        let Some(entry) = self.entry(id) else { return false };
        {
            let mut st = entry.st.lock();
            if st.item.status == Status::Completed {
                return true;
            }
            if !st.item.preflight {
                st.restore_backup();
                st.halt(Status::Canceled);
            }
        }
        if entry.status() != Status::Canceled {
            self.delete(id, true);
            return true;
        }
        self.settle();
        true
    }

    /// `queue`: yalnız o kuyruk
    pub fn start_all(self: &Arc<Self>, queue: Option<&str>) {
        for entry in self.entries() {
            let mut st = entry.st.lock();
            if queue.is_none_or(|q| st.item.queue_id == q) && matches!(st.item.status, Status::Paused | Status::Error) {
                st.item.status = Status::Queued;
                st.item.retry_at = None;
            }
        }
        self.save();
        self.fill_slots(queue);
    }

    pub fn pause_all(self: &Arc<Self>, queue: Option<&str>) {
        for entry in self.entries() {
            if queue.is_none_or(|q| entry.st.lock().item.queue_id == q) {
                Self::pause_entry(&entry);
            }
        }
        // Boşalan yerler doldurulmaz: hepsi durdurulmak istendi
        self.save();
    }

    pub fn delete(self: &Arc<Self>, id: &str, delete_file: bool) {
        let entry = {
            let mut entries = self.entries.lock();
            let Some(at) = entries.iter().position(|e| e.id == id) else { return };
            entries.remove(at)
        };
        self.clean_up(entry, delete_file);
        self.settle();
    }

    /// Listeden çıkarılmış kaydın geçici dosyalarını siler. Yarım kalan indirme, hedef adda önceden
    /// var olan kullanıcı dosyasına asla dokunmaz.
    fn clean_up(self: &Arc<Self>, entry: Arc<Entry>, delete_file: bool) {
        let completed = {
            let mut st = entry.st.lock();
            let completed = st.item.status == Status::Completed;
            if !completed {
                st.restore_backup();
                st.halt(Status::Canceled);
            }
            completed
        };
        let core = self.clone();
        self.rt.spawn(async move {
            let _turn = entry.run_lock.lock().await; // son yazma bitsin
            let (item, owns) = {
                let st = entry.st.lock();
                (st.item.clone(), st.owns_final)
            };
            remove_leftovers(&item, completed).await;
            // Ön indirme listede hiç görünmedi: "dosyayı da sil" kullanıcının seçimi değildir
            let delete = if completed && !item.preflight { delete_file } else { owns };
            if let Some(path) = item.path().filter(|p| delete && p.is_file()) {
                // Kullanıcının bitmiş dosyası yanlışlıkla silindiyse geri alınabilsin
                if completed && !item.preflight && core.recycle.get().is_some_and(|recycle| recycle(path)) {
                    return;
                }
                if let Err(e) = std::fs::remove_file(path) {
                    log::error!("dosya silinemedi: {}", io_text(&e));
                }
            }
        });
    }

    /// Listeden kaldırılabilecek biten kayıtlar. `missing_only`: dosyası artık yerinde olmayanlar;
    /// sürücü o an bağlı değilse dosya "yok" sayılmaz.
    pub fn clearable(&self, missing_only: bool) -> Vec<String> {
        let mut roots: HashMap<PathBuf, bool> = HashMap::new();
        self.downloads()
            .into_iter()
            .filter(|i| i.status == Status::Completed && !i.preflight)
            .filter(|i| {
                !missing_only
                    || i.path().is_some_and(|p| {
                        let root = p.ancestors().last().unwrap_or(p).to_path_buf();
                        *roots.entry(root.clone()).or_insert_with(|| root.exists()) && !p.exists()
                    })
            })
            .map(|i| i.id)
            .collect()
    }

    /// Yalnız kayıtları kaldırır; dosyalara dokunmaz.
    pub fn remove_records(&self, ids: &[String]) -> usize {
        let mut entries = self.entries.lock();
        let before = entries.len();
        entries.retain(|e| !(ids.contains(&e.id) && e.status() == Status::Completed));
        let removed = before - entries.len();
        drop(entries);
        if removed > 0 {
            self.save();
        }
        removed
    }

    /// Biten kayıtları listeden çıkarır ve geri konabilmeleri için yerleriyle verir.
    pub fn take_records(&self, ids: &[String]) -> Vec<(usize, Item)> {
        let taken = {
            let mut entries = self.entries.lock();
            let mut taken = vec![];
            let mut at = 0;
            entries.retain(|e| {
                let item = e.item();
                let take = ids.contains(&e.id) && item.status == Status::Completed;
                if take {
                    taken.push((at, item));
                }
                at += 1;
                !take
            });
            taken
        };
        if !taken.is_empty() {
            self.save();
        }
        taken
    }

    /// `take_records` ile çıkarılanları eski yerlerine koyar.
    pub fn restore_records(&self, records: Vec<(usize, Item)>) {
        {
            let mut entries = self.entries.lock();
            for (at, item) in records {
                if !entries.iter().any(|e| e.id == item.id) {
                    let at = at.min(entries.len());
                    entries.insert(at, Arc::new(Entry::new(item)));
                }
            }
        }
        self.save();
    }

    pub fn set_priority(self: &Arc<Self>, id: &str, priority: Priority) -> bool {
        let Some(entry) = self.entry(id) else { return false };
        entry.st.lock().item.priority = priority;
        self.settle();
        true
    }

    pub fn set_speed_limit(&self, id: &str, kbps: i64) -> bool {
        let Some(entry) = self.entry(id) else { return false };
        entry.st.lock().item.speed_limit_kbps = kbps.max(0);
        entry.limiter.reset();
        self.save();
        true
    }

    fn known_queue(&self, id: Option<&str>) -> String {
        let known = id.filter(|id| self.store.queues().iter().any(|q| q.id == *id));
        known.unwrap_or("main").to_string()
    }

    pub fn move_to_queue(self: &Arc<Self>, id: &str, queue: &str) -> bool {
        let Some(entry) = self.entry(id) else { return false };
        let queue = self.known_queue(Some(queue));
        let full = !self.has_free_slot(&queue);
        {
            let mut st = entry.st.lock();
            let moved = std::mem::replace(&mut st.item.queue_id, queue.clone()) != queue;
            // Birleştirme yerel disk işidir: yarıda kesilmez
            if moved && full && st.item.status == Status::Downloading {
                st.halt(Status::Queued);
            }
        }
        self.settle();
        true
    }

    pub fn delete_queue(self: &Arc<Self>, id: &str) {
        self.store.delete_queue(id);
        for entry in self.entries() {
            let mut st = entry.st.lock();
            if st.item.queue_id == id && id != "main" {
                st.item.queue_id = "main".into();
            }
        }
        self.settle();
    }

    /// "up" | "down" | "top" | "bottom"
    pub fn move_download(&self, id: &str, direction: &str) -> bool {
        {
            let mut entries = self.entries.lock();
            let Some(at) = entries.iter().position(|e| e.id == id) else { return false };
            let last = entries.len() - 1;
            // Bitenler sıra beklemez: bir üst/alt sıra, bekleyen bir öncekinin yeridir
            let waiting = |e: &Arc<Entry>| e.status() != Status::Completed;
            let to = match direction {
                "up" => entries[..at].iter().rposition(waiting).unwrap_or(at),
                "down" => entries[at + 1..].iter().position(waiting).map_or(at, |by| at + 1 + by),
                "top" => 0,
                "bottom" => last,
                _ => at,
            };
            let entry = entries.remove(at);
            entries.insert(to, entry);
        }
        self.save();
        true
    }

    /// Yeni ad; diskteki dosya da taşınır. Döndürdüğü: gerçekten verilen ad.
    pub fn rename(&self, id: &str, name: &str) -> Result<String, String> {
        let entry = self.entry(id).ok_or("Download not found")?;
        let old = entry.item();
        let mut name = safe_name(name, &old.filename);
        if extname(&name).is_empty() {
            name.push_str(extname(&old.filename));
        }
        let dir = Path::new(&old.save_dir);
        if name.to_lowercase() != old.filename.to_lowercase() {
            name = self.unique_name(&old.save_dir, &name, Some(id));
        }
        let mut st = entry.st.lock();
        let path = dir.join(&name);
        if st.item.status == Status::Completed {
            if let Some(from) = st.item.path().filter(|p| p.exists()) {
                std::fs::rename(from, &path).map_err(|e| io_text(&e))?;
            }
        } else if st.item.is_video() {
            st.wanted_name = Some(name.clone());
        } else {
            st.owns_final = !path.exists();
        }
        if st.item.status == Status::Completed || !st.item.is_video() {
            st.item.save_path = Some(path.to_string_lossy().into_owned());
        }
        st.item.filename = name.clone();
        st.item.custom_filename = true;
        drop(st);
        self.save();
        Ok(name)
    }

    /// Süresi dolan bağlantının yerine yenisi. İnen parçalar korunur.
    pub fn update_url(&self, id: &str, url: &str, referer: Option<&str>) -> bool {
        let Some(entry) = self.entry(id) else { return false };
        {
            let mut st = entry.st.lock();
            if st.item.status == Status::Completed {
                return false;
            }
            let host = |u: &str| Url::parse(u).ok().and_then(|u| u.host_str().map(str::to_lowercase));
            // Eski siteye ait çerezler yeni siteye gönderilmez
            if host(&st.item.url) != host(url) {
                st.item.headers.retain(|k, _| !is_credential(k));
            }
            if matches!(st.item.status, Status::Error) || st.item.status.is_active() {
                st.halt(Status::Paused);
            }
            st.item.error_msg = None;
            st.item.url = url.to_string();
            st.item.resolved_url = None;
            st.conn_limit = None; // yeni sunucunun sınırı farklı olabilir
            if let Some(referer) = referer {
                st.item.headers.retain(|k, _| !k.eq_ignore_ascii_case("referer"));
                st.item.headers.insert("Referer".into(), referer.into());
                st.item.referer = Some(referer.into());
            }
        }
        self.save();
        true
    }

    /// Sunucu bağlantının süresinin dolduğunu söyledi: geldiği sayfada aynı dosyanın taze adresi
    /// aranır. Aynı anda düşen parçaların hepsi için bir kez çalışır.
    pub(crate) fn link_expired(self: &Arc<Self>, entry: &Arc<Entry>) {
        let (url, referer) = {
            let mut st = entry.st.lock();
            if st.link_refreshed.is_some_and(|at| at.elapsed() < Duration::from_secs(60)) {
                return;
            }
            let Some(referer) = st.item.public().referer else { return };
            st.link_refreshed = Some(Instant::now());
            (st.item.url.clone(), referer)
        };
        let (core, id) = (self.clone(), entry.id.clone());
        self.rt.spawn(async move {
            let options = sniffer::Options { depth: 1, max_pages: 2, ..Default::default() };
            match core.sniff(&referer, &options).await {
                Ok(found) => match pick_refreshed(&url, found.links.iter().map(|l| l.url.as_str())) {
                    Some(fresh) => {
                        log::info!("[{id}] bağlantı kendiliğinden yenilendi");
                        core.update_url(&id, fresh, Some(&referer));
                        core.start(&id, false);
                    }
                    None => log::warn!("[{id}] sayfada aynı dosyanın yeni bağlantısı yok"),
                },
                Err(e) => log::warn!("[{id}] bağlantı yenilenemedi: {e}"),
            }
        });
    }

    /// Aynı adda dosya ya da indirme varsa "ad (1).ext".
    pub(crate) fn unique_name(&self, dir: &str, name: &str, except: Option<&str>) -> String {
        let dir = Path::new(dir);
        let used: Vec<String> = self
            .downloads()
            .into_iter()
            .filter(|i| except != Some(i.id.as_str()) && same_path(Path::new(&i.save_dir), dir))
            .map(|i| i.filename.to_lowercase())
            .collect();
        numbered_name(name, |n| dir.join(n).exists() || used.contains(&n.to_lowercase()))
    }

    // ---- Ekleme ----

    pub async fn add(self: &Arc<Self>, request: AddRequest) -> Result<Item, String> {
        let request = AddRequest { url: request.url.trim().to_string(), ..request };
        let url = Url::parse(&request.url).map_err(|_| format!("Invalid URL: {}", request.url))?;
        if !matches!(url.scheme(), "http" | "https") {
            return Err(format!("Unsupported protocol: {}:", url.scheme()));
        }
        let rename = self.store.with_settings(|s| s.duplicate_action != "overwrite");
        let mut item = Item {
            id: format!("dl_{}_{}", now_ms(), random_tag(5)),
            url: request.url.clone(),
            headers: request.headers.clone(),
            referer: request.referer.clone(),
            queue_id: self.known_queue(request.queue_id.as_deref()),
            preflight: request.preflight,
            backup_path: request.backup.clone(),
            status: if request.paused { Status::Paused } else { Status::Queued },
            ..Item::default()
        };
        let save_dir = request.save_dir.as_deref().map(str::trim).filter(|d| !d.is_empty()).map(String::from);
        let wanted = request.filename.as_deref().map(str::trim).filter(|n| !n.is_empty()).map(String::from);

        let unique;
        if request.video || video::is_video_site(&request.url) || video::is_stream_manifest(&request.url) {
            let quality = request.quality.filter(|q| !q.is_empty()).unwrap_or_else(|| "best".into());
            let ext = video::default_ext(&quality);
            item.kind = Kind::Video;
            item.category = "Video".into();
            item.segments_count = 1;
            item.referer = item.referer.or_else(|| crate::item::header(&request.headers, "referer").map(String::from));
            item.headers.clear();
            // Eklenti sekme başlığını gönderir; "YouTube" gibi genel bir adsa gerçek başlık sorulur
            item.custom_filename = wanted.as_deref().is_some_and(|n| !video::is_generic_title(n, &request.url));
            let title = match wanted {
                Some(name) if item.custom_filename => video::with_media_ext(&name, ext),
                name => match self.video_info(&request.url, item.referer.as_deref()).await {
                    Ok(info) if !info.title.is_empty() => format!("{}{ext}", info.title),
                    _ => video::with_media_ext(&name.unwrap_or_else(|| "Video Download".into()), ext),
                },
            };
            item.filename = safe_name(&title, "Video Download");
            item.save_dir = save_dir.unwrap_or_else(|| self.store.category_dir("Video"));
            item.quality = Some(quality);
            // Ön indirme var olan bir dosyayı asla hedeflemez: vazgeçilince silinir
            unique = request.preflight;
        } else {
            let info = self.http.inspect(&self.store, &request.url, &request.headers).await;
            let mut name = safe_name(wanted.as_deref().unwrap_or(&info.filename), "downloaded_file");
            if extname(&name).is_empty() {
                name = safe_name(&format!("{name}{}", extname(&info.filename)), "downloaded_file");
            }
            let category = request.category.filter(|c| !c.is_empty()).unwrap_or_else(|| info.category.into());
            item.save_dir = save_dir.unwrap_or_else(|| self.store.category_dir(&category));
            item.category = category_for(&name, &info.content_type).into();
            item.filename = name;
            item.segments_count = self.store.with_settings(|s| s.segments(request.segments));
            unique = rename || request.preflight;
        }

        {
            // Ad seçimi ile listeye giriş arasına başka bir ekleme girmesin
            let _slots = self.slots.lock();
            if unique {
                item.filename = self.unique_name(&item.save_dir, &item.filename, None);
            }
            if !item.is_video() {
                item.save_path = Some(Path::new(&item.save_dir).join(&item.filename).to_string_lossy().into_owned());
            }
            self.entries.lock().push(Arc::new(Entry::new(item.clone())));
        }
        self.save();
        if self.store.with_settings(|s| s.auto_start_downloads) {
            self.fill_slots(Some(&item.queue_id));
        }
        Ok(item)
    }

    /// Tek bir bozuk adres tüm partiyi düşürmez. Döndürdüğü: (eklenen, eklenemeyen).
    pub async fn add_batch(self: &Arc<Self>, urls: &[String], base: AddRequest) -> (Vec<Item>, usize) {
        let mut added = vec![];
        let mut failed = 0;
        for url in urls.iter().map(|u| u.trim()).filter(|u| !u.is_empty()) {
            match self.add(AddRequest { url: url.into(), ..base.clone() }).await {
                Ok(item) => added.push(item),
                Err(e) => {
                    log::error!("toplu ekleme: {e}");
                    failed += 1;
                }
            }
        }
        (added, failed)
    }

    /// Dosyayı baştan indirir. Eski dosya ancak yenisi başarıyla bitince silinir.
    pub async fn redownload(self: &Arc<Self>, id: &str) -> Result<Item, String> {
        let entry = self.entry(id).ok_or("Download not found")?;
        let (old, completed) = {
            let mut st = entry.st.lock();
            let completed = st.item.status == Status::Completed;
            if !completed {
                st.halt(Status::Canceled);
            }
            (st.item.clone(), completed)
        };
        let _turn = entry.run_lock.lock().await;
        remove_leftovers(&old, completed).await;
        let mut backup = None;
        if let Some(path) = old.path().filter(|p| p.exists()) {
            let to = with_suffix(path, &format!(".redownload-{}.bak", now_ms()));
            std::fs::rename(path, &to).map_err(|_| "Existing file is in use")?;
            backup = Some(to.to_string_lossy().into_owned());
        }
        self.entries.lock().retain(|e| e.id != id);

        let added = self
            .add(AddRequest {
                url: old.url.clone(),
                filename: Some(old.filename.clone()),
                category: Some(old.category.clone()),
                segments: Some(old.segments_count),
                video: old.is_video(),
                quality: old.quality.clone(),
                save_dir: Some(old.save_dir.clone()),
                headers: old.headers.clone(),
                referer: old.referer.clone(),
                queue_id: Some(old.queue_id.clone()),
                backup: backup.clone(),
                ..AddRequest::default()
            })
            .await;
        match added {
            Ok(item) => {
                if let Some(entry) = self.entry(&item.id) {
                    let mut st = entry.st.lock();
                    st.item.speed_limit_kbps = old.speed_limit_kbps;
                    st.item.priority = old.priority;
                }
                self.save();
                Ok(self.download(&item.id).unwrap_or(item))
            }
            Err(e) => {
                if let (Some(backup), Some(path)) = (backup, old.path()) {
                    let _ = std::fs::rename(backup, path);
                }
                self.entries.lock().push(entry.clone());
                self.save();
                Err(e)
            }
        }
    }

    // ---- Ön indirme (onay penceresi açıkken başlayan gizli indirme) ----

    /// Onaylandı: kullanıcının ad ve klasör seçimi uygulanır, indirme kaldığı yerden sürer.
    /// `None`: devralınamıyor (silinmiş ya da videoda kalite/klasör değişmiş), baştan eklenmeli.
    pub(crate) async fn confirm_preflight(self: &Arc<Self>, id: &str, choice: Confirm) -> Option<Item> {
        let entry = self.entry(id)?;
        // Küçük dosya tam şu an birleştiriliyor olabilir
        for _ in 0..80 {
            if entry.status() != Status::Merging {
                break;
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        let old = entry.item();
        let dir = choice.save_dir.as_deref().map(str::trim).filter(|d| !d.is_empty()).unwrap_or(&old.save_dir).to_string();
        let moved = !same_path(Path::new(&dir), Path::new(&old.save_dir));
        let mut name = choice.filename.as_deref().map_or_else(|| old.filename.clone(), |n| safe_name(n, &old.filename));

        if old.is_video() {
            let quality = choice.quality.as_deref().filter(|q| !q.is_empty());
            // yt-dlp yalnız başladığı klasör ve kalitede kaldığı yerden sürebilir
            if moved || quality.is_some_and(|q| Some(q) != old.quality.as_deref()) {
                return None;
            }
            if choice.filename.is_some() {
                name = video::with_media_ext(&name, video::default_ext(old.quality.as_deref().unwrap_or("")));
                entry.st.lock().item.custom_filename = true;
                if old.status == Status::Completed {
                    let _ = self.rename(id, &name);
                } else {
                    let mut st = entry.st.lock();
                    st.wanted_name = Some(name.clone());
                    st.item.filename = name;
                }
            }
        } else {
            if extname(&name).is_empty() {
                name.push_str(extname(&old.filename));
            }
            if moved || name != old.filename {
                if self.store.with_settings(|s| s.duplicate_action != "overwrite") {
                    name = self.unique_name(&dir, &name, Some(id));
                }
                if let Err(e) = self.relocate(&entry, &dir, &name, moved).await {
                    log::error!("ön indirme taşınamadı: {e}");
                    return None;
                }
            }
        }

        let ready = {
            let mut st = entry.st.lock();
            if let Some(n) = choice.segments.filter(|_| st.item.segments.is_empty()) {
                st.item.segments_count = n.clamp(1, 32);
            }
            st.item.preflight = false;
            if choice.queue_id.is_some() {
                st.item.queue_id = self.known_queue(choice.queue_id.as_deref());
            }
            if choice.paused && (st.item.status == Status::Downloading || st.item.status == Status::Queued) {
                st.halt(Status::Paused);
            }
            !choice.paused && matches!(st.item.status, Status::Paused | Status::Queued | Status::Error)
        };
        self.entry(id)?; // bu arada silinmiş olabilir
        if ready {
            self.start(id, false);
        }
        self.settle();
        self.download(id)
    }

    /// Yarım ya da bitmiş dosya indirmesini başka klasöre / ada taşır.
    async fn relocate(self: &Arc<Self>, entry: &Arc<Entry>, dir: &str, name: &str, moved: bool) -> Result<(), String> {
        std::fs::create_dir_all(dir).map_err(|e| io_text(&e))?;
        let target = Path::new(dir).join(name);
        if moved {
            let mut st = entry.st.lock();
            if st.item.status == Status::Downloading {
                st.halt(Status::Paused);
            }
        }
        let _turn = if moved { Some(entry.run_lock.lock().await) } else { None };
        let mut st = entry.st.lock();
        if st.item.status == Status::Completed {
            if let Some(from) = st.item.path() {
                move_file(from, &target).map_err(|e| io_text(&e))?;
            }
            st.owns_final = true;
        } else {
            let old_temp = st.item.temp_dir();
            st.item.save_dir = dir.into();
            let new_temp = st.item.temp_dir();
            if moved && old_temp.exists() {
                move_dir(&old_temp, &new_temp).map_err(|e| io_text(&e))?;
            }
            for segment in &mut st.item.segments {
                segment.temp_file_path = new_temp.join(format!("part_{}.tmp", segment.id)).to_string_lossy().into_owned();
            }
            st.owns_final = !target.exists();
        }
        st.item.save_dir = dir.into();
        st.item.filename = name.into();
        st.item.save_path = Some(target.to_string_lossy().into_owned());
        Ok(())
    }

    /// Aynı videonun yarım kalmış kaydı: yeni yakalanan taze adresle o sürdürülür.
    pub(crate) fn unfinished_like(&self, url: &str, referer: Option<&str>, filename: Option<&str>) -> Option<String> {
        self.downloads()
            .into_iter()
            .filter(|i| !i.preflight && matches!(i.status, Status::Paused | Status::Error))
            .find(|i| {
                let same_page = match (referer, i.referer.as_deref(), filename) {
                    (Some(a), Some(b), Some(name)) => {
                        let page = |u: &str| u.split('?').next().unwrap_or("").to_lowercase();
                        let title = video::bare_title(name);
                        page(a) == page(b) && !title.is_empty() && title == video::bare_title(&i.filename)
                    }
                    _ => false,
                };
                same_page || same_media(url, &i.url)
            })
            .map(|i| i.id)
    }

    // ---- Antivirüs ----

    async fn scan_for_viruses(self: Arc<Self>, entry: Arc<Entry>) {
        let item = entry.item();
        let Some(file) = item.path().filter(|p| p.exists()) else { return };
        let chosen = self.store.with_settings(|s| s.virus_scanner_path.trim().to_string());
        let Some(scanner) = (if chosen.is_empty() { default_scanner() } else { Some(PathBuf::from(chosen)) }).filter(|p| p.exists()) else {
            log::warn!("antivirüs programı bulunamadı");
            return;
        };
        let mut command = ytdlp::quiet_command(&scanner);
        let scanner_lower = scanner.to_string_lossy().to_lowercase();
        if scanner_lower.contains("mpcmdrun") {
            command.args(["-Scan", "-ScanType", "3", "-File"]);
        }
        let threat_code = if scanner_lower.contains("clam") { 1 } else { 2 };
        match command.arg(file).status().await {
            Ok(status) if status.code() == Some(threat_code) => {
                entry.st.lock().item.virus_alert = true;
                self.save();
                self.emit(AppEvent::VirusFound { filename: item.filename });
            }
            Ok(status) => log::info!("antivirüs taraması bitti: {status}"),
            Err(e) => log::warn!("antivirüs çalıştırılamadı: {e}"),
        }
    }
}

#[cfg(windows)]
fn default_scanner() -> Option<PathBuf> {
    let fixed = PathBuf::from(r"C:\Program Files\Windows Defender\MpCmdRun.exe");
    if fixed.exists() {
        return Some(fixed);
    }
    let mut versions: Vec<PathBuf> =
        std::fs::read_dir(r"C:\ProgramData\Microsoft\Windows Defender\Platform").ok()?.flatten().map(|e| e.path().join("MpCmdRun.exe")).collect();
    versions.sort();
    versions.into_iter().rev().find(|p| p.exists())
}

#[cfg(not(windows))]
fn default_scanner() -> Option<PathBuf> {
    for candidate in ["/usr/bin/clamscan", "/usr/local/bin/clamscan", "/opt/homebrew/bin/clamscan"] {
        let path = PathBuf::from(candidate);
        if path.is_file() {
            return Some(path);
        }
    }
    std::env::var_os("PATH")
        .into_iter()
        .flat_map(|p| std::env::split_paths(&p).collect::<Vec<_>>())
        .map(|dir| dir.join("clamscan"))
        .find(|p| p.is_file())
}

/// Yarım indirmeden kalan parçalar. Kapanan yt-dlp ya da antivirüs dosyayı bir an daha kilitli
/// tutabilir: birkaç kez denenir.
async fn remove_leftovers(item: &Item, completed: bool) {
    if completed {
        return;
    }
    for _ in 0..12 {
        let clean = if item.is_video() {
            video::remove_partials(item)
        } else {
            let dir = item.temp_dir();
            std::fs::remove_dir_all(&dir).is_ok() || !dir.exists()
        };
        if clean {
            return;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    log::warn!("[{}] geçici dosyalar silinemedi", item.id);
}

/// Farklı sürücüye taşımada kopyalar.
fn move_file(from: &Path, to: &Path) -> std::io::Result<()> {
    std::fs::rename(from, to).or_else(|_| {
        std::fs::copy(from, to)?;
        std::fs::remove_file(from)
    })
}

fn move_dir(from: &Path, to: &Path) -> std::io::Result<()> {
    if std::fs::rename(from, to).is_ok() {
        return Ok(());
    }
    std::fs::create_dir_all(to)?;
    for file in std::fs::read_dir(from)? {
        let file = file?;
        std::fs::copy(file.path(), to.join(file.file_name()))?;
    }
    std::fs::remove_dir_all(from)
}

/// Yalnız AYNI dosyayı gösteren bağlantı kabul edilir (adres sonundaki ad eşleşmeli); akışlarda
/// taze bir manifest de olur. Yanlış dosyaya geçmektense indirme hatada kalır.
fn pick_refreshed<'a>(old: &str, links: impl Iterator<Item = &'a str> + Clone) -> Option<&'a str> {
    let base = |u: &str| crate::paths::filename_from_url(u).to_lowercase();
    let stream = |u: &str| {
        let u = u.to_lowercase();
        u.contains(".m3u8") || u.contains(".mpd") || u.contains("master")
    };
    let name = base(old);
    let mut fresh = links.filter(|l| *l != old);
    let same = if extname(&name).is_empty() { None } else { fresh.clone().find(|l| base(l) == name) };
    same.or_else(|| if stream(old) { fresh.find(|l| stream(l)) } else { None })
}

/// Sorgu kısmı (geçici anahtar) dışında aynı adres mi? Oynatıcı sayfalarında yol her içerikte
/// aynıdır; orada video kimliği eşleşmeli.
fn same_media(a: &str, b: &str) -> bool {
    let (Ok(a), Ok(b)) = (Url::parse(a), Url::parse(b)) else { return false };
    if a.origin() != b.origin() || a.path() != b.path() || a.path() == "/" {
        return false;
    }
    let first = a.path().trim_start_matches('/').split('/').next().unwrap_or("").to_lowercase();
    if ["watch", "player", "video", "videos", "embed", "shorts"].contains(&first.as_str()) {
        let id = |u: &Url| {
            ["v", "video_id", "videoid", "vid"]
                .iter()
                .find_map(|k| u.query_pairs().find(|(q, v)| q == k && !v.is_empty()).map(|(_, v)| v.into_owned()))
        };
        return id(&a).is_some() && id(&a) == id(&b);
    }
    true
}

/// Hata metninin türü (arayüz açıklaması için).
pub fn error_kind(text: &str) -> Option<&'static str> {
    classify(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refreshed_links() {
        let links = ["https://s/logo.png", "https://s/f/film.zip?t=2"];
        assert_eq!(pick_refreshed("https://s/f/film.zip?t=1", links.into_iter()), Some(links[1]));
        assert_eq!(pick_refreshed("https://s/f/diger.zip", links.into_iter()), None);
        assert_eq!(pick_refreshed("https://s/a/master.m3u8?x", ["https://s/b/index.m3u8"].into_iter()), Some("https://s/b/index.m3u8"));
    }

    #[test]
    fn taken_records_return_to_their_place() {
        let home = tempfile::tempdir().unwrap();
        let rt = tokio::runtime::Runtime::new().unwrap();
        let item = |id: &str, status| Item { id: id.into(), status, ..Item::default() };
        Storage::open(home.path()).save_downloads(|| {
            vec![item("a", Status::Completed), item("b", Status::Paused), item("c", Status::Completed), item("d", Status::Completed)]
        });
        let core = Core::new(home.path(), PathBuf::new(), rt.handle().clone());
        let ids = |core: &Core| core.downloads().into_iter().map(|i| i.id).collect::<String>();
        let taken = core.take_records(&["a".into(), "b".into(), "c".into()]);
        assert_eq!(ids(&core), "bd"); // yarım indirme bu yolla çıkarılamaz
        core.restore_records(taken);
        assert_eq!(ids(&core), "abcd");
        assert_eq!(core.store.load_downloads().len(), 4);
    }

    #[test]
    fn media_identity() {
        assert!(same_media("https://c/a/b.m3u8?t=1", "https://c/a/b.m3u8?t=2"));
        assert!(!same_media("https://youtube.com/watch?v=1", "https://youtube.com/watch?v=2"));
        assert!(same_media("https://youtube.com/watch?v=1&t=4", "https://youtube.com/watch?v=1"));
        assert!(!same_media("https://c/?a", "https://c/?b"));
    }
}
