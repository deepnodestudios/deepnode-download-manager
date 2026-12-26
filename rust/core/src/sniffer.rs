//! Bir web sayfasındaki (istenirse alt sayfalarındaki) indirilebilir bağlantıları toplar.

use std::collections::{HashSet, VecDeque};
use std::sync::LazyLock;
use std::time::Duration;

use regex::Regex;
use reqwest::Method;
use serde::{Deserialize, Serialize};
use url::Url;

use crate::errors::request_text;
use crate::paths::{extname, filename_from_url};
use crate::queue::Core;
use crate::storage::category_for;

pub const FILE_TYPES: [(&str, &[&str]); 6] = [
    ("video", &[".mp4", ".mkv", ".avi", ".mov", ".webm", ".flv", ".m4v", ".m3u8", ".mpd", ".ts"]),
    ("audio", &[".mp3", ".wav", ".flac", ".m4a", ".aac", ".ogg"]),
    ("image", &[".jpg", ".jpeg", ".png", ".gif", ".webp", ".svg"]),
    ("document", &[".pdf", ".docx", ".xlsx", ".pptx", ".epub", ".csv", ".tsv", ".txt"]),
    ("archive", &[".zip", ".rar", ".7z", ".tar", ".gz", ".iso"]),
    ("program", &[".exe", ".msi", ".apk", ".dmg"]),
];
const MAX_PAGE: usize = 8 * 1024 * 1024;
const BROWSER: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/120.0.0.0 Safari/537.36";

static ATTRIBUTE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"(?i)(?:href|src|source|data-src)\s*=\s*["']([^"']+)["']"#).unwrap());
static BARE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)https?://[^\s"'<>()]+\.(?:mp4|mkv|avi|mp3|wav|flac|zip|rar|7z|pdf|docx|xlsx|csv|tsv|txt|exe|msi|iso|apk|jpg|png|webm|m3u8|mpd|ts)"#).unwrap()
});

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Options {
    /// 0..=3: kaç kat alt sayfaya inilsin
    pub depth: usize,
    pub same_domain_only: bool,
    /// `FILE_TYPES` anahtarları; boşsa hepsi
    pub file_types: Vec<String>,
    pub max_pages: usize,
}

impl Default for Options {
    fn default() -> Self {
        Self { depth: 0, same_domain_only: true, file_types: vec![], max_pages: 40 }
    }
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Link {
    pub url: String,
    pub filename: String,
    pub file_type: &'static str,
    pub category: &'static str,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Found {
    pub links: Vec<Link>,
    pub pages_scanned: usize,
}

fn type_of(ext: &str) -> Option<&'static str> {
    FILE_TYPES.iter().find(|(_, list)| list.contains(&ext)).map(|(name, _)| *name)
}

fn unescape(text: &str) -> String {
    text.replace("&amp;", "&").replace("&#38;", "&")
}

fn links_in(html: &str, base: &Url) -> Vec<Url> {
    let attributes = ATTRIBUTE.captures_iter(html).filter_map(|m| base.join(&unescape(&m[1])).ok());
    let bare = BARE.find_iter(html).filter_map(|m| Url::parse(&unescape(m.as_str())).ok());
    let mut seen = HashSet::new();
    attributes.chain(bare).filter(|u| matches!(u.scheme(), "http" | "https") && seen.insert(u.to_string())).collect()
}

impl Core {
    pub async fn sniff(&self, page: &str, options: &Options) -> Result<Found, String> {
        let start = Url::parse(page.trim()).map_err(|_| "Invalid page URL")?;
        let root = start.host_str().ok_or("Invalid page URL")?.to_lowercase();
        let inside = |u: &Url| u.host_str().map(str::to_lowercase).is_some_and(|h| h == root || h.ends_with(&format!(".{root}")));
        let wanted = |kind: &str| options.file_types.is_empty() || options.file_types.iter().any(|t| t == kind);

        let mut queue = VecDeque::from([(start, 0)]);
        let mut visited = HashSet::new();
        let mut found = Found { links: vec![], pages_scanned: 0 };
        let mut known = HashSet::new();
        let mut first_error = None;
        while let Some((url, level)) = queue.pop_front() {
            if found.pages_scanned >= options.max_pages.clamp(1, 100) || visited.len() > 300 {
                break;
            }
            if !visited.insert(url.to_string()) {
                continue;
            }
            let (html, base) = match self.page(&url).await {
                Ok(page) => page,
                Err(e) => {
                    first_error.get_or_insert(e); // tek sayfa hatası taramayı bozmasın
                    continue;
                }
            };
            found.pages_scanned += 1;
            if options.same_domain_only && !inside(&base) {
                continue; // başka siteye yönlendirildi
            }
            for link in links_in(&html, &base) {
                let ext = extname(link.path()).to_lowercase();
                if let Some(kind) = type_of(&ext) {
                    if wanted(kind) && known.insert(link.to_string()) {
                        let filename = filename_from_url(link.as_str());
                        found.links.push(Link { category: category_for(&filename, ""), filename, file_type: kind, url: link.into() });
                    }
                } else if level < options.depth.min(3)
                    && (!options.same_domain_only || inside(&link))
                    && ["", ".html", ".htm", ".php", ".asp", ".aspx", ".jsp"].contains(&ext.as_str())
                {
                    queue.push_back((link, level + 1));
                }
            }
        }
        match first_error {
            Some(e) if found.links.is_empty() => Err(format!("Could not scan page: {e}")),
            _ => Ok(found),
        }
    }

    async fn page(&self, url: &Url) -> Result<(String, Url), String> {
        let timeout = Duration::from_secs(12);
        let headers = [("User-Agent".to_string(), BROWSER.to_string())].into();
        let (mut response, last) = self.http.request(&self.store, Method::GET, url.as_str(), &headers, timeout).await?;
        if !response.status().is_success() {
            return Err(format!("status code {}", response.status().as_u16()));
        }
        let mut body = vec![];
        while let Some(chunk) = tokio::time::timeout(timeout, response.chunk()).await.map_err(|_| "timed out")?.map_err(|e| request_text(&e))? {
            body.extend_from_slice(&chunk);
            if body.len() > MAX_PAGE {
                return Err("page is too large".into());
            }
        }
        Ok((String::from_utf8_lossy(&body).into_owned(), Url::parse(&last).map_err(|e| e.to_string())?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_links() {
        let html = r#"<a href="/a/film.mp4?x=1&amp;y=2">x</a><img src='logo.png'><script>var u="https://cdn.t/v/b.m3u8"</script><a href="mailto:a@b">"#;
        let links: Vec<String> = links_in(html, &Url::parse("https://s.t/p/").unwrap()).into_iter().map(String::from).collect();
        assert_eq!(links, ["https://s.t/a/film.mp4?x=1&y=2", "https://s.t/p/logo.png", "https://cdn.t/v/b.m3u8"]);
    }
}
