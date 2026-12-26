//! DeepNode Download Manager'ın arayüzden bağımsız çekirdeği.

pub mod capture;
pub mod engine;
pub mod errors;
pub mod http;
pub mod item;
pub mod limiter;
mod measure;
pub mod net;
pub mod paths;
pub mod queue;
pub mod scheduler;
pub mod security;
pub mod server;
pub mod sniffer;
pub mod storage;
pub mod update;
pub mod video;
pub mod ytdlp;

pub use queue::{AddRequest, AppEvent, Core, Entry};

/// Uygulamanın sürümü (sunucu, güncelleyici ve "Hakkında" aynı değeri kullanır).
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

pub fn now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

/// Kısa rastgele ek: kimlikler ve geçici dosya adları için.
pub fn random_tag(len: usize) -> String {
    uuid::Uuid::new_v4().simple().to_string()[..len].to_string()
}
