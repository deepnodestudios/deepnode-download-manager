//! Yardımcı programlar: yt-dlp ve ffmpeg'i bulma, indirme, güncel tutma, çalıştırma.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::{Child, Command};

use crate::errors::{io_text, request_text};
use crate::queue::Core;

#[cfg(windows)]
const YTDLP: &str = "yt-dlp.exe";
#[cfg(not(windows))]
const YTDLP: &str = "yt-dlp";

#[cfg(windows)]
const FFMPEG: &str = "ffmpeg.exe";
#[cfg(not(windows))]
const FFMPEG: &str = "ffmpeg";

#[cfg(windows)]
const YTDLP_URL: &str = "https://github.com/yt-dlp/yt-dlp/releases/latest/download/yt-dlp.exe";
#[cfg(target_os = "macos")]
const YTDLP_URL: &str = "https://github.com/yt-dlp/yt-dlp/releases/latest/download/yt-dlp_macos";
#[cfg(all(unix, not(target_os = "macos")))]
const YTDLP_URL: &str = "https://github.com/yt-dlp/yt-dlp/releases/latest/download/yt-dlp_linux";

#[cfg(windows)]
const FFMPEG_URL: &str = "https://github.com/BtbN/FFmpeg-Builds/releases/latest/download/ffmpeg-master-latest-win64-gpl.zip";
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
const FFMPEG_URL: &str = "https://github.com/eugeneware/ffmpeg-static/releases/download/b6.1.1/ffmpeg-darwin-arm64.gz";
#[cfg(all(target_os = "macos", target_arch = "x86_64"))]
const FFMPEG_URL: &str = "https://github.com/eugeneware/ffmpeg-static/releases/download/b6.1.1/ffmpeg-darwin-x64.gz";
#[cfg(all(unix, not(target_os = "macos"), target_arch = "aarch64"))]
const FFMPEG_URL: &str = "https://github.com/eugeneware/ffmpeg-static/releases/download/b6.1.1/ffmpeg-linux-arm64.gz";
#[cfg(all(unix, not(target_os = "macos"), not(target_arch = "aarch64")))]
const FFMPEG_URL: &str = "https://github.com/eugeneware/ffmpeg-static/releases/download/b6.1.1/ffmpeg-linux-x64.gz";

const MIN_BINARY: u64 = 1_000_000;
/// Video siteleri sık değişir: bir aydan eski yt-dlp'de indirmeler bozulmaya başlar.
const FRESH_DAYS: i64 = 30;

pub struct Tools {
    data_dir: PathBuf,
    bin_dir: PathBuf,
    /// Bilgisayarda ayrıca kurulu yt-dlp'nin sürümü (bir kez sorulur)
    installed: tokio::sync::Mutex<Option<String>>,
    /// Aynı anda tek ffmpeg indirmesi
    ffmpeg: tokio::sync::Mutex<()>,
}

/// Penceresiz çalışan, İngilizce/UTF-8 çıktı veren komut.
pub(crate) fn quiet_command(program: &Path) -> Command {
    let mut command = Command::new(program);
    command
        .env("PYTHONIOENCODING", "utf-8")
        .env("PYTHONUTF8", "1")
        .env("LANG", "en_US.UTF-8")
        .env("LC_ALL", "en_US.UTF-8")
        .stdin(Stdio::null())
        .kill_on_drop(true);
    #[cfg(windows)]
    command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    #[cfg(unix)]
    command.process_group(0);
    command
}

#[cfg(unix)]
fn make_executable(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    if let Ok(meta) = std::fs::metadata(path) {
        let mut perms = meta.permissions();
        perms.set_mode(0o755);
        let _ = std::fs::set_permissions(path, perms);
    }
}

#[cfg(not(unix))]
fn make_executable(_path: &Path) {}

fn is_binary(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|m| m.len() >= MIN_BINARY)
}

fn on_path(name: &str) -> bool {
    std::env::var_os("PATH").is_some_and(|p| std::env::split_paths(&p).any(|dir| dir.join(name).is_file()))
}

/// Sürüm adı yayın tarihidir: "2026.12.06"
fn is_recent(version: &str, today: chrono::NaiveDate) -> bool {
    let mut parts = version.split('.').map(|p| p.parse::<u32>().ok());
    let mut next = || parts.next().flatten();
    let date = (|| chrono::NaiveDate::from_ymd_opt(next()? as i32, next()?, next()?))();
    date.is_some_and(|d| (today - d).num_days() <= FRESH_DAYS)
}

impl Tools {
    pub fn new(data_dir: PathBuf, bin_dir: PathBuf) -> Self {
        Self { data_dir, bin_dir, installed: Default::default(), ffmpeg: Default::default() }
    }

    async fn installed_version(&self) -> String {
        let mut known = self.installed.lock().await;
        if let Some(version) = known.as_ref() {
            return version.clone();
        }
        let version = if on_path(YTDLP) {
            let output = quiet_command(Path::new(YTDLP)).arg("--version").output().await;
            output.ok().filter(|o| o.status.success()).map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string()).unwrap_or_default()
        } else {
            String::new()
        };
        *known = Some(version.clone());
        version
    }
}

impl Core {
    pub(crate) async fn ytdlp(&self) -> Result<PathBuf, String> {
        let (configured, auto_update) = self.store.with_settings(|s| (s.yt_dlp_path.trim().to_string(), s.auto_update_yt_dlp));
        if !configured.is_empty() && Path::new(&configured).is_file() {
            return Ok(configured.into());
        }
        // Ayrıca kurulu yt-dlp yeniyse o kullanılır (tek dosyalık kopyadan hızlı açılır); eskiyse
        // ancak kullanıcı otomatik güncellemeyi kapattıysa
        let installed = self.tools.installed_version().await;
        if !installed.is_empty() && (!auto_update || is_recent(&installed, chrono::Utc::now().date_naive())) {
            return Ok(YTDLP.into());
        }
        let own = self.tools.data_dir.join(YTDLP);
        if is_binary(&own) {
            return Ok(own);
        }
        let bundled = self.tools.bin_dir.join(YTDLP);
        if is_binary(&bundled) {
            return Ok(bundled);
        }
        match self.fetch_file(YTDLP_URL, &own).await {
            Ok(()) if is_binary(&own) => Ok(own),
            _ if !installed.is_empty() => Ok(YTDLP.into()),
            _ => Err("yt-dlp not found. Check your internet connection or antivirus.".into()),
        }
    }

    /// yt-dlp'yi güncel tutar. Kullanıcının ayrıca kurduğu ya da ayarlardan seçtiği kopyaya
    /// güncelleyici çalıştırılır, dosyası değiştirilmez.
    pub async fn update_ytdlp(self: &Arc<Self>) {
        if !self.store.with_settings(|s| s.auto_update_yt_dlp) {
            return;
        }
        *self.tools.installed.lock().await = None; // yaşı yeniden değerlendirilsin
        let Ok(bin) = self.ytdlp().await else { return };
        if bin == Path::new(YTDLP) {
            return;
        }
        let own = self.tools.data_dir.join(YTDLP);
        if bin != self.tools.bin_dir.join(YTDLP) {
            let run = quiet_command(&bin).arg("-U").output();
            let updated = match tokio::time::timeout(Duration::from_secs(90), run).await {
                Ok(Ok(output)) => {
                    let text = String::from_utf8_lossy(&output.stdout).to_lowercase();
                    output.status.success() && (text.contains("up to date") || text.contains("updat"))
                }
                _ => false,
            };
            if updated || bin != own {
                return;
            }
        }
        // Uygulamayla gelen kopya salt okunurdur; yazılabilir güncel bir kopya indirilir
        match self.fetch_file(YTDLP_URL, &own).await {
            Ok(()) => log::info!("yt-dlp güncellendi"),
            Err(e) => log::warn!("yt-dlp güncellenemedi: {e}"),
        }
    }

    /// ffmpeg'in klasörü. `Some("")`: sistemde kurulu; `None`: yok, birleştirme yapılamaz.
    pub(crate) async fn ffmpeg_dir(&self) -> Option<PathBuf> {
        let _one = self.tools.ffmpeg.lock().await;
        for dir in [&self.tools.bin_dir, &self.tools.data_dir] {
            if is_binary(&dir.join(FFMPEG)) {
                return Some(dir.clone());
            }
        }
        if on_path(FFMPEG) {
            return Some(PathBuf::new());
        }
        #[cfg(windows)]
        let archive_path = self.tools.data_dir.join("ffmpeg_dl.zip");
        #[cfg(not(windows))]
        let archive_path = self.tools.data_dir.join("ffmpeg_dl.gz");
        let result = match self.fetch_file(FFMPEG_URL, &archive_path).await {
            Ok(()) => {
                let (archive_path, to) = (archive_path.clone(), self.tools.data_dir.join(FFMPEG));
                tokio::task::spawn_blocking(move || unpack(&archive_path, FFMPEG, &to)).await.map_err(|e| e.to_string()).and_then(|r| r)
            }
            Err(e) => Err(e),
        };
        let _ = std::fs::remove_file(&archive_path);
        match result {
            Ok(()) => Some(self.tools.data_dir.clone()),
            Err(e) => {
                log::error!("ffmpeg indirilemedi: {e}");
                None
            }
        }
    }

    /// Dosyayı `.part` olarak indirir, tamamsa yerine koyar.
    async fn fetch_file(&self, url: &str, to: &Path) -> Result<(), String> {
        let part = crate::engine::with_suffix(to, ".part");
        let result = async {
            let timeout = Duration::from_secs(30);
            let headers = [("User-Agent".to_string(), "DeepNode/2.0".to_string())].into();
            let (mut response, _) = self.http.request(&self.store, reqwest::Method::GET, url, &headers, timeout).await?;
            if !response.status().is_success() {
                return Err(format!("HTTP {}", response.status().as_u16()));
            }
            let size = response.content_length();
            let mut file = tokio::fs::File::create(&part).await.map_err(|e| io_text(&e))?;
            let mut got = 0u64;
            while let Some(chunk) = tokio::time::timeout(timeout, response.chunk())
                .await
                .map_err(|_| crate::http::timeout_text(timeout))?
                .map_err(|e| request_text(&e))?
            {
                file.write_all(&chunk).await.map_err(|e| io_text(&e))?;
                got += chunk.len() as u64;
            }
            file.flush().await.map_err(|e| io_text(&e))?;
            drop(file);
            if size.is_some_and(|s| s != got) {
                return Err(format!("Truncated download ({got})"));
            }
            let _ = std::fs::remove_file(to);
            std::fs::rename(&part, to).map_err(|e| io_text(&e))?;
            make_executable(to);
            Ok(())
        }
        .await;
        if result.is_err() {
            let _ = std::fs::remove_file(&part);
        }
        result
    }
}

#[cfg(windows)]
fn unpack(zip: &Path, name: &str, to: &Path) -> Result<(), String> {
    let text = |e: &dyn std::fmt::Display| e.to_string();
    let mut archive = zip::ZipArchive::new(std::fs::File::open(zip).map_err(|e| text(&e))?).map_err(|e| text(&e))?;
    let index = (0..archive.len())
        .find(|i| archive.by_index(*i).is_ok_and(|f| f.name().rsplit('/').next() == Some(name)))
        .ok_or("ffmpeg.exe not found in archive")?;
    let mut source = archive.by_index(index).map_err(|e| text(&e))?;
    std::io::copy(&mut source, &mut std::fs::File::create(to).map_err(|e| text(&e))?).map_err(|e| text(&e))?;
    Ok(())
}

#[cfg(not(windows))]
fn unpack(gz: &Path, _name: &str, to: &Path) -> Result<(), String> {
    let text = |e: &dyn std::fmt::Display| e.to_string();
    let file = std::fs::File::open(gz).map_err(|e| text(&e))?;
    let mut decoder = flate2::read::GzDecoder::new(file);
    let mut out = std::fs::File::create(to).map_err(|e| text(&e))?;
    std::io::copy(&mut decoder, &mut out).map_err(|e| text(&e))?;
    drop(out);
    make_executable(to);
    Ok(())
}

/// Bir süreç ve doğurdukları (yt-dlp → ffmpeg). Düşürülünce hepsi kapanır; uygulama çökse bile.
#[cfg(windows)]
pub(crate) struct Tree(windows::Win32::Foundation::HANDLE);

#[cfg(windows)]
unsafe impl Send for Tree {}
#[cfg(windows)]
unsafe impl Sync for Tree {}

#[cfg(windows)]
impl Tree {
    pub fn of(child: &Child) -> windows::core::Result<Self> {
        use windows::Win32::Foundation::HANDLE;
        use windows::Win32::System::JobObjects::*;
        unsafe {
            let tree = Self(CreateJobObjectW(None, None)?);
            let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            SetInformationJobObject(
                tree.0,
                JobObjectExtendedLimitInformation,
                &limits as *const _ as *const _,
                size_of_val(&limits) as u32,
            )?;
            if let Some(process) = child.raw_handle() {
                AssignProcessToJobObject(tree.0, HANDLE(process))?;
            }
            Ok(tree)
        }
    }
}

#[cfg(windows)]
impl Drop for Tree {
    fn drop(&mut self) {
        unsafe {
            let _ = windows::Win32::Foundation::CloseHandle(self.0);
        }
    }
}

#[cfg(unix)]
pub(crate) struct Tree(Option<i32>);

#[cfg(unix)]
impl Tree {
    pub fn of(child: &Child) -> Result<Self, ()> {
        Ok(Self(child.id().map(|id| id as i32)))
    }
}

#[cfg(unix)]
impl Drop for Tree {
    fn drop(&mut self) {
        if let Some(pid) = self.0.filter(|&id| id > 1) {
            unsafe {
                libc::kill(-pid, libc::SIGKILL);
            }
        }
    }
}

/// Çıktıyı en çok `limit` bayt okur; `None`: sınır aşıldı.
pub(crate) async fn read_limited(source: impl tokio::io::AsyncRead + Unpin, limit: usize) -> std::io::Result<Option<Vec<u8>>> {
    let mut out = vec![];
    source.take(limit as u64 + 1).read_to_end(&mut out).await?;
    Ok((out.len() <= limit).then_some(out))
}

#[cfg(test)]
mod tests {
    use super::is_recent;

    #[test]
    fn version_age() {
        let today = chrono::NaiveDate::from_ymd_opt(2026, 12, 23).unwrap();
        for (version, recent) in
            [("2026.12.06", true), ("2026.12.12.232815", true), ("2024.07.25", false), ("v22.1.0", false), ("", false)]
        {
            assert_eq!(is_recent(version, today), recent, "{version}");
        }
    }
}
