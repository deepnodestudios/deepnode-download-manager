//! İndirme kaydı. Alan adları `~/.deepnode/downloads.json` ile birebir aynıdır: eski sürümün
//! listesi olduğu gibi açılır.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{json, Value};

use crate::errors::classify;

pub type Headers = BTreeMap<String, String>;

/// Eksik, `null` ya da beklenmedik türdeki alan varsayılana düşer: tek bozuk alan yüzünden
/// kullanıcının kaydı kaybolmasın.
pub fn lenient<'de, D: Deserializer<'de>, T: DeserializeOwned + Default>(d: D) -> Result<T, D::Error> {
    let value = Value::deserialize(d)?;
    // JS tam sayıları kesirli yazabiliyor (ör. 12.0)
    let value = match value.as_f64() {
        Some(f) if !value.is_i64() && !value.is_u64() => json!(f.round() as i64),
        _ => value,
    };
    Ok(serde_json::from_value(value).unwrap_or_default())
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    #[default]
    Queued,
    Downloading,
    Merging,
    Paused,
    Completed,
    Error,
    Canceled,
}

impl Status {
    pub fn is_active(self) -> bool {
        matches!(self, Status::Downloading | Status::Merging)
    }
    pub fn name(self) -> &'static str {
        match self {
            Status::Queued => "queued",
            Status::Downloading => "downloading",
            Status::Merging => "merging",
            Status::Paused => "paused",
            Status::Completed => "completed",
            Status::Error => "error",
            Status::Canceled => "canceled",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Priority {
    High,
    #[default]
    Normal,
    Low,
}

impl Priority {
    pub fn parse(text: &str) -> Self {
        match text {
            "high" => Self::High,
            "low" => Self::Low,
            _ => Self::Normal,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    #[default]
    File,
    Video,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Segment {
    pub id: usize,
    #[serde(deserialize_with = "lenient")]
    pub start_byte: i64,
    #[serde(deserialize_with = "lenient")]
    pub end_byte: i64,
    #[serde(deserialize_with = "lenient")]
    pub downloaded: i64,
    /// 0: dosyanın boyutu bilinmiyor
    #[serde(deserialize_with = "lenient")]
    pub total: i64,
    #[serde(deserialize_with = "lenient")]
    pub completed: bool,
    #[serde(deserialize_with = "lenient")]
    pub temp_file_path: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Item {
    pub id: String,
    #[serde(deserialize_with = "lenient")]
    pub kind: Kind,
    pub url: String,
    #[serde(deserialize_with = "lenient")]
    pub filename: String,
    #[serde(deserialize_with = "lenient")]
    pub custom_filename: bool,
    #[serde(deserialize_with = "lenient")]
    pub quality: Option<String>,
    #[serde(deserialize_with = "lenient")]
    pub save_dir: String,
    #[serde(deserialize_with = "lenient")]
    pub save_path: Option<String>,
    #[serde(deserialize_with = "lenient")]
    pub category: String,
    #[serde(deserialize_with = "lenient")]
    pub referer: Option<String>,
    #[serde(deserialize_with = "lenient")]
    pub total_size: i64,
    #[serde(deserialize_with = "lenient")]
    pub downloaded_bytes: i64,
    #[serde(deserialize_with = "lenient")]
    pub status: Status,
    #[serde(deserialize_with = "lenient")]
    pub speed: i64,
    #[serde(deserialize_with = "lenient")]
    pub eta: i64,
    #[serde(deserialize_with = "lenient")]
    pub percent: Option<i64>,
    #[serde(deserialize_with = "lenient")]
    pub segments_count: usize,
    #[serde(deserialize_with = "lenient")]
    pub checksum: Option<String>,
    #[serde(deserialize_with = "lenient")]
    pub priority: Priority,
    #[serde(deserialize_with = "lenient")]
    pub queue_id: String,
    #[serde(deserialize_with = "lenient")]
    pub speed_limit_kbps: i64,
    #[serde(deserialize_with = "lenient")]
    pub error_msg: Option<String>,
    /// Kendiliğinden yeniden denenecek zaman (ms)
    #[serde(deserialize_with = "lenient")]
    pub retry_at: Option<i64>,
    /// Arka plan ön indirmesi: onaylanana dek listede gizli
    #[serde(deserialize_with = "lenient")]
    pub preflight: bool,
    #[serde(deserialize_with = "lenient")]
    pub virus_alert: bool,
    /// Videonun son dosyasını bu uygulama oluşturdu; yoksa temizlikte silinmez
    #[serde(deserialize_with = "lenient")]
    pub created_final: bool,
    #[serde(deserialize_with = "lenient")]
    pub segments: Vec<Segment>,

    // Yalnız diske yazılır, dışarı hiç verilmez (bkz. `public`)
    #[serde(deserialize_with = "lenient", skip_serializing_if = "Headers::is_empty")]
    pub headers: Headers,
    #[serde(deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub resolved_url: Option<String>,
    /// Kullanıcı durdurmadan yarım kaldı: sonraki açılışta kendiliğinden sürer
    #[serde(deserialize_with = "lenient", skip_serializing_if = "std::ops::Not::not")]
    pub interrupted: bool,
    /// "Yeniden İndir" sırasında kenara alınan eski dosya; başarısızlıkta geri konur
    #[serde(deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub backup_path: Option<String>,
    /// Yarım videonun diske yazdığı dosyalar: silinirken yalnız bunlar temizlenir
    #[serde(deserialize_with = "lenient", skip_serializing_if = "Vec::is_empty")]
    pub created_files: Vec<String>,
}

pub fn is_credential(header: &str) -> bool {
    header.eq_ignore_ascii_case("cookie") || header.eq_ignore_ascii_case("authorization")
}

pub fn header<'a>(headers: &'a Headers, name: &str) -> Option<&'a str> {
    headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
}

impl Item {
    pub fn is_video(&self) -> bool {
        self.kind == Kind::Video
    }

    pub fn path(&self) -> Option<&Path> {
        self.save_path.as_deref().filter(|p| !p.is_empty()).map(Path::new)
    }

    pub fn temp_dir(&self) -> PathBuf {
        Path::new(&self.save_dir).join(format!(".tmp_{}", self.id))
    }

    /// Eklendiği zaman kimlikte saklıdır: "dl_<ms>_<rastgele>"
    pub fn added_at(&self) -> i64 {
        self.id.split('_').nth(1).and_then(|t| t.parse().ok()).unwrap_or(0)
    }

    pub fn error_kind(&self) -> Option<&'static str> {
        (self.status == Status::Error).then(|| self.error_msg.as_deref().and_then(classify)).flatten()
    }

    pub fn segment_bytes(&self) -> i64 {
        self.segments.iter().map(|s| s.downloaded).sum()
    }

    /// 0..=100
    pub fn percentage(&self) -> i64 {
        if self.status == Status::Completed {
            return 100;
        }
        match self.percent {
            // Videoda yt-dlp'nin, birleştirmede kopyalamanın ilerlemesi
            Some(p) if self.is_video() || self.status == Status::Merging => p.clamp(0, 100),
            _ if self.total_size > 0 => (self.downloaded_bytes as f64 / self.total_size as f64 * 100.0).round().clamp(0.0, 100.0) as i64,
            _ => 0,
        }
    }

    /// Diske yazılacak hali. Biten indirmede oturum çerezlerine gerek kalmaz: düz metin tutma.
    pub fn stored(&self) -> Self {
        let mut item = self.clone();
        if item.status == Status::Completed {
            item.headers.retain(|k, _| !is_credential(k));
        }
        item.interrupted |= item.retry_at.is_some();
        item
    }

    /// Dışarı verilebilecek hali: tarayıcı çerezleri ve çözülmüş (imzalı) adres içermez.
    pub fn public(&self) -> Self {
        let mut item = self.clone();
        item.referer = item.referer.or_else(|| header(&self.headers, "referer").map(String::from));
        if item.total_size > 0 {
            item.downloaded_bytes = item.downloaded_bytes.min(item.total_size);
        }
        item.headers.clear();
        item.resolved_url = None;
        item.interrupted = false;
        item.backup_path = None;
        item.created_files.clear();
        item
    }

    pub fn public_json(&self) -> Value {
        let mut value = serde_json::to_value(self.public()).unwrap_or_default();
        value["errorKind"] = json!(self.error_kind());
        value
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_old_records() {
        let item: Item = serde_json::from_value(json!({
            "id": "dl_1766000000000_abcde", "url": "https://x/a.zip", "filename": null, "status": "paused",
            "totalSize": 12.0, "downloadedBytes": 5, "savePath": null, "priority": "bilinmeyen", "headers": {"Cookie": "a=1"},
            "segments": [{"id": 0, "startByte": 0, "endByte": -1, "downloaded": 5, "total": 0, "completed": null}],
            "yeniAlan": {"x": 1}
        }))
        .unwrap();
        assert_eq!((item.status, item.total_size, item.priority), (Status::Paused, 12, Priority::Normal));
        assert_eq!(item.segments[0].end_byte, -1);
        assert_eq!(item.added_at(), 1766000000000);
        assert_eq!(item.stored().headers["Cookie"], "a=1");
        assert!(!item.public_json().to_string().contains("a=1"));
        let done = Item { status: Status::Completed, ..item };
        assert!(done.stored().headers.is_empty());
    }
}
