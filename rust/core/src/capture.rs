//! Tarayıcıdan yakalama: onay penceresi, o açıkken arkada başlayan ön indirme ve kullanıcının
//! kararının eklentiye bildirilmesi.

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use tokio::sync::{watch, Notify};

use crate::http::FileInfo;
use crate::item::{Headers, Item, Status};
use crate::paths::extname;
use crate::queue::{AddRequest, AppEvent, Confirm, Core};
use crate::storage::{category_for, url_ext};
use crate::video;

const STASH_TTL: Duration = Duration::from_secs(600);
/// Onaylanmadan unutulan pencereler için emniyet
const PREFLIGHT_TTL: Duration = Duration::from_secs(900);

/// Onay penceresinin açılırken bildikleri
#[derive(Clone, Debug, Default)]
pub struct Prompt {
    pub url: String,
    pub filename: Option<String>,
    pub quality: Option<String>,
    pub referer: Option<String>,
    pub video: bool,
    /// Eklenti dosyayı tarayıcıya geri alabiliyor: "Tarayıcıyla indir" düğmesi gösterilir
    pub from_browser: bool,
    pub queue_id: Option<String>,
}

/// Adrese bağlı, süreli ve sınırlı sayıda kayıt.
struct Stash<T>(VecDeque<(String, T, Instant)>);

impl<T> Default for Stash<T> {
    fn default() -> Self {
        Self(VecDeque::new())
    }
}

impl<T: Clone> Stash<T> {
    fn put(&mut self, url: &str, value: T) {
        self.0.retain(|(u, ..)| u != url);
        self.0.push_back((url.to_string(), value, Instant::now()));
        if self.0.len() > 200 {
            self.0.pop_front();
        }
    }
    fn get(&self, url: &str, ttl: Duration) -> Option<T> {
        self.0.iter().find(|(u, _, at)| u == url && at.elapsed() < ttl).map(|(_, v, _)| v.clone())
    }
    fn remove(&mut self, url: &str) {
        self.0.retain(|(u, ..)| u != url);
    }
}

#[derive(Clone)]
struct Preflight {
    token: u64,
    video: bool,
    confirming: bool,
    /// `None`: hazırlanıyor; `Some("")`: başlatılamadı
    id: watch::Receiver<Option<String>>,
}

#[derive(Default)]
pub struct Capture {
    /// Tarayıcı oturumunun başlıkları (çerez, referer): onay gelince indirmeye eklenir
    headers: Mutex<Stash<Headers>>,
    names: Mutex<Stash<String>>,
    preflights: Mutex<HashMap<String, Preflight>>,
    /// "confirmed" | "cancelled" | "browser"; ilk okuyan alır
    decisions: Mutex<Stash<&'static str>>,
    decided: Notify,
}

impl Capture {
    fn decide(&self, url: &str, decision: &'static str) {
        self.decisions.lock().put(url, decision);
        self.decided.notify_waiters();
    }

    pub(crate) fn take_decisions(&self, urls: &[String]) -> Vec<(String, &'static str)> {
        let mut decisions = self.decisions.lock();
        urls.iter()
            .filter_map(|url| {
                let decision = decisions.get(url, PREFLIGHT_TTL)?;
                decisions.remove(url);
                Some((url.clone(), decision))
            })
            .collect()
    }

    /// Eklentinin açık pencerelerin tamamı için tek istekle beklemesi.
    pub(crate) async fn wait_decisions(&self, urls: &[String], wait: Duration) -> Vec<(String, &'static str)> {
        let deadline = tokio::time::Instant::now() + wait;
        loop {
            let notified = self.decided.notified();
            tokio::pin!(notified);
            notified.as_mut().enable(); // bakış ile bekleyiş arasında gelen karar kaçmasın
            let found = self.take_decisions(urls);
            if !found.is_empty() || tokio::time::timeout_at(deadline, notified).await.is_err() {
                return found;
            }
        }
    }
}

impl Core {
    /// Onay penceresini açtırır; onay beklerken indirme arkada gizlice başlar.
    pub fn prompt(self: &Arc<Self>, prompt: Prompt, headers: Headers) {
        if !headers.is_empty() {
            self.capture.headers.lock().put(&prompt.url, headers.clone());
        }
        self.capture.decisions.lock().remove(&prompt.url); // aynı adresin önceki kararı
        if prompt.video || !video::is_video_site(&prompt.url) {
            self.start_preflight(&prompt, headers);
        }
        self.emit(AppEvent::PromptAdd(prompt));
    }

    fn start_preflight(self: &Arc<Self>, prompt: &Prompt, headers: Headers) {
        let url = prompt.url.clone();
        let (ready, id) = watch::channel(None);
        let token = crate::now_ms() as u64 ^ u64::from(rand_u32());
        {
            let mut all = self.capture.preflights.lock();
            if all.contains_key(&url) {
                return;
            }
            all.insert(url.clone(), Preflight { token, video: prompt.video, confirming: false, id });
        }
        let request = AddRequest {
            url: url.clone(),
            filename: prompt.filename.clone().or_else(|| self.capture.names.lock().get(&url, STASH_TTL)),
            video: prompt.video,
            quality: prompt.quality.clone(),
            referer: prompt.referer.clone(),
            headers,
            preflight: true,
            ..AddRequest::default()
        };
        let core = self.clone();
        self.rt.spawn(async move {
            let added = core.add(request).await.map(|i| i.id).unwrap_or_default();
            let known = core.capture.preflights.lock().get(&url).is_some_and(|p| p.token == token);
            if !known {
                core.delete(&added, true); // hazırlanırken pencere kapatıldı
                return;
            }
            let _ = ready.send(Some(added));
            tokio::time::sleep(PREFLIGHT_TTL).await;
            if core.capture.preflights.lock().get(&url).is_some_and(|p| p.token == token) {
                core.drop_preflight(&url);
            }
        });
    }

    /// `false`: onay işlemi sürüyor, dokunulmadı.
    fn drop_preflight(self: &Arc<Self>, url: &str) -> bool {
        let id = {
            let mut all = self.capture.preflights.lock();
            match all.get(url) {
                Some(p) if p.confirming => return false,
                Some(p) => {
                    let id = p.id.borrow().clone();
                    all.remove(url);
                    id
                }
                None => return true,
            }
        };
        if let Some(id) = id.filter(|id| self.download(id).is_some_and(|i| i.preflight)) {
            self.delete(&id, true);
        }
        true
    }

    /// Bekleyen ön indirmeyi devralır. `None`: yok ya da uymuyor, baştan eklenmeli.
    async fn adopt_preflight(self: &Arc<Self>, url: &str, video: bool, choice: Confirm) -> Option<Item> {
        let mut id = {
            let mut all = self.capture.preflights.lock();
            let preflight = all.get_mut(url)?;
            if preflight.confirming {
                return None;
            }
            preflight.confirming = preflight.video == video;
            preflight.id.clone()
        };
        let same_kind = self.capture.preflights.lock().get(url).is_some_and(|p| p.confirming);
        let paused = choice.paused;
        let adopted = if same_kind {
            let id = id.wait_for(|id| id.is_some()).await.ok().and_then(|id| id.clone()).unwrap_or_default();
            self.confirm_preflight(&id, choice).await
        } else {
            None
        };
        match &adopted {
            Some(item) => {
                self.capture.preflights.lock().remove(url);
                if !paused {
                    self.emit(match item.status {
                        Status::Completed => AppEvent::Completed(Box::new(item.clone())),
                        _ => AppEvent::OpenProgress(item.id.clone()),
                    });
                }
            }
            None => {
                if let Some(p) = self.capture.preflights.lock().get_mut(url) {
                    p.confirming = false;
                }
                self.drop_preflight(url);
            }
        }
        adopted
    }

    /// Kullanıcı onay penceresinde "İndir" ya da "Daha sonra" dedi.
    pub async fn confirm_add(self: &Arc<Self>, mut request: AddRequest) -> Result<Item, String> {
        request.url = request.url.trim().to_string();
        let url = request.url.clone();
        let referer = request.referer.clone();
        if request.video {
            // Aynı videonun yarım kalmış kaydı varsa taze adresle o sürer
            if let Some(id) = self.unfinished_like(&url, referer.as_deref(), request.filename.as_deref()) {
                if self.update_url(&id, &url, referer.as_deref()) {
                    self.drop_preflight(&url);
                    self.start(&id, false);
                    self.emit(AppEvent::OpenProgress(id.clone()));
                    self.capture.decide(&url, "confirmed");
                    return self.download(&id).ok_or_else(|| "Download not found".into());
                }
            }
        }
        let choice = Confirm {
            filename: request.filename.clone(),
            save_dir: request.save_dir.clone(),
            segments: request.segments,
            quality: request.quality.clone(),
            queue_id: request.queue_id.clone(),
            paused: request.paused,
        };
        let item = match self.adopt_preflight(&url, request.video, choice).await {
            Some(item) => item,
            None => {
                if request.headers.is_empty() {
                    request.headers = self.capture.headers.lock().get(&url, STASH_TTL).unwrap_or_default();
                }
                let paused = request.paused;
                let item = self.add(request).await?;
                if !paused {
                    self.emit(AppEvent::OpenProgress(item.id.clone()));
                }
                item
            }
        };
        self.capture.headers.lock().remove(&url);
        self.capture.decide(&url, "confirmed");
        Ok(item)
    }

    /// Onay penceresi indirmeden kapatıldı.
    pub fn cancel_prompt(self: &Arc<Self>, url: &str) {
        let pending = self.capture.preflights.lock().contains_key(url);
        if pending && self.drop_preflight(url) {
            self.capture.decide(url, "cancelled");
        }
    }

    /// Yakalanan dosyayı tarayıcıya geri verir. `false`: tarayıcı yanıt vermedi, ön indirme durur.
    /// `force`: pencere hiç açılamadı; ön indirme her durumda silinir.
    pub async fn send_to_browser(self: &Arc<Self>, url: &str, force: bool) -> bool {
        if self.capture.preflights.lock().get(url).is_some_and(|p| p.confirming) {
            return false;
        }
        self.capture.decide(url, "browser");
        let waiting = || self.capture.decisions.lock().get(url, PREFLIGHT_TTL).is_some();
        for _ in 0..40 {
            if !waiting() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        let delivered = !waiting();
        if !delivered {
            self.capture.decisions.lock().remove(url);
        }
        if delivered || force {
            self.drop_preflight(url);
        }
        delivered
    }

    /// Onay penceresi için dosya bilgisi; yakalanan oturumla sorulur ki girişli siteler gerçek
    /// dosyayı göstersin.
    pub async fn inspect(&self, url: &str) -> FileInfo {
        let headers = self.capture.headers.lock().get(url, STASH_TTL).unwrap_or_default();
        let mut info = self.http.inspect(&self.store, url, &headers).await;
        if extname(&info.filename).is_empty() {
            if let Some(name) = self.capture.names.lock().get(url, STASH_TTL) {
                info.category = category_for(&name, &info.content_type);
                info.filename = name;
            }
        }
        info
    }

    /// Kendiliğinden yakalanan bağlantı dosya türü süzgecinden geçiyor mu?
    pub(crate) async fn wants_capture(&self, url: &str, filename: Option<&str>, headers: &Headers) -> bool {
        let mut name = filename.unwrap_or("").to_string();
        let mut mime = String::new();
        if extname(&name).is_empty() && url_ext(url).is_empty() {
            // Uzantısız adres: gerçek ad ve tür sunucudan, tarayıcının oturumuyla öğrenilir
            let info = self.http.inspect(&self.store, url, headers).await;
            mime = info.content_type;
            if !extname(&info.filename).is_empty() {
                self.capture.names.lock().put(url, info.filename.clone());
                name = info.filename;
            }
        }
        self.store.should_capture(url, &name, &mime)
    }
}

fn rand_u32() -> u32 {
    uuid::Uuid::new_v4().as_fields().0
}
