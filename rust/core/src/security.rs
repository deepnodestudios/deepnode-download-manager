//! Yerel sunucunun güven sınırı.
//!
//! Sunucu yalnız geri döngüde dinler; yine de ziyaret edilen her web sayfası ona istek
//! gönderebilir. Bu yüzden tarayıcıdan gelen istek yalnız DDM eklentisindense kabul edilir ve
//! `Host` geri döngü olmak zorundadır (DNS yeniden bağlama saldırısı). `Origin` taşımayan istek
//! tarayıcı sayfası değildir: sayfalar çapraz istekte bunu göndermek zorundadır.

use std::sync::LazyLock;

use regex::Regex;
use serde_json::{json, Value};
use url::Url;

use crate::storage::Settings;

static EXTENSION: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^(chrome|moz|edge|safari-web)-extension://[a-z0-9\-]{1,64}/?$").unwrap());

pub fn is_extension(origin: &str) -> bool {
    EXTENSION.is_match(origin)
}

pub fn is_local_host(host: &str, port: u16) -> bool {
    let host = host.trim().to_lowercase();
    let name = host.strip_suffix(&format!(":{port}")).unwrap_or(&host);
    matches!(name, "localhost" | "127.0.0.1" | "[::1]")
}

pub fn is_local_origin(origin: &str, port: u16) -> bool {
    origin.strip_prefix("http://").is_some_and(|h| h.ends_with(&format!(":{port}")) && is_local_host(h, port))
}

/// Eklentinin okuduğu ayarlar. Parolalar ve klasörler hiç gönderilmez.
pub fn settings_for_extension(s: &Settings) -> Value {
    json!({
        "app": "deepnode",
        "captureBypassKey": s.capture_bypass_key,
        "captureEnabled": s.capture_enabled,
        "clipboardWatch": s.clipboard_watch,
        "language": s.language,
        "theme": s.theme,
        "enableFileFiltering": s.enable_file_filtering,
        "capturedExtensions": s.captured_extensions,
        "ignoredExtensions": s.ignored_extensions,
    })
}

/// Güncelleme yalnız projenin kendi yayın kanallarından indirilebilir.
pub fn is_update_source(url: &str) -> bool {
    let Ok(url) = Url::parse(url) else { return false };
    let host = url.host_str().unwrap_or("").to_lowercase();
    url.scheme() == "https"
        && ["github.com", "api.github.com", "objects.githubusercontent.com", "release-assets.githubusercontent.com", "deepnodestudios.net"]
            .iter()
            .any(|h| host == *h || host.ends_with(&format!(".{h}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn origins() {
        assert!(is_extension("chrome-extension://abcdefghijklmnopabcdefghijklmnop") && !is_extension("https://chrome-extension.com"));
        assert!(is_local_host("127.0.0.1:5000", 5000) && is_local_host("[::1]:5000", 5000) && !is_local_host("evil.com:5000", 5000));
        assert!(is_local_origin("http://localhost:5000", 5000) && !is_local_origin("http://localhost:5001", 5000));
        assert!(!is_local_origin("http://localhost.evil.com:5000", 5000));
        assert!(is_update_source("https://github.com/a/b.exe") && !is_update_source("http://github.com/a.exe"));
        assert!(!is_update_source("https://github.com.evil.net/a.exe"));
    }
}
