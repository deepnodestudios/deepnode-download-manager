//! Boyutunu bildirmeyen video biçimlerinin gerçek boyutu.
//!
//! Parçalı yayınlar (HLS/DASH) yalnız bit hızını söyler, o da çoğu zaman tepe değeridir: "bit hızı ×
//! süre" gerçeğin iki katını gösterebiliyor. Bunun yerine yayın boyunca eşit aralıklı parçaların
//! boyutu sorulur.

use std::collections::HashMap;
use std::time::Duration;

use futures_util::future::{BoxFuture, FutureExt};
use futures_util::{stream, StreamExt};
use serde_json::Value;
use url::{Host, Url};

use crate::http::Http;
use crate::item::Headers;
use crate::storage::Storage;

/// Bir video için toplam istek; kaliteler arasında bölüşülür. Hareketli sahneler sakinlerin birkaç
/// katı yer tuttuğundan az örnek yanıltır.
const BUDGET: usize = 120;
/// Yavaş sunucuda süre dolarsa bu kadar örnek yeter
const ENOUGH: usize = 8;
/// Aynı anda ölçülen kalite ve her birinin istekleri: film sitelerinin sunucuları çabuk engelliyor
const FORMATS_AT_ONCE: usize = 2;
const AT_ONCE: usize = 4;
const REQUEST: Duration = Duration::from_secs(5);
/// Kalite listesi bundan uzun bekletilmez
const PATIENCE: Duration = Duration::from_secs(8);
const MAX_PLAYLIST: usize = 8 * 1024 * 1024;

#[derive(Clone, Debug, Default, PartialEq)]
struct Segment {
    url: String,
    seconds: f64,
    /// Listede yazıyorsa (#EXT-X-BYTERANGE)
    bytes: Option<i64>,
}

struct Source<'a> {
    http: &'a Http,
    store: &'a Storage,
    headers: Headers,
    /// Yalnız yayının kendi sunucusuna gönderilir
    cookies: String,
    host: String,
}

impl Source<'_> {
    fn headers_for(&self, url: &str) -> Headers {
        let mut headers = self.headers.clone();
        if !self.cookies.is_empty() && host_of(url).is_some_and(|h| h == self.host) {
            headers.insert("Cookie".into(), self.cookies.clone());
        }
        headers
    }

    /// Dosyanın boyutu; öğrenilemezse 0.
    async fn size(&self, url: &str) -> i64 {
        if is_private(url) && host_of(url).is_none_or(|h| h != self.host) {
            return 0; // internetteki bir liste yerel ağa istek attıramasın
        }
        self.http.size(self.store, url, &self.headers_for(url), REQUEST).await
    }

    async fn segments(&self, format: &Value, url: &str) -> Option<Vec<Segment>> {
        if let Some(list) = format["fragments"].as_array() {
            let base = format["fragment_base_url"].as_str().and_then(|b| Url::parse(b).ok());
            return list
                .iter()
                .map(|f| {
                    let url = f["url"].as_str().map(String::from).or_else(|| Some(base.as_ref()?.join(f["path"].as_str()?).ok()?.to_string()))?;
                    Some(Segment { url, seconds: f["duration"].as_f64().unwrap_or(0.0), bytes: None })
                })
                .collect();
        }
        let (response, last) = self.http.request(self.store, reqwest::Method::GET, url, &self.headers_for(url), REQUEST).await.ok()?;
        if !response.status().is_success() {
            return None;
        }
        let mut body = vec![];
        let mut chunks = response.bytes_stream();
        while let Some(chunk) = tokio::time::timeout(REQUEST, chunks.next()).await.ok()? {
            body.extend_from_slice(&chunk.ok()?);
            if body.len() > MAX_PLAYLIST {
                return None;
            }
        }
        playlist(&String::from_utf8_lossy(&body), &last)
    }

    async fn measure(&self, format: &Value, samples: usize) -> Option<i64> {
        let url = format["url"].as_str().unwrap_or("");
        let segmented = is_segmented(format);
        if !segmented {
            return Some(self.size(url).await).filter(|s| *s > 0);
        }
        let segments = self.segments(format, url).await?;
        if segments.iter().all(|s| s.bytes.is_some()) {
            return Some(segments.iter().filter_map(|s| s.bytes).sum()).filter(|s| *s > 0);
        }
        let picks = spread(segments.len(), samples);
        // İlk istek yanıtsızsa sunucu boyut vermiyor demektir: ötekilerle yorulmaz
        let first = self.size(&segments[*picks.first()?].url).await;
        if first <= 0 {
            return None;
        }
        let mut found = vec![(first, segments[picks[0]].seconds)];
        let mut jobs: Vec<BoxFuture<(i64, f64)>> = vec![];
        for &i in &picks[1..] {
            let segment = &segments[i];
            jobs.push(async move { (self.size(&segment.url).await, segment.seconds) }.boxed());
        }
        let mut rest = stream::iter(jobs).buffer_unordered(AT_ONCE);
        let deadline = tokio::time::Instant::now() + PATIENCE / 2;
        while let Ok(Some(sample)) = tokio::time::timeout_at(deadline, rest.next()).await {
            if sample.0 > 0 {
                found.push(sample);
            }
        }
        if found.len() < ENOUGH.min(picks.len()) {
            return None;
        }
        Some(estimate(&found, &segments))
    }
}

/// Yayın parçalı mı (boyutu tek istekle öğrenilemez)?
pub fn is_segmented(format: &Value) -> bool {
    let protocol = format["protocol"].as_str().unwrap_or("");
    protocol.contains("m3u8") || protocol.contains("dash") || format["fragments"].as_array().is_some_and(|f| !f.is_empty())
}

/// Boyutu bilinmeyen biçimleri ölçer; sonuç biçim kimliğine göredir. Aynı yayını paylaşan biçimler
/// bir kez ölçülür.
pub async fn sizes(http: &Http, store: &Storage, formats: &[&Value]) -> HashMap<String, i64> {
    let mut unique: Vec<(&str, &Value)> = vec![];
    for format in formats {
        let url = format["url"].as_str().or(format["fragment_base_url"].as_str()).unwrap_or("");
        let known = format["filesize"].as_f64().is_some_and(|s| s > 0.0);
        if !known && !url.is_empty() && !unique.iter().any(|(u, _)| *u == url) {
            unique.push((url, format));
        }
    }
    let segmented = unique.iter().filter(|(_, f)| is_segmented(f)).count();
    let samples = (BUDGET / segmented.max(1)).clamp(16, 60);
    let mut jobs: Vec<BoxFuture<(&str, Option<i64>)>> = vec![];
    for (url, format) in unique {
        let headers = format["http_headers"].as_object().into_iter().flatten();
        let source = Source {
            http,
            store,
            headers: headers.filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_string()))).collect(),
            cookies: cookie_header(format["cookies"].as_str().unwrap_or("")),
            host: host_of(url).unwrap_or_default(),
        };
        jobs.push(async move { (url, tokio::time::timeout(PATIENCE, source.measure(format, samples)).await.ok().flatten()) }.boxed());
    }
    let done: Vec<(&str, Option<i64>)> = stream::iter(jobs).buffer_unordered(FORMATS_AT_ONCE).collect().await;
    let found: HashMap<&str, i64> = done.into_iter().filter_map(|(url, size)| Some((url, size?))).collect();
    formats
        .iter()
        .filter_map(|f| {
            let url = f["url"].as_str().or(f["fragment_base_url"].as_str())?;
            Some((f["format_id"].as_str()?.to_string(), *found.get(url)?))
        })
        .collect()
}

/// `count` parçadan eşit aralıklı en çok `wanted` tanesi. Önce seyrek, sonra araları dolduran
/// sırayla: yarıda kesilirse de örnekler bütün yayına dağılmış olur.
fn spread(count: usize, wanted: usize) -> Vec<usize> {
    let picks: Vec<usize> = if count <= wanted { (0..count).collect() } else { (0..wanted).map(|i| (2 * i + 1) * count / (2 * wanted)).collect() };
    [0, 4, 2, 6, 1, 5, 3, 7].iter().flat_map(|&first| picks.iter().skip(first).step_by(8)).copied().collect()
}

fn estimate(found: &[(i64, f64)], segments: &[Segment]) -> i64 {
    let bytes: f64 = found.iter().map(|(b, _)| *b as f64).sum();
    let seconds: f64 = found.iter().map(|(_, s)| s).sum();
    let whole: f64 = segments.iter().map(|s| s.seconds).sum();
    let share = if found.len() == segments.len() {
        1.0
    } else if seconds > 0.0 && whole > 0.0 {
        whole / seconds
    } else {
        segments.len() as f64 / found.len() as f64
    };
    (bytes * share).round() as i64
}

/// HLS parça listesi; canlı yayında (sonu belli değil) ve ana listede `None`.
fn playlist(text: &str, address: &str) -> Option<Vec<Segment>> {
    if !text.trim_start_matches('\u{feff}').trim_start().starts_with("#EXTM3U") || !text.contains("#EXT-X-ENDLIST") {
        return None;
    }
    let base = Url::parse(address).ok()?;
    let mut segments = vec![];
    let mut next = Segment::default();
    for line in text.lines().map(str::trim) {
        if let Some(info) = line.strip_prefix("#EXTINF:") {
            next.seconds = info.split(',').next().unwrap_or("").trim().parse().unwrap_or(0.0);
        } else if let Some(range) = line.strip_prefix("#EXT-X-BYTERANGE:") {
            next.bytes = range.split('@').next().and_then(|n| n.trim().parse().ok());
        } else if !line.is_empty() && !line.starts_with('#') {
            next.url = base.join(line).ok()?.to_string();
            segments.push(std::mem::take(&mut next));
        }
    }
    Some(segments).filter(|s| !s.is_empty())
}

/// yt-dlp çerezleri "ad=değer; Domain=…; Path=/; ad2=…" biçiminde verir.
fn cookie_header(text: &str) -> String {
    const ATTRIBUTES: [&str; 8] = ["domain", "path", "expires", "secure", "version", "max-age", "samesite", "httponly"];
    text.split("; ")
        .filter(|pair| pair.split_once('=').is_some_and(|(name, _)| !ATTRIBUTES.contains(&name.trim().to_lowercase().as_str())))
        .collect::<Vec<_>>()
        .join("; ")
}

fn host_of(url: &str) -> Option<String> {
    Url::parse(url).ok()?.host_str().map(str::to_lowercase)
}

fn is_private(url: &str) -> bool {
    match Url::parse(url).ok().as_ref().and_then(Url::host) {
        Some(Host::Ipv4(ip)) => ip.is_private() || ip.is_loopback() || ip.is_link_local() || ip.is_unspecified(),
        Some(Host::Ipv6(ip)) => ip.is_loopback() || ip.is_unspecified() || ip.is_unique_local() || ip.is_unicast_link_local() || ip.to_ipv4_mapped().is_some(),
        Some(Host::Domain(name)) => name == "localhost" || name.ends_with(".localhost") || name.ends_with(".local"),
        None => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn playlists() {
        let text = "#EXTM3U\n#EXTINF:4.0,\na.ts\n#EXTINF:2.5,x\n../b.ts?k=1\n#EXT-X-ENDLIST";
        let list = playlist(text, "https://c.t/v/1/list.m3u8").unwrap();
        assert_eq!(list[1], Segment { url: "https://c.t/v/b.ts?k=1".into(), seconds: 2.5, bytes: None });
        assert_eq!(playlist("#EXTM3U\n#EXTINF:4,\na.ts", "https://c.t/x"), None, "canlı yayın");
        assert_eq!(playlist("<html>#EXT-X-ENDLIST", "https://c.t/x"), None);
        let ranged = playlist("#EXTM3U\n#EXTINF:4,\n#EXT-X-BYTERANGE:500@0\na.mp4\n#EXT-X-ENDLIST", "https://c.t/x").unwrap();
        assert_eq!(ranged[0].bytes, Some(500));
    }

    #[test]
    fn sampling() {
        let sorted = |mut p: Vec<usize>| {
            p.sort();
            p
        };
        assert_eq!(sorted(spread(3, 16)), [0, 1, 2]);
        let picks = spread(1000, 16);
        let all = sorted(picks.clone());
        assert_eq!((all.len(), all[0], all[15]), (16, 31, 968));
        assert!(picks[..8].iter().any(|p| *p < 100) && picks[..8].iter().any(|p| *p > 700), "ilk yarısı da yayılmış");
        let segments = vec![Segment { seconds: 4.0, ..Segment::default() }; 100];
        assert_eq!(estimate(&[(1000, 4.0), (3000, 4.0)], &segments), 200_000);
        // Son parça kısadır: süreye göre oranlanır, sayıya göre değil
        let uneven = [Segment { seconds: 9.0, ..Segment::default() }, Segment { seconds: 1.0, ..Segment::default() }];
        assert_eq!(estimate(&[(900, 9.0)], &uneven), 1000);
        assert_eq!(estimate(&[(900, 0.0)], &[Segment::default(), Segment::default()]), 1800);
    }

    #[test]
    fn requests_stay_outside() {
        assert!(is_private("http://192.168.1.1/a.ts") && is_private("http://[::1]/a") && is_private("http://localhost:5000/"));
        assert!(!is_private("https://cdn.example.com/a.ts") && !is_private("http://8.8.8.8/a"));
        assert_eq!(cookie_header("a=1; Domain=.x.t; Path=/; Secure; Expires=99; b=2"), "a=1; b=2");
        assert!(is_segmented(&json!({"protocol": "m3u8_native"})) && !is_segmented(&json!({"protocol": "https"})));
    }
}
