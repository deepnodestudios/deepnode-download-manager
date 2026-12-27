//! Uygulama güncellemesi: denetleme, indirme, kurma.
//!
//! Uygulamanın en ayrıcalıklı işi budur (indirilen dosya çalıştırılır). Kurulum dosyası yalnız
//! izinli adresten alınır ve yayındaki SHA-256 özetiyle birebir tutmuyorsa asla çalıştırılmaz.

use std::cmp::Ordering;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use parking_lot::Mutex;
use regex::Regex;
use reqwest::Method;
use serde::Serialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use tokio::io::AsyncWriteExt;

use crate::errors::{io_text, request_text};
use crate::paths::{extname, filename_from_url, safe_name};
use crate::queue::{AppEvent, Core};
use crate::security::is_update_source;

const RELEASES: &str = "https://api.github.com/repos/deepnodestudios/deepnode-download-manager/releases/latest";
const FALLBACK: &str = "https://deepnodestudios.net/DDM/updates/ddm-latest.json";

static HASH_IN_NOTES: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(?:sha-?256|checksum)[:\s=]+([a-f0-9]{64})|([a-f0-9]{64})\s+[*]?\S+\.(?:exe|dmg|appimage|deb)").unwrap()
});

#[cfg(windows)]
const FALLBACK_NAME: &str = "DeepNodeSetup.exe";
#[cfg(target_os = "macos")]
const FALLBACK_NAME: &str = "DeepNode-Download-Manager.dmg";
#[cfg(all(unix, not(target_os = "macos")))]
const FALLBACK_NAME: &str = "DeepNode-Download-Manager.AppImage";

fn is_supported_ext(name: &str) -> bool {
    let ext = extname(name).to_lowercase();
    #[cfg(windows)]
    return ext == ".exe";
    #[cfg(target_os = "macos")]
    return ext == ".dmg";
    #[cfg(all(unix, not(target_os = "macos")))]
    return matches!(ext.as_str(), ".appimage" | ".deb");
}

fn pick_asset<'a>(assets: &'a [(&'a str, &'a str)]) -> Option<&'a (&'a str, &'a str)> {
    #[cfg(windows)]
    return assets.iter().find(|(name, _)| extname(name).eq_ignore_ascii_case(".exe"));

    #[cfg(target_os = "macos")]
    {
        let exact = assets.iter().find(|(name, _)| {
            let l = name.to_lowercase();
            if !l.ends_with(".dmg") {
                return false;
            }
            if cfg!(target_arch = "aarch64") {
                l.contains("arm64") || l.contains("aarch64")
            } else {
                l.contains("x64") || l.contains("x86_64") || l.contains("intel")
            }
        });
        return exact.or_else(|| assets.iter().find(|(name, _)| name.to_lowercase().ends_with(".dmg")));
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let appimage = assets.iter().find(|(name, _)| name.to_lowercase().ends_with(".appimage"));
        let deb = assets.iter().find(|(name, _)| name.to_lowercase().ends_with(".deb"));
        appimage.or(deb)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateInfo {
    pub latest: String,
    pub available: bool,
    pub download_url: String,
    pub notes: String,
    pub sha256: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub enum UpdateState {
    #[default]
    Idle,
    Downloading(i64),
    Ready(PathBuf),
    Installing,
    Failed(String),
}

#[derive(Default)]
pub struct Updater {
    state: Mutex<UpdateState>,
}

impl Updater {
    pub fn state(&self) -> UpdateState {
        self.state.lock().clone()
    }
}

pub fn compare_versions(a: &str, b: &str) -> Ordering {
    let parse = |v: &str| {
        let digits = |p: &str| p.chars().take_while(char::is_ascii_digit).collect::<String>().parse::<u32>().unwrap_or(0);
        let mut parts = v.trim_start_matches(['v', 'V']).split('.').map(digits);
        [0; 3].map(|_| parts.next().unwrap_or(0))
    };
    parse(a).cmp(&parse(b))
}

fn hash_in_notes(notes: &str) -> Option<String> {
    HASH_IN_NOTES.captures(notes).and_then(|m| m.get(1).or(m.get(2))).map(|m| m.as_str().to_lowercase())
}

/// SHA256SUMS.txt satırı; GitHub dosya adındaki boşlukları noktaya çevirir.
fn hash_in_sums(sums: &str, name: &str) -> Option<String> {
    let normal = |n: &str| n.to_lowercase().split([' ', '.']).filter(|p| !p.is_empty()).collect::<Vec<_>>().join(".");
    sums.lines().find_map(|line| {
        let (hash, file) = line.trim().split_once(char::is_whitespace)?;
        let file = file.trim().trim_start_matches('*');
        (is_hash(hash) && normal(file) == normal(name)).then(|| hash.to_lowercase())
    })
}

/// Sürüm notlarında bu dosyanın adıyla yazılmış özet ("sha256: … ad.dmg"). Notlarda başka bir sistemin
/// dosyasının özeti de bulunabilir; o alınırsa indirilen dosya bozuk sanılır.
fn hash_named(notes: &str, name: &str) -> Option<String> {
    let lines = notes.lines().filter_map(|line| line.split_whitespace().find(|word| is_hash(word)).and_then(|h| line.find(h)).map(|at| &line[at..]));
    lines.filter_map(|line| hash_in_sums(line, name)).next()
}

/// Notlardaki özet. Eski sürümlerin notlarında dosya adı yazmayabilir: o zamanlar yalnız Windows vardı.
fn hash_for(notes: &str, name: &str) -> Option<String> {
    hash_named(notes, name).or_else(|| if cfg!(windows) { hash_in_notes(notes) } else { None })
}

fn is_hash(text: &str) -> bool {
    text.len() == 64 && text.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Özet yoksa ya da tutmuyorsa `false`.
pub fn verify(file: &Path, sha256: &str) -> bool {
    let Ok(mut source) = std::fs::File::open(file) else { return false };
    let mut hash = Sha256::new();
    is_hash(sha256)
        && std::io::copy(&mut source, &mut hash).is_ok()
        && hash.finalize().iter().map(|b| format!("{b:02x}")).collect::<String>() == sha256.to_lowercase()
}

impl Core {
    async fn fetch_text(&self, url: &str, seconds: u64) -> Result<String, String> {
        let headers = [
            ("User-Agent".to_string(), format!("DeepNode/{}", crate::VERSION)),
            ("Accept".to_string(), "application/vnd.github+json, */*".to_string()),
        ]
        .into();
        let timeout = Duration::from_secs(seconds);
        tokio::time::timeout(timeout * 2, async {
            let (response, _) = self.http.request(&self.store, Method::GET, url, &headers, timeout).await?;
            if !response.status().is_success() {
                return Err(format!("HTTP {}", response.status().as_u16()));
            }
            response.text().await.map_err(|e| request_text(&e))
        })
        .await
        .map_err(|_| "timed out".to_string())?
    }

    pub async fn check_update(&self) -> Result<UpdateInfo, String> {
        let info = match self.check_github().await {
            Ok(info) => info,
            Err(e) => {
                log::warn!("GitHub'dan güncelleme denetlenemedi: {e}");
                let text = self.fetch_text(FALLBACK, 6).await.map_err(|_| "Could not reach the update server")?;
                let data: Value = serde_json::from_str(&text).map_err(|e| e.to_string())?;
                let field = |k: &str| data[k].as_str().unwrap_or("").to_string();
                // Yedek bilgi Windows'un kurulum dosyasını gösterir; öteki sistemlerde işe yaramaz
                if !is_supported_ext(&filename_from_url(&field("downloadUrl"))) {
                    return Err("Could not reach the update server".into());
                }
                UpdateInfo {
                    latest: field("version"),
                    download_url: field("downloadUrl"),
                    sha256: Some(field("sha256").to_lowercase()).filter(|h| is_hash(h)).or_else(|| hash_in_notes(&field("notes"))),
                    notes: field("notes"),
                    available: false,
                }
            }
        };
        Ok(UpdateInfo { available: compare_versions(&info.latest, crate::VERSION) == Ordering::Greater, ..info })
    }

    async fn check_github(&self) -> Result<UpdateInfo, String> {
        let data: Value = serde_json::from_str(&self.fetch_text(RELEASES, 8).await?).map_err(|e| e.to_string())?;
        let notes = data["body"].as_str().unwrap_or("").to_string();
        let assets: Vec<(&str, &str)> = data["assets"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|a| Some((a["name"].as_str()?, a["browser_download_url"].as_str()?)))
            .collect();
        let installer = pick_asset(&assets);
        // Önce dosyanın kendi adıyla yazılmış özeti: her sistemin SHA256SUMS dosyası ayrıdır
        let mut sha256 = None;
        if let Some((name, _)) = installer {
            for (_, url) in assets.iter().filter(|(n, u)| n.to_uppercase().starts_with("SHA256SUMS") && is_update_source(u)) {
                if let Some(found) = self.fetch_text(url, 5).await.ok().and_then(|t| hash_in_sums(&t, name)) {
                    sha256 = Some(found);
                    break;
                }
            }
            sha256 = sha256.or_else(|| hash_for(&notes, name));
        }
        Ok(UpdateInfo {
            latest: data["tag_name"].as_str().unwrap_or("").trim_start_matches('v').into(),
            available: false,
            download_url: installer.map(|(_, url)| url.to_string()).unwrap_or_default(),
            notes,
            sha256,
        })
    }

    fn set_update(&self, state: UpdateState) {
        *self.update.state.lock() = state;
        self.changed();
    }

    /// İndirir, doğrular ve kurulumu başlatır.
    pub async fn install_update(self: &Arc<Self>, info: &UpdateInfo) {
        {
            let mut state = self.update.state.lock();
            if matches!(*state, UpdateState::Downloading(_) | UpdateState::Installing) {
                return;
            }
            *state = UpdateState::Downloading(0);
        }
        self.changed();
        let result = async {
            let file = self.fetch_update(&info.download_url, info.sha256.as_deref().unwrap_or("")).await?;
            self.set_update(UpdateState::Installing);
            #[cfg(windows)]
            {
                // Sessiz kurulum; bitince uygulama yeniden açılır
                let mut command = std::process::Command::new(&file);
                command.args(["/S", "--force-run"]);
                use std::os::windows::process::CommandExt;
                command.creation_flags(0x0000_0008 | 0x0000_0200); // DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP
                command.spawn().map_err(|e| format!("Installer could not be started: {}", io_text(&e)))?;
                Ok::<bool, String>(true)
            }
            #[cfg(target_os = "macos")]
            {
                std::process::Command::new("open")
                    .arg(&file)
                    .spawn()
                    .map_err(|e| format!("Installer could not be opened: {}", io_text(&e)))?;
                Ok::<bool, String>(false)
            }
            #[cfg(all(unix, not(target_os = "macos")))]
            {
                let is_appimage = file.to_string_lossy().to_lowercase().ends_with(".appimage");
                if is_appimage {
                    use std::os::unix::fs::PermissionsExt;
                    if let Ok(meta) = std::fs::metadata(&file) {
                        let mut perms = meta.permissions();
                        perms.set_mode(0o755);
                        let _ = std::fs::set_permissions(&file, perms);
                    }
                }
                let target = if is_appimage {
                    file.parent().unwrap_or(&file)
                } else {
                    file.as_path()
                };
                std::process::Command::new("xdg-open")
                    .arg(target)
                    .spawn()
                    .map_err(|e| format!("Installer could not be opened: {}", io_text(&e)))?;
                Ok::<bool, String>(false)
            }
        }
        .await;
        match result {
            Ok(true) => {
                tokio::time::sleep(Duration::from_millis(800)).await;
                self.emit(AppEvent::QuitForUpdate);
            }
            Ok(false) => {
                self.set_update(UpdateState::Idle);
            }
            Err(e) => {
                log::error!("güncelleme: {e}");
                self.set_update(UpdateState::Failed(e));
            }
        }
    }

    pub async fn fetch_update(&self, url: &str, sha256: &str) -> Result<PathBuf, String> {
        if !is_update_source(url) {
            return Err("Update source is not allowed".into());
        }
        if !is_hash(sha256) {
            return Err("SHA-256 checksum is missing or invalid; refusing to download an unverified installer.".into());
        }
        let dir = self.store.data_dir.join("updates");
        std::fs::create_dir_all(&dir).map_err(|e| io_text(&e))?;
        let name = safe_name(&filename_from_url(url), FALLBACK_NAME);
        let name = if is_supported_ext(&name) { name } else { FALLBACK_NAME.into() };
        let file = dir.join(name);
        let check = |file: PathBuf| {
            let sha256 = sha256.to_string();
            async move { tokio::task::spawn_blocking(move || verify(&file, &sha256)).await.unwrap_or(false) }
        };
        if check(file.clone()).await {
            return Ok(file); // önceki denemede inmiş
        }
        // Eski kurulum dosyaları birikmesin
        for old in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
            let _ = std::fs::remove_file(old.path());
        }

        let part = crate::engine::with_suffix(&file, ".part");
        let timeout = Duration::from_secs(30);
        let headers = [("User-Agent".to_string(), format!("DeepNode/{}", crate::VERSION))].into();
        let (mut response, _) = self.http.request(&self.store, Method::GET, url, &headers, timeout).await?;
        if !response.status().is_success() {
            return Err(format!("HTTP {}", response.status().as_u16()));
        }
        let size = response.content_length().unwrap_or(0);
        let mut out = tokio::fs::File::create(&part).await.map_err(|e| io_text(&e))?;
        let mut got = 0u64;
        let mut shown = 0;
        while let Some(chunk) =
            tokio::time::timeout(timeout, response.chunk()).await.map_err(|_| crate::http::timeout_text(timeout))?.map_err(|e| request_text(&e))?
        {
            out.write_all(&chunk).await.map_err(|e| io_text(&e))?;
            got += chunk.len() as u64;
            let percent = (got * 100).checked_div(size).unwrap_or(0) as i64;
            if percent != shown {
                shown = percent;
                self.set_update(UpdateState::Downloading(percent));
            }
        }
        out.flush().await.map_err(|e| io_text(&e))?;
        drop(out);
        if !check(part.clone()).await {
            let _ = std::fs::remove_file(&part);
            return Err("Installer checksum or verification failed".into());
        }
        std::fs::rename(&part, &file).map_err(|e| io_text(&e))?;
        Ok(file)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 2.1.0'ın notlarında yalnız Windows'un özeti vardı; Mac ve Linux onu kendininki sanıyordu.
    #[test]
    fn notes_hash_belongs_to_the_named_file() {
        let (exe, dmg) = ("a".repeat(64), "b".repeat(64));
        let notes = format!("Yenilikler\n\nsha256: {exe}  DeepNode Download Manager Setup 2.1.0.exe\n");
        assert_eq!(hash_named(&notes, "DeepNode.Download.Manager.Setup.2.1.0.exe"), Some(exe.clone()));
        assert_eq!(hash_named(&notes, "DeepNode-Download-Manager-2.1.0-macos-arm64.dmg"), None);
        let both = format!("{notes}{dmg}  DeepNode-Download-Manager-2.1.0-macos-arm64.dmg");
        assert_eq!(hash_named(&both, "DeepNode-Download-Manager-2.1.0-macos-arm64.dmg"), Some(dmg));
        assert_eq!(hash_for(&format!("SHA-256: {exe}"), "x.exe").is_some(), cfg!(windows));
    }

    #[test]
    fn versions_and_hashes() {
        assert_eq!(compare_versions("v1.10.0", "1.9.9"), Ordering::Greater);
        assert_eq!(compare_versions("1.3.6-beta.1", "1.3.6"), Ordering::Equal);
        let hash = "a".repeat(64);
        assert_eq!(hash_in_notes(&format!("SHA-256: {hash}")).as_deref(), Some(hash.as_str()));
        let sums = format!("{}  Baska.exe\n{hash}  DeepNode Download Manager Setup 1.7.1.exe\n", "b".repeat(64));
        assert_eq!(hash_in_sums(&sums, "DeepNode.Download.Manager.Setup.1.7.1.exe").as_deref(), Some(hash.as_str()));
        assert_eq!(hash_in_sums(&sums, "Yok.exe"), None);
        let cross_sums = format!(
            "{hash}  DeepNode-Download-Manager-2.1.0-macos-arm64.dmg\n{}  DeepNode-Download-Manager-2.1.0-linux-x86_64.AppImage\n",
            "c".repeat(64)
        );
        assert_eq!(
            hash_in_sums(&cross_sums, "DeepNode-Download-Manager-2.1.0-macos-arm64.dmg").as_deref(),
            Some(hash.as_str())
        );
        assert_eq!(
            hash_in_notes(&format!("{hash}  DeepNode-Download-Manager-2.1.0-linux-x86_64.AppImage")).as_deref(),
            Some(hash.as_str())
        );
        assert_eq!(
            hash_in_notes(&format!("{hash}  DeepNode-Download-Manager-2.1.0-macos-arm64.dmg")).as_deref(),
            Some(hash.as_str())
        );
        assert_eq!(
            hash_in_notes(&format!("{hash}  deepnode-download-manager_2.1.0_amd64.deb")).as_deref(),
            Some(hash.as_str())
        );
        assert!(pick_asset(&[("app.exe", "https://github.com/a/app.exe"), ("app.dmg", "https://github.com/a/app.dmg"), ("app.AppImage", "https://github.com/a/app.AppImage")]).is_some());
    }

    #[test]
    fn verification_fails_closed() {
        let file = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(file.path(), "abc").unwrap();
        assert!(verify(file.path(), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"));
        assert!(!verify(file.path(), "") && !verify(file.path(), &"0".repeat(64)));
    }
}
