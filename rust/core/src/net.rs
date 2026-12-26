//! Proxy ve site girişleri. Hem kendi motorumuz hem yt-dlp bunları kullanır.

use base64::Engine;
use percent_encoding::{utf8_percent_encode, NON_ALPHANUMERIC};
use url::Url;

use crate::storage::{Settings, SiteLogin};

/// Ayarlardaki proxy adresi. Şema ve port `proxyHost` içinde de verilebilir
/// ("socks5://127.0.0.1", "[::1]:1080"); şema yoksa http sayılır.
pub fn proxy_url(s: &Settings) -> Option<String> {
    let raw = s.proxy_host.trim();
    if !s.proxy_enabled || raw.is_empty() {
        return None;
    }
    let (scheme, rest) = raw.split_once("://").unwrap_or(("http", raw));
    let mut host = rest.split('/').next().unwrap_or("").to_string();
    let mut port = s.proxy_port;
    // Köşeli parantezsiz IPv6 ("::1") birden çok iki nokta içerir: port ayrıştırmasına girmez
    let split = if host.starts_with('[') { host.rfind("]:").map(|i| i + 1) } else { host.find(':').filter(|_| host.matches(':').count() == 1) };
    if let Some(i) = split {
        if let Ok(p) = host[i + 1..].parse::<u16>() {
            port = p;
            host.truncate(i);
        }
    }
    if host.is_empty() {
        return None;
    }
    let encode = |t: &str| utf8_percent_encode(t, NON_ALPHANUMERIC).to_string();
    let auth = if s.proxy_user.is_empty() { String::new() } else { format!("{}:{}@", encode(&s.proxy_user), encode(&s.proxy_pass)) };
    let port = if port == 0 { 8080 } else { port };
    Some(format!("{}://{auth}{host}:{port}", scheme.to_lowercase()))
}

/// Adresin alan adına kayıtlı giriş; en özel eşleşme ("cdn.site.com" > "site.com").
pub fn site_login<'a>(s: &'a Settings, url: &str) -> Option<&'a SiteLogin> {
    let host = Url::parse(url).ok()?.host_str()?.to_lowercase();
    s.site_logins
        .iter()
        .filter(|l| !l.host.is_empty() && !l.user.is_empty())
        .filter_map(|l| {
            let site = l.host.to_lowercase();
            let site = site.trim_start_matches("https://").trim_start_matches("http://").split('/').next()?.to_string();
            (host == site || host.ends_with(&format!(".{site}"))).then_some((site.len(), l))
        })
        .max_by_key(|(len, _)| *len)
        .map(|(_, l)| l)
}

pub fn basic_auth(s: &Settings, url: &str) -> Option<String> {
    let login = site_login(s, url)?;
    let token = base64::engine::general_purpose::STANDARD.encode(format!("{}:{}", login.user, login.pass));
    Some(format!("Basic {token}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn proxies() {
        let of = |host: &str, user: &str| {
            proxy_url(&Settings {
                proxy_enabled: true,
                proxy_host: host.into(),
                proxy_user: user.into(),
                proxy_pass: "p@ss".into(),
                ..Settings::default()
            })
        };
        assert_eq!(of("proxy.local", "").unwrap(), "http://proxy.local:8080");
        assert_eq!(of("socks5://127.0.0.1:1080/", "").unwrap(), "socks5://127.0.0.1:1080");
        assert_eq!(of("[::1]:3128", "a").unwrap(), "http://a:p%40ss@[::1]:3128");
        assert_eq!(of("  ", ""), None);
    }

    #[test]
    fn logins() {
        let login = |host: &str, user: &str| SiteLogin { host: host.into(), user: user.into(), pass: String::new() };
        let s = Settings { site_logins: vec![login("site.com", "genel"), login("cdn.site.com", "özel")], ..Settings::default() };
        assert_eq!(site_login(&s, "https://a.cdn.site.com/x").unwrap().user, "özel");
        assert_eq!(site_login(&s, "https://www.site.com/x").unwrap().user, "genel");
        assert!(site_login(&s, "https://evilsite.com/x").is_none());
    }
}
