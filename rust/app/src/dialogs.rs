//! Pencere içi iletişim kutuları ve ayarlar sayfası.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use ddm_core::item::{Item, Status};
use ddm_core::sniffer::{self, FILE_TYPES};
use ddm_core::storage::{Settings, SiteLogin, DEFAULT_CAPTURED, DEFAULT_IGNORED};
use ddm_core::update::UpdateState;
use ddm_core::AddRequest;
use serde_json::{json, Map, Value};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};

use crate::texts;
use crate::view::{find_urls, on_ui, sync, App};
use crate::win::{self, Ask};
use crate::{handle_of, Cfg, Dialog, Login, Pages, Panel, Pickable, Shortcut};

const PROJECT: &str = "https://github.com/deepnodestudios/deepnode-download-manager/releases";
const MAX_GENERATED: u64 = 1000;

enum Pending {
    Redownload(String),
    DeleteQueue(String),
}

#[derive(Default)]
pub struct State {
    /// Açık kutunun ilgili olduğu indirme(ler)
    ids: RefCell<Vec<String>>,
    pending: RefCell<Option<Pending>>,
    /// Toplu ekleme ve tarama: adres, seçili mi
    found: RefCell<Vec<(String, bool)>>,
    rows: Rc<VecModel<Pickable>>,
    kinds: Rc<VecModel<bool>>,
    settings: RefCell<Value>,
    rev: Cell<i32>,
    checking: Cell<bool>,
    check_failed: Cell<bool>,
}

/// "02:00", "2:5" → "02:05"; boş bırakılabilir.
fn clock(text: &str) -> Option<String> {
    let text = text.trim();
    if text.is_empty() {
        return Some(String::new());
    }
    let (h, m) = text.split_once([':', '.']).unwrap_or((text, "0"));
    let (h, m) = (h.trim().parse::<u8>().ok()?, m.trim().parse::<u8>().ok()?);
    (h < 24 && m < 60).then(|| format!("{h:02}:{m:02}"))
}

/// "dosya_[01-20].zip" ya da `*`: numaralı adresler.
fn generate(pattern: &str, from: &str, to: &str) -> Vec<String> {
    let range = regex::Regex::new(r"\[(\d+)-(\d+)\]").unwrap();
    let (from, to, place) = match range.captures(pattern) {
        Some(m) => (m[1].to_string(), m[2].to_string(), m[0].to_string()),
        None => (from.trim().to_string(), to.trim().to_string(), "*".to_string()),
    };
    let (Ok(a), Ok(b)) = (from.parse::<u64>(), to.parse::<u64>()) else { return vec![] };
    if !pattern.contains(&place) || !pattern.starts_with("http") {
        return vec![];
    }
    let digits = from.len();
    (a.min(b)..=a.max(b)).take(MAX_GENERATED as usize).map(|n| pattern.replacen(&place, &format!("{n:0digits$}"), 1)).collect()
}

impl App {
    fn panel(&self) -> Panel<'_> {
        self.window.global::<Panel>()
    }

    pub fn connect_dialogs(self: &Rc<Self>) {
        let panel = self.panel();
        let state = &self.dialogs;
        panel.set_found(ModelRc::from(state.rows.clone()));
        panel.set_kinds(ModelRc::from(state.kinds.clone()));
        sync(&state.kinds, vec![true; FILE_TYPES.len()]);
        panel.set_version(ddm_core::VERSION.into());

        macro_rules! link {
            (|$app:ident $(, $arg:ident)*| $body:expr) => {{
                let weak = Rc::downgrade(self);
                move |$($arg),*| {
                    if let Some($app) = weak.upgrade() {
                        $body
                    }
                }
            }};
        }
        panel.on_done(link!(|app, action| app.dialog_done(&action)));
        panel.on_typed(link!(|app, what, text| {
            let urls = match what.as_str() {
                "links" => find_urls(&text),
                _ => {
                    let mut parts = text.splitn(3, ' ');
                    let mut next = || parts.next().unwrap_or("");
                    let (from, to, pattern) = (next(), next(), next());
                    generate(pattern, from, to)
                }
            };
            app.show_found(urls.into_iter().map(|u| (u, None)).collect());
        }));
        panel.on_toggle(link!(|app, index| {
            if let Some(item) = app.dialogs.found.borrow_mut().get_mut(index as usize) {
                item.1 = !item.1;
            }
            app.mark_found();
        }));
        panel.on_toggle_kind(link!(|app, index| {
            use slint::Model;
            let kinds = &app.dialogs.kinds;
            if let Some(on) = kinds.row_data(index as usize) {
                kinds.set_row_data(index as usize, !on);
            }
        }));

        let cfg = self.window.global::<Cfg>();
        let weak = Rc::downgrade(self);
        cfg.on_read(move |_, key| weak.upgrade().map(|app| app.setting(&key)).unwrap_or_default().into());
        let weak = Rc::downgrade(self);
        cfg.on_index(move |_, key, values| {
            let current = weak.upgrade().map(|app| app.setting(&key)).unwrap_or_default();
            values.split(',').position(|v| v == current).unwrap_or(0) as i32
        });
        cfg.on_write(link!(|app, key, value| app.change_setting(&key, &value)));
        cfg.on_choose(link!(|app, key, values, index| {
            if let Some(value) = values.split(',').nth(index as usize) {
                app.change_setting(&key, value);
            }
        }));

        let pages = self.window.global::<Pages>();
        pages.set_path_sep(std::path::MAIN_SEPARATOR_STR.into());
        pages.set_default_scanner(if cfg!(windows) { "Windows Defender" } else { "clamscan" }.into());
        let codes = ["auto"].into_iter().chain(texts::LANGUAGES.iter().map(|(c, _)| *c)).collect::<Vec<_>>().join(",");
        pages.set_language_codes(codes.into());
        pages.on_open_store(|browser| {
            let url = match browser.as_str() {
                "firefox" => "https://addons.mozilla.org/addon/deepnode-download-manager/",
                _ => "https://chromewebstore.google.com/detail/deepnode-download-manager/mccfjjophkdkdkhfofekdhlpbkomaami",
            };
            win::open_in_browser(&browser, url);
        });
        pages.on_reset_types(link!(|app| app.save(json!({
            "capturedExtensions": DEFAULT_CAPTURED, "ignoredExtensions": DEFAULT_IGNORED, "enableFileFiltering": true
        }))));
        pages.on_browse(link!(|app, key| {
            let start = Some(app.setting(&key)).filter(|d| !d.is_empty()).unwrap_or_else(|| app.setting("downloadDir"));
            win::ask_path(handle_of(&app.window), app.tr("choose_folder"), Ask::Folder(start), move |path| {
                on_ui(move |app| app.change_setting(&key, &path));
            });
        }));
        pages.on_add_login(link!(|app, host, user, pass| {
            let host = host.trim().trim_start_matches("https://").trim_start_matches("http://").split('/').next().unwrap_or("").to_string();
            let mut logins = app.core.store.settings().site_logins;
            logins.retain(|l| l.host != host);
            logins.push(SiteLogin { host, user: user.trim().into(), pass: pass.into() });
            app.save(json!({ "siteLogins": logins }));
        }));
        pages.on_remove_login(link!(|app, index| {
            let mut logins = app.core.store.settings().site_logins;
            if (index as usize) < logins.len() {
                logins.remove(index as usize);
                app.save(json!({ "siteLogins": logins }));
            }
        }));
    }

    // ---- Ayarlar ----

    pub fn settings_changed(&self) {
        let settings = self.core.store.settings();
        let pages = self.window.global::<Pages>();
        let names: Vec<SharedString> =
            [self.tr("language_auto")].into_iter().chain(texts::LANGUAGES.iter().map(|(_, n)| n.to_string())).map(Into::into).collect();
        pages.set_language_names(ModelRc::new(VecModel::from(names)));
        pages.set_proxy_pass_set(!settings.proxy_pass.is_empty());
        let logins: Vec<Login> = settings.site_logins.iter().map(|l| Login { host: l.host.as_str().into(), user: l.user.as_str().into() }).collect();
        pages.set_logins(ModelRc::new(VecModel::from(logins)));
        *self.dialogs.settings.borrow_mut() = serde_json::to_value(&settings).unwrap_or_default();
        self.show_queue_names();
        self.show_extension();
        self.bump();
    }

    /// Ayarlardaki eklenti kartı.
    pub fn show_extension(&self) {
        let status = self.core.extension_status();
        let (state, note) = if status.last_seen_at == 0 {
            ("off", self.tr("ext_off_note"))
        } else if status.stale() {
            ("old", self.tr("ext_old_note"))
        } else {
            let (date, time) = win::date_time(status.last_seen_at);
            ("on", self.fill("ext_on_note", &[("version", &status.reported), ("time", &format!("{date} {time}"))]))
        };
        let pages = self.window.global::<Pages>();
        pages.set_extension_state(state.into());
        pages.set_extension_note(note.into());
    }

    fn bump(&self) {
        self.dialogs.rev.set(self.dialogs.rev.get().wrapping_add(1));
        self.window.global::<Cfg>().set_rev(self.dialogs.rev.get());
    }

    pub fn save(self: &Rc<Self>, updates: Value) {
        let Value::Object(updates) = updates else { return };
        // Etkisi `AppEvent::SettingsChanged` ile gelir
        if let Err(e) = self.core.change_settings(updates) {
            self.message(&self.tr("settings"), &self.fill("settings_failed", &[("reason", &self.error(&e))]));
        }
        self.settings_changed();
    }

    /// Ayarın metin hali. "a.b" iç içe alan, "sched:<kuyruk>:<alan>" zamanlayıcı.
    fn setting(&self, key: &str) -> String {
        if let Some((queue, field)) = key.strip_prefix("sched:").and_then(|k| k.rsplit_once(':')) {
            return self.schedule(queue, field);
        }
        if key == "proxyPass" {
            return String::new();
        }
        if key == "listView" {
            return if self.list.borrow().look.compact { "compact" } else { "wide" }.into();
        }
        if key == "speedLimitMb" {
            return texts::mb(self.lang(), self.core.store.with_settings(|s| s.global_speed_limit_kbps));
        }
        let settings = self.dialogs.settings.borrow();
        let value = key.split('.').try_fold(&*settings, |v, part| v.get(part));
        match value {
            Some(Value::String(text)) => text.clone(),
            Some(Value::Null) | None => String::new(),
            Some(other) => other.to_string(),
        }
    }

    fn change_setting(self: &Rc<Self>, key: &str, text: &str) {
        if let Some((queue, field)) = key.strip_prefix("sched:").and_then(|k| k.rsplit_once(':')) {
            self.change_schedule(queue, field, text);
            return self.bump();
        }
        let text = text.trim();
        if key == "listView" {
            return self.set_compact(text == "compact");
        }
        if key == "speedLimitMb" {
            return match texts::parse_mb(text) {
                Some(kbps) => self.save(json!({ "globalSpeedLimitKbps": kbps })),
                None => self.bump(),
            };
        }
        if let Some(category) = key.strip_prefix("categoryDirs.") {
            let mut dirs = self.core.store.settings().category_dirs;
            dirs.insert(category.into(), text.into());
            return self.save(json!({ "categoryDirs": dirs }));
        }
        let sample = serde_json::to_value(Settings::default()).unwrap_or_default();
        let value = match &sample[key] {
            Value::Bool(_) => json!(text == "true"),
            Value::Number(_) => match text.parse::<i64>() {
                Ok(n) if key == "connectionTimeoutSec" => json!(n.clamp(5, 300)),
                Ok(n) if key == "proxyPort" => json!(n.clamp(1, 65535)),
                Ok(n) => json!(n.max(0)),
                Err(_) if text.is_empty() => json!(0),
                Err(_) => return self.bump(),
            },
            _ if key.ends_with("Extensions") => json!(text.to_uppercase()),
            _ if key == "downloadDir" && text.is_empty() => return self.bump(),
            _ => json!(text),
        };
        let mut updates = Map::from_iter([(key.to_string(), value)]);
        if key == "proxyPass" {
            updates.insert("proxyPassEdited".into(), json!(true));
        }
        self.save(Value::Object(updates));
    }

    /// Ana kuyruğun zamanlayıcısı genel ayarlarda durur, diğerlerininki kuyruğun kendisinde.
    fn schedule(&self, queue: &str, field: &str) -> String {
        let s = self.core.store.settings();
        let q = self.core.store.queues().into_iter().find(|q| q.id == queue).unwrap_or_default();
        let main = queue == "main";
        if let Some(day) = field.strip_prefix("day").and_then(|d| d.parse::<u8>().ok()) {
            return if main { &s.schedule_days } else { &q.days }.contains(&day).to_string();
        }
        match (field, main) {
            ("enabled", true) => s.scheduler_enabled.to_string(),
            ("enabled", _) => q.scheduler_enabled.to_string(),
            ("start", true) => s.schedule_start_time,
            ("start", _) => q.start_time,
            ("stop", true) => s.schedule_stop_time,
            ("stop", _) => q.stop_time,
            ("after", true) => s.scheduler_after_stop,
            ("after", _) => q.after_stop,
            ("max", true) => s.max_concurrent_downloads.to_string(),
            ("max", _) => q.max_concurrent.unwrap_or(s.max_concurrent_downloads).to_string(),
            _ => String::new(),
        }
    }

    fn change_schedule(self: &Rc<Self>, queue: &str, field: &str, text: &str) {
        let main = queue == "main";
        let Some(mut q) = self.core.store.queues().into_iter().find(|q| q.id == queue) else { return };
        let mut days = if main { self.core.store.settings().schedule_days } else { q.days.clone() };
        let on = text == "true";
        let key = match field {
            "enabled" => {
                q.scheduler_enabled = on;
                "schedulerEnabled"
            }
            "start" | "stop" => {
                let Some(time) = clock(text).filter(|t| field == "stop" || !t.is_empty()) else { return };
                if field == "start" { q.start_time = time } else { q.stop_time = time }
                if field == "start" { "scheduleStartTime" } else { "scheduleStopTime" }
            }
            "after" => {
                q.after_stop = text.into();
                "schedulerAfterStop"
            }
            "max" => {
                q.max_concurrent = text.parse().ok();
                "maxConcurrentDownloads"
            }
            _ => {
                let Some(day) = field.strip_prefix("day").and_then(|d| d.parse::<u8>().ok()) else { return };
                days.retain(|d| *d != day);
                if on {
                    days.push(day);
                }
                q.days = days.clone();
                "scheduleDays"
            }
        };
        if main {
            let value = match field {
                "enabled" => json!(on),
                "start" => json!(q.start_time),
                "stop" => json!(q.stop_time),
                "after" => json!(text),
                "max" => json!(q.max_concurrent.unwrap_or(3)),
                _ => json!(days),
            };
            self.save(Value::Object(Map::from_iter([(key.to_string(), value)])));
        } else {
            self.core.store.update_queue(q);
            self.core.fill_slots(Some(queue));
            self.apply_settings();
        }
    }

    fn show_queue_names(&self) {
        let names: Vec<SharedString> = self.core.store.queues().iter().map(|q| self.queue_name(q).into()).collect();
        self.panel().set_queue_names(ModelRc::new(VecModel::from(names)));
    }

    // ---- Açma ----

    fn open(&self, dialog: Dialog) {
        let panel = self.panel();
        panel.set_error("".into());
        panel.set_busy(false);
        panel.set_open(dialog);
    }

    pub fn message(&self, title: &str, text: &str) {
        let panel = self.panel();
        *self.dialogs.pending.borrow_mut() = None;
        panel.set_name(title.into());
        panel.set_text(text.into());
        panel.set_address("".into());
        self.open(Dialog::Message);
    }

    /// Onay isteyen soru.
    fn ask(&self, title: String, text: String, accept: String, pending: Pending) {
        let panel = self.panel();
        panel.set_name(title.into());
        panel.set_text(text.into());
        panel.set_address(accept.into());
        *self.dialogs.pending.borrow_mut() = Some(pending);
        self.open(Dialog::Message);
    }

    pub fn ask_delete(self: &Rc<Self>, ids: Vec<String>, with_file: bool) {
        if ids.is_empty() {
            return;
        }
        if !self.core.store.with_settings(|s| s.confirm_on_delete) {
            return self.remove(&ids, with_file);
        }
        let items: Vec<Item> = ids.iter().filter_map(|id| self.core.download(id)).collect();
        let done = items.iter().filter(|i| i.status == Status::Completed).count();
        let text = match items.as_slice() {
            [one] => self.fill(if done == 1 { "remove_one" } else { "remove_unfinished" }, &[("name", &Self::shown_name(one))]),
            _ if done < items.len() => format!("{} {}", self.count("remove_many", ids.len()), self.tr("remove_unfinished_too")),
            _ => self.count("remove_many", ids.len()),
        };
        *self.dialogs.ids.borrow_mut() = ids;
        self.panel().set_text(text.into());
        self.panel().set_optional(done > 0);
        self.panel().set_option(with_file && done > 0);
        self.open(Dialog::Delete);
    }

    /// Bitmiş indirmenin dosyası yerinde değil: taşınmış ya da silinmiş.
    pub fn file_missing(&self, item: &Item) {
        let text = self.fill("file_missing_text", &[("name", &Self::shown_name(item))]);
        self.ask(self.tr("file_missing"), text, self.tr("download_again"), Pending::Redownload(item.id.clone()));
    }

    pub fn ask_delete_queue(&self, id: &str) {
        let Some(queue) = self.core.store.queues().into_iter().find(|q| q.id == id) else { return };
        self.ask(self.tr("delete_queue"), self.fill("delete_queue_text", &[("name", &self.queue_name(&queue))]), self.tr("delete_queue"), Pending::DeleteQueue(id.into()));
    }

    pub fn rename_queue(&self, id: &str) {
        let Some(queue) = self.core.store.queues().into_iter().find(|q| q.id == id) else { return };
        *self.dialogs.ids.borrow_mut() = vec![queue.id];
        self.panel().set_name(self.tr("rename").into());
        self.panel().set_input(queue.name.into());
        self.open(Dialog::Queue);
    }

    pub fn open_scheduler(&self, queue: &str) {
        let at = self.core.store.queues().iter().position(|q| q.id == queue).unwrap_or(0);
        self.panel().set_schedule_queue(at as i32);
        self.show_queue_names();
        self.choose_schedule_queue();
        self.open(Dialog::Scheduler);
    }

    fn reset_target(&self) {
        let panel = self.panel();
        self.show_queue_names();
        panel.set_folder("".into());
        panel.set_queue_index(0);
        panel.set_auto_start(self.core.store.with_settings(|s| s.auto_start_downloads));
        self.show_found(vec![]);
    }

    pub fn open_batch(&self, urls: Vec<String>) {
        self.reset_target();
        self.panel().set_input(urls.join("\n").into());
        self.show_found(urls.into_iter().map(|u| (u, None)).collect());
        self.window.set_settings_open(false);
        self.open(Dialog::Batch);
        self.show_window();
    }

    /// İndirmeye bağlı olmayan kutular.
    pub fn open_dialog(self: &Rc<Self>, action: &str) {
        let panel = self.panel();
        match action {
            "batch" => self.open_batch(vec![]),
            "sniffer" => {
                self.reset_target();
                // Kopyalanmış bir sayfa adresi varsa hazır gelsin
                let copied = win::clipboard_text();
                let copied = copied.trim();
                panel.set_input(if find_urls(copied) == [copied] { copied } else { "" }.into());
                panel.set_text("".into());
                self.open(Dialog::Sniffer);
            }
            "scheduler" => self.open_scheduler("main"),
            "clear" => {
                let (core, all) = (self.core.clone(), self.core.clearable(false).len());
                panel.set_completed(all as i32);
                panel.set_missing(0);
                panel.set_option(true);
                self.open(Dialog::Clear);
                // Yavaş ağ sürücüsü arayüzü dondurmasın
                self.core.rt.spawn_blocking(move || {
                    let missing = core.clearable(true).len();
                    on_ui(move |app| {
                        app.panel().set_missing(missing as i32);
                        app.panel().set_option(missing == 0);
                    });
                });
            }
            "new-queue" => {
                self.dialogs.ids.borrow_mut().clear();
                panel.set_name(self.tr("new_queue").into());
                panel.set_input("".into());
                self.open(Dialog::Queue);
            }
            "speed-limit" => {
                self.dialogs.ids.borrow_mut().clear();
                panel.set_name(self.tr("limit_all").into());
                panel.set_input(self.setting("speedLimitMb").into());
                self.open(Dialog::Speed);
            }
            "about" | "update" => {
                self.open(Dialog::About);
                self.show_update();
                if action == "about" && !matches!(self.core.update.state(), UpdateState::Downloading(_) | UpdateState::Installing) {
                    self.check_update();
                }
            }
            "shortcuts" => {
                self.show_shortcuts();
                self.open(Dialog::Shortcuts);
            }
            "import" => win::ask_path(handle_of(&self.window), self.tr("import_links"), Ask::OpenList, |path| on_ui(move |app| app.import(&path))),
            "export" => win::ask_path(handle_of(&self.window), self.tr("export_links"), Ask::SaveList, |path| {
                on_ui(move |app| {
                    let urls: Vec<String> = app.core.downloads().into_iter().filter(|i| !i.preflight).map(|i| i.url).collect();
                    match std::fs::write(&path, urls.join("\r\n")) {
                        Ok(()) => app.toast(&app.count("exported_count", urls.len())),
                        Err(e) => app.message(&app.tr("export_links"), &app.error(&ddm_core::errors::io_text(&e))),
                    }
                })
            }),
            _ => log::warn!("bilinmeyen eylem: {action}"),
        }
    }

    fn show_shortcuts(&self) {
        let list = [
            ("Ctrl+N", "new_download"),
            ("Ctrl+V", "paste_link"),
            ("Ctrl+F", "search"),
            ("Ctrl+A", "select_all"),
            ("Ctrl+C", "copy_link"),
            ("Enter", "key_open"),
            ("F2", "rename"),
            ("Del", "remove"),
            ("Shift+Del", "key_delete_file"),
            ("Ctrl+I", "details"),
            ("Ctrl+L", "grabber"),
            ("Ctrl+,", "settings"),
        ];
        let list = list.map(|(keys, text)| Shortcut { keys: keys.into(), text: self.tr(text).into() });
        self.panel().set_shortcuts(ModelRc::new(VecModel::from(Vec::from(list))));
    }

    pub fn open_item_dialog(self: &Rc<Self>, item: &Item, action: &str) {
        self.show_window();
        let panel = self.panel();
        *self.dialogs.ids.borrow_mut() = vec![item.id.clone()];
        panel.set_name(Self::shown_name(item).into());
        match action {
            "rename" => {
                panel.set_input(item.filename.as_str().into());
                self.open(Dialog::Rename);
            }
            "speed" => {
                panel.set_input(texts::mb(self.lang(), item.speed_limit_kbps).into());
                self.open(Dialog::Speed);
            }
            "refresh" => {
                panel.set_input("".into());
                panel.set_address(item.public().referer.filter(|r| r.starts_with("http")).unwrap_or_default().into());
                self.open(Dialog::Refresh);
            }
            "redownload" => self.ask(
                self.tr("download_again"),
                self.fill("download_again_text", &[("name", &Self::shown_name(item))]),
                self.tr("download_again"),
                Pending::Redownload(item.id.clone()),
            ),
            _ => log::warn!("bilinmeyen eylem: {action}"),
        }
    }

    /// Açık kutu süren bir işi gösteriyorsa tazeler.
    pub fn update_dialog(&self) {
        if self.panel().get_open() == Dialog::About {
            self.show_update();
        }
    }

    // ---- Kutulardaki düğmeler ----

    fn close_dialog(&self) {
        self.panel().set_open(Dialog::None);
        self.window.invoke_focus_list();
    }

    fn fail_dialog(&self, text: String) {
        self.panel().set_busy(false);
        self.panel().set_error(text.into());
    }

    fn dialog_done(self: &Rc<Self>, action: &str) {
        let panel = self.panel();
        let input = panel.get_input().trim().to_string();
        let ids = self.dialogs.ids.borrow().clone();
        let id = ids.first().cloned().unwrap_or_default();
        match action {
            "delete" => {
                let with_file = panel.get_option();
                self.close_dialog();
                self.remove(&ids, with_file);
            }
            "rename" => match self.core.rename(&id, &input) {
                Ok(_) => self.close_dialog(),
                Err(e) => self.fail_dialog(self.fill("rename_failed", &[("reason", &self.error(&e))])),
            },
            "speed" => match texts::parse_mb(&input) {
                None => self.fail_dialog(self.tr("not_a_number")),
                Some(kbps) => {
                    match id.is_empty() {
                        true => self.save(json!({ "globalSpeedLimitKbps": kbps })),
                        false => drop(self.core.set_speed_limit(&id, kbps)),
                    }
                    self.close_dialog();
                }
            },
            "queue" => {
                match self.core.store.queues().into_iter().find(|q| q.id == id) {
                    Some(queue) => drop(self.core.store.update_queue(ddm_core::storage::Queue { name: input, ..queue })),
                    None => drop(self.core.store.create_queue(&input)),
                }
                self.settings_changed();
                self.refresh();
                self.close_dialog();
            }
            "refresh" => {
                if input.starts_with("http://") || input.starts_with("https://") {
                    self.core.update_url(&id, &input, None);
                    self.core.start(&id, true);
                    self.close_dialog();
                } else {
                    self.fail_dialog(self.tr("not_a_link"));
                }
            }
            "open-page" => drop(win::open(&panel.get_address())),
            "paste" => {
                if let Some(url) = find_urls(&win::clipboard_text()).into_iter().next() {
                    panel.set_input(url.into());
                }
            }
            "clear" => {
                let (core, missing) = (self.core.clone(), !panel.get_option());
                self.core.rt.spawn_blocking(move || {
                    let ids = core.clearable(missing);
                    on_ui(move |app| app.remove(&ids, false));
                });
                self.close_dialog();
            }
            "select-all" | "select-none" => {
                self.dialogs.found.borrow_mut().iter_mut().for_each(|f| f.1 = action == "select-all");
                self.mark_found();
            }
            "browse" => {
                let start = Some(panel.get_folder().to_string()).filter(|f| !f.is_empty()).unwrap_or_else(|| self.setting("downloadDir"));
                win::ask_path(handle_of(&self.window), self.tr("choose_folder"), Ask::Folder(start), |path| {
                    on_ui(move |app| app.panel().set_folder(path.into()));
                });
            }
            "add-batch" => self.add_batch(),
            "scan" => self.scan(input),
            "schedule-queue" => self.choose_schedule_queue(),
            "check-update" => self.check_update(),
            "install-update" => {
                if let Some(info) = self.update.borrow().clone() {
                    let core = self.core.clone();
                    self.core.rt.spawn(async move { core.install_update(&info).await });
                }
            }
            "release-notes" => drop(win::open(PROJECT)),
            "message" => {
                let pending = self.dialogs.pending.borrow_mut().take();
                self.close_dialog();
                match pending {
                    Some(Pending::Redownload(id)) => {
                        let core = self.core.clone();
                        self.core.rt.spawn(async move {
                            if let Err(e) = core.redownload(&id).await {
                                on_ui(move |app| app.message(&app.tr("download_again"), &app.error(&e)));
                            }
                        });
                    }
                    Some(Pending::DeleteQueue(id)) => {
                        self.core.delete_queue(&id);
                        self.settings_changed();
                        self.set_filter("all");
                    }
                    None => {}
                }
            }
            _ => log::warn!("bilinmeyen düğme: {action}"),
        }
    }

    fn schedule_queue(&self) -> String {
        let index = self.panel().get_schedule_queue().max(0) as usize;
        self.core.store.queues().get(index).map(|q| q.id.clone()).unwrap_or_else(|| "main".into())
    }

    fn choose_schedule_queue(&self) {
        self.panel().set_schedule_prefix(format!("sched:{}:", self.schedule_queue()).into());
        self.bump();
    }

    // ---- Toplu ekleme ve tarama ----

    /// (adres, tarayıcının bulduğu ad ve tür)
    fn show_found(&self, links: Vec<(String, Option<(String, &'static str)>)>) {
        let rows = links.iter().map(|(url, about)| {
            let (name, kind) = about.clone().unwrap_or_else(|| (ddm_core::paths::filename_from_url(url), ""));
            Pickable {
                name: if name.is_empty() { url.clone() } else { name }.into(),
                detail: url.as_str().into(),
                kind: if kind.is_empty() { String::new() } else { self.tr(&format!("type_{kind}")) }.into(),
                on: true,
            }
        });
        sync(&self.dialogs.rows, rows.collect());
        *self.dialogs.found.borrow_mut() = links.into_iter().map(|(url, _)| (url, true)).collect();
        self.mark_found();
    }

    fn mark_found(&self) {
        use slint::Model;
        let found = self.dialogs.found.borrow();
        for (index, (_, on)) in found.iter().enumerate() {
            if let Some(mut row) = self.dialogs.rows.row_data(index).filter(|r| r.on != *on) {
                row.on = *on;
                self.dialogs.rows.set_row_data(index, row);
            }
        }
        self.panel().set_chosen(found.iter().filter(|f| f.1).count() as i32);
    }

    fn add_batch(self: &Rc<Self>) {
        let panel = self.panel();
        let urls: Vec<String> = self.dialogs.found.borrow().iter().filter(|f| f.1).map(|f| f.0.clone()).collect();
        let base = AddRequest {
            save_dir: Some(panel.get_folder().trim().to_string()).filter(|f| !f.is_empty()),
            queue_id: self.core.store.queues().get(panel.get_queue_index().max(0) as usize).map(|q| q.id.clone()),
            paused: panel.get_open() == Dialog::Batch && !panel.get_auto_start(),
            ..AddRequest::default()
        };
        self.close_dialog();
        self.add_all(urls, base);
    }

    fn add_all(&self, urls: Vec<String>, base: AddRequest) {
        let core = self.core.clone();
        self.core.rt.spawn(async move {
            let (_, failed) = core.add_batch(&urls, base).await;
            on_ui(move |app| match failed {
                0 => app.toast(&app.count("added_count", urls.len())),
                _ => app.message(&app.tr("batch_title"), &app.count("failed_count", failed)),
            });
        });
    }

    fn import(self: &Rc<Self>, path: &str) {
        let title = self.tr("import_links");
        let text = match std::fs::read(path) {
            Ok(text) => String::from_utf8_lossy(&text).into_owned(),
            Err(e) => return self.message(&title, &self.error(&ddm_core::errors::io_text(&e))),
        };
        // Eski sürümün JSON dışa aktarımı da adresleri "url" alanında taşır
        let urls = match serde_json::from_str::<Value>(&text) {
            Ok(data) => data
                .as_array()
                .or(data["items"].as_array())
                .into_iter()
                .flatten()
                .filter_map(|i| i.as_str().or(i["url"].as_str()).map(String::from))
                .filter(|u| u.starts_with("http"))
                .collect(),
            Err(_) => find_urls(&text),
        };
        if urls.is_empty() {
            return self.message(&title, &self.tr("import_empty"));
        }
        self.open_batch(urls);
    }

    fn scan(self: &Rc<Self>, page: String) {
        use slint::Model;
        let panel = self.panel();
        let types: Vec<String> = FILE_TYPES.iter().zip(self.dialogs.kinds.iter()).filter(|(_, on)| *on).map(|(t, _)| t.0.into()).collect();
        if types.is_empty() {
            return self.fail_dialog(self.tr("choose_type"));
        }
        panel.set_busy(true);
        panel.set_error("".into());
        self.show_found(vec![]);
        let options = sniffer::Options {
            depth: panel.get_depth().max(0) as usize,
            same_domain_only: panel.get_same_site(),
            file_types: types,
            ..Default::default()
        };
        let core = self.core.clone();
        self.core.rt.spawn(async move {
            let page = if page.contains("://") { page } else { format!("https://{page}") };
            let found = core.sniff(&page, &options).await;
            on_ui(move |app| {
                if app.panel().get_open() != Dialog::Sniffer {
                    return;
                }
                app.panel().set_busy(false);
                match found {
                    Ok(found) => {
                        app.panel().set_text(app.count("nothing_on_page", found.pages_scanned).into());
                        app.show_found(found.links.into_iter().map(|l| (l.url, Some((l.filename, l.file_type)))).collect());
                    }
                    Err(e) => app.fail_dialog(app.fill("scan_failed", &[("reason", &app.error(&e))])),
                }
            });
        });
    }

    // ---- Güncelleme ----

    fn check_update(self: &Rc<Self>) {
        self.dialogs.checking.set(true);
        self.dialogs.check_failed.set(false);
        self.show_update();
        let core = self.core.clone();
        self.core.rt.spawn(async move {
            let info = core.check_update().await;
            on_ui(move |app| {
                app.dialogs.checking.set(false);
                match info {
                    Ok(info) => app.found_update(info),
                    Err(e) => {
                        log::warn!("güncelleme denetlenemedi: {e}");
                        app.dialogs.check_failed.set(true);
                    }
                }
                app.show_update();
            });
        });
    }

    fn show_update(&self) {
        let panel = self.panel();
        let info = self.update.borrow();
        let available = info.as_ref().filter(|i| i.available);
        panel.set_latest(available.map(|i| i.latest.as_str()).unwrap_or_default().into());
        panel.set_notes(available.map(|i| texts::release_notes(&i.notes, self.lang())).unwrap_or_default().into());
        panel.set_error("".into());
        let state = match self.core.update.state() {
            UpdateState::Downloading(percent) => {
                panel.set_update_percent(percent as i32);
                "downloading"
            }
            UpdateState::Installing | UpdateState::Ready(_) => "installing",
            UpdateState::Failed(e) => {
                panel.set_error(self.fill("update_failed", &[("reason", &self.error(&e))]).into());
                "error"
            }
            UpdateState::Idle if self.dialogs.checking.get() => "checking",
            UpdateState::Idle if self.dialogs.check_failed.get() => "error",
            UpdateState::Idle if available.is_some() => "available",
            UpdateState::Idle if info.is_some() => "current",
            UpdateState::Idle => "",
        };
        panel.set_update(state.into());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn patterns() {
        assert_eq!(generate("https://x/f_[08-11].zip", "", ""), ["https://x/f_08.zip", "https://x/f_09.zip", "https://x/f_10.zip", "https://x/f_11.zip"]);
        assert_eq!(generate("https://x/*.jpg", "3", "1"), ["https://x/1.jpg", "https://x/2.jpg", "https://x/3.jpg"]);
        assert!(generate("https://x/a.jpg", "1", "3").is_empty());
        assert_eq!(generate("https://x/[1-99999]", "", "").len(), MAX_GENERATED as usize);
    }

    #[test]
    fn clocks() {
        assert_eq!(clock("2:5").as_deref(), Some("02:05"));
        assert_eq!(clock("23.30").as_deref(), Some("23:30"));
        assert_eq!(clock("").as_deref(), Some(""));
        assert_eq!((clock("24:00"), clock("a")), (None, None));
    }
}
