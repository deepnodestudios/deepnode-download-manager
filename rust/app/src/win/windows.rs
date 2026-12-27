//! Windows'a özgü işler: menü, bildirim, görev çubuğu, dosya seçme, sürükleme, açılışta başlatma.

use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::Ordering::Relaxed;

use windows::core::{w, Result, HSTRING, PCSTR, PCWSTR};
use windows::Win32::Foundation::{ERROR_SUCCESS, HWND, POINT, SYSTEMTIME};
use windows::Win32::Globalization::{GetDateFormatEx, GetTimeFormatEx, GetUserDefaultLocaleName, DATE_SHORTDATE, TIME_NOSECONDS};
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MonitorFromPoint, MONITORINFO, MONITOR_DEFAULTTONEAREST};
use windows::Win32::Networking::WinInet::{InternetGetConnectedState, INTERNET_CONNECTION};
use windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, IDataObject, CLSCTX_ALL, COINIT_APARTMENTTHREADED,
};
use windows::Win32::System::DataExchange::GetClipboardSequenceNumber;
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::Win32::System::Ole::{DROPEFFECT, DROPEFFECT_COPY};
use windows::Win32::System::Power::{SetThreadExecutionState, ES_CONTINUOUS, ES_SYSTEM_REQUIRED};
use windows::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyW, RegDeleteKeyValueW, RegGetValueW, RegSetValueExW, HKEY, HKEY_CURRENT_USER, REG_SZ, RRF_RT_REG_DWORD,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_RBUTTON};
use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
use windows::Win32::UI::Shell::{
    BHID_DataObject, FileOpenDialog, FileOperation, FileSaveDialog, IFileDialog, IFileOperation, ILFree, IShellItem, IShellItemArray,
    SHCreateItemFromParsingName, SHCreateShellItemArrayFromIDLists, SHDoDragDrop, SHOpenFolderAndSelectItems, SHParseDisplayName, SetCurrentProcessExplicitAppUserModelID, ShellExecuteW,
    FOFX_RECYCLEONDELETE, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_SILENT, FOS_FORCEFILESYSTEM, FOS_PICKFOLDERS, SIGDN_FILESYSPATH,
};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::drop::DRAGGING_OUT;
use super::Ask;

pub const APP_ID: PCWSTR = w!("com.deepnode.app");
const RUN_KEY: PCWSTR = w!(r"Software\Microsoft\Windows\CurrentVersion\Run");
const RUN_VALUE: PCWSTR = w!("DeepNode Download Manager");

/// Görev çubuğundaki düğmenin kimliği. Kurulu olmayan (geliştirme) kopya kurulu olanla aynı
/// düğmeyi paylaşmasın.
pub fn app_id() -> String {
    if installed() { "com.deepnode.app".into() } else { "com.deepnode.app.dev".into() }
}

/// Pencerelerden önce çağrılır.
pub fn identify() {
    let _ = unsafe { SetCurrentProcessExplicitAppUserModelID(&HSTRING::from(app_id())) };
}

pub fn in_front(window: isize) -> bool {
    unsafe { GetForegroundWindow().0 as isize == window }
}

/// Kurulu kopya mı? Geliştirme sırasında kayıt defterine dokunulmaz.
pub fn installed() -> bool {
    std::env::current_exe().is_ok_and(|e| e.with_file_name("Uninstall DeepNode Download Manager.exe").exists())
}

pub fn system_language() -> String {
    let mut name = [0u16; 85];
    let len = unsafe { GetUserDefaultLocaleName(&mut name) };
    let locale = String::from_utf16_lossy(&name[..(len.max(1) - 1) as usize]);
    // Görüntü dili bölge ayarından farklı olabilir
    unsafe {
        use windows::Win32::Globalization::{GetUserPreferredUILanguages, MUI_LANGUAGE_NAME};
        let (mut count, mut size) = (0, 0);
        if GetUserPreferredUILanguages(MUI_LANGUAGE_NAME, &mut count, None, &mut size).is_ok() && size > 1 {
            let mut list = vec![0u16; size as usize];
            if GetUserPreferredUILanguages(MUI_LANGUAGE_NAME, &mut count, Some(windows::core::PWSTR(list.as_mut_ptr())), &mut size).is_ok() {
                if let Some(first) = list.split(|c| *c == 0).next().filter(|f| !f.is_empty()) {
                    return String::from_utf16_lossy(first);
                }
            }
        }
    }
    locale
}

pub fn prefers_dark() -> bool {
    let mut light = 1u32;
    let mut size = 4u32;
    let read = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize"),
            w!("AppsUseLightTheme"),
            RRF_RT_REG_DWORD,
            None,
            Some(&mut light as *mut u32 as *mut _),
            Some(&mut size),
        )
    };
    read == ERROR_SUCCESS && light == 0
}

/// Tepsi simgesinin menüsü de koyu temaya uysun.
pub fn dark_menus(dark: bool) {
    unsafe {
        let Ok(theme) = LoadLibraryW(w!("uxtheme.dll")) else { return };
        // Belgelenmemiş ama Windows 10 1903'ten beri değişmeyen işlevler; yoksa menü açık kalır
        if let Some(set_mode) = GetProcAddress(theme, PCSTR(135 as *const u8)) {
            let set_mode: extern "system" fn(i32) -> i32 = std::mem::transmute(set_mode);
            set_mode(if dark { 2 } else { 3 });
        }
        if let Some(flush) = GetProcAddress(theme, PCSTR(136 as *const u8)) {
            let flush: extern "system" fn() = std::mem::transmute(flush);
            flush();
        }
    }
}

/// Kullanıcının bölge ayarına göre (tarih, saat).
pub fn date_time(ms: i64) -> (String, String) {
    use chrono::{Datelike, Local, TimeZone, Timelike};
    let Some(at) = Local.timestamp_millis_opt(ms).single() else { return Default::default() };
    let time = SYSTEMTIME {
        wYear: at.year() as u16,
        wMonth: at.month() as u16,
        wDay: at.day() as u16,
        wHour: at.hour() as u16,
        wMinute: at.minute() as u16,
        ..Default::default()
    };
    let (mut date, mut clock) = ([0u16; 80], [0u16; 80]);
    let (d, c) = unsafe {
        (
            GetDateFormatEx(PCWSTR::null(), DATE_SHORTDATE, Some(&time), PCWSTR::null(), Some(&mut date), PCWSTR::null()),
            GetTimeFormatEx(PCWSTR::null(), TIME_NOSECONDS, Some(&time), PCWSTR::null(), Some(&mut clock)),
        )
    };
    let text = |buffer: &[u16], len: i32| String::from_utf16_lossy(&buffer[..(len.max(1) - 1) as usize]);
    (text(&date, d), text(&clock, c))
}

pub fn online() -> bool {
    let mut flags = INTERNET_CONNECTION::default();
    unsafe { InternetGetConnectedState(&mut flags, None) }.is_ok()
}

pub fn clipboard_version() -> u32 {
    unsafe { GetClipboardSequenceNumber() }
}

/// Hep aynı iş parçacığından çağrılmalı: Windows isteği ona bağlar.
pub fn keep_awake(on: bool) {
    unsafe { SetThreadExecutionState(if on { ES_CONTINUOUS | ES_SYSTEM_REQUIRED } else { ES_CONTINUOUS }) };
}

pub fn beep() {
    let _ = unsafe { windows::Win32::System::Diagnostics::Debug::MessageBeep(MB_ICONASTERISK) };
}

pub fn error_box(text: &str) {
    unsafe { MessageBoxW(None, &HSTRING::from(text), w!("DeepNode Download Manager"), MB_OK | MB_ICONERROR) };
}

/// Komut penceresi açmadan başlatır.
fn run(program: &str, args: &[&str]) {
    if let Err(e) = Command::new(program).args(args).creation_flags(0x0800_0000).spawn() {
        log::error!("{program} çalıştırılamadı: {e}");
    }
}

/// Yalnız kurulu uygulama bilgisayarı kapatabilir ya da uyutabilir: geliştirirken ve denerken asla.
fn may_power_off(what: &str) -> bool {
    if !installed() {
        log::info!("{what} atlandı: kurulu kopya değil");
    }
    installed()
}

pub fn shut_down_pc() {
    if may_power_off("kapatma") {
        run("shutdown", &["/s", "/t", "0"]);
    }
}

pub fn sleep_pc() {
    if !may_power_off("uyku") {
        return;
    }
    run("rundll32.exe", &["powrprof.dll,SetSuspendState", "0,1,0"]);
}

/// Dosya, klasör ya da web adresini varsayılan uygulamayla açar. Kabuk komutu kurulmaz: dosya
/// adındaki işaretler komut olarak yorumlanamaz.
pub fn open(target: &str) -> bool {
    let result = unsafe { ShellExecuteW(None, w!("open"), &HSTRING::from(target), None, None, SW_SHOWNORMAL) };
    result.0 as usize > 32
}

pub fn open_in_browser(browser: &str, url: &str) {
    let relative = match browser {
        "firefox" => r"Mozilla Firefox\firefox.exe",
        _ => r"Google\Chrome\Application\chrome.exe",
    };
    let found = ["ProgramFiles", "ProgramFiles(x86)", "LOCALAPPDATA"]
        .iter()
        .filter_map(|v| std::env::var_os(v))
        .map(|dir| PathBuf::from(dir).join(relative))
        .find(|p| p.exists());
    if !found.is_some_and(|exe| Command::new(exe).arg(url).spawn().is_ok()) {
        open(url);
    }
}

/// Klasörü açıp dosyayı seçili gösterir. Yavaş ağ klasörü arayüzü bekletmesin diye ayrı iş parçacığında.
pub fn reveal(path: PathBuf) {
    std::thread::spawn(move || unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let mut item = std::ptr::null_mut();
        if SHParseDisplayName(&HSTRING::from(path.as_path()), None, &mut item, 0, None).is_ok() {
            let _ = SHOpenFolderAndSelectItems(item, None, 0);
            ILFree(Some(item));
        }
        CoUninitialize();
    });
}

/// Windows'un dosya seçme penceresi; `done` seçilen yolla (ayrı iş parçacığında) çağrılır.
pub fn ask_path(owner: isize, title: String, ask: Ask, done: impl FnOnce(String) + Send + 'static) {
    std::thread::spawn(move || {
        let chosen = unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            let chosen = path_dialog(owner, &title, &ask);
            CoUninitialize();
            chosen
        };
        if let Ok(path) = chosen {
            done(path);
        }
    });
}

unsafe fn path_dialog(owner: isize, title: &str, ask: &Ask) -> Result<String> {
    let save = matches!(ask, Ask::SaveList);
    let dialog: IFileDialog = CoCreateInstance(if save { &FileSaveDialog } else { &FileOpenDialog }, None, CLSCTX_ALL)?;
    dialog.SetTitle(&HSTRING::from(title))?;
    let mut options = dialog.GetOptions()? | FOS_FORCEFILESYSTEM;
    match ask {
        Ask::Folder(start) => {
            options |= FOS_PICKFOLDERS;
            if let Ok(folder) = SHCreateItemFromParsingName::<_, _, IShellItem>(&HSTRING::from(start), None) {
                let _ = dialog.SetFolder(&folder);
            }
        }
        Ask::OpenList => dialog.SetFileTypes(&[COMDLG_FILTERSPEC { pszName: w!("TXT, JSON"), pszSpec: w!("*.txt;*.json") }])?,
        Ask::SaveList => {
            dialog.SetFileTypes(&[COMDLG_FILTERSPEC { pszName: w!("TXT"), pszSpec: w!("*.txt") }])?;
            dialog.SetDefaultExtension(w!("txt"))?;
            dialog.SetFileName(w!("ddm-downloads.txt"))?;
        }
    }
    dialog.SetOptions(options)?;
    dialog.Show(Some(HWND(owner as *mut _)))?;
    let name = dialog.GetResult()?.GetDisplayName(SIGDN_FILESYSPATH)?;
    let path = name.to_string().unwrap_or_default();
    CoTaskMemFree(Some(name.0 as *const _));
    Ok(path)
}

/// Biten dosyayı başka bir pencereye (Gezgin, e-posta) sürükletir. Bırakılana dek döner.
pub fn drag_file(window: isize, path: &Path) -> std::result::Result<(), String> {
    unsafe {
        let mut item = std::ptr::null_mut();
        SHParseDisplayName(&HSTRING::from(path), None, &mut item, 0, None).map_err(|e| e.to_string())?;
        let result = (|| -> Result<()> {
            let items: IShellItemArray = SHCreateShellItemArrayFromIDLists(&[item as *const _])?;
            let data: IDataObject = items.BindToHandler(None, &BHID_DataObject)?;
            DRAGGING_OUT.store(true, Relaxed);
            let dropped: Result<DROPEFFECT> = SHDoDragDrop(Some(HWND(window as *mut _)), &data, None, DROPEFFECT_COPY);
            DRAGGING_OUT.store(false, Relaxed);
            dropped.map(|_| ())
        })();
        ILFree(Some(item));
        result.map_err(|e| e.to_string())
    }
}

// ---- İmleç ve ekran ----

/// (imleç, bulunduğu ekranın görev çubuğu dışındaki alanı: sol, üst, sağ, alt), piksel
pub fn cursor() -> ((i32, i32), (i32, i32, i32, i32)) {
    let mut at = POINT::default();
    let mut info = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
    unsafe {
        let _ = GetCursorPos(&mut at);
        let _ = GetMonitorInfoW(MonitorFromPoint(at, MONITOR_DEFAULTTONEAREST), &mut info);
    }
    let area = info.rcWork;
    ((at.x, at.y), (area.left, area.top, area.right, area.bottom))
}

/// Son tıklama sağ tuşla mıydı? (sağ tuşa yeni basıldı ya da hâlâ basılı)
pub fn right_button() -> bool {
    unsafe { GetAsyncKeyState(VK_RBUTTON.0 as i32) as u16 & 0x8001 != 0 }
}

pub fn focus(window: isize) {
    let _ = unsafe { SetForegroundWindow(HWND(window as *mut _)) };
}

// ---- Dosyalar ----

/// Dosyayı Geri Dönüşüm Kutusu'na taşır. `false`: taşınamadı.
pub fn recycle(path: &Path) -> bool {
    let path = path.to_path_buf();
    std::thread::spawn(move || unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let result = (|| -> Result<bool> {
            let work: IFileOperation = CoCreateInstance(&FileOperation, None, CLSCTX_ALL)?;
            work.SetOperationFlags(FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_SILENT | FOF_NOERRORUI | FOFX_RECYCLEONDELETE)?;
            let item: IShellItem = SHCreateItemFromParsingName(&HSTRING::from(path.as_path()), None)?;
            work.DeleteItem(&item, None)?;
            work.PerformOperations()?;
            Ok(!work.GetAnyOperationsAborted()?.as_bool() && !path.exists())
        })();
        CoUninitialize();
        result.unwrap_or_else(|e| {
            log::warn!("geri dönüşüm kutusuna taşınamadı: {e}");
            false
        })
    })
    .join()
    .unwrap_or(false)
}

/// Klasörün (henüz yoksa var olan en yakın üst klasörün) sürücüsündeki boş yer.
pub fn free_space(dir: &str) -> Option<i64> {
    let dir = Path::new(dir.trim()).ancestors().find(|p| p.is_dir())?;
    let mut free = 0u64;
    unsafe { GetDiskFreeSpaceExW(&HSTRING::from(dir), Some(&mut free), None, None) }.ok()?;
    Some(free as i64)
}

pub fn clipboard_text() -> String {
    arboard::Clipboard::new().and_then(|mut c| c.get_text()).unwrap_or_default()
}

/// Pencereyi kullanıcının önüne getirir.
pub fn bring_to_front(window: isize) {
    let window = HWND(window as *mut _);
    unsafe {
        if IsIconic(window).as_bool() {
            let _ = ShowWindow(window, SW_RESTORE);
        }
        // Başka uygulama öndeyken Windows yalnız simgeyi yakıp söndürür; kısa süre üstte tutmak öne alır
        let _ = SetWindowPos(window, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE);
        let _ = SetWindowPos(window, Some(HWND_NOTOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE);
        let _ = SetForegroundWindow(window);
    }
}

pub fn allow_foreground() {
    let _ = unsafe { AllowSetForegroundWindow(ASFW_ANY) };
}

// ---- Bildirim ----

fn xml(text: &str) -> String {
    text.chars().filter(|c| *c >= ' ' || *c == '\n').collect::<String>().replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('\'', "&apos;")
}

/// Windows bildirimi. `clicked` bildirimin kendisinde boş, düğmesinde o düğmenin adıyla çağrılır.
/// Yalnız kurulu uygulama bildirim gösterebilir.
pub fn notify(title: &str, body: &str, buttons: &[(&str, String)], clicked: impl Fn(String) + Send + Sync + 'static) {
    if !installed() {
        return;
    }
    use windows::core::{IInspectable, Interface};
    use windows::Data::Xml::Dom::XmlDocument;
    use windows::Foundation::TypedEventHandler;
    use windows::UI::Notifications::{ToastActivatedEventArgs, ToastNotification, ToastNotificationManager};
    let show = || -> Result<()> {
        let actions: String = buttons.iter().map(|(id, text)| format!("<action content='{}' arguments='{id}'/>", xml(text))).collect();
        let document = XmlDocument::new()?;
        document.LoadXml(&HSTRING::from(format!(
            "<toast><visual><binding template='ToastGeneric'><text>{}</text><text>{}</text></binding></visual><actions>{actions}</actions><audio silent='true'/></toast>",
            xml(title),
            xml(body)
        )))?;
        let toast = ToastNotification::CreateToastNotification(&document)?;
        toast.Activated(&TypedEventHandler::<ToastNotification, IInspectable>::new(move |_, args| {
            let chosen = args.as_ref().and_then(|a| a.cast::<ToastActivatedEventArgs>().ok()).and_then(|a| a.Arguments().ok());
            clicked(chosen.map(|c| c.to_string()).unwrap_or_default());
            Ok(())
        }))?;
        ToastNotificationManager::CreateToastNotifierWithId(&HSTRING::from_wide(unsafe { APP_ID.as_wide() }))?.Show(&toast)
    };
    if let Err(e) = show() {
        log::warn!("bildirim gösterilemedi: {e}");
    }
}

// ---- Kayıt defteri ----

fn write_value(key: PCWSTR, name: PCWSTR, value: &str) -> Result<()> {
    unsafe {
        let mut handle = HKEY::default();
        RegCreateKeyW(HKEY_CURRENT_USER, key, &mut handle).ok()?;
        let wide: Vec<u8> = value.encode_utf16().chain([0]).flat_map(u16::to_le_bytes).collect();
        let result = RegSetValueExW(handle, name, None, REG_SZ, Some(&wide)).ok();
        let _ = RegCloseKey(handle);
        result
    }
}

/// Windows açılışında başlatma, `deepnode://` bağlantıları ve bildirim kimliği.
pub fn register(launch_on_startup: bool, minimized: bool) {
    let Some(exe) = std::env::current_exe().ok().filter(|_| installed()) else { return };
    let exe = exe.to_string_lossy();
    let startup = unsafe {
        // Electron sürümünden kalan kayıtlar: uygulama iki kez başlamasın
        for old in [w!("electron.app.DeepNode Download Manager"), w!("com.deepnode.app")] {
            let _ = RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN_KEY, old);
        }
        if launch_on_startup {
            let hidden = if minimized { " --hidden" } else { "" };
            write_value(RUN_KEY, RUN_VALUE, &format!("\"{exe}\"{hidden} --opened-at-login"))
        } else {
            let _ = RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN_KEY, RUN_VALUE);
            Ok(())
        }
    };
    let identity = w!(r"Software\Classes\AppUserModelId\com.deepnode.app");
    let results = [
        startup,
        write_value(w!(r"Software\Classes\deepnode"), PCWSTR::null(), "URL:deepnode"),
        write_value(w!(r"Software\Classes\deepnode"), w!("URL Protocol"), ""),
        write_value(w!(r"Software\Classes\deepnode\shell\open\command"), PCWSTR::null(), &format!("\"{exe}\" \"%1\"")),
        write_value(identity, w!("DisplayName"), "DeepNode Download Manager"),
        write_value(identity, w!("IconUri"), &Path::new(&*exe).with_file_name("icon.png").to_string_lossy()),
    ];
    for error in results.into_iter().filter_map(Result::err) {
        log::error!("kayıt defteri: {error}");
    }
}
