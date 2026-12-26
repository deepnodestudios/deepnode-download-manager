//! Küçük pencereler: yeni indirme, ilerleme, tamamlandı, kapanma geri sayımı.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use ddm_core::capture::Prompt;
use ddm_core::http::FileInfo;
use ddm_core::item::{Item, Status};
use ddm_core::storage::CATEGORIES;
use ddm_core::video::VideoInfo;
use ddm_core::{AddRequest, Core};
use slint::{CloseRequestResponse, ComponentHandle, LogicalSize, ModelRc, Rgba8Pixel, SharedPixelBuffer, SharedString, Timer, TimerMode, VecModel};

use crate::list::{can_start, site};
use crate::menu::MenuItem;
use crate::texts::{self, bytes, join, speed, time_left};
use crate::view::{find_urls, on_ui, App};
use crate::win::{self, Ask};
use crate::{handle_of, AddWindow, CompleteWindow, CountdownWindow, ProgressWindow};

const MAX_ADD: usize = 12;
const MAX_COMPLETE: usize = 3;
const MAX_IMAGE: usize = 6 << 20;
/// Bağlantı sayısı seçenekleri; 0 = ayarlardaki
const PARTS: [usize; 6] = [0, 1, 4, 8, 16, 32];
const COUNTDOWN: i32 = 60;

fn strings(list: impl IntoIterator<Item = String>) -> ModelRc<SharedString> {
    ModelRc::new(VecModel::from(list.into_iter().map(SharedString::from).collect::<Vec<_>>()))
}

/// Yazılan metindeki adres. "site.com/a.zip" gibi başı eksik olan tamamlanır.
fn address(text: &str) -> Option<String> {
    let text = text.trim();
    if text.contains(char::is_whitespace) || text.is_empty() {
        return None;
    }
    if text.contains("://") {
        return Some(text.to_string()).filter(|t| t.starts_with("http://") || t.starts_with("https://"));
    }
    let host = text.split('/').next().unwrap_or("");
    (host.contains('.') && !host.starts_with('.') && !host.ends_with('.')).then(|| format!("https://{text}"))
}

/// Küçük resmi kartın boyutuna indirir (yüksek çözünürlüklü ekran için iki kat).
fn thumbnail(data: &[u8]) -> Option<SharedPixelBuffer<Rgba8Pixel>> {
    let mut reader = image::ImageReader::new(std::io::Cursor::new(data)).with_guessed_format().ok()?;
    let mut limits = image::Limits::default();
    (limits.max_image_width, limits.max_image_height) = (Some(8000), Some(8000));
    reader.limits(limits);
    let small = reader.decode().ok()?.resize_to_fill(196, 112, image::imageops::FilterType::Triangle).to_rgba8();
    Some(SharedPixelBuffer::clone_from_slice(small.as_raw(), small.width(), small.height()))
}

pub struct Add {
    id: u64,
    pub window: AddWindow,
    prompt: Prompt,
    /// Seçim listesindeki kalitelerin değerleri: "best", "1080", "fmt:137", "audio"
    qualities: RefCell<Vec<String>>,
    /// Kullanıcı elle değiştirdiyse kendiliğinden doldurulmaz
    own_name: Cell<bool>,
    own_folder: Cell<bool>,
    size: Cell<i64>,
    /// Son bilgi isteği; eskilerin yanıtı yok sayılır
    lookup: Cell<u64>,
    timer: Timer,
    queue_ids: Vec<String>,
}

impl Add {
    fn is_video(&self, url: &str) -> bool {
        (self.prompt.video && url == self.prompt.url) || ddm_core::server::looks_like_video(url)
    }

    fn quality(&self) -> String {
        self.qualities.borrow().get(self.window.get_quality().max(0) as usize).cloned().unwrap_or_else(|| "best".into())
    }

    fn category(&self) -> &'static str {
        CATEGORIES[self.window.get_category().clamp(0, 6) as usize]
    }

    /// Pencere içeriği kadar yüksek olur.
    fn fit(&self) {
        let window = self.window.window();
        // İlk açılışta boyu Slint kendisi, içeriğe göre verir
        if window.is_visible() {
            let width = window.size().to_logical(window.scale_factor()).width;
            window.set_size(LogicalSize::new(width, self.window.get_wanted_height()));
        }
    }

    fn update_folder(&self, app: &App) {
        if !self.own_folder.get() {
            self.window.set_folder(app.core.store.category_dir(self.category()).into());
        }
        self.show_space(app);
    }

    /// Seçilen sürücüdeki boş yer; dosya sığmıyorsa uyarı.
    fn show_space(&self, app: &App) {
        let (lang, size) = (app.lang(), self.size.get());
        let free = win::free_space(&self.window.get_folder());
        let tight = free.is_some_and(|f| size > f);
        self.window.set_folder_bad(tight);
        let note = free.map(|f| {
            let free = bytes(lang, f);
            if tight { app.fill("no_space", &[("free", &free), ("size", &bytes(lang, size))]) } else { app.fill("free_space", &[("size", &free)]) }
        });
        self.window.set_folder_note(note.unwrap_or_default().into());
    }

    fn set_category(&self, app: &App, category: &str) {
        let index = CATEGORIES.iter().position(|c| *c == category).unwrap_or(6);
        self.window.set_category(index as i32);
        self.window.set_category_id(self.category().into());
        self.update_folder(app);
    }

    fn set_note(&self, text: String, bad: bool) {
        self.window.set_note(text.into());
        self.window.set_note_bad(bad);
    }

    fn set_qualities(&self, app: &App, info: Option<&VideoInfo>, wanted: &str) {
        let lang = app.lang();
        let resolution = |h: i64| match h {
            2160.. => format!("{h}p 4K"),
            1440.. => format!("{h}p 2K"),
            1080.. => format!("{h}p Full HD"),
            720.. => format!("{h}p HD"),
            _ => format!("{h}p"),
        };
        let size = |size: i64| if size > 0 { bytes(lang, size) } else { String::new() };
        let top = info.and_then(|i| i.qualities.first());
        let top = top.map(|q| join(&[&app.tr("q_best"), &resolution(q.height), &size(q.size)]));
        let mut list = vec![("best".to_string(), top.unwrap_or_else(|| app.tr("q_best")))];
        if let Some(info) = info {
            for v in &info.variants {
                let format = join(&[&v.container, &v.vcodec]).replace("  ·  ", " ");
                list.push((format!("fmt:{}", v.format_id), join(&[&resolution(v.height), &format, &size(v.size)])));
            }
        }
        // Eklentide seçilen kalite listede yoksa da görünsün
        if wanted != "audio" && !list.iter().any(|(value, _)| value == wanted) {
            let height = wanted.parse::<i64>().ok();
            let bytes = info.and_then(|i| i.qualities.iter().find(|q| Some(q.height) == height)).map_or(0, |q| q.size);
            let text = height.map_or_else(|| app.tr("q_best"), resolution);
            list.insert(1, (wanted.to_string(), join(&[&text, &size(bytes)])));
        }
        let audio = info.map_or(0, |i| i.audio_size);
        list.push(("audio".into(), join(&[&app.tr("q_audio"), &size(audio)])));
        let current = list.iter().position(|(value, _)| value == wanted).unwrap_or(0);
        self.window.set_qualities(strings(list.iter().map(|(_, text)| text.clone())));
        *self.qualities.borrow_mut() = list.into_iter().map(|(value, _)| value).collect();
        self.window.set_quality(current as i32);
    }

    /// Adres değişti: türünü hemen tahmin et, ayrıntıyı biraz sonra sunucudan iste.
    fn url_changed(self: &Rc<Self>, app: &Rc<App>, wait: Duration) {
        let typed = self.window.get_url();
        let mut links = find_urls(&typed);
        if links.len() > 1 {
            // Birden çok bağlantı yapıştırıldı: liste olarak eklensin
            app.close_add(self.id, true);
            return app.open_batch(links);
        }
        if links.len() == 1 && typed.trim().contains(char::is_whitespace) {
            self.window.set_url(links.remove(0).into());
        }
        let url = address(&self.window.get_url());
        let lookup = self.lookup.get() + 1;
        self.lookup.set(lookup);
        self.size.set(0);
        self.set_note(String::new(), false);
        self.window.set_has_picture(false);
        self.window.set_loading(url.is_some());
        self.window.set_headline(app.tr("paste_to_start").into());
        let known = url.as_ref().and_then(|u| app.core.downloads().into_iter().find(|i| !i.preflight && i.url == *u));
        self.window.set_known(known.map(|i| app.fill("already_listed", &[("status", &app.status_text(&i))])).unwrap_or_default().into());
        let Some(url) = url else {
            self.window.set_video(false);
            if !self.window.get_url().trim().is_empty() {
                self.window.set_headline(app.tr("not_a_link").into());
            }
            return self.timer.stop();
        };
        let video = self.is_video(&url);
        self.window.set_video(video);
        if !self.own_name.get() && url != self.prompt.url {
            self.window.set_filename("".into());
        }
        if video {
            let wanted = self.prompt.quality.clone().filter(|_| url == self.prompt.url).unwrap_or_else(|| "best".into());
            self.set_qualities(app, None, &wanted);
            self.set_category(app, if wanted == "audio" { "Music" } else { "Video" });
        } else {
            let name = ddm_core::paths::filename_from_url(&url);
            self.set_category(app, ddm_core::storage::category_for(&name, ""));
        }
        let (core, id, referer) = (app.core.clone(), self.id, self.prompt.referer.clone());
        self.timer.start(TimerMode::SingleShot, wait, move || {
            let (core, url, referer) = (core.clone(), url.clone(), referer.clone());
            core.rt.clone().spawn(async move {
                if video {
                    let info = core.video_info(&url, referer.as_deref()).await;
                    let picture = info.as_ref().ok().and_then(|i| i.thumbnail.clone());
                    on_ui(move |app| app.with_add(id, lookup, |app, add| add.show_video(app, info)));
                    let Some(picture) = picture else { return };
                    match core.fetch_image(&picture, MAX_IMAGE).await {
                        Ok(data) => {
                            let Ok(Some(pixels)) = tokio::task::spawn_blocking(move || thumbnail(&data)).await else { return };
                            on_ui(move |app| {
                                app.with_add(id, lookup, |_, add| {
                                    add.window.set_picture(slint::Image::from_rgba8(pixels));
                                    add.window.set_has_picture(true);
                                })
                            });
                        }
                        Err(e) => log::info!("küçük resim alınamadı: {e}"),
                    }
                } else {
                    let info = core.inspect(&url).await;
                    on_ui(move |app| app.with_add(id, lookup, |app, add| add.show_file(app, info)));
                }
            });
        });
    }

    fn show_file(&self, app: &App, info: FileInfo) {
        let page = info.content_type.starts_with("text/html");
        self.size.set(info.total_size);
        self.window.set_loading(false);
        self.window.set_headline(if info.total_size > 0 { bytes(app.lang(), info.total_size) } else { app.tr("size_unknown") }.into());
        let from = site(&Item { url: info.final_url, ..Item::default() });
        self.set_note(if page { app.tr("is_a_page") } else { from }, page);
        if !self.own_name.get() {
            self.window.set_filename(info.filename.into());
        }
        self.set_category(app, info.category);
    }

    fn show_video(&self, app: &App, info: Result<std::sync::Arc<VideoInfo>, String>) {
        self.window.set_loading(false);
        let from = site(&Item { url: self.prompt.referer.clone().filter(|r| r.starts_with("http")).unwrap_or_else(|| self.window.get_url().into()), ..Item::default() });
        let quality = self.quality();
        match info {
            Ok(info) => {
                self.set_qualities(app, Some(&info), &quality);
                // HLS'te yt-dlp yalnız "master" der: sayfa başlığı daha anlamlıdır
                let name = self.prompt.filename.clone().filter(|n| !n.is_empty()).unwrap_or_else(|| info.title.clone());
                let title = std::path::Path::new(&name).file_stem().map(|s| s.to_string_lossy().into_owned()).filter(|_| self.prompt.filename.is_some());
                self.window.set_headline(title.unwrap_or_else(|| info.title.clone()).into());
                let length = info.duration as i64;
                let length = match length {
                    ..=0 => String::new(),
                    3600.. => format!("{}:{:02}:{:02}", length / 3600, length / 60 % 60, length % 60),
                    _ => format!("{}:{:02}", length / 60, length % 60),
                };
                self.set_note(join(&[&from, &length]), false);
                if !self.own_name.get() {
                    self.set_media_name(&name);
                }
            }
            Err(e) => {
                log::warn!("kaliteler alınamadı: {e}");
                self.window.set_headline(from.into());
                let kind = texts::error_key(&e);
                // Nedeni biliniyorsa o, bilinmiyorsa yine de indirilebileceği söylenir
                let known = matches!(kind, "login" | "unavailable" | "unsupported" | "network");
                self.set_note(if known { app.error(&e) } else { app.tr("qualities_failed") }, true);
            }
        }
    }

    fn set_media_name(&self, name: &str) {
        let ext = ddm_core::video::default_ext(&self.quality());
        self.window.set_filename(ddm_core::video::with_media_ext(name, ext).into());
    }

    fn accept(self: &Rc<Self>, app: &Rc<App>, start: bool) {
        let window = &self.window;
        let Some(url) = address(&window.get_url()).filter(|_| !window.get_busy()) else { return };
        let Some(limit) = texts::parse_mb(&window.get_speed()) else {
            return self.set_note(app.tr("not_a_number"), true);
        };
        window.set_busy(true);
        let video = window.get_video();
        let text = |t: SharedString| Some(t.trim().to_string()).filter(|t| !t.is_empty());
        let folder = text(window.get_folder());
        if let Some(folder) = folder.as_deref().filter(|_| self.own_folder.get()) {
            app.list.borrow_mut().look.remember_folder(folder);
            app.save_look();
        }
        let request = AddRequest {
            url,
            filename: text(window.get_filename()),
            category: Some(self.category().into()),
            save_dir: folder,
            segments: PARTS.get(window.get_parts().max(0) as usize).copied().filter(|n| *n > 0),
            video,
            quality: video.then(|| self.quality()),
            referer: self.prompt.referer.clone(),
            queue_id: self.queue_ids.get(window.get_queue().max(0) as usize).cloned(),
            paused: !start,
            ..AddRequest::default()
        };
        let (core, id) = (app.core.clone(), self.id);
        core.rt.clone().spawn(async move {
            let result = core.confirm_add(request).await;
            if let (Ok(item), true) = (&result, limit > 0) {
                core.set_speed_limit(&item.id, limit);
            }
            on_ui(move |app| match result {
                Ok(_) => app.close_add(id, false),
                Err(e) => {
                    if let Some(add) = app.add_window(id) {
                        add.window.set_busy(false);
                        add.set_note(app.error(&e), true);
                    }
                }
            });
        });
    }

    fn choose_folder(self: &Rc<Self>, folder: &str, app: &App) {
        self.window.set_folder(folder.into());
        self.own_folder.set(true);
        self.show_space(app);
    }

    fn folder_menu(self: &Rc<Self>, app: &Rc<App>) {
        let mut items = vec![MenuItem::new("browse", app.tr("choose_folder")).icon("folder-open")];
        if self.own_folder.get() {
            items.push(MenuItem::new("auto", app.tr("folder_auto")).icon("undo"));
        }
        let recent = app.list.borrow().look.folders.clone();
        if !recent.is_empty() {
            items.push(MenuItem::line());
        }
        items.extend(recent.iter().map(|f| MenuItem::new(format!("dir:{f}"), f.as_str()).icon("folder")));
        let id = self.id;
        app.show_menu(items, move |app, chosen| {
            let Some(add) = app.add_window(id) else { return };
            match chosen {
                "auto" => {
                    add.own_folder.set(false);
                    add.update_folder(app);
                }
                "browse" => {
                    let start = add.window.get_folder().to_string();
                    win::ask_path(handle_of(&add.window), app.tr("choose_folder"), Ask::Folder(start), move |path| {
                        on_ui(move |app| {
                            if let Some(add) = app.add_window(id) {
                                add.choose_folder(&path, app);
                            }
                        });
                    });
                }
                _ => add.choose_folder(chosen.trim_start_matches("dir:"), app),
            }
        });
    }
}

/// Gösterir ve kullanıcının önüne getirir.
fn present(window: &(impl ComponentHandle + 'static)) {
    if let Err(e) = window.show() {
        return log::error!("pencere gösterilemedi: {e}");
    }
    let weak = window.as_weak();
    Timer::single_shot(Duration::from_millis(50), move || {
        if let Some(window) = weak.upgrade() {
            win::bring_to_front(handle_of(&window));
        }
    });
}

/// Pencere kendi geri çağrısı içinde yok edilmesin.
fn retire<W: 'static>(window: W) {
    Timer::single_shot(Duration::ZERO, move || drop(window));
}

impl App {
    fn add_window(&self, id: u64) -> Option<Rc<Add>> {
        self.adds.borrow().iter().find(|a| a.id == id).cloned()
    }

    fn with_add(&self, id: u64, lookup: u64, action: impl FnOnce(&App, &Rc<Add>)) {
        if let Some(add) = self.add_window(id).filter(|a| a.lookup.get() == lookup) {
            action(self, &add);
        }
    }

    /// `cancel`: onaylanmadan kapandı, arkadaki ön indirme silinir.
    fn close_add(&self, id: u64, cancel: bool) {
        let Some(add) = self.add_window(id) else { return };
        self.adds.borrow_mut().retain(|a| a.id != id);
        self.list.borrow_mut().look.more = add.window.get_more();
        let _ = add.window.hide();
        if cancel {
            // Boş açılan pencereye sonradan kopyalanan bağlantının da ön indirmesi olabilir
            let url = if add.prompt.url.is_empty() { add.window.get_url().to_string() } else { add.prompt.url.clone() };
            self.core.cancel_prompt(&url);
        }
        retire(add);
    }

    pub fn open_add(self: &Rc<Self>, prompt: Prompt) {
        // Boş bekleyen pencere varken kopyalanan bağlantı ona yazılır
        let waiting = self.adds.borrow().iter().find(|a| a.prompt.url.is_empty() && a.window.get_url().is_empty()).cloned();
        if let Some(add) = waiting.filter(|_| !prompt.from_browser && !prompt.video) {
            if !prompt.url.is_empty() {
                add.window.set_url(prompt.url.into());
                add.url_changed(self, Duration::ZERO);
            }
            return present(&add.window);
        }
        if self.adds.borrow().len() >= MAX_ADD {
            // Onaylanamayacak indirme arkada inmesin; dosya kaybolmasın diye tarayıcıya geri verilir
            let core = self.core.clone();
            self.core.rt.spawn(async move {
                if prompt.from_browser {
                    core.send_to_browser(&prompt.url, true).await;
                } else {
                    core.cancel_prompt(&prompt.url);
                }
            });
            return;
        }
        let window = match AddWindow::new() {
            Ok(window) => window,
            Err(e) => return log::error!("onay penceresi açılamadı: {e}"),
        };
        crate::view::dress(&window, self);
        let id = self.next_id();
        let queues = self.core.store.queues();
        window.set_queues(strings(queues.iter().map(|q| self.queue_name(q))));
        window.set_queue(queues.iter().position(|q| Some(&q.id) == prompt.queue_id.as_ref()).unwrap_or(0) as i32);
        window.set_categories(strings(CATEGORIES.iter().map(|c| self.category_name(c))));
        let usual = self.core.store.with_settings(|s| s.default_segments);
        window.set_part_choices(strings(PARTS.iter().map(|n| if *n == 0 { self.fill("parts_auto", &[("n", &usual.to_string())]) } else { n.to_string() })));
        window.set_from_browser(prompt.from_browser);
        window.set_category(6);
        window.set_more(self.list.borrow().look.more);
        let add = Rc::new(Add {
            id,
            window,
            prompt,
            qualities: RefCell::default(),
            own_name: Cell::new(false),
            own_folder: Cell::new(false),
            size: Cell::new(0),
            lookup: Cell::new(0),
            timer: Timer::default(),
            queue_ids: queues.into_iter().map(|q| q.id).collect(),
        });

        let w = &add.window;
        let link = |action: fn(&Rc<App>, &Rc<Add>)| {
            let app = Rc::downgrade(self);
            move || {
                if let Some((app, add)) = app.upgrade().and_then(|app| app.add_window(id).map(|add| (app, add))) {
                    action(&app, &add);
                }
            }
        };
        let changed = link(|app, add| add.url_changed(app, Duration::from_millis(400)));
        w.on_url_edited(move |_| changed());
        w.on_name_edited(link(|_, add| add.own_name.set(!add.window.get_filename().is_empty())));
        w.on_folder_edited(link(|app, add| {
            add.own_folder.set(true);
            add.show_space(app);
        }));
        let chosen = link(|app, add| {
            add.own_folder.set(false);
            let category = add.category();
            add.set_category(app, category);
        });
        w.on_category_chosen(move |_| chosen());
        let chosen = link(|app, add| {
            let audio = add.quality() == "audio";
            add.set_category(app, if audio { "Music" } else { "Video" });
            let name = add.window.get_filename();
            let stem = name.strip_suffix(".mp3").or(name.strip_suffix(".mp4")).unwrap_or(&name).to_string();
            if !stem.is_empty() {
                add.set_media_name(&stem);
            }
        });
        w.on_quality_chosen(move |_| chosen());
        w.on_folder_menu(link(|app, add| add.folder_menu(app)));
        w.on_resized(link(|_, add| add.fit()));
        w.on_show_known(link(|app, add| {
            let url = address(&add.window.get_url());
            if let Some(item) = app.core.downloads().into_iter().find(|i| !i.preflight && Some(&i.url) == url.as_ref()) {
                app.close_add(add.id, true);
                app.show_window();
                app.show_item(&item.id);
            }
        }));
        let accept = Rc::downgrade(self);
        w.on_confirm(move |start| {
            if let Some((app, add)) = accept.upgrade().and_then(|app| app.add_window(id).map(|add| (app, add))) {
                add.accept(&app, start);
            }
        });
        w.on_cancel(link(|app, add| app.close_add(add.id, true)));
        w.on_batch(link(|app, add| {
            app.close_add(add.id, true);
            app.open_batch(vec![]);
        }));
        w.on_to_browser(link(|app, add| {
            add.window.set_busy(true);
            let (core, id, url) = (app.core.clone(), add.id, add.prompt.url.clone());
            app.core.rt.spawn(async move {
                let delivered = core.send_to_browser(&url, false).await;
                on_ui(move |app| {
                    if delivered {
                        app.close_add(id, false);
                    } else if let Some(add) = app.add_window(id) {
                        add.window.set_busy(false);
                        add.set_note(app.tr("browser_silent"), true);
                    }
                });
            });
        }));
        let close = link(|app, add| app.close_add(add.id, true));
        w.window().on_close_requested(move || {
            close();
            CloseRequestResponse::HideWindow
        });

        if add.prompt.url.is_empty() {
            // Panoda bağlantı varsa hazır gelsin
            if let Some(url) = address(&win::clipboard_text()).filter(|u| find_urls(u).len() == 1) {
                w.set_url(url.into());
            }
        } else {
            w.set_url(add.prompt.url.as_str().into());
            w.set_filename(add.prompt.filename.clone().unwrap_or_default().into());
            w.set_pinned(true);
        }
        add.update_folder(self);
        self.adds.borrow_mut().push(add.clone());
        add.url_changed(self, Duration::ZERO);
        present(w);
    }

    // ---- İlerleme ----

    pub fn open_progress(self: &Rc<Self>, id: String) {
        if self.progress.borrow().len() >= MAX_ADD || self.progress.borrow().contains_key(&id) {
            return;
        }
        let Ok(window) = ProgressWindow::new() else { return };
        crate::view::dress(&window, self);
        let (app, key) = (Rc::downgrade(self), id.clone());
        window.on_act(move |action| {
            let Some(app) = app.upgrade() else { return };
            match action.as_str() {
                "close" => app.close_progress(&key),
                "cancel" => {
                    app.core.cancel(&key);
                    app.close_progress(&key);
                }
                "open" | "reveal" => {
                    app.act_on(&key, &action);
                    app.close_progress(&key);
                }
                _ => app.act_on(&key, &action),
            }
        });
        let (app, key) = (Rc::downgrade(self), id.clone());
        window.window().on_close_requested(move || {
            if let Some(app) = app.upgrade() {
                app.close_progress(&key);
            }
            CloseRequestResponse::HideWindow
        });
        let shown = window.clone_strong();
        self.progress.borrow_mut().insert(id, window);
        self.update_progress();
        let _ = shown.show();
    }

    fn close_progress(&self, id: &str) {
        let Some(window) = self.progress.borrow_mut().remove(id) else { return };
        let _ = window.hide();
        retire(window);
    }

    pub fn update_progress(&self) {
        let ids: Vec<String> = self.progress.borrow().keys().cloned().collect();
        let dialog = self.core.store.with_settings(|s| s.show_complete_dialog);
        for id in ids {
            match self.core.download(&id) {
                None => self.close_progress(&id),
                // Tamamlandı penceresi açılacak: bu kapansın
                Some(item) if item.status == Status::Completed && dialog => self.close_progress(&id),
                Some(item) => self.show_progress(&item),
            }
        }
    }

    fn show_progress(&self, item: &Item) {
        let all = self.progress.borrow();
        let Some(window) = all.get(&item.id) else { return };
        let lang = self.lang();
        let percent = self.percent(item.percentage());
        window.set_caption(join(&[&percent, &item.filename]).into());
        window.set_filename(Self::shown_name(item).into());
        window.set_category(item.category.as_str().into());
        window.set_source(site(item).into());
        window.set_percent(percent.into());
        window.set_fraction(item.percentage() as f32 / 100.0);
        window.set_amount(self.amount(item).into());
        window.set_speed(speed(lang, item.speed).into());
        window.set_remaining(time_left(lang, item.eta).into());
        let failed = item.error_msg.as_deref().filter(|_| item.status == Status::Error && item.retry_at.is_none());
        window.set_status(failed.map_or_else(|| self.status_text(item), |e| self.error(e)).into());
        window.set_status_bad(failed.is_some());
        window.set_running(item.status == Status::Downloading);
        window.set_finished(item.status == Status::Completed);
        window.set_can_start(can_start(item));
        let parts: Vec<f32> = match item.segments.len() {
            0 | 1 => vec![],
            _ => item.segments.iter().map(|s| if s.total > 0 { s.downloaded as f32 / s.total as f32 } else { 0.0 }).collect(),
        };
        window.set_parts(ModelRc::new(VecModel::from(parts)));
    }

    // ---- Tamamlandı ----

    pub fn open_complete(self: &Rc<Self>, item: &Item) {
        if self.complete.borrow().len() >= MAX_COMPLETE {
            return;
        }
        let Ok(window) = CompleteWindow::new() else { return };
        crate::view::dress(&window, self);
        window.set_filename(Self::shown_name(item).into());
        window.set_size(join(&[&self.tr("st_completed"), &self.amount(item)]).into());
        let folder = item.path().and_then(|p| p.parent()).map(|p| p.to_string_lossy().into_owned());
        window.set_path(folder.unwrap_or_else(|| item.save_dir.clone()).into());
        window.set_pinned(true);
        let id = self.next_id();
        let (app, key) = (Rc::downgrade(self), item.id.clone());
        window.on_act(move |action| {
            if let Some(app) = app.upgrade() {
                if action != "close" {
                    app.act_on(&key, &action);
                }
                app.close_complete(id);
            }
        });
        let core: std::sync::Arc<Core> = self.core.clone();
        window.on_hide_toggled(move |hide| {
            let _ = core.change_settings([("showCompleteDialog".to_string(), (!hide).into())].into_iter().collect());
        });
        let app = Rc::downgrade(self);
        window.window().on_close_requested(move || {
            if let Some(app) = app.upgrade() {
                app.close_complete(id);
            }
            CloseRequestResponse::HideWindow
        });
        let _ = window.show();
        // Görülecek kadar üstte kalır, sonra diğer pencereler gibi davranır
        let weak = window.as_weak();
        Timer::single_shot(Duration::from_millis(1500), move || {
            if let Some(window) = weak.upgrade() {
                window.set_pinned(false);
            }
        });
        self.complete.borrow_mut().push((id, window));
    }

    fn close_complete(&self, id: u64) {
        let mut all = self.complete.borrow_mut();
        if let Some(at) = all.iter().position(|(i, _)| *i == id) {
            let (_, window) = all.remove(at);
            let _ = window.hide();
            retire(window);
        }
    }

    // ---- Kapanma geri sayımı ----

    /// `action`: "shutdown" | "sleep"; başkası yalnız pencereyi gösterir. Kullanıcı vazgeçmezse süre dolunca yapılır.
    pub fn open_countdown(self: &Rc<Self>, action: &str) {
        if self.countdown.borrow().is_some() {
            return;
        }
        let sleep = action == "sleep";
        let shutdown = action == "shutdown";
        let run = move || match (sleep, shutdown) {
            (true, _) => win::sleep_pc(),
            (_, true) => win::shut_down_pc(),
            _ => {} // önizleme
        };
        let Ok(window) = CountdownWindow::new() else { return run() };
        crate::view::dress(&window, self);
        window.set_headline(self.tr(if sleep { "count_sleep" } else { "count_shutdown" }).into());
        window.set_text(self.tr("count_text").into());
        window.set_now_text(self.tr(if sleep { "sleep_now" } else { "shutdown_now" }).into());
        window.set_total(COUNTDOWN);
        window.set_seconds(COUNTDOWN);
        let weak = Rc::downgrade(self);
        let finish = move |accepted: bool| {
            if let Some((window, timer)) = weak.upgrade().and_then(|app| app.countdown.borrow_mut().take()) {
                timer.stop();
                let _ = window.hide();
                retire((window, timer));
                if accepted {
                    run();
                }
            }
        };
        let done = finish.clone();
        window.on_now(move || done(true));
        let done = finish.clone();
        window.on_cancel(move || done(false));
        let done = finish.clone();
        window.window().on_close_requested(move || {
            done(false);
            CloseRequestResponse::HideWindow
        });
        let timer = Timer::default();
        let weak = window.as_weak();
        timer.start(TimerMode::Repeated, Duration::from_secs(1), move || {
            let Some(window) = weak.upgrade() else { return };
            let left = window.get_seconds() - 1;
            window.set_seconds(left.max(0));
            if left <= 0 {
                finish(true);
            }
        });
        present(&window);
        *self.countdown.borrow_mut() = Some((window, timer));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses() {
        assert_eq!(address(" https://x.test/a b "), None);
        assert_eq!(address("https://x.test/a.zip ").as_deref(), Some("https://x.test/a.zip"));
        assert_eq!(address("x.test/a.zip").as_deref(), Some("https://x.test/a.zip"));
        assert_eq!((address("ftp://x.test/a"), address("merhaba"), address(""), address("a.")), (None, None, None, None));
    }

    #[test]
    fn thumbnails() {
        let mut png = vec![];
        image::RgbImage::from_pixel(400, 300, image::Rgb([200, 10, 10])).write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png).unwrap();
        let small = thumbnail(&png).unwrap();
        assert_eq!((small.width(), small.height(), small.as_slice()[0].r), (196, 112, 200));
        assert!(thumbnail(b"bozuk").is_none());
    }
}
