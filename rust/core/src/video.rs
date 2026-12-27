//! Video siteleri ve akış manifestleri (HLS/DASH): yt-dlp ile indirme.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use regex::Regex;
use serde::Serialize;
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncRead, BufReader};
use tokio::sync::{mpsc, OnceCell, Semaphore};
use tokio_util::sync::CancellationToken;
use url::Url;

use crate::errors::io_text;
use crate::item::{Headers, Item, Status};
use crate::measure;
use crate::net;
use crate::paths::{extname, numbered_name, same_path};
use crate::queue::{Core, Entry};
use crate::ytdlp::{quiet_command, read_limited, Tree};

const INFO_TTL: Duration = Duration::from_secs(600);
/// Normal bir videonun bilgisi birkaç MB'tır; oynatma listesi ya da çok uzun yayın bunu aşabilir.
const MAX_INFO: usize = 64 * 1024 * 1024;
/// Ölçülen boyutun yt-dlp çıktısına eklendiği alan
const MEASURED: &str = "ddm_size";
/// Ses hep bu hızda MP3 yapılır: boyutu baştan bellidir
const MP3_KBPS: f64 = 192.0;
const STALL: Duration = Duration::from_secs(120);
/// ffmpeg birleştirirken yt-dlp doğal olarak susar; büyük dosyada bu dakikalar sürer.
const STALL_POSTPROCESS: Duration = Duration::from_secs(45 * 60);
/// Hiç ilerleme olmadan bu kadar 403/404: bağlantı ölmüştür, sonsuz deneme anlamsız.
const MAX_EXPIRED: u32 = 20;
const BROWSER: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/125.0.0.0 Safari/537.36";

macro_rules! re {
    ($name:ident, $pattern:expr) => {
        static $name: LazyLock<Regex> = LazyLock::new(|| Regex::new($pattern).unwrap());
    };
}
re!(SITES, r"(?i)(^|\.)(youtube\.com|youtu\.be|vimeo\.com|dailymotion\.com|twitch\.tv|tiktok\.com|instagram\.com|facebook\.com|fb\.watch|twitter\.com|x\.com|reddit\.com|soundcloud\.com|bilibili\.com|ok\.ru|vk\.com)$");
re!(MEDIA_EXT, r"(?i)\.(mp4|mkv|webm|m4a|mp3|aac|opus|flv|avi|ts|mov|m4v)$");
re!(GENERIC, r"(?i)^(youtube(\s+shorts)?|youtu\.?be|shorts|tiktok|instagram|facebook|fb|twitter|x|vimeo|dailymotion|twitch|reddit|soundcloud|bilibili|video|watch|video download)$");
re!(QUALITY_TAG, r"(?i)(\s*\[\d+p\])+\s*$");
re!(HEIGHT, r"(?i)(?:x|^hls-)(\d+)|(\d+)p");
re!(DESTINATION, r"\[(?:download|ExtractAudio|ffmpeg|Merger|VideoConvertor)\]\s+(?:Destination:\s+|Merging formats into\s+)(.+)$");
re!(ALREADY, r"\[download\]\s+(.+?)\s+has already been downloaded");
re!(POSTPROCESS, r"(?i)^\[(Merger|ExtractAudio|VideoConvertor|VideoRemuxer|Fixup\w*|Metadata|EmbedSubtitle|EmbedThumbnail|ThumbnailsConvertor|ffmpeg|MoveFiles)\]");
re!(STREAM_PART, r"\.f[\w-]+\.[^.]+$");

fn http_url(url: &str) -> Option<Url> {
    Url::parse(url.trim()).ok().filter(|u| matches!(u.scheme(), "http" | "https"))
}

pub fn is_video_site(url: &str) -> bool {
    http_url(url).and_then(|u| u.host_str().map(|h| SITES.is_match(h))).unwrap_or(false)
}

fn is_youtube(url: &str) -> bool {
    http_url(url).and_then(|u| u.host_str().map(str::to_lowercase)).is_some_and(|h| {
        ["youtube.com", "youtu.be"].iter().any(|s| h == *s || h.ends_with(&format!(".{s}")))
    })
}

/// HLS/DASH manifesti: siteden bağımsız olarak yt-dlp ile indirilir.
pub fn is_stream_manifest(url: &str) -> bool {
    http_url(url).is_some_and(|u| {
        let full = format!("{}?{}", u.path(), u.query().unwrap_or("")).to_lowercase();
        [".m3u8", ".mpd"].iter().any(|e| full.contains(&format!("{e}?")) || full.trim_end_matches('?').ends_with(e))
    })
}

pub fn default_ext(quality: &str) -> &'static str {
    if quality == "audio" { ".mp3" } else { ".mp4" }
}

pub fn with_media_ext(name: &str, ext: &str) -> String {
    let name = name.trim();
    if name.is_empty() || MEDIA_EXT.is_match(name) { name.to_string() } else { format!("{name}{ext}") }
}

/// Uzantısız ve kalite etiketsiz ad, karşılaştırma için.
pub(crate) fn bare_title(name: &str) -> String {
    let name = name.trim();
    let stem = if MEDIA_EXT.is_match(name) || name.ends_with(".txt") || name.ends_with(".m3u8") {
        &name[..name.len() - extname(name).len()]
    } else {
        name
    };
    QUALITY_TAG.replace(stem, "").trim().to_lowercase()
}

/// Sekme başlığı çoğu zaman yalnız site adıdır ("YouTube"): video adı sayılmaz.
pub fn is_generic_title(name: &str, url: &str) -> bool {
    let title = bare_title(name);
    if title.is_empty() || GENERIC.is_match(&title) {
        return true;
    }
    let host = http_url(url).and_then(|u| u.host_str().map(|h| h.trim_start_matches("www.").to_lowercase())).unwrap_or_default();
    title == host || Some(title.as_str()) == host.split('.').next()
}

fn clean_title(name: &str) -> String {
    let kept: String = name.chars().filter(|c| !r#"/\?%*:|"<>"#.contains(*c)).collect();
    kept.split_whitespace().collect::<Vec<_>>().join(" ")
}

// ---- Video bilgisi ----

/// İnecek biçimler ve boyutları. Menüde gösterilen boyut da yt-dlp'den istenen biçim de buradan
/// gelir: ikisi ayrı ayrı seçilince boyut inen dosyayı tutmuyordu.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Plan {
    /// yt-dlp biçim kimlikleri: "137+140"
    format: String,
    /// Bayt; bilinmiyorsa 0
    video: i64,
    audio: i64,
}

impl Plan {
    fn size(&self) -> i64 {
        if self.video > 0 { self.video + self.audio } else { 0 }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Quality {
    pub height: i64,
    /// Video + ses, bayt; bilinmiyorsa 0
    pub size: i64,
    #[serde(skip)]
    plan: Plan,
}

/// Aynı çözünürlüğün farklı biçimi (ör. küçük AV1 ve büyük H.264)
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Variant {
    pub height: i64,
    pub format_id: String,
    pub container: String,
    pub vcodec: String,
    pub has_audio: bool,
    pub size: i64,
    #[serde(skip)]
    plan: Plan,
}

#[derive(Clone, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VideoInfo {
    pub title: String,
    pub thumbnail: Option<String>,
    pub duration: f64,
    pub heights: Vec<i64>,
    pub qualities: Vec<Quality>,
    pub variants: Vec<Variant>,
    /// MP3'e çevrilmiş ses
    pub audio_size: i64,
    #[serde(skip)]
    audio: Plan,
}

type Shared = Arc<OnceCell<Arc<VideoInfo>>>;
static CACHE: LazyLock<Mutex<HashMap<String, (Instant, Shared)>>> = LazyLock::new(Default::default);
/// Akışta fareyle gezinmek onlarca yt-dlp başlatmasın.
static PROBES: Semaphore = Semaphore::const_new(3);

impl Core {
    /// Videonun küçük resmi; `limit` bayttan büyükse alınmaz.
    pub async fn fetch_image(&self, url: &str, limit: usize) -> Result<Vec<u8>, String> {
        let headers = Headers::from([("User-Agent".to_string(), crate::http::USER_AGENT.to_string())]);
        let (mut response, _) = self.http.request(&self.store, reqwest::Method::GET, url, &headers, Duration::from_secs(10)).await?;
        if !response.status().is_success() {
            return Err(format!("Server responded with status code {}", response.status().as_u16()));
        }
        let mut data = vec![];
        while let Some(chunk) = response.chunk().await.map_err(|e| crate::errors::request_text(&e))? {
            data.extend_from_slice(&chunk);
            if data.len() > limit {
                return Err("Image is too large".into());
            }
        }
        Ok(data)
    }

    pub async fn video_info(&self, url: &str, referer: Option<&str>) -> Result<Arc<VideoInfo>, String> {
        let url = http_url(url).ok_or("Invalid video URL")?.to_string();
        let key = format!("{url}|{}", referer.unwrap_or(""));
        let cell = {
            let mut cache = CACHE.lock();
            cache.retain(|_, (at, _)| at.elapsed() < INFO_TTL);
            cache.entry(key.clone()).or_insert_with(|| (Instant::now(), Shared::default())).1.clone()
        };
        let info = cell
            .get_or_try_init(|| async {
                let _slot = PROBES.acquire().await.map_err(|e| e.to_string())?;
                self.probe(&url, referer).await.map(Arc::new)
            })
            .await?
            .clone();
        // Tek 360p çoğu zaman eksik listedir: sonraki istek yeniden sorsun
        if info.heights.first().is_none_or(|h| *h <= 360) {
            CACHE.lock().remove(&key);
        }
        Ok(info)
    }

    async fn probe(&self, url: &str, referer: Option<&str>) -> Result<VideoInfo, String> {
        let bin = self.ytdlp().await?;
        // Önce çerezsiz (hızlı); oturum isteyen sitelerde bir de tarayıcı çerezleriyle
        let mut attempts: Vec<Vec<String>> = vec![referer.map(|r| vec!["--referer".into(), r.into()]).unwrap_or_default()];
        if referer.is_some() && !is_youtube(url) {
            attempts.push([attempts[0].clone(), cookie_args()].concat());
        }
        let mut best: Option<Value> = None;
        let mut error = String::new();
        for extra in attempts {
            match self.probe_once(&bin, url, &extra).await {
                Ok(found) => {
                    let height = max_height(&found);
                    if best.as_ref().is_none_or(|b| height > max_height(b)) {
                        best = Some(found);
                    }
                    if height >= 720 {
                        break;
                    }
                }
                Err(e) if error.is_empty() => error = e,
                Err(_) => {}
            }
        }
        let mut found = best.ok_or(error)?;
        self.measure(&mut found).await;
        Ok(summarize(&found))
    }

    /// Menüde gösterilecek biçimlerden boyutu bildirilmeyenleri ölçer.
    async fn measure(&self, j: &mut Value) {
        let info = summarize(j);
        let plans = info.variants.iter().map(|v| &v.plan).chain(info.qualities.iter().map(|q| &q.plan)).chain([&info.audio]);
        let wanted: HashSet<String> = plans.flat_map(|p| p.format.split('+')).map(String::from).collect();
        let formats = j["formats"].as_array().into_iter().flatten().filter(|f| wanted.contains(text(f, "format_id"))).collect::<Vec<_>>();
        let sizes = measure::sizes(&self.http, &self.store, &formats).await;
        for f in j["formats"].as_array_mut().into_iter().flatten() {
            if let Some(size) = sizes.get(text(f, "format_id")) {
                f[MEASURED] = (*size).into();
            }
        }
    }

    async fn probe_once(&self, bin: &Path, url: &str, extra: &[String]) -> Result<Value, String> {
        let config = self.network_config(url)?;
        let mut command = quiet_command(bin);
        command
            .args(["-J", "--no-playlist", "--flat-playlist", "--no-warnings", "--encoding", "utf-8", "--socket-timeout", "20"])
            .args(config.args())
            .args(extra)
            .args(["--", url])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = command.spawn().map_err(|e| format!("Could not run yt-dlp: {}", io_text(&e)))?;
        let _tree = Tree::of(&child).ok();
        let (out, err) = (child.stdout.take().unwrap(), child.stderr.take().unwrap());
        let work = async {
            let (out, err) = tokio::join!(read_limited(out, MAX_INFO), read_limited(err, 1024 * 1024));
            Ok::<_, std::io::Error>((out?, err?.unwrap_or_default()))
        };
        let (out, err) = tokio::time::timeout(Duration::from_secs(30), work)
            .await
            .map_err(|_| "yt-dlp timed out")?
            .map_err(|e| io_text(&e))?;
        let out = out.ok_or("Video info too large (stream has too many fragments or the page is a playlist)")?;
        let status = child.wait().await.map_err(|e| io_text(&e))?;
        if !status.success() {
            let text = String::from_utf8_lossy(&err);
            let line = text.lines().find(|l| l.contains("ERROR")).map(|l| l.trim_start_matches("ERROR: ").to_string());
            return Err(line.unwrap_or_else(|| format!("yt-dlp exit code {}", status.code().unwrap_or(-1))));
        }
        serde_json::from_slice(&out).map_err(|_| "Could not parse yt-dlp output".into())
    }

    /// Proxy ve site parolası komut satırında görünmesin diye geçici dosyadan verilir.
    fn network_config(&self, url: &str) -> Result<Config, String> {
        let settings = self.store.settings();
        let quote = |v: &str| format!("\"{}\"", v.replace('\\', "\\\\").replace('"', "\\\"").replace(['\n', '\r'], ""));
        let mut lines = vec![];
        if let Some(proxy) = net::proxy_url(&settings) {
            lines.push(format!("--proxy {}", quote(&proxy)));
        }
        if let Some(login) = net::site_login(&settings, url) {
            lines.push(format!("--username {}", quote(&login.user)));
            lines.push(format!("--password {}", quote(&login.pass)));
        }
        if lines.is_empty() {
            return Ok(Config(None));
        }
        let path = self.store.data_dir.join(format!(".ytdlp_{}.conf", crate::random_tag(12)));
        std::fs::write(&path, lines.join("\n") + "\n").map_err(|e| io_text(&e))?;
        Ok(Config(Some(path)))
    }
}

struct Config(Option<PathBuf>);
impl Config {
    fn args(&self) -> Vec<String> {
        self.0.iter().flat_map(|p| ["--config-locations".to_string(), p.to_string_lossy().into_owned()]).collect()
    }
}
impl Drop for Config {
    fn drop(&mut self) {
        if let Some(path) = &self.0 {
            let _ = std::fs::remove_file(path);
        }
    }
}

fn cookie_args() -> Vec<String> {
    let browser = std::env::var("DDM_COOKIES_BROWSER").unwrap_or_else(|_| "chrome".into());
    if browser.trim().is_empty() { vec![] } else { vec!["--cookies-from-browser".into(), browser.trim().into()] }
}

fn text<'a>(f: &'a Value, key: &str) -> &'a str {
    f[key].as_str().unwrap_or("")
}

/// Menüde yalnız gerçekten indirilebilen biçimler gösterilir.
fn downloadable(f: &Value) -> bool {
    let (id, note) = (text(f, "format_id").to_lowercase(), text(f, "format_note").to_lowercase());
    if text(f, "ext") == "mhtml" || text(f, "protocol") == "mhtml" || note.contains("storyboard") || note.contains("preview") {
        return false;
    }
    if id.strip_prefix("sb").is_some_and(|r| r.starts_with(|c: char| c.is_ascii_digit())) {
        return false;
    }
    !text(f, "url").is_empty() || !text(f, "fragment_base_url").is_empty() || f["fragments"].as_array().is_some_and(|a| !a.is_empty())
}

fn height_of(f: &Value) -> i64 {
    if let Some(h) = f["height"].as_f64().filter(|h| *h > 0.0) {
        return h as i64;
    }
    for key in ["resolution", "format_note", "format_id"] {
        if let Some(m) = HEIGHT.captures(text(f, key)) {
            return m.get(1).or(m.get(2)).and_then(|n| n.as_str().parse().ok()).unwrap_or(0);
        }
    }
    let hint = format!("{} {}", text(f, "format_id"), text(f, "format_note")).to_lowercase();
    match () {
        _ if hint.contains("high") || hint.contains("hd") => 720,
        _ if hint.contains("low") || hint.contains("sd") => 360,
        _ => 0,
    }
}

fn has_codec(f: &Value, key: &str) -> bool {
    !matches!(text(f, key), "" | "none")
}

fn is_video_format(f: &Value) -> bool {
    let audio_only = f["width"].is_null() && !has_codec(f, "vcodec") && (has_codec(f, "acodec") || text(f, "vcodec") == "none");
    downloadable(f) && height_of(f) > 0 && !audio_only
}

fn max_height(j: &Value) -> i64 {
    j["formats"].as_array().into_iter().flatten().filter(|f| downloadable(f)).map(height_of).max().unwrap_or(0)
}

fn codec_name(codec: &str) -> String {
    let c = codec.to_lowercase();
    for (prefixes, name) in [
        (&["avc1", "h264"][..], "H.264"),
        (&["av01", "av1"], "AV1"),
        (&["vp9", "vp09"], "VP9"),
        (&["vp8", "vp08"], "VP8"),
        (&["hev1", "hvc1", "h265"], "H.265"),
    ] {
        if prefixes.iter().any(|p| c.starts_with(p)) {
            return name.into();
        }
    }
    if c == "none" { String::new() } else { codec.split('.').next().unwrap_or("").to_uppercase() }
}

fn container_name(f: &Value) -> String {
    match text(f, "ext").to_lowercase().as_str() {
        "mp4" | "m4v" => "MP4".into(),
        "webm" => "WebM".into(),
        other => other.to_uppercase(),
    }
}

/// Biçimin boyutu; güvenilir bir bilgi yoksa 0 (yanlış sayı göstermektense hiç göstermemek iyidir).
fn size_of(f: &Value, duration: f64) -> i64 {
    let number = |k: &str| f[k].as_f64().filter(|n| *n > 0.0);
    let guess = number("tbr").map(|t| t * 125.0 * duration).filter(|n| *n > 0.0);
    // yt-dlp boyut bilmiyorsa "bit hızı × süre" yazar. Parçalı yayınlarda bu hız tepe değeridir
    let reported = number("filesize_approx").filter(|n| !measure::is_segmented(f) || guess.is_none_or(|g| (n / g - 1.0).abs() > 0.02));
    let guess = guess.filter(|_| !measure::is_segmented(f));
    number("filesize").or(number(MEASURED)).or(reported).or(guess).unwrap_or(0.0).round() as i64
}

/// yt-dlp'nin ham çıktısından kalite listesi. Biçimler kötüden iyiye sıralı gelir.
pub fn summarize(j: &Value) -> VideoInfo {
    let duration = j["duration"].as_f64().unwrap_or(0.0);
    let size = |f: &Value| size_of(f, duration);
    // Aynı ailenin hangisi daha yüksek nitelikli: boyutu ölçülmemişse bit hızına bakılır
    let weight = |f: &Value| ["filesize", "filesize_approx", "tbr"].iter().find_map(|k| f[*k].as_f64().filter(|n| *n > 0.0)).unwrap_or(0.0);
    let empty = vec![];
    let formats = j["formats"].as_array().unwrap_or(&empty);
    // yt-dlp'de null "bilinmiyor", "none" ise "yok" demektir
    let none = |f: &Value, key: &str| text(f, key) == "none";
    let sounds: Vec<&Value> = formats.iter().filter(|f| downloadable(f) && none(f, "vcodec") && !none(f, "acodec")).collect();
    let plan = |f: &Value| {
        // Aynı kapsayıcının sesi: MP4 seçilince dosya gerçekten MP4 olur
        let wanted = if text(f, "ext") == "webm" { "webm" } else { "m4a" };
        let sound = sounds.iter().rfind(|s| text(s, "ext") == wanted).or(sounds.last()).filter(|_| none(f, "acodec"));
        let id = text(f, "format_id");
        Plan {
            format: sound.map_or_else(|| id.into(), |s| format!("{id}+{}", text(s, "format_id"))),
            video: size(f),
            audio: sound.map_or(0, |s| size(s)),
        }
    };

    let mut videos: Vec<&Value> = formats.iter().filter(|f| is_video_format(f)).collect();
    let source = format!("{}{}{}", text(j, "extractor_key"), text(j, "extractor"), text(j, "webpage_url")).to_lowercase();
    if source.contains("youtu") {
        // Aynı yükseklikte doğrudan akış varken HLS gösterilmez: menüde görünüp indirmede düşebiliyor
        let hls = |f: &Value| text(f, "protocol").contains("m3u8") || text(f, "format_id").starts_with("hls-");
        let direct: Vec<i64> = videos.iter().filter(|f| !hls(f)).map(|f| height_of(f)).collect();
        videos.retain(|f| !hls(f) || !direct.contains(&height_of(f)));
    }
    let mut heights: Vec<i64> = videos.iter().map(|f| height_of(f)).collect();
    heights.sort_by(|a, b| b.cmp(a));
    heights.dedup();

    let mut qualities = vec![];
    let mut variants: Vec<Variant> = vec![];
    for &height in &heights {
        let same: Vec<&Value> = videos.iter().filter(|f| height_of(f) == height).copied().collect();
        // Bu yüksekliğin en iyisi; varsa her yerde oynayan MP4
        if let Some(best) = same.iter().rfind(|f| text(f, "ext") == "mp4").or(same.last()) {
            let plan = plan(best);
            qualities.push(Quality { height, size: plan.size(), plan });
        }
        // Her (kapsayıcı, codec) ailesinin en yükseği
        let mut families: Vec<((String, String), &Value)> = vec![];
        for f in same {
            let family = (container_name(f), codec_name(text(f, "vcodec")));
            match families.iter_mut().find(|(k, _)| *k == family) {
                Some((_, best)) if weight(f) > weight(best) => *best = f,
                Some(_) => {}
                None => families.push((family, f)),
            }
        }
        variants.extend(families.into_iter().map(|((container, vcodec), f)| {
            let plan = plan(f);
            let has_audio = has_codec(f, "acodec");
            Variant { height, format_id: text(f, "format_id").into(), container, vcodec, has_audio, size: plan.size(), plan }
        }));
    }
    variants.sort_by(|a, b| b.height.cmp(&a.height).then(b.size.cmp(&a.size)));
    let audio = sounds.last().map_or_else(Plan::default, |s| Plan { format: text(s, "format_id").into(), video: size(s), audio: 0 });
    VideoInfo {
        title: text(j, "title").into(),
        thumbnail: j["thumbnail"].as_str().map(String::from),
        duration,
        heights,
        qualities,
        variants,
        audio_size: if duration > 0.0 { (duration * MP3_KBPS * 125.0) as i64 } else { audio.size() },
        audio,
    }
}

impl VideoInfo {
    /// Seçilen kalitede inecek biçimler ve boyutları.
    fn plan(&self, quality: &str) -> Plan {
        if quality == "audio" {
            return self.audio.clone();
        }
        if let Some(id) = quality.strip_prefix("fmt:") {
            return self.variants.iter().find(|v| v.format_id == id).map(|v| v.plan.clone()).unwrap_or_default();
        }
        let max = quality.parse::<i64>().unwrap_or(i64::MAX);
        self.qualities.iter().find(|q| q.height <= max).map(|q| q.plan.clone()).unwrap_or_default()
    }
}

// ---- İndirme ----

/// yt-dlp biçim seçicisi. Önce menüde gösterilen biçimler istenir; adres yeniden sorulduğunda
/// değişmiş olabilirler, o zaman aynı kalitenin genel tarifi geçerlidir (mp4 + m4a öncelikli:
/// dönüştürmeden temiz birleşir).
fn format_selector(quality: &str, merge: bool, planned: &str) -> String {
    let safe = |id: &str| !id.is_empty() && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
    let general = match (quality, quality.strip_prefix("fmt:"), quality.parse::<u32>()) {
        ("audio", ..) => "ba/b".into(),
        (_, Some(id), _) if safe(id) => if merge { format!("{id}+ba/{id}") } else { id.into() },
        (_, _, Ok(h)) if merge => format!("bv*[height<={h}][ext=mp4]+ba[ext=m4a]/bv*[height<={h}]+ba/b[height<={h}]/b"),
        (_, _, Ok(h)) => format!("b[ext=mp4][height<={h}]/b[height<={h}]/b"),
        _ if merge => "bv*[ext=mp4]+ba[ext=m4a]/bv*+ba/b".into(),
        _ => "b[ext=mp4]/b".into(),
    };
    if merge && planned.split('+').all(safe) { format!("{planned}/{general}") } else { general }
}

/// Çıktı şablonu. Kullanıcının verdiği ad aynen, bilinen başlık kalite etiketiyle kullanılır.
fn output_template(item: &Item, quality: &str) -> String {
    let stem = clean_title(&QUALITY_TAG.replace(&MEDIA_EXT.replace(&item.filename, ""), ""));
    let known = !stem.is_empty() && !is_generic_title(&stem, &item.url);
    let stem = if known { stem.replace('%', "%%") } else { "%(title)s".into() };
    let tag = if quality == "audio" || (known && item.custom_filename) { "" } else { " [%(height)sp]" };
    Path::new(&item.save_dir.replace('%', "%%")).join(format!("{stem}{tag}.%(ext)s")).to_string_lossy().into_owned()
}

/// Bir yt-dlp çalışmasının çıktıdan izlenen durumu.
#[derive(Default)]
struct Watch {
    plan: Plan,
    /// Önceki akışların toplamı: önce video, sonra ses iner
    done: i64,
    /// Kaçıncı akış (0: video)
    streams: usize,
    stream: String,
    stream_total: i64,
    postprocess: bool,
    expired: u32,
    error: Option<String>,
}

impl Watch {
    /// Bitince oluşacak toplam: inenler + süren akış + sırası gelmemiş ses.
    fn total(&self) -> i64 {
        let waiting = if self.streams == 0 { self.plan.audio } else { 0 };
        self.done + self.stream_total + waiting
    }

    /// Süren akışın boyutu. yt-dlp parçalı yayında inenlere bakıp tahmin eder; bu tahmin başta oynaktır,
    /// ilerledikçe kesinleşir: ağırlığı inen pay kadardır.
    fn stream_size(&self, got: i64, exact: i64, guess: i64) -> i64 {
        let planned = if self.streams == 0 { self.plan.video } else { self.plan.audio };
        match (exact, guess) {
            (1.., _) => exact,
            (_, 1..) if planned > 0 => {
                let share = (got as f64 / guess as f64).clamp(0.0, 1.0);
                (guess as f64 * share + planned as f64 * (1.0 - share)) as i64
            }
            (_, 1..) => guess,
            _ => planned,
        }
        .max(got)
    }
}

enum End {
    Success,
    Stopped,
    Failed(String),
}

impl Core {
    pub(crate) async fn run_video(self: Arc<Self>, entry: Arc<Entry>, run: u64, cancel: CancellationToken) {
        let _turn = entry.run_lock.lock().await;
        let end = tokio::select! {
            _ = cancel.cancelled() => return,
            prepared = self.prepare_video(&entry, run) => match prepared {
                Ok((bin, base, plan)) => self.download_video(&entry, run, &cancel, &bin, base, plan).await,
                Err(e) => End::Failed(e),
            },
        };
        match end {
            End::Stopped => {}
            End::Failed(text) => self.fail(&entry, run, text),
            End::Success => {
                if self.finish_video(&entry, run) {
                    self.completed(&entry);
                }
            }
        }
    }

    async fn prepare_video(&self, entry: &Arc<Entry>, run: u64) -> Result<(PathBuf, Vec<String>, Plan), String> {
        let bin = self.ytdlp().await?;
        let item = entry.item();
        let quality = item.quality.clone().unwrap_or_else(|| "best".into());
        let info = self.video_info(&item.url, item.referer.as_deref()).await.ok();
        let plan = info.as_ref().map_or_else(Plan::default, |i| i.plan(&quality));
        {
            let mut st = entry.st.lock();
            if st.run != run {
                return Err("stopped".into());
            }
            if let Some(info) = info.filter(|i| !i.title.is_empty()) {
                if !st.item.custom_filename && is_generic_title(&st.item.filename, &item.url) {
                    st.item.filename = format!("{}{}", clean_title(&info.title), default_ext(&quality));
                }
            }
            if plan.size() > 0 {
                st.item.total_size = plan.size();
            }
        }
        self.save();
        let item = entry.item();
        std::fs::create_dir_all(&item.save_dir).map_err(|e| format!("Could not create save directory: {}", io_text(&e)))?;
        let ffmpeg = self.ffmpeg_dir().await;

        let mut args: Vec<String> = ["-f".into(), format_selector(&quality, ffmpeg.is_some(), &plan.format), "-o".into(), output_template(&item, &quality)].into();
        args.extend(
            [
                "--encoding", "utf-8", "--no-playlist", "--newline", "--no-color", "--continue", "--no-mtime",
                "--socket-timeout", "30", "--retries", "20", "--fragment-retries", "infinite", "--retry-sleep", "3",
                "--fixup", "warn", "--hls-split-discontinuity", "--skip-unavailable-fragments",
                // 4 paralel parça hassas sunucularda istek sınırını tetikliyordu
                "--concurrent-fragments", "2",
                "--progress-template",
                "download:OMNI|%(progress.downloaded_bytes)s|%(progress.total_bytes)s|%(progress.total_bytes_estimate)s|%(progress.speed)s|%(progress.eta)s",
            ]
            .map(String::from),
        );
        let (own, general) = self.speed_limits(entry);
        let limit = match (own > 0.0, general > 0.0) {
            (true, true) => own.min(general),
            _ => own.max(general),
        };
        if limit > 0.0 {
            args.extend(["--limit-rate".into(), format!("{}K", (limit / 1024.0) as i64)]);
        }
        if let Some(referer) = &item.referer {
            args.extend(["--referer".into(), referer.clone()]);
        }
        if !is_youtube(&item.url) {
            args.extend(["--user-agent".into(), BROWSER.into()]);
        }
        if let Some(dir) = ffmpeg {
            if quality == "audio" {
                args.extend(["-x", "--audio-format", "mp3", "--audio-quality"].map(String::from));
                args.push(format!("{MP3_KBPS}K"));
            }
            if !dir.as_os_str().is_empty() {
                args.extend(["--ffmpeg-location".into(), dir.to_string_lossy().into_owned()]);
            }
        }
        Ok((bin, args, plan))
    }

    async fn download_video(self: &Arc<Self>, entry: &Arc<Entry>, run: u64, cancel: &CancellationToken, bin: &Path, base: Vec<String>, plan: Plan) -> End {
        let item = entry.item();
        let first = self.launch_ytdlp(entry, run, cancel, bin, &base, &plan).await;
        let End::Failed(error) = first else { return first };
        if is_youtube(&item.url) {
            // Seçilen biçim artık yoksa aynı yükseklikteki en iyisi
            let quality = item.quality.as_deref().unwrap_or("");
            let height = match quality.parse::<u32>() {
                Ok(h) => Some(h),
                Err(_) if quality.starts_with("fmt:") => Some(
                    Regex::new(r"\[(\d+)p\]").ok().and_then(|r| r.captures(&item.filename)?[1].parse().ok()).unwrap_or(1080),
                ),
                Err(_) => None,
            };
            let mut args = base;
            args[1] = match (quality, height) {
                ("audio", _) => "ba/b".into(),
                (_, Some(h)) => format!("bv*[height<={h}]+ba/b[height<={h}]/b"),
                _ => "bv*+ba/b".into(),
            };
            return self.launch_ytdlp(entry, run, cancel, bin, &args, &Plan::default()).await;
        }
        if item.referer.is_some() && !cookie_args().is_empty() {
            // Oturuma bağlı sunucu olabilir: tarayıcı çerezleriyle bir kez daha
            return match self.launch_ytdlp(entry, run, cancel, bin, &[cookie_args(), base].concat(), &plan).await {
                End::Failed(second) if second.to_lowercase().contains("cookie") || second.to_lowercase().contains("decrypt") => End::Failed(error),
                end => end,
            };
        }
        End::Failed(error)
    }

    async fn launch_ytdlp(self: &Arc<Self>, entry: &Arc<Entry>, run: u64, cancel: &CancellationToken, bin: &Path, args: &[String], plan: &Plan) -> End {
        let url = entry.item().url;
        let config = match self.network_config(&url) {
            Ok(config) => config,
            Err(e) => return End::Failed(e),
        };
        let mut command = quiet_command(bin);
        command.args(args).args(config.args()).args(["--", url.trim()]).stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut child = match command.spawn() {
            Ok(child) => child,
            Err(e) => return End::Failed(format!("Could not run yt-dlp ({}). Your antivirus may be blocking it.", io_text(&e))),
        };
        let tree = Tree::of(&child).ok();
        let (lines, mut incoming) = mpsc::channel(256);
        tokio::spawn(read_lines(child.stdout.take().unwrap(), lines.clone()));
        tokio::spawn(read_lines(child.stderr.take().unwrap(), lines));

        let mut watch = Watch { plan: plan.clone(), ..Watch::default() };
        let early = loop {
            let patience = if watch.postprocess { STALL_POSTPROCESS } else { STALL };
            tokio::select! {
                _ = cancel.cancelled() => break Some(End::Stopped),
                line = tokio::time::timeout(patience, incoming.recv()) => match line {
                    Err(_) => break Some(End::Failed("Download stalled (no data received)".into())),
                    Ok(None) => break None,
                    Ok(Some(line)) => {
                        let expired = watch.expired;
                        if !self.follow(entry, run, &mut watch, &line) {
                            break Some(End::Stopped);
                        }
                        if watch.expired > expired {
                            self.link_expired(entry);
                        }
                        if watch.expired >= MAX_EXPIRED {
                            break Some(End::Failed("Link expired (404/403)".into()));
                        }
                    }
                },
            }
        };
        if let Some(end) = early {
            drop(tree); // yt-dlp ve ffmpeg birlikte kapanır
            let _ = child.kill().await;
            return end;
        }
        match child.wait().await {
            Ok(status) if status.success() => End::Success,
            Ok(status) => End::Failed(watch.error.unwrap_or_else(|| format!("yt-dlp exit code {}", status.code().unwrap_or(-1)))),
            Err(e) => End::Failed(io_text(&e)),
        }
    }

    /// Bir çıktı satırını işler; `false`: çalışma artık geçersiz.
    fn follow(&self, entry: &Entry, run: u64, watch: &mut Watch, line: &str) -> bool {
        let mut st = entry.st.lock();
        if st.run != run {
            return false;
        }
        let item = &mut st.item;
        if let Some((_, progress)) = line.split_once("OMNI|") {
            let mut fields = progress.split('|').map(|f| f.trim().parse::<f64>().unwrap_or(0.0).max(0.0) as i64);
            let mut next = || fields.next().unwrap_or(0);
            let (got, exact, guess, speed, eta) = (next(), next(), next(), next(), next());
            watch.stream_total = watch.stream_size(got, exact, guess);
            if watch.done + got > item.downloaded_bytes {
                watch.expired = 0; // ilerliyor: bağlantı yaşıyor
            }
            item.downloaded_bytes = watch.done + got;
            item.total_size = watch.total();
            item.speed = speed;
            item.eta = eta;
            if item.total_size > 0 {
                item.percent = Some((item.downloaded_bytes * 100 / item.total_size).min(99));
            }
            drop(st);
            self.changed();
            return true;
        }

        if POSTPROCESS.is_match(line) {
            watch.postprocess = true;
            item.speed = 0;
            item.eta = 0;
            item.status = Status::Merging;
        }
        let existing = ALREADY.captures(line);
        if let Some(m) = existing.as_ref().or(DESTINATION.captures(line).as_ref()) {
            let path = m[1].trim().trim_matches('"').to_string();
            if line.starts_with("[download]") {
                watch.postprocess = false;
                item.status = Status::Downloading;
                if !watch.stream.is_empty() && watch.stream != path {
                    watch.done += std::mem::take(&mut watch.stream_total);
                    watch.streams += 1;
                }
                watch.stream = path.clone();
                if existing.is_some() {
                    // Önceki çalışmada inmiş akış: ilerleme satırı gelmez
                    watch.stream_total = std::fs::metadata(&path).map_or(0, |m| m.len() as i64);
                }
            }
            // Önceden var olan dosya sahiplenilmez: temizlikte silinmesin
            if existing.is_none() && !item.created_files.contains(&path) {
                item.created_files.push(path.clone());
            }
            let shown = STREAM_PART.replace(&path, "").into_owned();
            let whole = shown == path;
            if whole || item.save_path.is_none() {
                item.save_path = Some(path.clone());
                item.created_final = existing.is_none();
            }
            if !item.custom_filename {
                if let Some(name) = Path::new(&shown).file_name() {
                    item.filename = with_media_ext(&name.to_string_lossy(), default_ext(item.quality.as_deref().unwrap_or("")));
                }
            }
            st.owns_final = st.item.created_final;
            drop(st);
            self.save();
            return true;
        }

        let lower = line.to_lowercase();
        if line.starts_with("ERROR:") || lower.contains("http error 40") {
            let expired = ["404", "403", "forbidden", "not found", "expired"].iter().any(|t| lower.contains(t));
            if expired && !lower.contains("cookie") {
                watch.expired += 1;
                watch.error = Some("Link expired (404/403)".into());
            } else {
                watch.error = Some(line.trim_start_matches("ERROR:").trim().chars().take(300).collect());
            }
        }
        true
    }

    /// Biten videoya istenen adı verir ve kaydı tamamlar.
    fn finish_video(&self, entry: &Entry, run: u64) -> bool {
        let overwrite = self.store.with_settings(|s| s.duplicate_action == "overwrite");
        let mut st = entry.st.lock();
        if st.run != run {
            return false;
        }
        let wanted = st.wanted_name.take();
        let item = &mut st.item;
        // Birleştirmeden sonra akış parçası silinmiştir; geriye kalan son çıktıyı bul
        if !item.path().is_some_and(Path::is_file) {
            if let Some(last) = item.created_files.iter().rev().find(|p| Path::new(p).is_file()) {
                item.save_path = Some(last.clone());
            }
        }
        let Some(mut path) = item.path().filter(|p| p.is_file()).map(Path::to_path_buf) else {
            drop(st);
            self.fail_missing(entry, run);
            return false;
        };
        let current = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
        let ext = extname(&current).to_string();
        let mut name = match wanted {
            // Gerçek kapsayıcı seçilenden farklı olabilir (ör. webm): uzantı dosyanınki kalsın
            Some(name) => format!("{}{ext}", MEDIA_EXT.replace(&name, "")),
            None => current.clone(),
        };
        if !MEDIA_EXT.is_match(&name) {
            name.push_str(default_ext(item.quality.as_deref().unwrap_or("")));
        }
        if name != current {
            let dir = path.parent().unwrap_or(Path::new("")).to_path_buf();
            if !overwrite {
                name = numbered_name(&name, |n| dir.join(n).exists() && !same_path(&dir.join(n), &path));
            }
            let target = dir.join(&name);
            match std::fs::rename(&path, &target) {
                Ok(()) => path = target,
                Err(e) => {
                    log::warn!("videoya seçilen ad verilemedi: {}", io_text(&e));
                    name = current;
                }
            }
        }
        item.filename = name;
        item.save_path = Some(path.to_string_lossy().into_owned());
        item.total_size = std::fs::metadata(&path).map(|m| m.len() as i64).unwrap_or(item.total_size);
        item.downloaded_bytes = item.total_size;
        item.created_files.clear();
        item.status = Status::Completed;
        true
    }

    fn fail_missing(&self, entry: &Entry, run: u64) {
        let mut st = entry.st.lock();
        if st.run == run {
            st.item.status = Status::Error;
            st.item.error_msg = Some("The downloaded video file was not found".into());
            drop(st);
            self.save();
        }
    }
}

/// Satırları ayırır; yt-dlp bazı satırları yalnız `\r` ile bitirir.
async fn read_lines(source: impl AsyncRead + Unpin, to: mpsc::Sender<String>) {
    let mut reader = BufReader::new(source);
    let mut buffer = vec![];
    while reader.read_until(b'\n', &mut buffer).await.is_ok_and(|n| n > 0) {
        for line in String::from_utf8_lossy(&buffer).split(['\r', '\n']).filter(|l| !l.is_empty()) {
            if to.send(line.to_string()).await.is_err() {
                return;
            }
        }
        buffer.clear();
    }
}

/// Yarım videonun parçaları (.part, .ytdl, .f401.mp4, .temp.mp4). Yalnız bu indirmenin yazdığı
/// dosyalar silinir; aynı klasöre inen başka bir videoya dokunulmaz. `false`: silinemeyen kaldı.
pub(crate) fn remove_partials(item: &Item) -> bool {
    let created: Vec<(&Path, String)> = item
        .created_files
        .iter()
        .filter_map(|f| Path::new(f).file_name().map(|n| (Path::new(f), n.to_string_lossy().to_lowercase())))
        .collect();
    // Eski sürümden kalan kayıtta liste yoktur: başlıkla başlayan parçalar
    let title = if created.is_empty() { bare_title(&item.filename) } else { String::new() };
    let Ok(files) = std::fs::read_dir(&item.save_dir) else { return true };
    let mut clean = true;
    for file in files.flatten() {
        let name = file.file_name().to_string_lossy().to_lowercase();
        let partial = name.ends_with(".part") || name.ends_with(".ytdl") || name.contains(".part-frag") || name.contains(".temp.") || STREAM_PART.is_match(&name);
        let ours = created.iter().any(|(path, created)| {
            let stem = &created[..created.len() - extname(created).len()];
            let continues = |p: &str| name.strip_prefix(p).is_some_and(|rest| rest.starts_with('.'));
            path.parent().is_some_and(|dir| same_path(dir, Path::new(&item.save_dir)))
                && (name == *created || (partial && (continues(created) || name.starts_with(&format!("{stem}.temp.")))))
        });
        let old = title.chars().count() >= 4
            && partial
            && name.strip_prefix(&title).is_some_and(|rest| rest.starts_with('.') || rest.trim_start().starts_with('['));
        // Bitmiş son dosyanın kaderine `owns_final` karar verir
        let is_final = item.path().is_some_and(|p| same_path(p, &file.path()));
        if (ours || old) && !is_final {
            clean &= std::fs::remove_file(file.path()).is_ok();
        }
    }
    clean
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn urls() {
        assert!(is_video_site("https://www.youtube.com/watch?v=1") && !is_video_site("https://notyoutube.com/x"));
        assert!(is_stream_manifest("https://c/x.m3u8?t=1") && is_stream_manifest("https://c/x.mpd"));
        assert!(!is_stream_manifest("https://c/x.mp4") && !is_stream_manifest("ftp://c/x.m3u8"));
        assert!(is_generic_title("YouTube [640p].mp4", "https://youtube.com") && !is_generic_title("Kedi", "https://youtube.com"));
        assert!(is_generic_title("site.mp4", "https://www.site.com/x"));
    }

    #[test]
    fn qualities() {
        let f = |id: &str, h: i64, ext: &str, v: &str, a: &str, size: i64, protocol: &str| json!({"format_id": id, "height": h, "ext": ext, "vcodec": v, "acodec": a, "filesize": size, "protocol": protocol, "url": "u"});
        let j = json!({"title": "T", "duration": 10, "extractor_key": "Youtube", "formats": [
            {"format_id": "sb0", "ext": "mhtml", "height": 90, "url": "u"},
            f("140", 0, "m4a", "none", "mp4a", 100, "https"),
            f("hls-1080", 1080, "mp4", "avc1", "mp4a", 0, "m3u8_native"),
            f("137", 1080, "mp4", "avc1.64", "none", 5000, "https"),
            f("399", 1080, "mp4", "av01.0", "none", 2000, "https"),
            f("18", 360, "mp4", "avc1", "mp4a", 700, "https"),
            {"format_id": "616", "height": 2160, "vcodec": "vp9"},
        ]});
        let info = summarize(&j);
        assert_eq!(info.heights, [1080, 360]);
        assert_eq!(info.qualities.iter().map(|q| (q.height, q.size)).collect::<Vec<_>>(), [(1080, 2100), (360, 700)]);
        let ids: Vec<&str> = info.variants.iter().map(|v| v.format_id.as_str()).collect();
        assert_eq!(ids, ["137", "399", "18"]);
        let plan = |q: &str| (info.plan(q).format, info.plan(q).size());
        assert_eq!([plan("fmt:137"), plan("720"), plan("best"), plan("audio")], [("137+140".into(), 5100), ("18".into(), 700), ("399+140".into(), 2100), ("140".into(), 100)]);
        assert_eq!(info.audio_size, 240_000, "10 saniyelik 192 kbps MP3");
    }

    #[test]
    fn sizes_are_real_or_absent() {
        let f = |id: &str, h: i64, ext: &str, a: Value, extra: Value| {
            let mut f = json!({"format_id": id, "height": h, "ext": ext, "vcodec": if h > 0 { "vp9" } else { "none" }, "acodec": a, "protocol": "m3u8_native", "url": id, "tbr": 800.0, "filesize_approx": 1_000_000});
            f.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
            f
        };
        let info = summarize(&json!({"duration": 10, "formats": [
            f("ses", 0, "mp4", Value::Null, json!({"ddm_size": 50, "format_note": "English 720p"})),
            f("tepe", 480, "mp4", "none".into(), json!({})),
            f("ölçülen", 720, "mp4", "none".into(), json!({"ddm_size": 700})),
            f("sesli", 1080, "mp4", Value::Null, json!({"ddm_size": 900})),
            f("bildirilen", 1440, "webm", "opus".into(), json!({"filesize_approx": 3000})),
        ]}));
        let found: Vec<_> = info.qualities.iter().map(|q| (q.height, q.size, q.plan.format.as_str())).collect();
        assert_eq!(found, [(1440, 3000, "bildirilen"), (1080, 900, "sesli"), (720, 750, "ölçülen+ses"), (480, 0, "tepe+ses")]);
    }

    #[test]
    fn total_follows_the_download() {
        let mut w = Watch { plan: Plan { format: String::new(), video: 1000, audio: 100 }, ..Watch::default() };
        w.stream_total = w.stream_size(0, 0, 5000);
        assert_eq!(w.total(), 1100, "başta ölçülen boyut geçerlidir");
        w.stream_total = w.stream_size(400, 0, 800);
        assert_eq!(w.total(), 900 + 100, "yarıda ikisinin ortası");
        w.stream_total = w.stream_size(800, 800, 0);
        assert_eq!(w.total(), 900, "kesin boyut gelince küçülebilir de");
        (w.done, w.streams, w.stream_total) = (800, 1, 0);
        w.stream_total = w.stream_size(10, 0, 0);
        assert_eq!(w.total(), 900);
    }

    #[test]
    fn selectors() {
        assert_eq!(format_selector("fmt:137", true, ""), "137+ba/137");
        assert_eq!(format_selector("fmt:137", true, "137+140"), "137+140/137+ba/137");
        assert_eq!(format_selector("fmt:1;rm", true, "1;rm+2"), format_selector("best", true, ""));
        assert!(format_selector("720", false, "22").starts_with("b[ext=mp4][height<=720]"));
        let sep = std::path::MAIN_SEPARATOR;
        let dir = if cfg!(windows) { r"C:\v" } else { "/v" };
        let item = |name: &str, custom| Item { filename: name.into(), save_dir: dir.into(), custom_filename: custom, ..Item::default() };
        assert_eq!(output_template(&item("%100 Doğal.mp4", true), "best"), format!("{dir}{sep}100 Doğal.%(ext)s"));
        assert_eq!(output_template(&item("Kedi [720p].mp4", false), "720"), format!("{dir}{sep}Kedi [%(height)sp].%(ext)s"));
        assert_eq!(output_template(&item("YouTube.mp4", true), "audio"), format!("{dir}{sep}%(title)s.%(ext)s"));
    }

    #[test]
    fn partials() {
        let dir = tempfile::tempdir().unwrap();
        let path = |n: &str| dir.path().join(n).to_string_lossy().into_owned();
        for n in ["Kedi.f137.mp4", "Kedi.f140.m4a.part", "Kedi.f140.m4a.part-Frag3", "Kedi.temp.mp4", "Kedi.mp4", "Kedi 2.f137.mp4.part"] {
            std::fs::write(path(n), "x").unwrap();
        }
        let item = Item {
            save_dir: dir.path().to_string_lossy().into(),
            save_path: Some(path("Kedi.mp4")),
            created_files: vec![path("Kedi.f137.mp4"), path("Kedi.f140.m4a"), path("Kedi.mp4")],
            ..Item::default()
        };
        assert!(remove_partials(&item));
        let mut left: Vec<_> = std::fs::read_dir(dir.path()).unwrap().flatten().map(|f| f.file_name().into_string().unwrap()).collect();
        left.sort();
        assert_eq!(left, ["Kedi 2.f137.mp4.part", "Kedi.mp4"]);
    }
}
