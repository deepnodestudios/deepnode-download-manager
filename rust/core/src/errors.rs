//! İndirme hatasının türü. İki motorun (kendi motorumuz + yt-dlp) serbest metinli hata
//! mesajlarından tek yerde çıkarılır; hem otomatik yeniden deneme kararı hem de arayüzdeki
//! anlaşılır açıklama bunu kullanır.

use std::sync::LazyLock;

use regex::Regex;

static KINDS: LazyLock<Vec<(&str, Regex)>> = LazyLock::new(|| {
    let network = [
        "ECONNRESET", "ECONNREFUSED", "ECONNABORTED", "ETIMEDOUT", "ENOTFOUND", "EAI_AGAIN", "ENETUNREACH", "ENETDOWN",
        "EHOSTUNREACH", "EPIPE", "socket hang up", "socket disconnected", "Connection lost", "Connection closed early",
        r"s no response\)", "timed out", "getaddrinfo", "Failed to resolve", "Temporary failure in name resolution",
        "Network is unreachable", "Network error", "connection (was )?(reset|aborted|refused)", "Remote end closed",
        "Download stalled", r"WinError 100\d\d",
    ]
    .join("|");
    [
        // Video siteleri (yt-dlp): beklemekle düzelmez, kullanıcının bilmesi gereken farklıdır
        ("login", r"sign in to confirm|sign in if|private video|login required|log ?in to|members.only|requires authentication|age.restricted"),
        ("unavailable", r"video (is )?(unavailable|not available)|has been removed|no longer available|not available in your country|geo.?restrict|live event will begin|premieres in"),
        ("unsupported", r"unsupported url|no video formats found|requested format is not available|drm"),
        ("rate", r"(status code|HTTP Error) 429|too many requests"),
        ("server", r"(status code|HTTP Error) (408|5\d\d)"),
        // Türkçe metin: eski sürümlerin kayıtlarında kalan mesaj
        ("expired", r"Link expired|Bağlantı süresi doldu|(status code|HTTP Error) (401|403|404|410)"),
        ("disk", "ENOSPC|No space left"),
        ("permission", "EACCES|EPERM|Permission denied|Access is denied"),
        ("network", network.as_str()),
    ]
    .into_iter()
    .map(|(kind, re)| (kind, Regex::new(&format!("(?i){re}")).expect("sabit desen")))
    .collect()
});

pub fn classify(message: &str) -> Option<&'static str> {
    KINDS.iter().find(|(_, re)| re.is_match(message)).map(|(kind, _)| *kind)
}

/// Disk hatalarını sınıflandırıcının ve eski kayıtların tanıdığı kodlarla yazar.
pub fn io_text(err: &std::io::Error) -> String {
    use std::io::ErrorKind::*;
    let code = match (err.raw_os_error(), err.kind()) {
        (Some(112 | 39), _) | (_, StorageFull) => "ENOSPC: ",
        (Some(5), _) | (_, PermissionDenied) => "EACCES: ",
        _ => "",
    };
    format!("{code}{err}")
}

/// Ağ hatasının nedenini zincirin en içinden çıkarır.
pub fn request_text(err: &reqwest::Error) -> String {
    use std::io::ErrorKind::*;
    let mut parts: Vec<String> = vec![];
    let mut source: Option<&(dyn std::error::Error + 'static)> = std::error::Error::source(err);
    while let Some(e) = source {
        if let Some(io) = e.downcast_ref::<std::io::Error>() {
            let code = match io.kind() {
                ConnectionRefused => Some("ECONNREFUSED"),
                ConnectionReset => Some("ECONNRESET"),
                ConnectionAborted => Some("ECONNABORTED"),
                TimedOut => Some("ETIMEDOUT"),
                HostUnreachable => Some("EHOSTUNREACH"),
                NetworkUnreachable => Some("ENETUNREACH"),
                BrokenPipe => Some("EPIPE"),
                _ => None,
            };
            if let Some(code) = code {
                return format!("Network error: {code}");
            }
        }
        let text = e.to_string();
        if !parts.contains(&text) {
            parts.push(text);
        }
        source = e.source();
    }
    let detail = parts.join(": ");
    let lower = detail.to_lowercase();
    if lower.contains("dns error") {
        return "Network error: getaddrinfo ENOTFOUND".into();
    }
    // Sertifika sorunu beklemekle düzelmez: "ağ hatası" sayılıp tekrar tekrar denenmesin
    if lower.contains("certificate") {
        return format!("TLS certificate problem: {detail}");
    }
    if err.is_builder() {
        return format!("Invalid request: {detail}");
    }
    format!("Network error: {}", if detail.is_empty() { "connection failed" } else { &detail })
}

#[cfg(test)]
mod tests {
    use super::classify;

    #[test]
    fn kinds() {
        for (text, kind) in [
            ("Server responded with status code 429", Some("rate")),
            ("ERROR: HTTP Error 503: Service Unavailable", Some("server")),
            ("Server responded with status code 404", Some("expired")),
            ("Link expired (404/403)", Some("expired")),
            ("ENOSPC: no space", Some("disk")),
            ("EACCES: denied", Some("permission")),
            ("Timeout (30s no response)", Some("network")),
            ("Connection closed early (incomplete data)", Some("network")),
            ("[youtube] x: Sign in to confirm you’re not a bot. Use --cookies", Some("login")),
            ("[youtube] x: Private video. Sign in if you've been granted access", Some("login")),
            ("[youtube] x: Video unavailable", Some("unavailable")),
            ("Unsupported URL: https://x", Some("unsupported")),
            ("Merged size mismatch (1/2)", None),
        ] {
            assert_eq!(classify(text), kind, "{text}");
        }
    }
}
