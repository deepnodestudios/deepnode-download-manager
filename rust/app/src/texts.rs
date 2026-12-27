//! Arayüz dilleri: `lang/*.json`.

use std::collections::HashMap;
use std::sync::LazyLock;

/// (kod, dilin kendi adı)
pub const LANGUAGES: [(&str, &str); 14] = [
    ("tr", "Türkçe"),
    ("en", "English"),
    ("es", "Español"),
    ("pt-BR", "Português (Brasil)"),
    ("ru", "Русский"),
    ("de", "Deutsch"),
    ("fr", "Français"),
    ("zh-CN", "简体中文"),
    ("ar", "العربية"),
    ("hi", "हिन्दी"),
    ("id", "Bahasa Indonesia"),
    ("vi", "Tiếng Việt"),
    ("ja", "日本語"),
    ("ko", "한국어"),
];

macro_rules! dictionaries {
    ($($code:literal),*) => { [$(($code, include_str!(concat!("../lang/", $code, ".json")))),*] };
}

/// Düz metin ya da sayıya göre değişen biçimler: {"one": "{n} file", "other": "{n} files"}
#[derive(serde::Deserialize)]
#[serde(untagged)]
enum Text {
    Plain(String),
    Forms(HashMap<String, String>),
}

type Dictionary = HashMap<String, Text>;
static TEXTS: LazyLock<HashMap<&'static str, Dictionary>> = LazyLock::new(|| {
    dictionaries!["tr", "en", "es", "pt-BR", "ru", "de", "fr", "zh-CN", "ar", "hi", "id", "vi", "ja", "ko"]
        .into_iter()
        .map(|(code, text)| (code, serde_json::from_str(text).unwrap_or_else(|e| panic!("{code}.json: {e}"))))
        .collect()
});

fn find(lang: &str, key: &str) -> Option<&'static Text> {
    TEXTS.get(lang).and_then(|d| d.get(key)).or_else(|| TEXTS["en"].get(key))
}

pub fn tr(lang: &str, key: &str) -> String {
    match find(lang, key) {
        Some(Text::Plain(text)) => text.clone(),
        Some(Text::Forms(forms)) => forms["other"].clone(),
        None => key.into(),
    }
}

/// Dilin bu sayı için kullandığı çoğul biçimi (Unicode CLDR kuralları, tam sayılar).
fn plural(lang: &str, n: u64) -> &'static str {
    let (last, two) = (n % 10, n % 100);
    match lang {
        "ru" if last == 1 && two != 11 => "one",
        "ru" if (2..=4).contains(&last) && !(12..=14).contains(&two) => "few",
        "ru" => "many",
        "ar" => match (n, two) {
            (0, _) => "zero",
            (1, _) => "one",
            (2, _) => "two",
            (_, 3..=10) => "few",
            (_, 11..) => "many",
            _ => "other",
        },
        "fr" | "pt-BR" | "hi" if n <= 1 => "one",
        "tr" | "en" | "de" | "es" if n == 1 => "one",
        _ => "other",
    }
}

/// Sayılı metin: "3 indirme", "3 загрузки".
pub fn count(lang: &str, key: &str, n: i64) -> String {
    let text = match find(lang, key) {
        Some(Text::Forms(forms)) => forms.get(plural(lang, n.unsigned_abs())).unwrap_or(&forms["other"]).clone(),
        _ => tr(lang, key),
    };
    text.replace("{n}", &n.to_string())
}

/// Metindeki `{ad}` yerlerini doldurur.
pub fn fill(lang: &str, key: &str, values: &[(&str, &str)]) -> String {
    values.iter().fold(tr(lang, key), |text, (name, value)| text.replace(&format!("{{{name}}}"), value))
}

/// Metindeki tek yeri, adı ne olursa olsun, doldurur.
pub fn fill_one(lang: &str, key: &str, value: &str) -> String {
    let text = tr(lang, key);
    match (text.find('{'), text.find('}')) {
        (Some(a), Some(b)) if a < b => format!("{}{value}{}", &text[..a], &text[b + 1..]),
        _ => format!("{text} {value}"),
    }
}

/// "auto" Windows'un dilini izler; desteklenmiyorsa İngilizce.
pub fn resolve(preference: &str, system: &str) -> &'static str {
    let find = |wanted: &str| LANGUAGES.iter().map(|(c, _)| *c).find(|c| c.eq_ignore_ascii_case(wanted));
    if let Some(code) = find(preference) {
        return code;
    }
    let base = system.split('-').next().unwrap_or("");
    let family = || LANGUAGES.iter().map(|(c, _)| *c).find(|c| c.split('-').next().is_some_and(|b| b.eq_ignore_ascii_case(base)));
    find(system).or_else(family).unwrap_or("en")
}

pub fn font(lang: &str) -> &'static str {
    #[cfg(windows)]
    {
        match lang {
            "ja" => "Yu Gothic UI",
            "ko" => "Malgun Gothic",
            "zh-CN" => "Microsoft YaHei UI",
            "hi" => "Nirmala UI",
            "ar" => "Segoe UI",
            _ if modern() => "Segoe UI Variable Text",
            _ => "Segoe UI",
        }
    }
    #[cfg(not(windows))]
    {
        let _ = lang;
        ""
    }
}

/// Sabit genişlikli yazı tipi.
pub fn mono_font() -> &'static str {
    #[cfg(windows)]
    {
        "Consolas"
    }
    #[cfg(target_os = "macos")]
    {
        "Menlo"
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        "monospace"
    }
}

/// Büyük başlıkların yazı tipi.
pub fn display_font(lang: &str) -> &'static str {
    #[cfg(windows)]
    {
        match font(lang) {
            "Segoe UI Variable Text" => "Segoe UI Variable Display",
            other => other,
        }
    }
    #[cfg(not(windows))]
    {
        let _ = lang;
        ""
    }
}

/// Windows 11'in yeni yazı tipi.
#[cfg(windows)]
fn modern() -> bool {
    static FOUND: LazyLock<bool> = LazyLock::new(|| {
        let windows = std::env::var_os("windir").unwrap_or_else(|| r"C:\Windows".into());
        std::path::Path::new(&windows).join(r"Fonts\SegUIVar.ttf").exists()
    });
    *FOUND
}

/// Hatanın türü: metinleri `err_<tür>` ve `fix_<tür>`. Tanınmayan hatada boş.
pub fn error_key(message: &str) -> &'static str {
    match message {
        "Existing file is in use" => "locked",
        _ => ddm_core::queue::error_kind(message).unwrap_or(""),
    }
}

/// Kullanıcıya hatanın anlaşılır açıklaması; tanınmayan teknik mesaj aynen kalır.
pub fn error(lang: &str, message: &str) -> String {
    match error_key(message) {
        "" => message.into(),
        kind => tr(lang, &format!("err_{kind}")),
    }
}

/// GitHub sürüm notu iki dillidir ("## What's New" --- "## Yenilikler"): uygun bölüm, işaretsiz.
pub fn release_notes(raw: &str, lang: &str) -> String {
    let raw = raw.replace("\r\n", "\n");
    let sections: Vec<&str> = raw.split("\n---").collect();
    let wanted = if lang == "tr" { "yenilikler" } else { "what's new" };
    let section = sections.iter().find(|s| s.to_lowercase().contains(wanted)).or(sections.first()).copied().unwrap_or("");
    section
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#') && !l.chars().all(|c| c == '-'))
        .map(|l| match l.strip_prefix("- ").or(l.strip_prefix("* ")) {
            Some(point) => format!("•  {}", point.replace("**", "")),
            None => l.replace("**", ""),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// "3,1 MB": birimler ve ondalık işareti dile göre.
pub fn bytes(lang: &str, n: i64) -> String {
    let names = tr(lang, "units");
    let names: Vec<&str> = names.split(' ').collect();
    if n <= 0 {
        return format!("0 {}", names[0]);
    }
    let unit = (n.ilog2() / 10).min(5) as usize;
    let value = n as f64 / 1024f64.powi(unit as i32);
    let digits = if unit == 0 || value >= 100.0 { 0 } else { 1 };
    format!("{} {}", decimal(lang, value, digits), names[unit])
}

/// Sondaki sıfırsız sayı: "3,1", "12".
pub fn decimal(lang: &str, value: f64, digits: usize) -> String {
    let text = format!("{value:.digits$}");
    let text = if digits > 0 { text.trim_end_matches('0').trim_end_matches('.') } else { &text };
    text.replace('.', &tr(lang, "decimal"))
}

pub fn speed(lang: &str, n: i64) -> String {
    fill(lang, "per_second", &[("size", &bytes(lang, n))])
}

/// "2,5" → 2560 KB/sn; boş ya da 0 sınırsız demektir.
pub fn parse_mb(text: &str) -> Option<i64> {
    let text = text.trim().replace(',', ".");
    if text.is_empty() {
        return Some(0);
    }
    let value: f64 = text.parse().ok()?;
    (0.0..=100_000.0).contains(&value).then(|| if value > 0.0 { ((value * 1024.0).round() as i64).max(1) } else { 0 })
}

/// KB/sn → kutuda gösterilecek MB/sn; sınırsızsa boş.
pub fn mb(lang: &str, kbps: i64) -> String {
    if kbps <= 0 { String::new() } else { decimal(lang, kbps as f64 / 1024.0, 2) }
}

/// "45 sn", "4 dk 20 sn", "2 sa 5 dk"
pub fn duration(lang: &str, seconds: i64) -> String {
    let (d, h, m, s) = (seconds / 86400, seconds / 3600 % 24, seconds / 60 % 60, seconds % 60);
    let put = |key: &str, a: i64, b: i64| fill(lang, key, &[("a", &a.to_string()), ("b", &b.to_string())]);
    match seconds {
        ..=0 => String::new(),
        1..60 => put("time_s", s, 0),
        60..600 if s > 0 => put("time_ms", m, s),
        60..3600 => put("time_m", m, 0),
        3600..86400 if m > 0 => put("time_hm", h, m),
        3600..86400 => put("time_h", h, 0),
        _ => put("time_dh", d, h),
    }
}

/// "4 dk kaldı"
pub fn time_left(lang: &str, seconds: i64) -> String {
    match seconds {
        ..=0 => String::new(),
        // Saniyeler durmadan oynamasın
        60..600 => fill(lang, "left", &[("time", &duration(lang, (seconds + 2) / 5 * 5))]),
        _ => fill(lang, "left", &[("time", &duration(lang, seconds))]),
    }
}

/// "Video · youtube.com": boş parçalar atlanır.
pub fn join(parts: &[&str]) -> String {
    parts.iter().filter(|p| !p.is_empty()).copied().collect::<Vec<_>>().join("  ·  ")
}

#[cfg(test)]
mod tests {
    use super::*;

    const SOURCES: [&str; 17] = [
        include_str!("../ui/main.slint"),
        include_str!("../ui/list.slint"),
        include_str!("../ui/details.slint"),
        include_str!("../ui/menu.slint"),
        include_str!("../ui/dialogs.slint"),
        include_str!("../ui/settings.slint"),
        include_str!("../ui/small.slint"),
        include_str!("../ui/widgets.slint"),
        include_str!("view.rs"),
        include_str!("list.rs"),
        include_str!("details.rs"),
        include_str!("menu.rs"),
        include_str!("small.rs"),
        include_str!("main.rs"),
        include_str!("dialogs.rs"),
        include_str!("drop.rs"),
        include_str!("texts.rs"),
    ];

    fn holes(text: &str) -> Vec<String> {
        let mut found: Vec<String> = regex::Regex::new(r"\{\w+\}").unwrap().find_iter(text).map(|m| m.as_str().into()).collect();
        found.sort();
        found.dedup();
        found
    }

    /// Her dilde aynı metinler, aynı boşluklarla; sayılı metinlerde dilin bütün çoğul biçimleri.
    #[test]
    fn every_language_is_complete() {
        let mut problems = vec![];
        for (code, _) in LANGUAGES {
            for key in TEXTS[code].keys().filter(|k| !TEXTS["en"].contains_key(*k)) {
                problems.push(format!("{code}: {key} fazla"));
            }
            for (key, english) in &TEXTS["en"] {
                let Some(text) = TEXTS[code].get(key) else {
                    problems.push(format!("{code}: {key} eksik"));
                    continue;
                };
                let expected = holes(&tr("en", key));
                match text {
                    Text::Plain(text) => {
                        if text.trim().is_empty() && !matches!(english, Text::Plain(e) if e.is_empty()) {
                            problems.push(format!("{code}: {key} boş"));
                        }
                        if holes(text) != expected {
                            problems.push(format!("{code}: {key} boşlukları farklı: {text}"));
                        }
                    }
                    Text::Forms(forms) => {
                        let mut needed: Vec<&str> = (0..=200).map(|n| plural(code, n)).chain(["other"]).collect();
                        needed.sort();
                        needed.dedup();
                        for form in needed {
                            // "1 dosya" yerine "bir dosya" yazılabilir: sayı yalnız genel biçimde zorunlu
                            match forms.get(form) {
                                None => problems.push(format!("{code}: {key} için {form} biçimi eksik")),
                                Some(text) if matches!(form, "zero" | "one" | "two") => {
                                    if holes(text).iter().any(|h| !expected.contains(h)) {
                                        problems.push(format!("{code}: {key}.{form} boşlukları farklı"));
                                    }
                                }
                                Some(text) if holes(text) != expected => problems.push(format!("{code}: {key}.{form} boşlukları farklı")),
                                _ => {}
                            }
                        }
                    }
                }
            }
        }
        assert!(problems.is_empty(), "{}", problems.join("\n"));
    }

    /// Kullanılan her anahtarın metni var mı; kullanılmayan metin kaldı mı?
    #[test]
    fn keys_match_the_sources() {
        let sources = SOURCES.concat();
        let used = regex::Regex::new(r#"(?:T\.[tvn]\(|\.tr\(|\.fill\(|\.count\(|tr\(lang, |fill\(lang, |put\()(?:[\w.() ]+ == ""? \? )?"([a-z]\w+)""#).unwrap();
        let mut missing: Vec<&str> = used.captures_iter(&sources).map(|m| m.get(1).unwrap().as_str()).filter(|k| !k.ends_with('_') && !TEXTS["en"].contains_key(*k)).collect();
        missing.sort();
        missing.dedup();
        assert!(missing.is_empty(), "metni yok: {missing:?}");

        // Sonu değişken anahtarlar: "cat_" + kategori gibi
        let built = ["cat_", "day_", "type_", "err_", "fix_", "st_", "done_", "chip_", "queue_", "col_", "depth_", "when_", "key_", "pri_", "units", "decimal"];
        let mut unused: Vec<&String> = TEXTS["en"].keys().filter(|k| !built.iter().any(|b| k.starts_with(b)) && !sources.contains(&format!("\"{k}\""))).collect();
        unused.sort();
        assert!(unused.is_empty(), "kullanılmıyor: {unused:?}");
    }

    #[test]
    fn languages() {
        assert_eq!(resolve("auto", "pt-PT"), "pt-BR");
        assert_eq!(resolve("auto", "nl-NL"), "en");
        assert_eq!(resolve("ja", "tr-TR"), "ja");
        let forms = |lang: &str, list: &[u64]| list.iter().map(|n| plural(lang, *n)).collect::<Vec<_>>();
        assert_eq!(forms("ru", &[1, 2, 5, 11, 12, 21, 22, 111]), ["one", "few", "many", "many", "many", "one", "few", "many"]);
        assert_eq!(forms("ar", &[0, 1, 2, 3, 10, 11, 99, 100, 103]), ["zero", "one", "two", "few", "few", "many", "many", "other", "few"]);
        assert_eq!(forms("fr", &[0, 1, 2]), ["one", "one", "other"]);
        assert_eq!(forms("ja", &[1, 2]), ["other", "other"]);
    }

    #[test]
    fn numbers() {
        assert_eq!((bytes("en", 0), bytes("en", 1536), bytes("tr", 1536), bytes("en", 150 << 30)), ("0 B".into(), "1.5 KB".into(), "1,5 KB".into(), "150 GB".into()));
        assert_eq!((bytes("fr", 15 << 20), speed("tr", 15 << 20)), ("15 Mo".into(), "15 MB/sn".into()));
        assert_eq!([45, 65, 240, 700, 7500, 7200, 90000].map(|s| duration("tr", s)), ["45 sn", "1 dk 5 sn", "4 dk", "11 dk", "2 sa 5 dk", "2 sa", "1 gün 1 sa"]);
        assert_eq!([parse_mb("2,5"), parse_mb(""), parse_mb("0"), parse_mb("0.0001"), parse_mb("x"), parse_mb("-1")], [Some(2560), Some(0), Some(0), Some(1), None, None]);
        assert_eq!((mb("tr", 2560), mb("tr", 0), mb("en", 100)), ("2,5".into(), String::new(), "0.1".into()));
        assert_eq!(fill_one("tr", "percent", "7"), "%7");
    }

    #[test]
    fn notes() {
        let notes = "## What's New\r\n- **Fast** a\r\n\r\n---\r\n\r\n## Yenilikler\r\n- Hızlı";
        assert_eq!(release_notes(notes, "tr"), "•  Hızlı");
        assert_eq!(release_notes(notes, "de"), "•  Fast a");
    }
}
