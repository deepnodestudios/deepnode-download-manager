//! İlerlemeyi görev çubuğunda gösterir: simgenin kutusu soldan sağa renkle dolar. Windows 10'a
//! kadar görev çubuğu bunu, ilerlemesini bildiren programlar için kendisi yapar (`ITaskbarList3`).
//! Windows 11 yalnız ince bir çizgi çizer; orada kutunun tam üstüne konan, tıklamaları geçiren
//! saydam bir pencere doldurulur. DeepNode Copy'deki `taskbar.rs` modülünden uyarlandı.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use ddm_core::item::{Item, Status};

const GREEN: [u8; 3] = [0, 215, 75];
const YELLOW: [u8; 3] = [255, 190, 0];
const RED: [u8; 3] = [255, 50, 50];

const GLOW_CYCLE: Duration = Duration::from_millis(1500);
/// Işığın iki yana yayılması, kutunun genişliğine oranla.
const GLOW_REACH: f32 = 0.4;
/// Kullanıcı pencereye bu kadar bakınca hata rengi görülmüş sayılır.
const SEEN: Duration = Duration::from_secs(5);

/// Kutunun içi; yerler genişliğin oranıdır.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Fill {
    /// Sol kenardan başlayan renk.
    Part { color: [u8; 3], share: f32 },
    /// Boyut henüz bilinmiyor: sağa kayan ışık.
    Glow { center: f32 },
}

/// Birlikte inen indirmeler tek iş sayılır: biri bitince renk geri gitmez.
#[derive(Default)]
pub struct Batch {
    ids: HashSet<String>,
    /// Hata rengine ne zamandır bakılıyor?
    seen: Option<Instant>,
}

impl Batch {
    /// `watched`: ana pencere şu an önde.
    pub fn fill(&mut self, items: &[Item], watched: bool) -> Option<Fill> {
        let known: HashMap<&str, &Item> = items.iter().filter(|i| !i.preflight).map(|i| (i.id.as_str(), i)).collect();
        // Kaldırılan ve iptal edilen indirme işten düşer
        self.ids.retain(|id| known.get(id.as_str()).is_some_and(|i| i.status != Status::Canceled));
        let running: Vec<&&Item> = known.values().filter(|i| i.status.is_active()).collect();
        if !running.is_empty() {
            let finished = |id: &String| matches!(known[id.as_str()].status, Status::Completed | Status::Error);
            if self.ids.iter().all(finished) {
                self.ids.clear(); // öncekiler bitmişti: yeni iş baştan dolar
            }
            self.ids.extend(running.iter().map(|i| i.id.clone()));
        }
        let batch: Vec<&Item> = self.ids.iter().map(|id| known[id.as_str()]).collect();
        let any = |test: &dyn Fn(&Item) -> bool| batch.iter().any(|i| test(i));

        // Başladığı baştan belli olsun diye hiç boş kalmaz
        let share = |list: &[&Item]| {
            let total: i64 = list.iter().map(|i| i.total_size).sum();
            let done: f64 = list.iter().map(|i| i.total_size as f64 * i.percentage() as f64 / 100.0).sum();
            if total > 0 { (done / total as f64).clamp(0.05, 1.0) as f32 } else { 0.05 }
        };
        let sized: Vec<&Item> = batch.iter().copied().filter(|i| i.total_size > 0).collect();
        if !running.is_empty() {
            self.seen = None;
            // Videoda boyut bilinmese de yüzde bellidir
            let measured = running.iter().any(|i| i.total_size > 0 || i.percentage() > 0);
            return Some(match measured {
                true if sized.is_empty() => Fill::Part { color: GREEN, share: (running.iter().map(|i| i.percentage()).sum::<i64>() as f32 / running.len() as f32 / 100.0).clamp(0.05, 1.0) },
                true => Fill::Part { color: GREEN, share: share(&sized) },
                false => Fill::Glow { center: 0.5 },
            });
        }
        // Bağlantı bekleniyor: birazdan kendiliğinden denenecek
        if any(&|i| i.status == Status::Queued || (i.status == Status::Error && i.retry_at.is_some())) {
            return Some(Fill::Part { color: YELLOW, share: share(&sized) });
        }
        if any(&|i| i.status == Status::Error) {
            if !watched {
                self.seen = None;
            } else if self.seen.get_or_insert_with(Instant::now).elapsed() >= SEEN {
                self.ids.clear();
                return None;
            }
            return Some(Fill::Part { color: RED, share: 1.0 });
        }
        if any(&|i| i.status == Status::Paused) {
            return Some(Fill::Part { color: YELLOW, share: share(&sized) });
        }
        self.ids.clear();
        None
    }
}

#[allow(dead_code)]
fn glow(elapsed: Duration) -> Fill {
    let cycle = (elapsed.as_secs_f32() / GLOW_CYCLE.as_secs_f32()).fract();
    Fill::Glow { center: cycle * (1.0 + 2.0 * GLOW_REACH) - GLOW_REACH }
}

#[cfg(not(windows))]
pub struct Taskbar;

#[cfg(not(windows))]
impl Taskbar {
    pub fn new(_app_id: String) -> Self {
        Self
    }
    pub fn show(&mut self, _fill: Option<Fill>, _windows: Vec<isize>) {}
}

#[cfg(windows)]
mod platform {
    use super::*;
    use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
    use std::sync::LazyLock;
    use windows::core::{w, Result, HSTRING};
    use windows::Win32::Foundation::{COLORREF, HWND, POINT, RECT, SIZE};
    use windows::Win32::Graphics::Gdi::{
        CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, SelectObject, AC_SRC_ALPHA, AC_SRC_OVER, BITMAPINFO, BITMAPINFOHEADER,
        BLENDFUNCTION, DIB_RGB_COLORS,
    };
    use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED};
    use windows::Win32::System::Variant::VARIANT;
    use windows::Win32::UI::Accessibility::{
        CUIAutomation, IUIAutomation, IUIAutomationCondition, IUIAutomationElement, IUIAutomationTreeWalker, TreeScope_Descendants,
        UIA_AutomationIdPropertyId, UIA_ImageControlTypeId,
    };
    use windows::Win32::UI::HiDpi::GetDpiForWindow;
    use windows::Win32::UI::Shell::{ITaskbarList3, TaskbarList, TBPF_ERROR, TBPF_INDETERMINATE, TBPF_NOPROGRESS, TBPF_NORMAL, TBPF_PAUSED};
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, DispatchMessageW, FindWindowExW, GetAncestor, GetWindow, PeekMessageW, SetWindowPos, ShowWindow,
        UpdateLayeredWindow, WindowFromPoint, GA_ROOT, GW_HWNDPREV, HWND_TOPMOST, MSG, PM_REMOVE, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SW_HIDE,
        SW_SHOWNOACTIVATE, ULW_ALPHA, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
    };

    /// Uygulama simgesinin 64 x 64 saydamlığı: renk simgenin arkasında kalır.
    const LOGO: u32 = 64;
    static LOGO_ALPHA: LazyLock<Vec<u8>> = LazyLock::new(|| {
        let icon = image::load_from_memory(include_bytes!("../assets/icon.png")).expect("simge geçerli");
        icon.resize_exact(LOGO, LOGO, image::imageops::FilterType::Triangle).to_rgba8().pixels().map(|p| p.0[3]).collect()
    });
    const OPACITY: f32 = 0.45;

    /// Çizimi kendi iş parçacığında yapar: görev çubuğuna sorulan yerler arayüzü bekletmez.
    pub struct Taskbar {
        changes: Sender<(Option<Fill>, Vec<isize>)>,
        last: (Option<Fill>, Vec<isize>),
    }

    impl Taskbar {
        pub fn new(app_id: String) -> Self {
            let app_id = HSTRING::from(app_id);
            let (changes, received) = channel();
            std::thread::spawn(move || run(&received, &app_id));
            Self { changes, last: (None, vec![]) }
        }

        /// `windows`: görev çubuğunda düğmesi olan pencerelerimiz.
        pub fn show(&mut self, fill: Option<Fill>, windows: Vec<isize>) {
            let next = (fill, windows);
            if self.last != next {
                let _ = self.changes.send(next.clone());
                self.last = next;
            }
        }
    }

fn run(changes: &Receiver<(Option<Fill>, Vec<isize>)>, app_id: &HSTRING) {
    let mut progress = match unsafe { Progress::new(app_id) } {
        Ok(progress) => progress,
        Err(e) => return log::warn!("görev çubuğunda ilerleme yok: {e}"),
    };
    let mut current: (Option<Fill>, Vec<isize>) = (None, vec![]);
    let mut since = Instant::now();
    let mut changed = Instant::now();
    loop {
        // Gösterilecek bir şey yokken iş parçacığı uyur
        let wait = match current.0 {
            None => Duration::MAX,
            Some(Fill::Glow { .. }) => Duration::from_millis(40),
            // Uzun süre değişmeyen renkte (duraklatıldı, hata) görev çubuğu daha seyrek yoklanır
            Some(Fill::Part { .. }) if changed.elapsed() > Duration::from_secs(5) => Duration::from_millis(500),
            Some(Fill::Part { .. }) => Duration::from_millis(150),
        };
        let received = if wait == Duration::MAX { changes.recv().map_err(|_| RecvTimeoutError::Disconnected) } else { changes.recv_timeout(wait) };
        match received {
            Ok(next) => {
                if !matches!(current.0, Some(Fill::Glow { .. })) {
                    since = Instant::now();
                }
                current = next;
                changed = Instant::now();
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return,
        }
        let fill = current.0.map(|fill| match fill {
            Fill::Glow { .. } => glow(since.elapsed()),
            part => part,
        });
        unsafe { progress.show(fill, &current.1) };
    }
}

struct Progress {
    taskbar: ITaskbarList3,
    automation: IUIAutomation,
    is_our_button: IUIAutomationCondition,
    /// Düğmenin içindeki simgeyi görür; aramalar onu bulmaz.
    walker: IUIAutomationTreeWalker,
    /// Her ekranın görev çubuğu için bir tane.
    boxes: Vec<IconBox>,
    /// Kutu ne zamandır bulunamıyor?
    missing_since: Option<Instant>,
    /// Görev çubuğuna bildirilenler ve hangi pencereler için.
    reported: Vec<(isize, Fill)>,
}

impl Progress {
    unsafe fn new(app_id: &HSTRING) -> Result<Self> {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let taskbar: ITaskbarList3 = CoCreateInstance(&TaskbarList, None, CLSCTX_INPROC_SERVER)?;
        taskbar.HrInit()?;
        let automation: IUIAutomation = CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER)?;
        let id = VARIANT::from(format!("Appid: {app_id}").as_str());
        let is_our_button = automation.CreatePropertyCondition(UIA_AutomationIdPropertyId, &id)?;
        let walker = automation.RawViewWalker()?;
        Ok(Self { taskbar, automation, is_our_button, walker, boxes: vec![], missing_since: None, reported: vec![] })
    }

    unsafe fn show(&mut self, fill: Option<Fill>, windows: &[isize]) {
        // Penceresi olan her iş parçacığından beklenir.
        let mut message = MSG::default();
        while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
            DispatchMessageW(&message);
        }

        let Some(fill) = fill.filter(|_| !windows.is_empty()) else {
            self.boxes.clear();
            self.missing_since = None;
            return self.report(None, windows);
        };
        let bars = drawn_taskbars();
        self.boxes.retain(|b| bars.contains(&b.bar));
        for &bar in &bars {
            if !self.boxes.iter().any(|b| b.bar == bar) {
                self.boxes.push(IconBox::new(bar));
            }
        }
        let mut found = false;
        for b in &mut self.boxes {
            found |= b.show(fill, &self.automation, &self.is_our_button, &self.walker);
        }
        if found {
            self.missing_since = None;
        } else {
            self.missing_since.get_or_insert_with(Instant::now);
        }
        // Kutu bulunamıyorsa ince çizgi hiç yoktan iyidir.
        let lost = self.missing_since.is_some_and(|since| since.elapsed() > Duration::from_secs(3));
        self.report((bars.is_empty() || lost).then_some(fill), windows);
    }

    /// Çizimi görev çubuğuna bırakır.
    unsafe fn report(&mut self, fill: Option<Fill>, windows: &[isize]) {
        if fill.is_none() && self.reported.is_empty() {
            return;
        }
        let next: Vec<_> = windows.iter().filter_map(|&window| Some((window, fill?))).collect();
        for &(window, _) in &self.reported {
            if !next.iter().any(|n| n.0 == window) {
                let _ = self.taskbar.SetProgressState(HWND(window as *mut _), TBPF_NOPROGRESS);
            }
        }
        for &(window, fill) in next.iter().filter(|n| !self.reported.contains(n)) {
            let window = HWND(window as *mut _);
            let _ = match fill {
                Fill::Glow { .. } => self.taskbar.SetProgressState(window, TBPF_INDETERMINATE),
                Fill::Part { color, share } => {
                    let state = match color {
                        GREEN => TBPF_NORMAL,
                        YELLOW => TBPF_PAUSED,
                        _ => TBPF_ERROR,
                    };
                    let _ = self.taskbar.SetProgressState(window, state);
                    self.taskbar.SetProgressValue(window, (share * 1000.0) as u64, 1000)
                }
            };
        }
        self.reported = next;
    }
}

/// Windows 11 tarzındaki görev çubukları, asıl olan başta.
unsafe fn drawn_taskbars() -> Vec<isize> {
    let mut bars = vec![];
    for class in [w!("Shell_TrayWnd"), w!("Shell_SecondaryTrayWnd")] {
        let mut last = None;
        while let Ok(bar) = FindWindowExW(None, last, class, None) {
            if FindWindowExW(Some(bar), None, w!("Windows.UI.Composition.DesktopWindowContentBridge"), None).is_ok() {
                bars.push(bar.0 as isize);
            }
            last = Some(bar);
        }
    }
    bars
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Look {
    pub(super) area: RECT,
    pub(super) icon: Option<RECT>,
    pub(super) radius: f32,
    pub(super) fill: Fill,
}

/// Bir görev çubuğunda simgemizin kutusu.
struct IconBox {
    bar: isize,
    button: Option<IUIAutomationElement>,
    icon: Option<IUIAutomationElement>,
    found_at: Instant,
    next_search: Instant,
    pause: Duration,
    /// Kutunun üstündeki pencere.
    window: Option<HWND>,
    shown: Option<Look>,
}

impl IconBox {
    fn new(bar: isize) -> Self {
        let now = Instant::now();
        let pause = Duration::from_millis(100);
        Self { bar, button: None, icon: None, found_at: now, next_search: now, pause, window: None, shown: None }
    }

    /// `false`: bu görev çubuğunda düğmemiz yok.
    unsafe fn show(&mut self, fill: Fill, automation: &IUIAutomation, is_our_button: &IUIAutomationCondition, walker: &IUIAutomationTreeWalker) -> bool {
        let bar = HWND(self.bar as *mut _);
        if self.button.is_none() && Instant::now() >= self.next_search {
            self.button = automation.ElementFromHandle(bar).and_then(|bar| bar.FindFirst(TreeScope_Descendants, is_our_button)).ok();
            self.found_at = Instant::now();
            // Arama görev çubuğunu 0,1 saniyeye dek oyalar ve düğmemiz her çubukta yoktur.
            self.next_search = Instant::now() + self.pause;
            self.pause = (self.pause * 2).min(Duration::from_secs(5));
        }
        // Başka bir program açılıp kapandıkça düğme yer değiştirir.
        let Some(area) = self.button.as_ref().and_then(|button| place(button)) else {
            if self.button.take().is_some() {
                self.icon = None;
                self.next_search = Instant::now();
                self.pause = Duration::from_millis(100);
            }
            self.hide();
            return false;
        };
        if self.icon.is_none() {
            self.icon = self.button.as_ref().and_then(|button| icon_in(button, walker));
        }
        let icon = self.icon.as_ref().and_then(|icon| place(icon));
        // Yeni düğme önce görünmezdir, simgesi bir an sonra gelir.
        if icon.is_none() && self.found_at.elapsed() < Duration::from_secs(2) {
            return true;
        }

        let scale = GetDpiForWindow(bar) as f32 / 96.0;
        let look = Look { area: visible_part(area, scale), icon, radius: 4.0 * scale, fill };
        // Görev çubuğunu başka bir şey kaplıyor (tam ekran video gibi).
        let center = POINT { x: (look.area.left + look.area.right) / 2, y: (look.area.top + look.area.bottom) / 2 };
        if GetAncestor(WindowFromPoint(center), GA_ROOT) != bar {
            self.hide();
            return true;
        }
        if self.shown != Some(look) {
            match self.draw(&look) {
                Ok(()) => self.shown = Some(look),
                Err(e) => {
                    log::warn!("görev çubuğu ilerlemesi çizilemedi: {e}");
                    return false;
                }
            }
        }
        // Görev çubuğu tıklanınca öne gelir.
        if let Some(window) = self.window.filter(|&window| !is_above(window, bar)) {
            let _ = SetWindowPos(window, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
        }
        true
    }

    unsafe fn hide(&mut self) {
        if let (Some(window), Some(_)) = (self.window, self.shown.take()) {
            let _ = ShowWindow(window, SW_HIDE);
        }
    }

    unsafe fn draw(&mut self, look: &Look) -> Result<()> {
        let window = match self.window {
            Some(window) => window,
            None => {
                let style = WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TOPMOST;
                let window = CreateWindowExW(style, w!("Static"), None, WS_POPUP, 0, 0, 0, 0, None, None, None, None)?;
                *self.window.insert(window)
            }
        };
        let size = SIZE { cx: look.area.right - look.area.left, cy: look.area.bottom - look.area.top };
        let pixels = paint(look, size.cx, size.cy);

        let format = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: size.cx,
                biHeight: -size.cy, // ilk satır en üstteki
                biPlanes: 1,
                biBitCount: 32,
                ..Default::default()
            },
            ..Default::default()
        };
        let canvas = CreateCompatibleDC(None);
        let mut bits = std::ptr::null_mut();
        let drawn = CreateDIBSection(Some(canvas), &format, DIB_RGB_COLORS, &mut bits, None, 0).and_then(|bitmap| {
            std::ptr::copy_nonoverlapping(pixels.as_ptr(), bits.cast(), pixels.len());
            let before = SelectObject(canvas, bitmap.into());
            let blend = BLENDFUNCTION { BlendOp: AC_SRC_OVER as u8, SourceConstantAlpha: 255, AlphaFormat: AC_SRC_ALPHA as u8, ..Default::default() };
            let result = UpdateLayeredWindow(
                window,
                None,
                Some(&POINT { x: look.area.left, y: look.area.top }),
                Some(&size),
                Some(canvas),
                Some(&POINT::default()),
                COLORREF(0),
                Some(&blend),
                ULW_ALPHA,
            );
            SelectObject(canvas, before);
            let _ = DeleteObject(bitmap.into());
            result
        });
        let _ = DeleteDC(canvas);
        drawn?;
        let _ = ShowWindow(window, SW_SHOWNOACTIVATE);
        Ok(())
    }
}

impl Drop for IconBox {
    fn drop(&mut self) {
        if let Some(window) = self.window {
            let _ = unsafe { DestroyWindow(window) };
        }
    }
}

unsafe fn icon_in(button: &IUIAutomationElement, walker: &IUIAutomationTreeWalker) -> Option<IUIAutomationElement> {
    let mut child = walker.GetFirstChildElement(button).ok()?;
    while child.CurrentControlType().ok()? != UIA_ImageControlTypeId {
        child = walker.GetNextSiblingElement(&child).ok()?;
    }
    Some(child)
}

/// Görev çubuğundaki bir şeyin yeri, hâlâ varsa.
unsafe fn place(element: &IUIAutomationElement) -> Option<RECT> {
    element.CurrentBoundingRectangle().ok().filter(|r| r.right > r.left && r.bottom > r.top)
}

unsafe fn is_above(window: HWND, other: HWND) -> bool {
    let mut next = GetWindow(other, GW_HWNDPREV);
    while let Ok(above) = next {
        if above == window {
            return true;
        }
        next = GetWindow(above, GW_HWNDPREV);
    }
    false
}

/// Windows 11'in çizdiği kutu, fareye tepki veren düğmeden küçüktür.
pub(super) fn visible_part(button: RECT, scale: f32) -> RECT {
    let (x, y) = (2.0 * scale, 4.0 * scale);
    RECT {
        left: (button.left as f32 + x).round() as i32,
        top: (button.top as f32 + y).round() as i32,
        right: (button.right as f32 - x).round() as i32,
        bottom: (button.bottom as f32 - y).round() as i32,
    }
}

/// Renk simgenin arkasındadır: simgenin olduğu yer saydam kalır. Piksel başına mavi, yeşil,
/// kırmızı ve opaklık; renkler opaklıkla çarpılmış halde.
pub(super) fn paint(look: &Look, width: i32, height: i32) -> Vec<u8> {
    let color = match look.fill {
        Fill::Part { color, .. } => color,
        Fill::Glow { .. } => GREEN,
    };
    let mut pixels = Vec::with_capacity((width * height * 4) as usize);
    for y in 0..height {
        for x in 0..width {
            let strength = match look.fill {
                Fill::Part { share, .. } => (share * width as f32 - x as f32).clamp(0.0, 1.0),
                Fill::Glow { center } => (1.0 - ((x as f32 + 0.5) / width as f32 - center).abs() / GLOW_REACH).max(0.0),
            };
            let icon = look.icon.map_or(0.0, |icon| icon_at(icon, look.area.left + x, look.area.top + y));
            let opacity = OPACITY * strength * inside_corner(x, y, width, height, look.radius) * (1.0 - icon);
            let [r, g, b] = color.map(|channel| (f32::from(channel) * opacity).round() as u8);
            pixels.extend([b, g, r, (255.0 * opacity).round() as u8]);
        }
    }
    pixels
}

/// Pikselin ne kadarı yuvarlak köşeli kutunun içinde, 0-1.
fn inside_corner(x: i32, y: i32, width: i32, height: i32, radius: f32) -> f32 {
    let beyond = |at: i32, size: i32| {
        let at = at as f32 + 0.5;
        (radius - at).max(at - (size as f32 - radius)).max(0.0)
    };
    (radius + 0.5 - beyond(x, width).hypot(beyond(y, height))).clamp(0.0, 1.0)
}

/// Simge pikselin ne kadarını örtüyor, 0-1.
fn icon_at(icon: RECT, x: i32, y: i32) -> f32 {
    const POINTS: [f32; 2] = [0.25, 0.75];
    let logo = |at: f32, from: i32, to: i32| {
        let position = (at - from as f32) / (to - from) as f32 * LOGO as f32;
        (0.0..LOGO as f32).contains(&position).then_some(position as usize)
    };
    let mut sum = 0.0;
    for dx in POINTS {
        for dy in POINTS {
            if let (Some(column), Some(row)) = (logo(x as f32 + dx, icon.left, icon.right), logo(y as f32 + dy, icon.top, icon.bottom)) {
                sum += f32::from(LOGO_ALPHA[row * LOGO as usize + column]) / 255.0;
            }
        }
    }
    sum / 4.0
}
}

#[cfg(windows)]
pub use platform::Taskbar;

#[cfg(test)]
mod tests {
    use super::*;

    fn item(id: &str, status: Status, percent: i64) -> Item {
        Item { id: id.into(), status, total_size: 1000, downloaded_bytes: percent * 10, ..Item::default() }
    }
    fn part(color: [u8; 3], share: f32) -> Option<Fill> {
        Some(Fill::Part { color, share })
    }

    #[test]
    fn colour_and_amount_follow_the_downloads() {
        use Status::{Canceled, Completed, Downloading, Error, Paused};
        let mut batch = Batch::default();
        assert_eq!(batch.fill(&[item("eski", Paused, 40), item("bitmiş", Completed, 100)], false), None);
        assert_eq!(batch.fill(&[item("a", Downloading, 0)], false), part(GREEN, 0.05));
        assert_eq!(batch.fill(&[item("a", Downloading, 50), item("b", Downloading, 0)], false), part(GREEN, 0.25));
        // Biri bitince renk geri gitmez
        assert_eq!(batch.fill(&[item("a", Completed, 100), item("b", Downloading, 20)], false), part(GREEN, 0.6));
        assert_eq!(batch.fill(&[item("a", Completed, 100), item("b", Paused, 20)], false), part(YELLOW, 0.6));
        assert_eq!(batch.fill(&[item("a", Completed, 100), item("b", Canceled, 20)], false), None);
        // Yeni iş baştan dolar
        assert_eq!(batch.fill(&[item("a", Completed, 100), item("c", Downloading, 10)], false), part(GREEN, 0.1));
        assert_eq!(batch.fill(&[item("a", Completed, 100), item("c", Completed, 100)], false), None);
        assert_eq!(batch.fill(&[item("d", Downloading, 10)], false), part(GREEN, 0.1));
        assert_eq!(batch.fill(&[item("d", Error, 10)], false), part(RED, 1.0));
        let waiting = Item { retry_at: Some(1), ..item("d", Error, 10) };
        assert_eq!(batch.fill(&[waiting], false), part(YELLOW, 0.1));
        assert_eq!(batch.fill(&[], false), None);
    }

    #[test]
    fn an_error_stays_until_it_is_seen() {
        let failed = [item("a", Status::Error, 10)];
        let mut batch = Batch::default();
        batch.fill(&[item("a", Status::Downloading, 10)], false);
        assert_eq!(batch.fill(&failed, true), part(RED, 1.0));
        batch.seen = Instant::now().checked_sub(SEEN);
        assert_eq!(batch.fill(&failed, true), None);
        assert_eq!(batch.fill(&failed, false), None);
    }

    #[test]
    fn a_light_crosses_the_box_while_the_size_is_unknown() {
        let unknown = Item { total_size: 0, ..item("a", Status::Downloading, 0) };
        assert!(matches!(Batch::default().fill(&[unknown.clone()], false), Some(Fill::Glow { .. })));
        let video = Item { kind: ddm_core::item::Kind::Video, percent: Some(40), ..unknown };
        assert_eq!(Batch::default().fill(&[video], false), part(GREEN, 0.4));
        let at = |ms| match glow(Duration::from_millis(ms)) {
            Fill::Glow { center } => (center * 100.0).round(),
            other => panic!("{other:?}"),
        };
        assert_eq!((at(0), at(750), at(1500)), (-40.0, 50.0, -40.0));
    }

    /// %125 ölçekli ekranda ölçülen kutu: düğme 1334,1380 55x60, simge ortasında 30x30.
    #[cfg(windows)]
    #[test]
    fn colour_fills_the_box_but_not_the_icon() {
        use platform::{paint, visible_part, Look};
        use windows::Win32::Foundation::RECT;
        let button = RECT { left: 1334, top: 1380, right: 1389, bottom: 1440 };
        let area = visible_part(button, 1.25);
        assert_eq!(area, RECT { left: 1337, top: 1385, right: 1387, bottom: 1435 });

        let icon = Some(RECT { left: 1347, top: 1395, right: 1377, bottom: 1425 });
        let look = Look { area, icon, radius: 5.0, fill: Fill::Part { color: GREEN, share: 0.5 } };
        let pixels = paint(&look, 50, 50);
        let at = |x: usize, y: usize| <[u8; 4]>::try_from(&pixels[(y * 50 + x) * 4..][..4]).unwrap();
        let green = [34, 97, 0, 115];
        assert_eq!((at(1, 25), at(24, 3), at(24, 46)), (green, green, green));
        assert_eq!((at(25, 3), at(48, 25)), ([0; 4], [0; 4])); // henüz dolmadı
        assert_eq!(at(24, 25), [0; 4]); // simge
        assert_eq!(at(0, 0), [0; 4]); // yuvarlak köşe
    }
}
