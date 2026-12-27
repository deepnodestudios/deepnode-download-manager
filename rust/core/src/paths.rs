//! Dosya adı ve yol güvenliği.
//!
//! İndirilecek dosyanın adı üç dış kaynaktan gelebilir: sunucunun `Content-Disposition` başlığı,
//! tarayıcı eklentisi, kullanıcının "Yeniden Adlandır" girdisi. Üçü de yol bileşeni ("../", "C:\")
//! taşıyabildiğinden adlar tek noktadan temizlenir. Türkçe ve diğer Unicode karakterler korunur.

use std::path::{Component, Path, PathBuf};
use std::sync::LazyLock;

use percent_encoding::percent_decode_str;
use regex::Regex;
use url::Url;

/// Windows'ta uzantıyla bile dosya adı olarak kullanılamayan aygıt adları
static RESERVED: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^(con|prn|aux|nul|com[0-9]|lpt[0-9])(\.|$)").unwrap());
static PARAM: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"(?:^|;)\s*([\w!#$%&'*+.^`|~-]+)\s*=\s*("(?:[^"\\]|\\.)*"|[^;]*)"#).unwrap());
static EXTENDED: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"^"?([\w!#$%&+^`{}~.-]+)'[^']*'(.*?)"?$"#).unwrap());

const MAX_NAME: usize = 180; // uzantı payı + uzun yol riskine karşı emniyet payı

/// Noktasıyla birlikte uzantı; yoksa boş.
pub fn extname(name: &str) -> &str {
    let base = name.rsplit(['/', '\\']).next().unwrap_or(name);
    match base.rfind('.') {
        Some(i) if i > 0 => &base[i..],
        _ => "",
    }
}

fn utf16_prefix(text: &str, max: usize) -> &str {
    let mut used = 0;
    for (i, c) in text.char_indices() {
        used += c.len_utf16();
        if used > max {
            return &text[..i];
        }
    }
    text
}

/// Bir dosya adını tek bir yol bileşenine indirger: "../../evil.exe" -> "evil.exe"
pub fn safe_name(raw: &str, fallback: &str) -> String {
    let last = raw.trim().rsplit(['/', '\\']).next().unwrap_or("");
    let clean: String =
        last.chars().map(|c| if c < ' ' || r#"<>:"|?*"#.contains(c) { '_' } else { c }).collect();
    // Baştaki noktalar gizli dosya üretir; sondakileri Windows sessizce kırpar
    let edge = |c: char| c == '.' || c.is_whitespace();
    let mut name = clean.trim_matches(edge).to_string();
    if name.is_empty() {
        return fallback.to_string();
    }
    if RESERVED.is_match(&name) {
        name.insert(0, '_');
    }
    if name.encode_utf16().count() > MAX_NAME {
        let ext = utf16_prefix(extname(&name), 12).to_string();
        name = format!("{}{ext}", utf16_prefix(&name, MAX_NAME - ext.encode_utf16().count()));
    }
    name
}

fn latin1(bytes: &[u8]) -> String {
    bytes.iter().map(|&b| b as char).collect()
}

fn decode_uri(text: &str) -> Option<String> {
    // JS'teki decodeURIComponent gibi: bozuk dizide hiç çözme
    let bytes = text.as_bytes();
    for (i, _) in text.match_indices('%') {
        if !bytes.get(i + 1..i + 3).is_some_and(|h| h.iter().all(u8::is_ascii_hexdigit)) {
            return None;
        }
    }
    percent_decode_str(text).decode_utf8().ok().map(|s| s.into_owned())
}

/// `Content-Disposition` başlığından dosya adı (RFC 6266 / 5987). Sunucuların çoğu Türkçe adı ham
/// UTF-8 gönderir; başlık bayt olarak alınır.
pub fn filename_from_content_disposition(header: &[u8]) -> String {
    let header = latin1(header);
    let mut plain = None;
    let mut extended = None;
    for m in PARAM.captures_iter(&header) {
        let value = m[2].trim().to_string();
        match m[1].to_lowercase().as_str() {
            "filename" => plain = plain.or(Some(value)),
            "filename*" => extended = extended.or(Some(value)),
            _ => {}
        }
    }
    if let Some(m) = extended.as_deref().and_then(|v| EXTENDED.captures(v)) {
        let bytes: Vec<u8> = percent_decode_str(&m[2]).collect();
        let name = encoding_rs::Encoding::for_label(m[1].as_bytes())
            .and_then(|e| e.decode_without_bom_handling_and_without_replacement(&bytes).map(|s| s.trim().to_string()));
        if let Some(name) = name.filter(|n| !n.is_empty()) {
            return name;
        }
    }
    let mut name = plain.unwrap_or_default();
    if name.len() > 1 && name.starts_with('"') && name.ends_with('"') {
        name = name[1..name.len() - 1].replace("\\\"", "\"").replace("\\\\", "\\");
    }
    let name = name.strip_prefix('"').unwrap_or(&name);
    let name = name.strip_suffix('"').unwrap_or(name);
    let bytes: Vec<u8> = name.chars().map(|c| c as u8).collect();
    let name = String::from_utf8(bytes).unwrap_or_else(|_| name.to_string()); // gerçekten latin1 olabilir
    decode_uri(&name).unwrap_or(name).trim().to_string()
}

/// Adresin son yol parçası, %-kodları çözülmüş ("My%20File.zip" -> "My File.zip").
pub fn filename_from_url(raw: &str) -> String {
    let Ok(url) = Url::parse(raw) else { return String::new() };
    let segment = url.path().trim_end_matches('/').rsplit('/').next().unwrap_or("");
    decode_uri(segment).unwrap_or_else(|| segment.to_string())
}

/// `.` ve `..` çözülmüş, karşılaştırmaya uygun yol (diske bakmaz).
pub fn normalize(path: &Path) -> PathBuf {
    let absolute = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let mut out = PathBuf::new();
    for part in absolute.components() {
        match part {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            other => out.push(other),
        }
    }
    out
}

/// Windows ve macOS yolları büyük/küçük harf ayırt etmez; Linux ayırt eder.
pub fn same_path(a: &Path, b: &Path) -> bool {
    #[cfg(any(windows, target_os = "macos"))]
    {
        normalize(a).to_string_lossy().to_lowercase() == normalize(b).to_string_lossy().to_lowercase()
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        normalize(a) == normalize(b)
    }
}

pub fn is_inside(dir: &Path, target: &Path) -> bool {
    normalize(target).starts_with(normalize(dir))
}

/// "ad.zip" -> "ad (1).zip", "ad (2).zip" …; `taken` false dediği ilk aday.
pub fn numbered_name(name: &str, taken: impl Fn(&str) -> bool) -> String {
    if name.is_empty() || !taken(name) {
        return name.to_string();
    }
    let (base, ext) = match name.rfind('.') {
        Some(i) if i > 0 => name.split_at(i),
        _ => (name, ""),
    };
    (1..1000)
        .map(|i| format!("{base} ({i}){ext}"))
        .find(|n| !taken(n))
        .unwrap_or_else(|| format!("{base} ({}){ext}", crate::now_ms()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn content_disposition() {
        for (header, want) in [
            ("attachment; filename=\"Türkiye raporu ışık.pdf\"", "Türkiye raporu ışık.pdf"),
            ("attachment; filename=\"It's a test.pdf\"", "It's a test.pdf"),
            ("attachment; filename=\"a;b (1).zip\"", "a;b (1).zip"),
            ("attachment; filename=\"fallback.zip\"; filename*=UTF-8''%C3%A7al%C4%B1%C5%9Fma.zip", "çalışma.zip"),
            ("attachment; filename*=iso-8859-1'en'%A3%20rates.txt", "£ rates.txt"),
            ("attachment; filename=duz.zip", "duz.zip"),
            ("inline; filename=\"50% off.zip\"", "50% off.zip"),
            ("attachment; filename=\"tirnakli \\\"ad\\\".zip\"", "tirnakli \"ad\".zip"),
            ("attachment", ""),
        ] {
            assert_eq!(filename_from_content_disposition(header.as_bytes()), want, "{header}");
        }
    }

    #[test]
    fn names() {
        assert_eq!(filename_from_url("https://x.test/a/My%20File%20%C3%A7.zip?x=1"), "My File ç.zip");
        for (raw, want) in [
            ("../../evil.exe", "evil.exe"),
            (r"C:\Windows\x.dll", "x.dll"),
            ("  ..gizli. ", "gizli"),
            ("a<b>:c?.txt", "a_b__c_.txt"),
            ("con.txt", "_con.txt"),
            ("..", "yedek"),
            ("", "yedek"),
            ("Özgeçmiş ğüşiöç.pdf", "Özgeçmiş ğüşiöç.pdf"),
        ] {
            assert_eq!(safe_name(raw, "yedek"), want, "{raw}");
        }
        let long = safe_name(&format!("{}.mp4", "ş".repeat(400)), "x");
        assert!(long.ends_with(".mp4") && long.encode_utf16().count() == 180);
        assert_eq!(numbered_name("a.zip", |n| n == "a.zip" || n == "a (1).zip"), "a (2).zip");
    }

    #[test]
    fn inside() {
        #[cfg(windows)]
        {
            assert!(is_inside(Path::new(r"C:\a"), Path::new(r"C:\a\b.exe")));
            assert!(!is_inside(Path::new(r"C:\a"), Path::new(r"C:\a\..\b.exe")));
            assert!(!is_inside(Path::new(r"C:\a"), Path::new(r"C:\ab\c.exe")));
        }
        #[cfg(not(windows))]
        {
            assert!(is_inside(Path::new("/a"), Path::new("/a/b.exe")));
            assert!(!is_inside(Path::new("/a"), Path::new("/a/../b.exe")));
            assert!(!is_inside(Path::new("/a"), Path::new("/ab/c.exe")));
        }
    }
}
