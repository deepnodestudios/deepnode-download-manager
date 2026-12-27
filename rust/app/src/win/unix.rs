//! macOS ve Linux'a özgü işler: bildirim, dosya seçme, çöp kutusu, açılışta başlatma, tema.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use super::Ask;

const APP_NAME: &str = "DeepNode Download Manager";
const APP_ID: &str = "com.deepnode.app";
const DEV_APP_ID: &str = "com.deepnode.app.dev";

static MAIN_FOCUSED: AtomicBool = AtomicBool::new(true);
static RIGHT_DOWN: AtomicBool = AtomicBool::new(false);
static CURSOR_STATE: Mutex<((i32, i32), (i32, i32, i32, i32))> =
    Mutex::new(((400, 300), (0, 0, 1280, 800)));
static AWAKE_CHILD: Mutex<Option<Child>> = Mutex::new(None);
static DARK_CACHE: Mutex<Option<(Instant, bool)>> = Mutex::new(None);

pub fn record_cursor(x: i32, y: i32, area: (i32, i32, i32, i32)) {
    if let Ok(mut guard) = CURSOR_STATE.lock() {
        *guard = ((x, y), area);
    }
}

pub fn record_right_button(down: bool) {
    RIGHT_DOWN.store(down, Relaxed);
}

pub fn record_focused(focused: bool) {
    MAIN_FOCUSED.store(focused, Relaxed);
}

pub fn app_id() -> String {
    if installed() {
        APP_ID.into()
    } else {
        DEV_APP_ID.into()
    }
}

pub fn identify() {}

pub fn in_front(_window: isize) -> bool {
    MAIN_FOCUSED.load(Relaxed)
}

pub fn installed() -> bool {
    #[cfg(target_os = "macos")]
    {
        std::env::current_exe()
            .is_ok_and(|p| p.to_string_lossy().contains(".app/Contents/MacOS"))
    }
    #[cfg(not(target_os = "macos"))]
    {
        if std::env::var_os("APPIMAGE").is_some() {
            return true;
        }
        std::env::current_exe().is_ok_and(|p| {
            let s = p.to_string_lossy();
            s.starts_with("/usr/") || s.starts_with("/opt/")
        })
    }
}

fn clean_locale(raw: &str) -> String {
    let trimmed = raw.trim().trim_matches('"');
    let without_enc = trimmed.split(['.', '@']).next().unwrap_or("");
    without_enc.replace('_', "-")
}

pub fn system_language() -> String {
    for key in ["LC_ALL", "LC_MESSAGES", "LANG"] {
        if let Ok(value) = std::env::var(key) {
            let cleaned = clean_locale(&value);
            if !cleaned.is_empty() && !matches!(cleaned.as_str(), "C" | "POSIX") {
                return cleaned;
            }
        }
    }
    #[cfg(target_os = "macos")]
    {
        if let Ok(out) = Command::new("defaults").args(["read", "-g", "AppleLanguages"]).output() {
            if out.status.success() {
                let text = String::from_utf8_lossy(&out.stdout);
                for line in text.lines() {
                    let trimmed = line.trim().trim_matches(|c| matches!(c, '(' | ')' | ',' | '"' | ' '));
                    if !trimmed.is_empty() {
                        return clean_locale(trimmed);
                    }
                }
            }
        }
    }
    "en".into()
}

fn query_prefers_dark() -> bool {
    #[cfg(target_os = "macos")]
    {
        Command::new("defaults")
            .args(["read", "-g", "AppleInterfaceStyle"])
            .stderr(Stdio::null())
            .output()
            .is_ok_and(|o| o.status.success() && String::from_utf8_lossy(&o.stdout).contains("Dark"))
    }
    #[cfg(not(target_os = "macos"))]
    {
        if std::env::var("GTK_THEME").is_ok_and(|t| t.to_lowercase().contains("dark")) {
            return true;
        }
        if let Ok(out) = Command::new("gsettings")
            .args(["get", "org.gnome.desktop.interface", "color-scheme"])
            .stderr(Stdio::null())
            .output()
        {
            if out.status.success() {
                let text = String::from_utf8_lossy(&out.stdout).to_lowercase();
                if text.contains("prefer-dark") {
                    return true;
                }
                if text.contains("prefer-light") {
                    return false;
                }
            }
        }
        let home = std::env::var_os("HOME").map(PathBuf::from);
        if let Some(kde) = home.map(|h| h.join(".config/kdeglobals")) {
            if let Ok(text) = std::fs::read_to_string(kde) {
                let lower = text.to_lowercase();
                if lower.contains("colorscheme=") && lower.contains("dark") {
                    return true;
                }
            }
        }
        false
    }
}

pub fn prefers_dark() -> bool {
    if let Ok(mut cache) = DARK_CACHE.lock() {
        if let Some((at, value)) = *cache {
            if at.elapsed() < Duration::from_secs(5) {
                return value;
            }
        }
        let value = query_prefers_dark();
        *cache = Some((Instant::now(), value));
        return value;
    }
    query_prefers_dark()
}

pub fn dark_menus(_dark: bool) {}

pub fn date_time(ms: i64) -> (String, String) {
    use chrono::{Local, TimeZone};
    let Some(at) = Local.timestamp_millis_opt(ms).single() else {
        return Default::default();
    };
    (at.format("%Y-%m-%d").to_string(), at.format("%H:%M").to_string())
}

pub fn online() -> bool {
    #[cfg(target_os = "macos")]
    {
        true
    }
    #[cfg(not(target_os = "macos"))]
    {
        let Ok(entries) = std::fs::read_dir("/sys/class/net") else {
            return true;
        };
        let mut saw_iface = false;
        for entry in entries.flatten() {
            let name = entry.file_name();
            if name == "lo" {
                continue;
            }
            if let Ok(state) = std::fs::read_to_string(entry.path().join("operstate")) {
                saw_iface = true;
                if state.trim() == "up" {
                    return true;
                }
            }
        }
        !saw_iface
    }
}

pub fn clipboard_version() -> u32 {
    let mut hasher = DefaultHasher::new();
    clipboard_text().hash(&mut hasher);
    hasher.finish() as u32
}

pub fn keep_awake(on: bool) {
    let Ok(mut slot) = AWAKE_CHILD.lock() else { return };
    if on {
        if let Some(child) = slot.as_mut() {
            if child.try_wait().ok().flatten().is_none() {
                return;
            }
        }
        #[cfg(target_os = "macos")]
        let child = Command::new("caffeinate")
            .args(["-i", "-w", &std::process::id().to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .ok();
        #[cfg(not(target_os = "macos"))]
        let child = Command::new("systemd-inhibit")
            .args([
                "--what=idle:sleep",
                "--who=DeepNode Download Manager",
                "--why=Active downloads",
                "--mode=block",
                "sleep",
                "infinity",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .ok();
        *slot = child;
    } else if let Some(mut child) = slot.take() {
        let _ = child.kill();
        let _ = child.wait();
    }
}

pub fn beep() {
    #[cfg(target_os = "macos")]
    {
        let _ = Command::new("afplay")
            .arg("/System/Library/Sounds/Glass.aiff")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
    }
    #[cfg(not(target_os = "macos"))]
    {
        let ok = Command::new("canberra-gtk-play")
            .args(["-i", "complete"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .is_ok();
        if !ok {
            let _ = Command::new("paplay")
                .arg("/usr/share/sounds/freedesktop/stereo/complete.oga")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn();
        }
    }
}

#[cfg(target_os = "macos")]
fn escape_applescript(text: &str) -> String {
    text.replace('\\', "\\\\").replace('"', "\\\"").replace(['\n', '\r'], " ")
}

pub fn error_box(text: &str) {
    eprintln!("{APP_NAME}: {text}");
    #[cfg(target_os = "macos")]
    {
        let script = format!(
            "display alert \"{}\" message \"{}\" as critical",
            escape_applescript(APP_NAME),
            escape_applescript(text)
        );
        let _ = Command::new("osascript").args(["-e", &script]).status();
    }
    #[cfg(not(target_os = "macos"))]
    {
        let ok = Command::new("zenity")
            .args(["--error", "--title", APP_NAME, "--text", text])
            .status()
            .is_ok();
        if !ok {
            let _ = Command::new("kdialog")
                .args(["--error", text, "--title", APP_NAME])
                .status();
        }
    }
}

fn may_power_off(what: &str) -> bool {
    if !installed() {
        log::info!("{what} atlandı: kurulu kopya değil");
    }
    installed()
}

pub fn shut_down_pc() {
    if !may_power_off("kapatma") {
        return;
    }
    #[cfg(target_os = "macos")]
    let _ = Command::new("osascript")
        .args(["-e", "tell application \"System Events\" to shut down"])
        .spawn();
    #[cfg(not(target_os = "macos"))]
    let _ = Command::new("systemctl").arg("poweroff").spawn();
}

pub fn sleep_pc() {
    if !may_power_off("uyku") {
        return;
    }
    #[cfg(target_os = "macos")]
    let _ = Command::new("pmset").arg("sleepnow").spawn();
    #[cfg(not(target_os = "macos"))]
    let _ = Command::new("systemctl").arg("suspend").spawn();
}

pub fn open(target: &str) -> bool {
    #[cfg(target_os = "macos")]
    let program = "open";
    #[cfg(not(target_os = "macos"))]
    let program = "xdg-open";
    Command::new(program)
        .arg(target)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .is_ok()
}

pub fn open_in_browser(browser: &str, url: &str) {
    #[cfg(target_os = "macos")]
    {
        let app = match browser {
            "firefox" => "Firefox",
            _ => "Google Chrome",
        };
        if Command::new("open").args(["-a", app, url]).spawn().is_ok() {
            return;
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        let candidates: &[&str] = match browser {
            "firefox" => &["firefox"],
            _ => &["google-chrome", "chromium", "chromium-browser"],
        };
        for exe in candidates {
            if Command::new(exe)
                .arg(url)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .is_ok()
            {
                return;
            }
        }
    }
    let _ = open(url);
}

#[cfg(not(target_os = "macos"))]
fn file_url(path: &Path) -> String {
    let raw = path.to_string_lossy();
    let mut out = String::from("file://");
    for byte in raw.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'/' => {
                out.push(byte as char);
            }
            other => out.push_str(&format!("%{other:02X}")),
        }
    }
    out
}

pub fn reveal(path: PathBuf) {
    std::thread::spawn(move || {
        #[cfg(target_os = "macos")]
        {
            let _ = Command::new("open").args(["-R"]).arg(&path).spawn();
        }
        #[cfg(not(target_os = "macos"))]
        {
            let uri = file_url(&path);
            let shown = Command::new("dbus-send")
                .args([
                    "--session",
                    "--dest=org.freedesktop.FileManager1",
                    "--type=method_call",
                    "/org/freedesktop/FileManager1",
                    "org.freedesktop.FileManager1.ShowItems",
                    &format!("array:string:{uri}"),
                    "string:",
                ])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .is_ok_and(|s| s.success());
            if !shown {
                let dir = path.parent().unwrap_or(&path);
                let _ = open(&dir.to_string_lossy());
            }
        }
    });
}

pub fn ask_path(_owner: isize, title: String, ask: Ask, done: impl FnOnce(String) + Send + 'static) {
    std::thread::spawn(move || {
        let output = run_path_dialog(&title, &ask);
        if let Some(path) = output.filter(|p| !p.is_empty()) {
            done(path);
        }
    });
}

#[cfg(target_os = "macos")]
fn run_path_dialog(title: &str, ask: &Ask) -> Option<String> {
    let t = escape_applescript(title);
    let script = match ask {
        Ask::Folder(start) => {
            if !start.trim().is_empty() && Path::new(start).is_dir() {
                format!(
                    "POSIX path of (choose folder with prompt \"{t}\" default location POSIX file \"{}\")",
                    escape_applescript(start)
                )
            } else {
                format!("POSIX path of (choose folder with prompt \"{t}\")")
            }
        }
        Ask::OpenList => format!(
            "POSIX path of (choose file with prompt \"{t}\" of type {{\"txt\", \"json\"}})"
        ),
        Ask::SaveList => format!(
            "POSIX path of (choose file name with prompt \"{t}\" default name \"ddm-downloads.txt\")"
        ),
    };
    let out = Command::new("osascript").args(["-e", &script]).output().ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

#[cfg(not(target_os = "macos"))]
fn run_path_dialog(title: &str, ask: &Ask) -> Option<String> {
    let mut zenity = Command::new("zenity");
    zenity.args(["--file-selection", "--title", title]);
    match ask {
        Ask::Folder(start) => {
            zenity.arg("--directory");
            if !start.trim().is_empty() && Path::new(start).is_dir() {
                zenity.args(["--filename", &format!("{}/", start.trim_end_matches('/'))]);
            }
        }
        Ask::OpenList => {
            zenity.args(["--file-filter=TXT, JSON | *.txt *.json"]);
        }
        Ask::SaveList => {
            zenity.args(["--save", "--confirm-overwrite", "--filename=ddm-downloads.txt"]);
        }
    }
    if let Ok(out) = zenity.output() {
        if out.status.success() {
            return Some(String::from_utf8_lossy(&out.stdout).trim().to_string());
        }
        // User canceled dialog
        return None;
    }

    let mut kdialog = Command::new("kdialog");
    kdialog.args(["--title", title]);
    match ask {
        Ask::Folder(start) => {
            kdialog.arg("--getexistingdirectory");
            kdialog.arg(if !start.trim().is_empty() && Path::new(start).is_dir() { start.as_str() } else { "." });
        }
        Ask::OpenList => {
            kdialog.args(["--getopenfilename", ".", "*.txt *.json | TXT, JSON"]);
        }
        Ask::SaveList => {
            kdialog.args(["--getsavefilename", "ddm-downloads.txt", "*.txt | TXT"]);
        }
    }
    let out = kdialog.output().ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

pub fn drag_file(_window: isize, _path: &Path) -> Result<(), String> {
    Ok(())
}

pub fn cursor() -> ((i32, i32), (i32, i32, i32, i32)) {
    CURSOR_STATE
        .lock()
        .map(|g| *g)
        .unwrap_or(((400, 300), (0, 0, 1280, 800)))
}

pub fn right_button() -> bool {
    RIGHT_DOWN.load(Relaxed)
}

pub fn focus(_window: isize) {}

fn unique_dest(dir: &Path, name: &str) -> PathBuf {
    let candidate = dir.join(name);
    if !candidate.exists() {
        return candidate;
    }
    let (base, ext) = match name.rfind('.') {
        Some(i) if i > 0 => name.split_at(i),
        _ => (name, ""),
    };
    let stamp = chrono::Local::now().format("%Y%m%d%H%M%S");
    (1..1000)
        .map(|i| dir.join(format!("{base}_{stamp}_{i}{ext}")))
        .find(|p| !p.exists())
        .unwrap_or_else(|| dir.join(format!("{base}_{stamp}{ext}")))
}

pub fn recycle(path: &Path) -> bool {
    if !path.exists() {
        return false;
    }
    #[cfg(target_os = "macos")]
    {
        let Some(home) = std::env::var_os("HOME").map(PathBuf::from) else {
            return false;
        };
        let trash = home.join(".Trash");
        if std::fs::create_dir_all(&trash).is_err() {
            return false;
        }
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "item".into());
        let dest = unique_dest(&trash, &name);
        if std::fs::rename(path, &dest).is_ok() {
            return true;
        }
        std::fs::copy(path, &dest).is_ok() && std::fs::remove_file(path).is_ok()
    }
    #[cfg(not(target_os = "macos"))]
    {
        if Command::new("gio")
            .args(["trash"])
            .arg(path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success() && !path.exists())
        {
            return true;
        }
        let trash = std::env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")))
            .map(|d| d.join("Trash"));
        let Some(trash) = trash else { return false };
        let (files, info) = (trash.join("files"), trash.join("info"));
        if std::fs::create_dir_all(&files).is_err() || std::fs::create_dir_all(&info).is_err() {
            return false;
        }
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "item".into());
        let dest = unique_dest(&files, &name);
        let entry_name = dest
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or(name);
        let abs = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        let encoded = file_url(&abs);
        let encoded_path = encoded.strip_prefix("file://").unwrap_or(&encoded);
        let deleted_at = chrono::Local::now().format("%Y-%m-%dT%H:%M:%S");
        let meta = format!(
            "[Trash Info]\nPath={encoded_path}\nDeletionDate={deleted_at}\n"
        );
        if std::fs::write(info.join(format!("{entry_name}.trashinfo")), meta).is_err() {
            return false;
        }
        if std::fs::rename(path, &dest).is_ok() {
            return true;
        }
        std::fs::copy(path, &dest).is_ok() && std::fs::remove_file(path).is_ok()
    }
}

pub fn free_space(dir: &str) -> Option<i64> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    let dir = Path::new(dir.trim()).ancestors().find(|p| p.is_dir())?;
    let c_path = CString::new(dir.as_os_str().as_bytes()).ok()?;
    let mut stat: libc::statvfs = unsafe { std::mem::zeroed() };
    let rc = unsafe { libc::statvfs(c_path.as_ptr(), &mut stat) };
    if rc != 0 {
        return None;
    }
    let bytes = (stat.f_bavail as u64).saturating_mul(stat.f_frsize as u64);
    Some(bytes.min(i64::MAX as u64) as i64)
}

pub fn clipboard_text() -> String {
    arboard::Clipboard::new()
        .and_then(|mut c| c.get_text())
        .unwrap_or_default()
}

pub fn bring_to_front(_window: isize) {}

pub fn allow_foreground() {}

pub fn notify(
    title: &str,
    body: &str,
    _buttons: &[(&str, String)],
    _clicked: impl Fn(String) + Send + Sync + 'static,
) {
    if !installed() {
        return;
    }
    let (title, body) = (title.to_string(), body.to_string());
    std::thread::spawn(move || {
        #[cfg(target_os = "macos")]
        {
            let script = format!(
                "display notification \"{}\" with title \"{}\"",
                escape_applescript(&body),
                escape_applescript(&title)
            );
            let _ = Command::new("osascript").args(["-e", &script]).status();
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = Command::new("notify-send")
                .args(["-a", APP_NAME, &title, &body])
                .status();
        }
    });
}

#[cfg(target_os = "macos")]
fn xml_escape(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

pub fn register(launch_on_startup: bool, minimized: bool) {
    if !installed() {
        return;
    }
    let Ok(exe) = std::env::current_exe() else { return };
    let Some(home) = std::env::var_os("HOME").map(PathBuf::from) else { return };

    #[cfg(target_os = "macos")]
    {
        let dir = home.join("Library/LaunchAgents");
        let plist = dir.join("com.deepnode.app.plist");
        if !launch_on_startup {
            let _ = std::fs::remove_file(plist);
            return;
        }
        if let Err(e) = std::fs::create_dir_all(&dir) {
            log::error!("LaunchAgents oluşturulamadı: {e}");
            return;
        }
        let mut args = format!("        <string>{}</string>\n", xml_escape(&exe.to_string_lossy()));
        if minimized {
            args.push_str("        <string>--hidden</string>\n");
        }
        args.push_str("        <string>--opened-at-login</string>\n");
        let content = format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
<plist version=\"1.0\">\n\
<dict>\n\
    <key>Label</key>\n\
    <string>{APP_ID}</string>\n\
    <key>ProgramArguments</key>\n\
    <array>\n\
{args}    </array>\n\
    <key>RunAtLoad</key>\n\
    <true/>\n\
</dict>\n\
</plist>\n"
        );
        if let Err(e) = std::fs::write(plist, content) {
            log::error!("LaunchAgent yazılamadı: {e}");
        }
    }

    #[cfg(not(target_os = "macos"))]
    {
        let dir = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".config"))
            .join("autostart");
        let file = dir.join("deepnode-download-manager.desktop");
        if !launch_on_startup {
            let _ = std::fs::remove_file(file);
            return;
        }
        if let Err(e) = std::fs::create_dir_all(&dir) {
            log::error!("autostart klasörü oluşturulamadı: {e}");
            return;
        }
        let target = std::env::var_os("APPIMAGE").map(PathBuf::from).unwrap_or(exe);
        let hidden = if minimized { " --hidden" } else { "" };
        let content = format!(
            "[Desktop Entry]\n\
Type=Application\n\
Name={APP_NAME}\n\
Exec=\"{}\"{hidden} --opened-at-login\n\
Icon=deepnode-download-manager\n\
Terminal=false\n\
X-GNOME-Autostart-enabled=true\n",
            target.to_string_lossy().replace('"', "\\\"")
        );
        if let Err(e) = std::fs::write(file, content) {
            log::error!("autostart dosyası yazılamadı: {e}");
        }
    }
}
