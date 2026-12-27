//! DeepNode Download Manager.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod details;
mod dialogs;
mod drop;
mod instance;
mod list;
mod menu;
mod privacy;
mod small;
mod taskbar;
mod texts;
mod view;
mod win;

use std::io::Write;
use std::path::{Path, PathBuf};

use ddm_core::{storage, Core};
use parking_lot::Mutex;
use slint::winit_030::WinitWindowAccessor;
use slint::ComponentHandle;

slint::include_modules!();

const SENTRY_DSN: &str = "https://0539cc69af07f295b1a95145be9fab8a@o4512196697128960.ingest.de.sentry.io/4512196703420496";

/// Pencerenin Windows tutamacı; henüz gösterilmediyse ya da başka işletim sistemindeyse 0.
pub fn handle_of(window: &impl ComponentHandle) -> isize {
    #[cfg(windows)]
    {
        use slint::winit_030::winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
        window
            .window()
            .with_winit_window(|w| match w.window_handle().map(|h| h.as_raw()) {
                Ok(RawWindowHandle::Win32(h)) => h.hwnd.get(),
                _ => 0,
            })
            .unwrap_or(0)
    }
    #[cfg(not(windows))]
    {
        let _ = window;
        0
    }
}

pub fn bring_to_front(window: &impl ComponentHandle) {
    #[cfg(windows)]
    win::bring_to_front(handle_of(window));
    #[cfg(not(windows))]
    window.window().with_winit_window(|w| {
        w.set_minimized(false);
        w.focus_window();
    });
}

pub fn focus_window(window: &impl ComponentHandle) {
    #[cfg(windows)]
    win::focus(handle_of(window));
    #[cfg(not(windows))]
    window.window().with_winit_window(|w| w.focus_window());
}

/// `~/.deepnode/ddm.log`: sorun bildirirken bakılacak kısa günlük.
struct Log(Mutex<std::fs::File>);

impl log::Log for Log {
    fn enabled(&self, metadata: &log::Metadata) -> bool {
        metadata.target().starts_with("ddm") || metadata.target().starts_with("DeepNode") || metadata.level() <= log::Level::Warn
    }
    fn log(&self, record: &log::Record) {
        if self.enabled(record.metadata()) {
            let time = chrono::Local::now().format("%m-%d %H:%M:%S");
            let _ = writeln!(self.0.lock(), "{time} {:5} {}", record.level(), record.args());
        }
    }
    fn flush(&self) {}
}

fn start_log(dir: &Path) {
    let path = dir.join("ddm.log");
    if std::fs::metadata(&path).is_ok_and(|m| m.len() > 1024 * 1024) {
        let _ = std::fs::rename(&path, dir.join("ddm.old.log"));
    }
    if let Ok(file) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = log::set_boxed_logger(Box::new(Log(Mutex::new(file))));
        log::set_max_level(log::LevelFilter::Info);
    }
    // Pencereli uygulamada çökme mesajını gören olmaz: nedeni günlükte dursun
    let before = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        log::error!("çöktü: {info}");
        before(info);
    }));
}

type Allowed = std::sync::Arc<dyn Fn() -> bool + Send + Sync>;

/// Ayar kapalıyken dışarı hiçbir istek çıkmaz. Olayı elemek yetmez: kütüphane "şu kadar olay elendi"
/// diye ayrıca haber verir.
struct Gate(std::sync::Arc<dyn sentry::Transport>, Allowed);

impl sentry::Transport for Gate {
    fn send_envelope(&self, envelope: sentry::Envelope) {
        if (self.1)() {
            self.0.send_envelope(envelope);
        }
    }
    fn flush(&self, timeout: std::time::Duration) -> bool {
        self.0.flush(timeout)
    }
    fn shutdown(&self, timeout: std::time::Duration) -> bool {
        self.0.shutdown(timeout)
    }
}

struct GateFactory(Allowed);

impl sentry::TransportFactory for GateFactory {
    fn create_transport_with_options(&self, options: sentry::TransportOptions) -> std::sync::Arc<dyn sentry::Transport> {
        std::sync::Arc::new(Gate(sentry::transports::DefaultTransportFactory.create_transport_with_options(options), self.0.clone()))
    }
}

fn report_options(allowed: impl Fn() -> bool + Send + Sync + 'static) -> sentry::ClientOptions {
    let allowed: Allowed = std::sync::Arc::new(allowed);
    let gate = allowed.clone();
    let mut options = sentry::ClientOptions::default();
    options.release = Some(format!("deepnode-download-manager@{}", ddm_core::VERSION).into());
    options.environment = Some("production".into());
    // Boş bırakılırsa kütüphane bilgisayarın adını koyar
    options.server_name = Some("desktop".into());
    options.transport = Some(std::sync::Arc::new(GateFactory(gate)));
    options.before_send = Some(std::sync::Arc::new(move |event| allowed().then(|| privacy::scrub_event(event)).flatten()));
    options
}

/// Hata bildirimi. Kullanıcı kapattıysa, geliştirme derlemesinde ve testte hiçbir şey gönderilmez;
/// adresler ve dosya yolları her durumda ayıklanır.
fn start_reports(core: &std::sync::Arc<Core>) -> Option<sentry::ClientInitGuard> {
    if cfg!(debug_assertions) || !win::installed() {
        return None;
    }
    let settings = core.clone();
    let options = report_options(move || settings.store.with_settings(|s| s.telemetry_enabled));
    let guard = sentry::init((SENTRY_DSN, options));
    sentry::configure_scope(|scope| {
        scope.set_tag("process", "rust");
        scope.set_user(core.store.settings().anonymous_id.map(|id| sentry::User { id: Some(id), ..Default::default() }));
    });
    Some(guard)
}

fn resource_dir(name: &str) -> PathBuf {
    if let Ok(exe) = std::env::current_exe() {
        let beside = exe.with_file_name(name);
        if beside.exists() {
            return beside;
        }
        if let Some(dir) = exe.parent() {
            let mac = dir.join("../Resources").join(name);
            if mac.exists() {
                return mac;
            }
            let linux = dir.join("../lib/deepnode-download-manager").join(name);
            if linux.exists() {
                return linux;
            }
        }
    }
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").join(name)
}

fn bin_dir() -> PathBuf {
    resource_dir("bin")
}

fn extension_version() -> String {
    let dir = resource_dir("browser-extension");
    let manifest = std::fs::read(dir.join("manifest.json")).unwrap_or_default();
    serde_json::from_slice::<serde_json::Value>(&manifest).ok().and_then(|m| m["version"].as_str().map(String::from)).unwrap_or_default()
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let home = storage::home_dir();
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(4).enable_all().build().expect("tokio");
    let instance = match instance::claim(&rt, &home, &args) {
        Some(instance) => instance,
        None => return, // açık olan kopyaya iletildi
    };
    win::identify();
    let core = Core::new(&home, bin_dir(), rt.handle().clone());
    start_log(&core.store.data_dir);
    log::info!("DDM {} başladı", ddm_core::VERSION);
    // Kendiliğinden bırakılırsa yanıt vermeyen bir ağda kapanışı bekletir
    let reports = start_reports(&core).map(std::mem::ManuallyDrop::new);
    core.set_bundled_extension(extension_version());

    if let Err(e) = view::run(core.clone(), instance, args) {
        log::error!("arayüz açılamadı: {e}");
        win::error_box(&e.to_string());
    }
    core.shutdown();
    if let Some(reports) = &reports {
        reports.flush(Some(std::time::Duration::from_secs(2)));
    }
    log::info!("DDM kapandı");
    drop(core);
    rt.shutdown_timeout(std::time::Duration::from_secs(2));
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    use std::time::Duration;

    /// Yerel bir sahte Sentry sunucusu: gelen isteğin tamamını verir.
    fn receive(server: &std::net::TcpListener) -> Option<String> {
        server.set_nonblocking(true).unwrap();
        let mut stream = (0..60).find_map(|_| {
            std::thread::sleep(Duration::from_millis(50));
            server.accept().ok()
        })?.0;
        stream.set_nonblocking(false).unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let (mut all, mut part) = (vec![], [0; 4096]);
        loop {
            let text = String::from_utf8_lossy(&all).into_owned();
            let length = text.to_lowercase().split("content-length: ").nth(1).and_then(|t| t.split("\r\n").next().and_then(|n| n.parse::<usize>().ok()));
            if let (Some(length), Some(body)) = (length, all.windows(4).position(|w| w == b"\r\n\r\n")) {
                if all.len() >= body + 4 + length {
                    break;
                }
            }
            match stream.read(&mut part) {
                Ok(n) if n > 0 => all.extend_from_slice(&part[..n]),
                _ => break,
            }
        }
        let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}");
        Some(String::from_utf8_lossy(&all).into_owned())
    }

    /// Çökme gerçekten gönderilir; kullanıcıya ait hiçbir şey içermez; kapatılınca hiç gitmez.
    #[test]
    fn crash_reports_reach_sentry_without_personal_data() {
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let allowed = Arc::new(AtomicBool::new(true));
        let switch = allowed.clone();
        let dsn = format!("http://anahtar@{}/42", server.local_addr().unwrap());
        let guard = std::mem::ManuallyDrop::new(sentry::init((dsn, report_options(move || switch.load(Ordering::Relaxed)))));

        let crash = || {
            let _ = std::panic::catch_unwind(|| panic!(r"açılamadı: https://ornek.test/ozel/film.mp4?imza=9f8e konum C:\Users\ayse\Gizli Belge.pdf"));
        };
        crash();
        let sent = receive(&server).expect("rapor gönderilmedi");
        assert!(sent.starts_with("POST /api/42/envelope/"), "{sent}");
        assert!(sent.contains("deepnode-download-manager@") && sent.contains("açılamadı"), "{sent}");
        for private in ["ayse", "Gizli", "ornek.test", "imza", "film.mp4"] {
            assert!(!sent.contains(private), "{private} gönderildi: {sent}");
        }
        let computer = std::env::var("COMPUTERNAME").or_else(|_| std::env::var("HOSTNAME")).unwrap_or_default();
        assert!(computer.is_empty() || !sent.to_lowercase().contains(&computer.to_lowercase()), "bilgisayarın adı gönderildi");

        allowed.store(false, Ordering::Relaxed);
        crash();
        guard.flush(Some(Duration::from_secs(2)));
        server.set_nonblocking(true).unwrap();
        assert!(server.accept().is_err(), "kapalıyken rapor gönderildi");
    }
}
