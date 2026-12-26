//! HTTP istekleri: proxy, site girişi ve yönlendirme takibi.
//!
//! Yönlendirme başka bir siteye giderse (ya da https'ten http'ye düşerse) `Cookie` ve
//! `Authorization` düşürülür. Aynı sitenin alt alan adlarına (site.com -> cdn.site.com) geçişte
//! korunur; indirme bağlantılarının çoğu böyle çalışır.

use std::time::Duration;

use parking_lot::Mutex;
use reqwest::{Client, Method, Proxy, Response};
use url::Url;

use crate::errors::request_text;
use crate::item::{is_credential, Headers};
use crate::net;
use crate::paths::{filename_from_content_disposition, filename_from_url, safe_name};
use crate::storage::{category_for, Storage};

const MAX_REDIRECTS: usize = 5;
pub const USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) DeepNode/1.0";

#[derive(Default)]
pub struct Http {
    /// Proxy ayarı değişince yenisi kurulur
    client: Mutex<Option<(Option<String>, Client)>>,
}

fn same_site(from: &str, to: &str) -> bool {
    let normal = |h: &str| h.to_lowercase().trim_start_matches("www.").to_string();
    let (from, to) = (normal(from), normal(to));
    !from.is_empty() && (from == to || to.ends_with(&format!(".{from}")))
}

impl Http {
    pub fn client(&self, store: &Storage) -> Result<Client, String> {
        let proxy = store.with_settings(net::proxy_url);
        let mut cached = self.client.lock();
        if let Some((key, client)) = cached.as_ref() {
            if *key == proxy {
                return Ok(client.clone());
            }
        }
        let mut builder = Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            // Her parça ayrı bağlantı olsun: HTTP/2 hepsini tek bağlantıda birleştirirdi
            .http1_only()
            .no_proxy()
            .tcp_nodelay(true)
            .connect_timeout(Duration::from_secs(30))
            .pool_idle_timeout(Duration::from_secs(15));
        if let Some(url) = &proxy {
            // "socks5h": alan adını proxy çözer, DNS sorgusu dışarı sızmaz
            let url = url.replacen("socks5://", "socks5h://", 1).replacen("socks://", "socks5h://", 1);
            builder = builder.proxy(Proxy::all(url).map_err(|e| format!("Proxy address is invalid: {e}"))?);
        }
        let client = builder.build().map_err(|e| format!("Could not create HTTP client: {e}"))?;
        *cached = Some((proxy, client.clone()));
        Ok(client)
    }

    /// Yönlendirmeleri izler; yönlendirme olmayan ilk yanıtı ve adresini döndürür.
    pub async fn request(
        &self,
        store: &Storage,
        method: Method,
        url: &str,
        headers: &Headers,
        timeout: Duration,
    ) -> Result<(Response, String), String> {
        let client = self.client(store)?;
        let mut current = Url::parse(url).map_err(|_| format!("Invalid URL: {url}"))?;
        let mut headers = headers.clone();
        for _ in 0..=MAX_REDIRECTS {
            if !matches!(current.scheme(), "http" | "https") {
                return Err(format!("Unsupported protocol: {}:", current.scheme()));
            }
            let mut request = client.request(method.clone(), current.clone());
            for (name, value) in &headers {
                // Geçersiz karakter taşıyan başlık isteği tümden düşürmesin
                match (reqwest::header::HeaderName::try_from(name), reqwest::header::HeaderValue::from_bytes(value.as_bytes())) {
                    (Ok(name), Ok(value)) => request = request.header(name, value),
                    _ => log::warn!("geçersiz başlık atlandı: {name}"),
                }
            }
            if !headers.keys().any(|k| k.eq_ignore_ascii_case("authorization")) {
                if let Some(auth) = store.with_settings(|s| net::basic_auth(s, current.as_str())) {
                    request = request.header("Authorization", auth);
                }
            }
            let response = tokio::time::timeout(timeout, request.send())
                .await
                .map_err(|_| timeout_text(timeout))?
                .map_err(|e| request_text(&e))?;
            let location = response.headers().get("location").filter(|_| response.status().is_redirection());
            let Some(location) = location else {
                return Ok((response, current.to_string()));
            };
            let location = String::from_utf8_lossy(location.as_bytes()).into_owned();
            let next = current.join(&location).map_err(|_| "Invalid redirect target".to_string())?;
            let downgrade = current.scheme() == "https" && next.scheme() == "http";
            if downgrade || !same_site(current.host_str().unwrap_or(""), next.host_str().unwrap_or("")) {
                headers.retain(|k, _| !is_credential(k));
            }
            current = next;
        }
        Err("Too many redirects".into())
    }

    /// Adresin ardındaki dosyanın adı, boyutu ve parçalı indirme desteği. Sunucuya ulaşılamazsa
    /// adresten tahmin edilen bilgiyle döner.
    pub async fn inspect(&self, store: &Storage, url: &str, headers: &Headers) -> FileInfo {
        let timeout = Duration::from_secs(8);
        let mut headers = headers.clone();
        headers.entry("User-Agent".into()).or_insert_with(|| USER_AGENT.into());
        if let Ok((response, last)) = self.request(store, Method::HEAD, url, &headers, timeout).await {
            if response.status().as_u16() < 400 {
                return FileInfo::read(&response, url, &last, false);
            }
        }
        // Bazı sunucular HEAD'i reddeder: tek baytlık istekle hem boyut hem parça desteği öğrenilir
        headers.insert("Range".into(), "bytes=0-0".into());
        if let Ok((response, last)) = self.request(store, Method::GET, url, &headers, timeout).await {
            if response.status().as_u16() < 400 {
                return FileInfo::read(&response, url, &last, true);
            }
        }
        let filename = safe_name(&filename_from_url(url), "downloaded_file");
        let category = category_for(&filename, "");
        FileInfo { final_url: url.into(), filename, category, ..FileInfo::default() }
    }

    /// Yalnız boyut; öğrenilemezse 0. `inspect`ten farkı: HEAD boyutsuz yanıtlanırsa da sorulur.
    pub async fn size(&self, store: &Storage, url: &str, headers: &Headers, timeout: Duration) -> i64 {
        let mut headers = headers.clone();
        for (method, probe) in [(Method::HEAD, false), (Method::GET, true)] {
            if probe {
                headers.insert("Range".into(), "bytes=0-0".into());
            }
            match self.request(store, method, url, &headers, timeout).await {
                Ok((response, last)) if response.status().is_success() => {
                    let size = FileInfo::read(&response, url, &last, probe).total_size;
                    if size > 0 {
                        return size;
                    }
                }
                Ok(_) => {}
                Err(_) => return 0, // sunucuya ulaşılamıyor
            }
        }
        0
    }
}

pub fn timeout_text(timeout: Duration) -> String {
    format!("Timeout ({}s no response)", timeout.as_secs())
}

#[derive(Clone, Debug, Default, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FileInfo {
    pub final_url: String,
    pub filename: String,
    pub total_size: i64,
    pub accept_ranges: bool,
    pub content_type: String,
    pub category: &'static str,
}

impl FileInfo {
    fn read(response: &Response, asked: &str, last: &str, probe: bool) -> Self {
        let bytes = |name: &str| response.headers().get(name).map(|v| v.as_bytes());
        let text = |name: &str| bytes(name).map(|b| String::from_utf8_lossy(b).into_owned()).unwrap_or_default();
        let content_type = text("content-type");
        let mut size = text("content-length").trim().parse::<i64>().unwrap_or(0);
        let mut accept_ranges = text("accept-ranges") == "bytes";
        let range = text("content-range");
        if !range.is_empty() {
            // "bytes 0-0/1234": gerçek boyut sondadır, content-length yalnız istenen aralığındır
            let total = range.trim().strip_prefix("bytes ").and_then(|r| r.split_once('/')).map(|(_, t)| t.parse::<i64>().unwrap_or(0));
            accept_ranges = total.is_some() || (accept_ranges && !probe);
            size = total.unwrap_or(if probe { 0 } else { size });
        } else if probe && response.status().as_u16() == 206 {
            size = 0;
            accept_ranges = false;
        }
        let name = [
            bytes("content-disposition").map(filename_from_content_disposition).unwrap_or_default(),
            filename_from_url(last),
            filename_from_url(asked),
        ];
        let filename = safe_name(name.iter().find(|n| !n.is_empty()).map_or("", |n| n), "downloaded_file");
        Self {
            final_url: last.into(),
            category: category_for(&filename, &content_type),
            filename,
            total_size: size.max(0),
            accept_ranges,
            content_type,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::same_site;

    #[test]
    fn credentials_stay_on_site() {
        assert!(same_site("site.com", "cdn.site.com"));
        assert!(same_site("www.site.com", "site.com"));
        assert!(!same_site("cdn.site.com", "site.com"));
        assert!(!same_site("site.com", "evilsite.com"));
    }
}
