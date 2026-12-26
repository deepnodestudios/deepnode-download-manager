//! Ayarlar, kuyruklar ve indirme listesi: `~/.deepnode` altındaki JSON dosyaları.

use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};

use parking_lot::{Mutex, RwLock};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use url::Url;

use crate::item::{lenient, Item};
use crate::paths::extname;

pub const CATEGORIES: [&str; 7] = ["Video", "Music", "Compressed", "Documents", "Programs", "Images", "General"];
pub const DEFAULT_CAPTURED: &str =
    "ZIP RAR 7Z TAR GZ ISO EXE MSI APK PDF DOCX XLSX PPTX MP4 MKV AVI MOV WEBM MP3 FLAC WAV";
pub const DEFAULT_IGNORED: &str = "JS CSS HTML PHP JSON WOFF WOFF2 PNG JPG GIF SVG ICO XML TORRENT";

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SiteLogin {
    pub host: String,
    pub user: String,
    pub pass: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Settings {
    pub anonymous_id: Option<String>,
    pub download_dir: String,
    pub max_concurrent_downloads: usize,
    pub default_segments: usize,
    pub global_speed_limit_kbps: i64,
    pub clipboard_watch: bool,
    pub sound_notifications: bool,
    pub yt_dlp_path: String,
    pub launch_on_startup: bool,
    pub start_minimized: bool,
    pub minimize_to_tray_on_close: bool,
    pub use_category_folders: bool,
    pub auto_start_downloads: bool,
    pub auto_resume: bool,
    pub prevent_sleep: bool,
    /// "rename" | "overwrite"
    pub duplicate_action: String,
    pub max_retries: u32,
    pub connection_timeout_sec: u64,
    pub notify_on_complete: bool,
    pub show_complete_dialog: bool,
    /// Başlayan her indirme için küçük ilerleme penceresi
    pub show_progress_window: bool,
    pub confirm_on_delete: bool,
    /// "nothing" | "exit" | "shutdown" | "sleep"
    pub after_all_complete: String,
    pub virus_scan_enabled: bool,
    pub virus_scanner_path: String,
    pub category_dirs: BTreeMap<String, String>,
    pub proxy_enabled: bool,
    pub proxy_host: String,
    pub proxy_port: u16,
    pub proxy_user: String,
    pub proxy_pass: String,
    pub site_logins: Vec<SiteLogin>,
    pub scheduler_enabled: bool,
    pub schedule_start_time: String,
    pub schedule_stop_time: String,
    /// 0 = Pazar … 6 = Cumartesi
    pub schedule_days: Vec<u8>,
    pub scheduler_after_stop: String,
    pub auto_update_yt_dlp: bool,
    pub theme: String,
    pub language: String,
    pub capture_bypass_key: String,
    pub capture_enabled: bool,
    pub enable_file_filtering: bool,
    pub captured_extensions: String,
    pub ignored_extensions: String,
    pub telemetry_enabled: bool,
    /// Bu sürümün tanımadığı ayarlar kaybolmasın
    #[serde(flatten)]
    pub other: Map<String, Value>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            anonymous_id: None,
            download_dir: String::new(),
            max_concurrent_downloads: 3,
            default_segments: 8,
            global_speed_limit_kbps: 0,
            clipboard_watch: true,
            sound_notifications: true,
            yt_dlp_path: String::new(),
            launch_on_startup: false,
            start_minimized: false,
            minimize_to_tray_on_close: true,
            use_category_folders: true,
            auto_start_downloads: true,
            auto_resume: true,
            prevent_sleep: true,
            duplicate_action: "rename".into(),
            max_retries: 5,
            connection_timeout_sec: 30,
            notify_on_complete: true,
            show_complete_dialog: true,
            show_progress_window: true,
            confirm_on_delete: true,
            after_all_complete: "nothing".into(),
            virus_scan_enabled: false,
            virus_scanner_path: String::new(),
            category_dirs: BTreeMap::new(),
            proxy_enabled: false,
            proxy_host: String::new(),
            proxy_port: 8080,
            proxy_user: String::new(),
            proxy_pass: String::new(),
            site_logins: vec![],
            scheduler_enabled: false,
            schedule_start_time: "02:00".into(),
            schedule_stop_time: "08:00".into(),
            schedule_days: vec![1, 2, 3, 4, 5, 6, 0],
            scheduler_after_stop: "nothing".into(),
            auto_update_yt_dlp: true,
            theme: "system".into(),
            language: "auto".into(),
            capture_bypass_key: "Shift".into(),
            capture_enabled: true,
            enable_file_filtering: true,
            captured_extensions: DEFAULT_CAPTURED.into(),
            ignored_extensions: DEFAULT_IGNORED.into(),
            telemetry_enabled: true,
            other: Map::new(),
        }
    }
}

impl Settings {
    /// Kayıtlı ayarları varsayılanların üzerine alan alan uygular: türü yanlış tek bir alan
    /// (elle düzenlenmiş dosya) diğer ayarları düşürmez.
    fn merged(self, updates: &Map<String, Value>) -> Self {
        let mut current = self;
        for (key, value) in updates {
            let mut whole = serde_json::to_value(&current).unwrap_or_default();
            let value = match value.as_f64() {
                Some(f) if value.is_f64() => json!(f.round() as i64),
                _ => value.clone(),
            };
            whole[key] = value;
            match serde_json::from_value(whole) {
                Ok(next) => current = next,
                Err(e) => log::warn!("settings: {key} yok sayıldı: {e}"),
            }
        }
        current
    }

    pub fn segments(&self, wanted: Option<usize>) -> usize {
        wanted.filter(|n| *n > 0).unwrap_or(self.default_segments).clamp(1, 32)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Queue {
    pub id: String,
    pub name: String,
    #[serde(deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub max_concurrent: Option<usize>,
    pub scheduler_enabled: bool,
    pub start_time: String,
    pub stop_time: String,
    pub days: Vec<u8>,
    pub after_stop: String,
    #[serde(deserialize_with = "lenient")]
    pub speed_limit_kbps: i64,
}

impl Queue {
    pub fn new(id: &str, name: &str) -> Self {
        Self {
            id: id.into(),
            name: name.into(),
            max_concurrent: Some(3),
            scheduler_enabled: false,
            start_time: "02:00".into(),
            stop_time: "08:00".into(),
            days: (0..7).collect(),
            after_stop: "nothing".into(),
            speed_limit_kbps: 0,
        }
    }
}

fn default_queues() -> Vec<Queue> {
    vec![
        Queue { max_concurrent: None, ..Queue::new("main", "Ana İndirme Kuyruğu") },
        Queue {
            max_concurrent: Some(1),
            start_time: "01:00".into(),
            stop_time: "06:00".into(),
            ..Queue::new("sync", "Senkronizasyon Kuyruğu")
        },
    ]
}

/// Önce geçici dosyaya yazar, eskisini `.bak` yapar, sonra yerine taşır.
fn write_json(path: &Path, data: &impl Serialize) -> io::Result<()> {
    let tmp = path.with_extension(format!("json.tmp_{}", crate::random_tag(8)));
    std::fs::write(&tmp, serde_json::to_vec_pretty(data)?)?;
    if path.exists() {
        let _ = std::fs::copy(path, path.with_extension("json.bak"));
    }
    std::fs::rename(&tmp, path).or_else(|e| {
        // Antivirüs dosyayı bir an kilitlemiş olabilir
        let copied = std::fs::copy(&tmp, path).map(|_| ()).map_err(|_| e);
        let _ = std::fs::remove_file(&tmp);
        copied
    })
}

enum Loaded<T> {
    Missing,
    /// Dosya var ama şu an okunamıyor (kilit, izin): üzerine yazılmamalı
    Unreadable,
    Ok(T),
}

fn read_json<T: DeserializeOwned>(path: &Path) -> Loaded<T> {
    let text = match std::fs::read(path) {
        Ok(text) => text,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Loaded::Missing,
        Err(e) => {
            log::error!("{} okunamadı: {e}", path.display());
            return Loaded::Unreadable;
        }
    };
    match serde_json::from_slice(&text) {
        Ok(data) => Loaded::Ok(data),
        Err(e) => {
            log::error!("{} bozuk: {e}", path.display());
            let backup = path.with_extension("json.bak");
            if let Some(data) = std::fs::read(&backup).ok().and_then(|t| serde_json::from_slice(&t).ok()) {
                let _ = std::fs::copy(&backup, path);
                return Loaded::Ok(data);
            }
            let _ = std::fs::copy(path, path.with_extension(format!("json.corrupted_{}", crate::now_ms())));
            Loaded::Missing
        }
    }
}

pub fn home_dir() -> PathBuf {
    std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")).map(PathBuf::from).unwrap_or_default()
}

pub struct Storage {
    pub data_dir: PathBuf,
    settings: RwLock<Settings>,
    queues: RwLock<Vec<Queue>>,
    /// Listeyi aynı anda iki iş parçacığı yazmasın
    downloads_file: Mutex<PathBuf>,
}

impl Storage {
    pub fn open(home: &Path) -> Self {
        let data_dir = home.join(".deepnode");
        let legacy = home.join(".omnidownloader"); // eski markanın klasörü bir kez taşınır
        if legacy.exists() && !data_dir.exists() {
            if let Err(e) = std::fs::rename(&legacy, &data_dir) {
                log::error!("veri klasörü taşınamadı: {e}");
            }
        }
        let downloads = home.join("Downloads");
        for dir in [&data_dir, &downloads] {
            if let Err(e) = std::fs::create_dir_all(dir) {
                log::error!("{} oluşturulamadı: {e}", dir.display());
            }
        }

        let settings_file = data_dir.join("settings.json");
        let loaded = read_json::<Map<String, Value>>(&settings_file);
        let keep_file = matches!(loaded, Loaded::Unreadable);
        let stored = match loaded {
            Loaded::Ok(map) => map,
            _ => Map::new(),
        };
        let had_id = stored.get("anonymousId").is_some_and(Value::is_string);
        let mut settings = Settings::default().merged(&stored);
        let old_default = downloads.join("OmniDownloads");
        if settings.download_dir.is_empty() || Path::new(&settings.download_dir) == old_default {
            settings.download_dir = downloads.to_string_lossy().into_owned();
        }
        if settings.capture_bypass_key == "Alt" {
            settings.capture_bypass_key = "Shift".into();
        }
        if !had_id {
            settings.anonymous_id = Some(uuid::Uuid::new_v4().to_string());
            if !keep_file {
                let _ = write_json(&settings_file, &settings);
            }
        }

        let mut queues = match read_json::<Vec<Queue>>(&data_dir.join("queues.json")) {
            Loaded::Ok(list) if !list.is_empty() => list,
            _ => default_queues(),
        };
        if !queues.iter().any(|q| q.id == "main") {
            queues.insert(0, default_queues().remove(0));
        }

        Self {
            downloads_file: Mutex::new(data_dir.join("downloads.json")),
            data_dir,
            settings: RwLock::new(settings),
            queues: RwLock::new(queues),
        }
    }

    pub fn settings(&self) -> Settings {
        self.settings.read().clone()
    }

    /// Kopyalamadan okuma: sık çağrılan yerler için.
    pub fn with_settings<R>(&self, read: impl FnOnce(&Settings) -> R) -> R {
        read(&self.settings.read())
    }

    /// Kısmi güncelleme. Boş gelen parola "değişmedi" demektir; silmek için `proxyPassEdited: true`
    /// (site girişlerinde `passEdited`) gerekir.
    pub fn save_settings(&self, updates: Map<String, Value>) -> io::Result<Settings> {
        let mut updates = updates;
        let previous = self.settings();
        let edited = updates.remove("proxyPassEdited") == Some(json!(true));
        updates.remove("proxyPassSet");
        if !edited && updates.get("proxyPass").is_none_or(|p| p == "") {
            updates.remove("proxyPass");
        }
        if let Some(Value::Array(logins)) = updates.get_mut("siteLogins") {
            for login in logins.iter_mut().filter_map(Value::as_object_mut) {
                login.remove("hasPass");
                let edited = login.remove("passEdited") == Some(json!(true));
                if !edited && login.get("pass").is_none_or(|p| p == "") {
                    let known = previous.site_logins.iter().find(|l| login.get("host").is_some_and(|h| *h == l.host));
                    login.insert("pass".into(), json!(known.map(|l| l.pass.as_str()).unwrap_or("")));
                }
            }
        }
        updates.remove("anonymousId");

        let next = previous.merged(&updates);
        write_json(&self.data_dir.join("settings.json"), &next)?;
        *self.settings.write() = next.clone();
        if updates.contains_key("maxConcurrentDownloads") {
            self.change_queues(|queues| {
                if let Some(main) = queues.iter_mut().find(|q| q.id == "main") {
                    main.max_concurrent = Some(next.max_concurrent_downloads.max(1));
                }
            });
        }
        Ok(next)
    }

    pub fn queues(&self) -> Vec<Queue> {
        self.queues.read().clone()
    }

    fn change_queues<R>(&self, change: impl FnOnce(&mut Vec<Queue>) -> R) -> R {
        let mut queues = self.queues.write();
        let result = change(&mut queues);
        if let Err(e) = write_json(&self.data_dir.join("queues.json"), &*queues) {
            log::error!("queues.json yazılamadı: {e}");
        }
        result
    }

    pub fn create_queue(&self, name: &str) -> Queue {
        let queue = Queue::new(&format!("q_{}_{}", crate::now_ms(), crate::random_tag(4)), name.trim());
        self.change_queues(|q| q.push(queue.clone()));
        queue
    }

    /// Ana kuyruğun adı değişmez.
    pub fn update_queue(&self, queue: Queue) -> bool {
        self.change_queues(|queues| match queues.iter_mut().find(|q| q.id == queue.id) {
            Some(old) => {
                let name = if old.id == "main" { old.name.clone() } else { queue.name.clone() };
                *old = Queue { name, ..queue };
                true
            }
            None => false,
        })
    }

    pub fn delete_queue(&self, id: &str) {
        if id != "main" {
            self.change_queues(|q| q.retain(|q| q.id != id));
        }
    }

    pub fn queue_speed_limit(&self, id: &str) -> i64 {
        self.queues.read().iter().find(|q| q.id == id).map_or(0, |q| q.speed_limit_kbps)
    }

    /// Aynı anda kaç indirme: ana kuyruk genel ayara, diğerleri kendi sınırına uyar.
    pub fn queue_slots(&self, id: &str) -> usize {
        let general = self.with_settings(|s| s.max_concurrent_downloads);
        let own = self.queues.read().iter().find(|q| q.id == id).and_then(|q| q.max_concurrent).unwrap_or(0);
        let (first, second) = if id == "main" { (general, own) } else { (own, general) };
        [first, second, 3].into_iter().find(|n| *n > 0).unwrap_or(3)
    }

    pub fn load_downloads(&self) -> Vec<Item> {
        let file = self.downloads_file.lock();
        let Loaded::Ok(list) = read_json::<Vec<Value>>(&file) else { return vec![] };
        list.into_iter()
            .filter_map(|v| match serde_json::from_value::<Item>(v) {
                Ok(item) if !item.id.is_empty() => Some(item),
                Ok(_) => None,
                Err(e) => {
                    log::error!("indirme kaydı okunamadı: {e}");
                    None
                }
            })
            .collect()
    }

    /// `items` kilit alındıktan SONRA üretilir: yavaş kalan bir yazma yenisinin üzerine geçmesin.
    pub fn save_downloads(&self, items: impl FnOnce() -> Vec<Item>) {
        let file = self.downloads_file.lock();
        if let Err(e) = write_json(&file, &items()) {
            log::error!("downloads.json yazılamadı: {e}");
        }
    }

    pub fn category_dir(&self, category: &str) -> String {
        self.with_settings(|s| {
            if !s.use_category_folders {
                return s.download_dir.clone();
            }
            let category = crate::paths::safe_name(category, "General");
            match s.category_dirs.get(&category).map(|d| d.trim()).filter(|d| !d.is_empty()) {
                Some(dir) => dir.to_string(),
                None => Path::new(&s.download_dir).join(category).to_string_lossy().into_owned(),
            }
        })
    }

    /// Ayarlardaki dosya türü süzgeci: bu adres kendiliğinden yakalansın mı?
    pub fn should_capture(&self, url: &str, filename: &str, mime: &str) -> bool {
        self.with_settings(|s| {
            if !s.enable_file_filtering {
                return true;
            }
            let mut ext = if filename.contains('.') { extname(filename).to_string() } else { url_ext(url) };
            if ext.is_empty() {
                ext = ext_from_mime(mime).to_string();
            }
            let ext = ext.trim_start_matches('.').to_uppercase();
            if ext.is_empty() {
                return true;
            }
            let has = |list: &str| {
                list.split([' ', ',', ';', '\n', '\t', '\r']).any(|e| e.trim_start_matches('.').eq_ignore_ascii_case(&ext))
            };
            !has(&s.ignored_extensions) && (s.captured_extensions.trim().is_empty() || has(&s.captured_extensions))
        })
    }
}

/// Adresteki uzantı. SourceForge gibi siteler "/dosya.exe/download" biçiminde adres üretir.
pub fn url_ext(url: &str) -> String {
    let Ok(url) = Url::parse(url) else { return String::new() };
    let segments: Vec<&str> = url.path().split('/').filter(|s| !s.is_empty()).collect();
    let Some(last) = segments.last() else { return String::new() };
    let ext = extname(last);
    if ext.is_empty() && last.eq_ignore_ascii_case("download") && segments.len() > 1 {
        return extname(segments[segments.len() - 2]).to_lowercase();
    }
    ext.to_lowercase()
}

pub fn category_for(filename: &str, mime: &str) -> &'static str {
    let ext = extname(filename).trim_start_matches('.').to_lowercase();
    let mime = mime.to_lowercase();
    let has = |part: &str| mime.contains(part);
    match ext.as_str() {
        "mp4" | "mkv" | "avi" | "mov" | "webm" | "flv" | "wmv" | "m4v" | "3gp" | "3gpp" | "asf" | "f4m" | "f4f" | "mpd"
        | "m3u8" | "ts" => "Video",
        _ if mime.starts_with("video/") || has("mpegurl") || has("dash+xml") || has("f4m+xml") => "Video",
        "mp3" | "flac" | "wav" | "aac" | "ogg" | "m4a" | "wma" | "opus" | "aiff" | "mid" | "midi" => "Music",
        _ if mime.starts_with("audio/") => "Music",
        "zip" | "rar" | "7z" | "tar" | "gz" | "bz2" | "iso" | "xz" | "tgz" | "dmg" => "Compressed",
        "pdf" | "docx" | "doc" | "xlsx" | "xls" | "pptx" | "ppt" | "txt" | "epub" | "csv" | "tsv" | "rtf" | "odt" => "Documents",
        _ if has("pdf") || has("document") || has("spreadsheet") || has("presentation") => "Documents",
        "exe" | "msi" | "bat" | "cmd" | "apk" | "sh" | "deb" | "rpm" | "appimage" => "Programs",
        "jpg" | "jpeg" | "png" | "gif" | "svg" | "webp" | "bmp" | "ico" | "avif" | "tiff" | "tif" => "Images",
        _ if mime.starts_with("image/") => "Images",
        _ => "General",
    }
}

/// Uzantısız adresler (ör. "?action=download&tid=…") tür süzgecinden Content-Type ile geçer.
fn ext_from_mime(mime: &str) -> &'static str {
    match mime.split(';').next().unwrap_or("").trim().to_lowercase().as_str() {
        "application/x-bittorrent" | "application/torrent" => "torrent",
        "application/zip" | "application/x-zip" | "application/x-zip-compressed" => "zip",
        "application/x-rar" | "application/x-rar-compressed" | "application/vnd.rar" => "rar",
        "application/x-7z-compressed" | "application/x-compress-7z" => "7z",
        "application/gzip" | "application/x-gzip" => "gz",
        "application/x-tar" | "application/x-gtar" => "tar",
        "application/x-bzip2" => "bz2",
        "application/pdf" => "pdf",
        "application/x-msdownload" | "application/x-msdos-program" | "application/x-dosexec" => "exe",
        "application/x-msi" => "msi",
        "application/x-iso9660-image" => "iso",
        "application/vnd.android.package-archive" => "apk",
        "application/x-apple-diskimage" => "dmg",
        "application/vnd.debian.binary-package" | "application/x-deb" => "deb",
        "application/dash+xml" | "video/vnd.mpeg.dash.mpd" => "mpd",
        "application/f4m+xml" => "f4m",
        "application/vnd.apple.mpegurl" | "application/x-mpegurl" | "application/octet-stream-m3u8" | "video/mpegurl"
        | "video/x-mpegurl" => "m3u8",
        "video/mp4" => "mp4",
        "video/webm" => "webm",
        "video/x-matroska" => "mkv",
        "video/quicktime" => "mov",
        "video/x-flv" | "video/flv" => "flv",
        "video/3gpp" | "video/3gpp2" => "3gp",
        "video/x-ms-wmv" => "wmv",
        "video/x-ms-asf" => "asf",
        "video/avi" | "video/msvideo" | "video/x-msvideo" => "avi",
        "audio/mpeg" | "audio/mp3" => "mp3",
        "audio/mp4" | "audio/mp4a-latm" => "m4a",
        "audio/wav" | "audio/x-wav" => "wav",
        "audio/flac" => "flac",
        "audio/aac" => "aac",
        "audio/ogg" => "ogg",
        "audio/opus" => "opus",
        "audio/x-ms-wma" => "wma",
        "application/msword" => "doc",
        "application/vnd.openxmlformats-officedocument.wordprocessingml.document" => "docx",
        "application/vnd.ms-excel" => "xls",
        "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet" => "xlsx",
        "application/vnd.ms-powerpoint" => "ppt",
        "application/vnd.openxmlformats-officedocument.presentationml.presentation" => "pptx",
        _ => "",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn map(value: Value) -> Map<String, Value> {
        value.as_object().unwrap().clone()
    }

    #[test]
    fn settings_survive() {
        let home = tempfile::tempdir().unwrap();
        let dir = home.path().join(".deepnode");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("settings.json"),
            json!({"maxRetries": 3.0, "theme": 5, "language": "tr", "proxyPass": "gizli", "gelecek": [1],
                "siteLogins": [{"host": "a.com", "user": "u", "pass": "p"}]})
            .to_string(),
        )
        .unwrap();
        let store = Storage::open(home.path());
        let s = store.settings();
        assert_eq!((s.max_retries, s.theme.as_str(), s.language.as_str()), (3, "system", "tr"));
        // Boş gelen parola kayıtlıyı silmez; açıkça silinince silinir
        let logins = json!([{"host": "a.com", "user": "u2", "pass": "", "hasPass": true}]);
        let s = store.save_settings(map(json!({"proxyPass": "", "siteLogins": logins}))).unwrap();
        assert_eq!((s.proxy_pass.as_str(), s.site_logins[0].pass.as_str()), ("gizli", "p"));
        let s = store.save_settings(map(json!({"proxyPass": "", "proxyPassEdited": true}))).unwrap();
        assert_eq!(s.proxy_pass, "");
        let again = Storage::open(home.path()).settings();
        assert_eq!(again, s);
        assert_eq!(again.other["gelecek"], json!([1]));
    }

    #[test]
    fn corrupt_file_uses_backup() {
        let home = tempfile::tempdir().unwrap();
        let store = Storage::open(home.path());
        for n in 0..2 {
            store.save_downloads(|| vec![Item { id: format!("dl_{n}_x"), ..Item::default() }]);
        }
        std::fs::write(store.data_dir.join("downloads.json"), "{bozuk").unwrap();
        assert_eq!(store.load_downloads()[0].id, "dl_0_x");
    }

    #[test]
    fn capture_filter() {
        let home = tempfile::tempdir().unwrap();
        let store = Storage::open(home.path());
        assert!(store.should_capture("https://x/a.zip", "", ""));
        assert!(!store.should_capture("https://x/a.css", "", ""));
        assert!(store.should_capture("https://sf.net/p/a.exe/download", "", ""));
        assert!(!store.should_capture("https://x/?action=download", "", "application/x-bittorrent"));
        assert!(store.should_capture("https://x/?action=download", "", ""));
        assert_eq!(category_for("a.MP4", ""), "Video");
        assert_eq!(category_for("a", "application/pdf"), "Documents");
    }
}
