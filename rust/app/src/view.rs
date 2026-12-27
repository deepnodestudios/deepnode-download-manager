//! Ana pencere ve uygulamanın arayüz tarafı. Her şey arayüz iş parçacığında çalışır; arka plandaki
//! işler sonucu `on_ui` ile buraya gönderir.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashSet, VecDeque};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::Arc;
use std::time::{Duration, Instant};

use ddm_core::capture::Prompt;
use ddm_core::item::{Item, Priority, Status};
use ddm_core::storage::Queue;
use ddm_core::update::UpdateInfo;
use ddm_core::{AppEvent, Core};
use serde_json::json;
use slint::winit_030::{winit, WinitWindowAccessor};
use slint::{CloseRequestResponse, ComponentHandle, Global, Model, ModelRc, SharedString, Timer, TimerMode, VecModel};

use crate::instance::Instance;
use crate::list::{can_pause, can_start, is_running, is_unfinished, Listing, Look};
use crate::menu::{Menu, MenuItem};
use crate::texts::{self, join, speed, time_left};
use crate::taskbar::{Batch, Taskbar};
use crate::win;
use crate::{handle_of, AddWindow, Column, CompleteWindow, CountdownWindow, Dialog, Fact, Fonts, MainWindow, MenuWindow, NavItem, Panel, ProgressWindow, Row, Tray, T};

const REFRESH: Duration = Duration::from_millis(200);
/// Hız eğrisinde bir dakika
const HISTORY: usize = 60;
/// Hız sınırı menüsündeki hazır değerler, MB/sn
const LIMITS: [i64; 6] = [1, 2, 5, 10, 20, 50];
const WEBSITE: &str = "https://deepnodestudios.net/DDM/";
const NAME: &str = "DeepNode Download Manager";

thread_local! {
    static APP: RefCell<Option<Rc<App>>> = const { RefCell::new(None) };
}
/// Yeni pencerelerin başlık çubuğu da temaya uysun
static DARK: AtomicBool = AtomicBool::new(true);
/// Şu an kurulan pencere menüdür: görev çubuğunda görünmez
pub static IS_MENU: AtomicBool = AtomicBool::new(false);

/// Arayüz iş parçacığında çalıştırır (her yerden çağrılabilir).
pub fn on_ui(action: impl FnOnce(&Rc<App>) + Send + 'static) {
    let _ = slint::invoke_from_event_loop(move || {
        if let Some(app) = APP.with_borrow(Clone::clone) {
            action(&app);
        }
    });
}

pub struct App {
    pub core: Arc<Core>,
    pub window: MainWindow,
    tray: Tray,
    taskbar: RefCell<(Batch, Taskbar)>,
    lang: Cell<&'static str>,
    dark: Cell<bool>,
    ids: Cell<u64>,
    pub rows: Rc<VecModel<Row>>,
    pub nav: Rc<VecModel<NavItem>>,
    pub columns: Rc<VecModel<Column>>,
    pub facts: Rc<VecModel<Fact>>,
    pub list: RefCell<Listing>,
    pub menu: Menu,
    revision: Cell<u64>,
    speeds: RefCell<VecDeque<f64>>,
    ticks: Cell<u32>,
    timer: Timer,

    pub adds: RefCell<Vec<Rc<crate::small::Add>>>,
    pub progress: RefCell<BTreeMap<String, ProgressWindow>>,
    pub complete: RefCell<Vec<(u64, CompleteWindow)>>,
    pub countdown: RefCell<Option<(CountdownWindow, Timer)>>,
    pub dialogs: crate::dialogs::State,

    toast_timer: Timer,
    /// Listeden kaldırılan son kayıtlar: "Geri al" için
    removed: RefCell<Vec<(usize, Item)>>,
    clipboard: Cell<u32>,
    /// Uygulamanın kendi kopyaladığı metin yeni indirme sanılmasın
    copied: RefCell<String>,
    awake: Cell<bool>,
    online: Cell<bool>,
    last_tick: Cell<Instant>,
    last_wall: Cell<i64>,
    tray_hint: Cell<bool>,
    takes_drops: Cell<bool>,
    pub update: RefCell<Option<UpdateInfo>>,
    notified_version: RefCell<String>,
    update_dismissed: Cell<bool>,
    extension_dismissed: Cell<bool>,
}

/// Tema, yazı tipi ve metinler her pencerede aynı.
pub trait Dress: ComponentHandle + Sized + 'static {
    fn set_look(&self, dark: bool, rtl: bool, font: SharedString);
}
macro_rules! dress {
    ($($window:ty),*) => { $(impl Dress for $window {
        fn set_look(&self, dark: bool, rtl: bool, font: SharedString) {
            self.set_dark(dark);
            self.set_rtl(rtl);
            self.set_text_font(font);
        }
    })* };
}
dress!(MainWindow, AddWindow, ProgressWindow, CompleteWindow, CountdownWindow, MenuWindow);

fn speak<'a, C>(component: &'a C, lang: &str)
where
    T<'a>: Global<'a, C>,
{
    let t = T::get(component);
    t.on_tr(|lang, key| texts::tr(&lang, &key).into());
    t.on_fill(|lang, key, value| texts::fill_one(&lang, &key, &value).into());
    t.on_count(|lang, key, n| texts::count(&lang, &key, n.into()).into());
    t.set_lang(lang.into());
}

pub fn dress<'a, W: Dress>(window: &'a W, app: &App)
where
    T<'a>: Global<'a, W>,
    Fonts<'a>: Global<'a, W>,
{
    speak(window, app.lang());
    Fonts::get(window).set_mono(texts::mono_font().into());
    window.set_look(app.dark.get(), app.rtl(), texts::font(app.lang()).into());
}

/// Pencerenin başlık çubuğu: içerikle aynı zemin, kenarlık ve yazı.
#[cfg(windows)]
struct Frame {
    theme: winit::window::Theme,
    back: winit::platform::windows::Color,
    border: winit::platform::windows::Color,
    text: winit::platform::windows::Color,
}

#[cfg(windows)]
fn frame() -> Frame {
    use winit::platform::windows::Color;
    // Renkler ui/look.slint içindeki `ground`, `line` ve `text` ile aynı
    if DARK.load(Relaxed) {
        Frame {
            theme: winit::window::Theme::Dark,
            back: Color::from_rgb(0x0e, 0x11, 0x17),
            border: Color::from_rgb(0x23, 0x29, 0x36),
            text: Color::from_rgb(0xee, 0xf2, 0xf8),
        }
    } else {
        Frame {
            theme: winit::window::Theme::Light,
            back: Color::from_rgb(0xf1, 0xf4, 0xf9),
            border: Color::from_rgb(0xdf, 0xe5, 0xee),
            text: Color::from_rgb(0x14, 0x1c, 0x2a),
        }
    }
}

#[cfg(not(windows))]
fn current_theme() -> winit::window::Theme {
    if DARK.load(Relaxed) {
        winit::window::Theme::Dark
    } else {
        winit::window::Theme::Light
    }
}

/// Yalnız değişen satırları yazar: liste her çeyrek saniyede baştan çizilmesin.
pub fn sync<M: Clone + PartialEq + 'static>(model: &VecModel<M>, new: Vec<M>) {
    let old = model.row_count();
    for (index, item) in new.iter().enumerate().take(old) {
        if model.row_data(index).as_ref() != Some(item) {
            model.set_row_data(index, item.clone());
        }
    }
    if new.len() < old {
        for index in (new.len()..old).rev() {
            model.remove(index);
        }
    } else if new.len() > old {
        model.extend(new.into_iter().skip(old));
    }
}

pub fn run(core: Arc<Core>, instance: Instance, args: Vec<String>) -> Result<(), slint::PlatformError> {
    let settings = core.store.settings();
    DARK.store(is_dark(&settings.theme), Relaxed);
    slint::BackendSelector::new()
        .backend_name("winit".into())
        .renderer_name("software".into())
        .with_winit_window_attributes_hook(|attributes| {
            #[cfg(windows)]
            {
                use winit::platform::windows::{CornerPreference, WindowAttributesExtWindows};
                let frame = frame();
                attributes
                    .with_theme(Some(frame.theme))
                    .with_corner_preference(CornerPreference::Round)
                    .with_title_background_color(Some(frame.back))
                    .with_title_text_color(frame.text)
                    .with_border_color(Some(frame.border))
                    // Bırakılan bağlantıları `drop.rs` karşılar; winit yalnız dosya alır
                    .with_drag_and_drop(false)
                    .with_skip_taskbar(IS_MENU.load(Relaxed))
            }
            #[cfg(not(windows))]
            {
                attributes
                    .with_theme(Some(current_theme()))
                    .with_drag_and_drop(true)
            }
        })
        .select()?;
    core.set_recycler(win::recycle);

    let look: Look = std::fs::read(core.store.data_dir.join("ui.json")).ok().and_then(|t| serde_json::from_slice(&t).ok()).unwrap_or_default();
    let app = Rc::new(App {
        window: MainWindow::new()?,
        tray: Tray::new()?,
        taskbar: RefCell::new((Batch::default(), Taskbar::new(win::app_id()))),
        lang: Cell::new(texts::resolve(&settings.language, &win::system_language())),
        dark: Cell::new(DARK.load(Relaxed)),
        ids: Cell::new(1),
        rows: Rc::default(),
        nav: Rc::default(),
        columns: Rc::default(),
        facts: Rc::default(),
        list: RefCell::new(Listing::new(look)),
        menu: Menu::default(),
        revision: Cell::new(0),
        speeds: RefCell::new(VecDeque::from(vec![0.0; HISTORY])),
        ticks: Cell::new(0),
        timer: Timer::default(),
        adds: RefCell::default(),
        progress: RefCell::default(),
        complete: RefCell::default(),
        countdown: RefCell::default(),
        dialogs: Default::default(),
        toast_timer: Timer::default(),
        removed: RefCell::default(),
        clipboard: Cell::new(win::clipboard_version()),
        copied: RefCell::default(),
        awake: Cell::new(false),
        online: Cell::new(win::online()),
        last_tick: Cell::new(Instant::now()),
        last_wall: Cell::new(ddm_core::now_ms()),
        tray_hint: Cell::new(false),
        takes_drops: Cell::new(false),
        update: RefCell::default(),
        notified_version: RefCell::default(),
        update_dismissed: Cell::new(false),
        extension_dismissed: Cell::new(false),
        core,
    });
    app.window.set_rows(ModelRc::from(app.rows.clone()));
    app.window.set_nav(ModelRc::from(app.nav.clone()));
    app.window.set_columns(ModelRc::from(app.columns.clone()));
    app.window.set_facts(ModelRc::from(app.facts.clone()));
    app.connect();
    app.connect_dialogs();
    // "Hepsi bitince" tek seferliktir: dünkü seçim bugün bilgisayarı kapatmasın
    if settings.after_all_complete != "nothing" {
        app.set_when_done("nothing");
    }
    app.apply_settings();
    APP.set(Some(app.clone()));

    // Olaylar sunucu başlamadan dinlenmeli
    let mut events = app.core.subscribe();
    app.core.rt.spawn(async move {
        loop {
            match events.recv().await {
                Ok(event) => on_ui(move |app| app.on_event(event)),
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                Err(_) => return,
            }
        }
    });
    let port = std::env::var("DN_PORT").ok().and_then(|p| p.parse().ok()).unwrap_or(5000);
    app.core.start_services(port, false);
    app.core.rt.spawn(instance.listen(|args| on_ui(move |app| app.open_args(&args, true))));

    let autostart = args.iter().any(|a| matches!(a.as_str(), "--hidden" | "--minimized" | "--opened-at-login" | "-m" | "/hidden"));
    let hidden = args.iter().any(|a| a == "--hidden") || (autostart && settings.start_minimized);
    let look = app.list.borrow().look.clone();
    app.window.window().set_size(slint::LogicalSize::new(look.width, look.height));
    app.window.window().set_maximized(look.maximized);
    app.window.set_details_open(look.details);
    app.refresh();
    if !hidden {
        app.window.show()?;
    }
    app.tray.show()?;
    app.open_args(&args, false);

    let weak = Rc::downgrade(&app);
    app.timer.start(TimerMode::Repeated, REFRESH, move || {
        if let Some(app) = weak.upgrade() {
            app.tick();
        }
    });
    app.watch_updates();
    let result = slint::run_event_loop_until_quit();
    app.save_look();
    win::keep_awake(false);
    APP.set(None);
    result
}

fn is_dark(theme: &str) -> bool {
    match theme {
        "dark" => true,
        "light" => false,
        _ => win::prefers_dark(),
    }
}

impl App {
    pub fn lang(&self) -> &'static str {
        self.lang.get()
    }
    pub fn rtl(&self) -> bool {
        self.lang() == "ar"
    }
    pub fn tr(&self, key: &str) -> String {
        texts::tr(self.lang(), key)
    }
    pub fn fill(&self, key: &str, values: &[(&str, &str)]) -> String {
        texts::fill(self.lang(), key, values)
    }
    pub fn count(&self, key: &str, n: usize) -> String {
        texts::count(self.lang(), key, n as i64)
    }
    pub fn error(&self, message: &str) -> String {
        texts::error(self.lang(), message)
    }
    pub fn percent(&self, n: i64) -> String {
        self.fill("percent", &[("n", &n.to_string())])
    }
    pub fn next_id(&self) -> u64 {
        self.ids.replace(self.ids.get() + 1)
    }
    pub fn queue_name(&self, queue: &Queue) -> String {
        match queue.id.as_str() {
            // Hazır kuyruklar adları değiştirilmedikçe dile uyar
            "main" => self.tr("queue_main"),
            "sync" => self.tr("queue_sync"),
            _ => queue.name.clone(),
        }
    }
    pub fn category_name(&self, category: &str) -> String {
        self.tr(&format!("cat_{}", if category.is_empty() { "General" } else { category }))
    }
    pub fn status_text(&self, item: &Item) -> String {
        if item.status == Status::Error && item.retry_at.is_some() {
            return self.tr("st_waiting");
        }
        self.tr(&format!("st_{}", item.status.name()))
    }

    fn connect(self: &Rc<Self>) {
        let w = &self.window;
        macro_rules! link {
            (|$app:ident $(, $arg:ident)*| $body:expr) => {{
                let weak = Rc::downgrade(self);
                move |$($arg),*| {
                    if let Some($app) = weak.upgrade() {
                        $body
                    }
                }
            }};
        }
        w.on_act(link!(|app, action| app.act(&action)));
        self.tray.on_act(link!(|app, action| app.act(&action)));
        w.on_filter_chosen(link!(|app, filter| {
            app.set_filter(&filter);
            app.window.invoke_focus_list();
        }));
        w.on_queue_menu(link!(|app, id| app.queue_menu(id.trim_start_matches("queue:"))));
        w.on_search_edited(link!(|app, text| app.set_search(&text)));
        w.on_scrolled(link!(|app| app.show_rows()));
        w.on_row_clicked(link!(|app, id, control, shift| app.select(&id, control, shift)));
        w.on_row_toggled(link!(|app, id| app.select(&id, true, false)));
        w.on_row_opened(link!(|app, id| {
            if let Some(item) = app.core.download(&id) {
                app.open_item(&item);
            }
        }));
        w.on_row_menu(link!(|app, id| app.open_menu(&id)));
        w.on_row_act(link!(|app, id, action| app.act_on(&id, &action)));
        w.on_row_drag(link!(|app, id| {
            let path = app.core.download(&id).filter(|i| i.status == Status::Completed).and_then(|i| i.path().map(|p| p.to_path_buf()));
            if let Some(path) = path.filter(|p| p.is_file()) {
                if let Err(e) = win::drag_file(handle_of(&app.window), &path) {
                    log::warn!("sürükleme: {e}");
                }
            }
        }));
        w.on_span_selected(link!(|app, from, to| app.select_span(from, to)));
        w.on_toggle_all(link!(|app| app.toggle_all()));
        w.on_clear_selection(link!(|app| app.clear_selection()));
        w.on_sort(link!(|app, column| app.sort_by(&column)));
        w.on_column_resized(link!(|app, id, by| app.resize_column(&id, |width| width + by)));
        w.on_column_fit(link!(|app, id| app.fit_column(&id)));
        w.on_column_moved(link!(|app, id, by| app.move_column(&id, by)));
        w.on_header_menu(link!(|app| app.column_menu()));
        w.on_detail_act(link!(|app, action| {
            let id = app.window.get_detail().id;
            app.act_on(&id, &action);
        }));
        w.on_toast_clicked(link!(|app| app.undo()));
        let weak = Rc::downgrade(self);
        w.on_list_key(move |key, control, shift| weak.upgrade().is_some_and(|app| app.list_key(&key, control, shift)));
        let weak = Rc::downgrade(self);
        w.window().on_close_requested(move || {
            let Some(app) = weak.upgrade() else { return CloseRequestResponse::HideWindow };
            app.save_look();
            if app.core.store.with_settings(|s| s.minimize_to_tray_on_close) {
                if !app.tray_hint.replace(true) {
                    win::notify(NAME, &app.tr("still_running"), &[], |_| on_ui(|app| app.show_window()));
                }
            } else {
                let _ = slint::quit_event_loop();
            }
            CloseRequestResponse::HideWindow
        });
        #[cfg(not(windows))]
        w.window().on_winit_window_event(|window, event| {
            use slint::winit_030::EventResult;
            use winit::event::{ElementState, MouseButton, WindowEvent};
            match event {
                WindowEvent::CursorMoved { position, .. } => {
                    window.with_winit_window(|winit_win| {
                        let origin = winit_win.outer_position().unwrap_or_default();
                        let area = winit_win
                            .current_monitor()
                            .map(|m| {
                                let p = m.position();
                                let s = m.size();
                                (p.x, p.y, p.x + s.width as i32, p.y + s.height as i32)
                            })
                            .unwrap_or((0, 0, 1280, 800));
                        win::record_cursor(
                            origin.x + position.x.round() as i32,
                            origin.y + position.y.round() as i32,
                            area,
                        );
                    });
                }
                WindowEvent::MouseInput { button: MouseButton::Right, state, .. } => {
                    win::record_right_button(*state == ElementState::Pressed);
                }
                WindowEvent::Focused(focused) => {
                    win::record_focused(*focused);
                }
                WindowEvent::HoveredFile(_) => {
                    on_ui(|app| app.window.set_dropping(true));
                }
                WindowEvent::HoveredFileCancelled => {
                    on_ui(|app| app.window.set_dropping(false));
                }
                WindowEvent::DroppedFile(path) => {
                    let urls = crate::drop::urls_in_file(&path.to_string_lossy());
                    on_ui(move |app| {
                        app.window.set_dropping(false);
                        app.add_urls(urls, "no_link_dropped");
                    });
                }
                _ => {}
            }
            EventResult::Propagate
        });
    }

    // ---- Ayarların etkisi ----

    pub fn apply_settings(self: &Rc<Self>) {
        let settings = self.core.store.settings();
        self.lang.set(texts::resolve(&settings.language, &win::system_language()));
        self.apply_theme(is_dark(&settings.theme));
        speak(&self.tray, self.lang());
        self.window.set_display_font(texts::display_font(self.lang()).into());
        self.settings_changed();
        win::register(settings.launch_on_startup, settings.start_minimized);
        self.window.set_scheduler_on(settings.scheduler_enabled || self.core.store.queues().iter().any(|q| q.scheduler_enabled));

        let limit = settings.global_speed_limit_kbps;
        self.window.set_limited(limit > 0);
        self.window.set_limit(if limit > 0 { self.fill("limited_to", &[("speed", &speed(self.lang(), limit * 1024))]) } else { self.tr("no_limit") }.into());
        self.window.set_when_done_set(settings.after_all_complete != "nothing");
        self.window.set_when_done(self.tr(&format!("chip_{}", settings.after_all_complete)).into());
        self.show_columns();
        self.revision.set(0);
    }

    fn apply_theme(&self, dark: bool) {
        DARK.store(dark, Relaxed);
        self.dark.set(dark);
        win::dark_menus(dark);
        fn paint<'a, W: Dress>(window: &'a W, app: &App)
        where
            T<'a>: Global<'a, W>,
            Fonts<'a>: Global<'a, W>,
        {
            dress(window, app);
            #[cfg(windows)]
            {
                use winit::platform::windows::WindowExtWindows;
                let frame = frame();
                window.window().with_winit_window(|w| {
                    w.set_theme(Some(frame.theme));
                    w.set_title_background_color(Some(frame.back));
                    w.set_title_text_color(frame.text);
                    w.set_border_color(Some(frame.border));
                });
            }
            #[cfg(not(windows))]
            {
                let theme = current_theme();
                window.window().with_winit_window(|w| {
                    w.set_theme(Some(theme));
                });
            }
        }
        paint(&self.window, self);
        self.adds.borrow().iter().for_each(|a| paint(&a.window, self));
        self.progress.borrow().values().for_each(|p| paint(p, self));
        self.complete.borrow().iter().for_each(|(_, c)| paint(c, self));
        if let Some((window, _)) = self.countdown.borrow().as_ref() {
            paint(window, self);
        }
    }

    pub fn save_look(&self) {
        let window = self.window.window();
        let mut list = self.list.borrow_mut();
        if window.is_visible() && !window.is_minimized() {
            list.look.maximized = window.is_maximized();
            if !window.is_maximized() {
                let size = window.size().to_logical(window.scale_factor());
                (list.look.width, list.look.height) = (size.width, size.height);
            }
        }
        if let Err(e) = std::fs::write(self.core.store.data_dir.join("ui.json"), serde_json::to_vec_pretty(&list.look).unwrap_or_default()) {
            log::warn!("görünüm kaydedilemedi: {e}");
        }
    }

    // ---- Düzenli işler ----

    fn tick(self: &Rc<Self>) {
        let ticks = self.ticks.replace(self.ticks.get().wrapping_add(1));
        let revision = self.core.revision();
        if self.revision.replace(revision) != revision {
            // Tepsideyken liste çizilmez; pencere açılırken tazelenir
            if self.window.window().is_visible() {
                self.refresh();
            }
            self.update_progress();
            self.update_dialog();
            self.show_taskbar(&self.core.downloads());
        }
        if !ticks.is_multiple_of(5) {
            return;
        }
        // Saniyede bir
        let items = self.core.downloads();
        self.watch_speed(&items);
        self.show_taskbar(&items);
        self.watch_clipboard();
        self.show_columns();
        if !self.takes_drops.get() && self.window.window().is_visible() {
            let handle = handle_of(&self.window);
            if handle != 0 {
                self.takes_drops.set(true);
                crate::drop::accept_drops(handle);
            }
        }
        if ticks.is_multiple_of(10) && self.core.store.with_settings(|s| s.theme == "system") && win::prefers_dark() != self.dark.get() {
            self.apply_theme(win::prefers_dark());
        }
        if ticks.is_multiple_of(25) {
            self.watch_connection();
            self.show_banners();
            self.show_extension();
        }
    }

    /// Görev çubuğundaki simgenin kutusu ilerlemeyle dolar.
    fn show_taskbar(&self, items: &[Item]) {
        let main = handle_of(&self.window);
        let mut windows: Vec<isize> = self.progress.borrow().values().map(handle_of).collect();
        if self.window.window().is_visible() {
            windows.push(main);
        }
        windows.retain(|w| *w != 0);
        let (batch, taskbar) = &mut *self.taskbar.borrow_mut();
        let fill = batch.fill(items, win::in_front(main));
        taskbar.show(fill, windows);
    }

    fn watch_speed(&self, items: &[Item]) {
        let mut done = (0i64, 0i64);
        let mut now = 0;
        let mut active = 0;
        for item in items.iter().filter(|i| i.status.is_active()) {
            now += item.speed;
            if !item.preflight {
                active += 1;
                if item.total_size > 0 {
                    done = (done.0 + item.downloaded_bytes.min(item.total_size), done.1 + item.total_size);
                }
            }
        }
        let progress = match (active, done.1) {
            (0, _) => None,
            (_, 0) => Some(-1.0),
            _ => Some(done.0 as f32 / done.1 as f32),
        };
        let status = match progress {
            None => NAME.to_string(),
            Some(p) => {
                let percent = if p >= 0.0 { self.percent((p * 100.0) as i64) } else { String::new() };
                join(&["DeepNode", &percent, &speed(self.lang(), now)])
            }
        };
        self.tray.set_status(status.into());
        let awake = active > 0 && self.core.store.with_settings(|s| s.prevent_sleep);
        if self.awake.replace(awake) != awake {
            win::keep_awake(awake);
        }

        let mut speeds = self.speeds.borrow_mut();
        speeds.pop_front();
        speeds.push_back(now as f64);
        if self.window.window().is_visible() {
            let shape = curve(speeds.make_contiguous(), f64::from(self.window.get_panel_width()), 88.0, self.rtl());
            self.window.set_curve(shape.into());
        }
    }

    /// Üst panel: toplam hız ya da durum, kalan süre, toplu durdurma/sürdürme.
    pub fn show_hero(&self, items: &[Item]) {
        let lang = self.lang();
        let active: Vec<&Item> = items.iter().filter(|i| i.status.is_active()).collect();
        let waiting = items.iter().filter(|i| is_running(i)).count() - active.len();
        let paused = items.iter().filter(|i| is_unfinished(i)).count();
        let (headline, summary) = if !active.is_empty() {
            let now: i64 = active.iter().map(|i| i.speed).sum();
            let known = active.iter().all(|i| i.total_size > 0);
            let rest: i64 = items.iter().filter(|i| is_running(i)).map(|i| (i.total_size - i.downloaded_bytes).max(0)).sum();
            let left = if known && now > 0 { time_left(lang, rest / now) } else { String::new() };
            let queued = if waiting > 0 { self.count("waiting_count", waiting) } else { String::new() };
            (if now > 0 { speed(lang, now) } else { self.tr("hero_connecting") }, join(&[&self.count("running_count", active.len()), &queued, &left]))
        } else if waiting > 0 {
            (self.tr("hero_waiting"), self.count("waiting_count", waiting))
        } else if paused > 0 {
            (self.tr("hero_idle"), self.count("unfinished_count", paused))
        } else {
            (self.tr("hero_idle"), self.tr("hero_hint"))
        };
        self.window.set_headline(headline.into());
        self.window.set_summary(summary.into());
        self.window.set_bulk(if !active.is_empty() || waiting > 0 { "pause" } else if paused > 0 { "resume" } else { "" }.into());
    }

    fn watch_connection(&self) {
        let online = win::online();
        let returned = online && !self.online.replace(online);
        // Saat, geçen süreden çok ilerlediyse bilgisayar uykudaydı
        let (elapsed, wall) = (self.last_tick.replace(Instant::now()).elapsed(), ddm_core::now_ms());
        let slept = wall - self.last_wall.replace(wall) > elapsed.as_millis() as i64 + 20_000 || elapsed > Duration::from_secs(60);
        if returned || slept {
            let core = self.core.clone();
            self.core.rt.spawn(async move {
                tokio::time::sleep(Duration::from_secs(if slept { 8 } else { 1 })).await; // ağın bağlanmasına pay
                core.retry_network_errors();
            });
        }
    }

    fn watch_clipboard(self: &Rc<Self>) {
        if !self.core.store.with_settings(|s| s.clipboard_watch && s.capture_enabled) {
            return;
        }
        let version = win::clipboard_version();
        if self.clipboard.replace(version) == version {
            return;
        }
        let text = win::clipboard_text();
        if text.is_empty() || text == *self.copied.borrow() || text.len() > 200_000 {
            return;
        }
        let urls: Vec<String> = find_urls(&text).into_iter().filter(|u| self.is_file_link(u)).collect();
        match urls.as_slice() {
            [] => {}
            [url] if text.trim() == url => self.core.prompt(Prompt { url: url.clone(), ..Prompt::default() }, Default::default()),
            [_] => {} // cümle içindeki tek adres: kullanıcı yazıyı kopyalamış
            _ => self.open_batch(urls),
        }
    }

    /// Uzantısız sayfa adresleri sayılmaz: içinde bağlantı geçen sıradan metin pencere açmasın.
    fn is_file_link(&self, url: &str) -> bool {
        !ddm_core::storage::url_ext(url).is_empty()
            && self.core.store.with_settings(|s| s.enable_file_filtering)
            && self.core.store.should_capture(url, "", "")
    }

    fn watch_updates(self: &Rc<Self>) {
        let core = self.core.clone();
        self.core.rt.spawn(async move {
            tokio::time::sleep(Duration::from_secs(12)).await;
            loop {
                if let Ok(info) = core.check_update().await {
                    on_ui(move |app| app.found_update(info));
                }
                tokio::time::sleep(Duration::from_secs(6 * 3600)).await;
            }
        });
    }

    pub fn found_update(self: &Rc<Self>, info: UpdateInfo) {
        if info.available && *self.notified_version.borrow() != info.latest {
            *self.notified_version.borrow_mut() = info.latest.clone();
            self.update_dismissed.set(false);
            win::notify(&self.fill("update_ready", &[("version", &info.latest)]), &self.tr("update_notice"), &[], |_| {
                on_ui(|app| {
                    app.show_window();
                    app.act("update");
                });
            });
        }
        *self.update.borrow_mut() = Some(info);
        self.show_banners();
    }

    fn show_banners(&self) {
        let update = self.update.borrow().as_ref().filter(|u| u.available && !self.update_dismissed.get()).map(|u| self.fill("update_ready", &[("version", &u.latest)]));
        self.window.set_update_notice(update.unwrap_or_default().into());
        let old = self.core.extension_status().stale() && !self.extension_dismissed.get();
        self.window.set_extension_warning(if old { self.tr("extension_old") } else { String::new() }.into());
    }

    // ---- Kısa bildirim ----

    pub fn toast(self: &Rc<Self>, text: &str) {
        self.show_toast(text, "", 4);
    }

    fn show_toast(self: &Rc<Self>, text: &str, button: &str, seconds: u64) {
        self.window.set_toast(text.into());
        self.window.set_toast_button(button.into());
        let weak = Rc::downgrade(self);
        self.toast_timer.start(TimerMode::SingleShot, Duration::from_secs(seconds), move || {
            if let Some(app) = weak.upgrade() {
                app.window.set_toast("".into());
                app.removed.borrow_mut().clear();
            }
        });
    }

    /// Kayıtları listeden kaldırır. Yalnız kayıtları kaldırılan bitmiş indirmeler geri alınabilir.
    pub fn remove(self: &Rc<Self>, ids: &[String], with_files: bool) {
        if ids.is_empty() {
            return;
        }
        let (done, unfinished): (Vec<Item>, Vec<Item>) =
            ids.iter().filter_map(|id| self.core.download(id)).partition(|i| i.status == Status::Completed);
        unfinished.iter().for_each(|i| self.core.delete(&i.id, true));
        if with_files {
            done.iter().for_each(|i| self.core.delete(&i.id, true));
            return self.toast(&self.count("recycled_count", ids.len()));
        }
        let done: Vec<String> = done.into_iter().map(|i| i.id).collect();
        let taken = self.core.take_records(&done);
        let undo = !taken.is_empty() && unfinished.is_empty();
        *self.removed.borrow_mut() = if undo { taken } else { vec![] };
        self.show_toast(&self.count("removed_count", ids.len()), &if undo { self.tr("undo") } else { String::new() }, if undo { 8 } else { 4 });
    }

    fn undo(self: &Rc<Self>) {
        let records = self.removed.borrow_mut().split_off(0);
        self.window.set_toast("".into());
        self.toast_timer.stop();
        if !records.is_empty() {
            self.core.restore_records(records);
            self.refresh();
        }
        self.window.invoke_focus_list();
    }

    // ---- Olaylar ----

    fn on_event(self: &Rc<Self>, event: AppEvent) {
        match event {
            AppEvent::PromptAdd(prompt) => self.open_add(prompt),
            AppEvent::PromptBatch(urls) => self.open_batch(urls),
            AppEvent::OpenProgress(id) => {
                if self.core.store.with_settings(|s| s.show_progress_window) {
                    self.open_progress(id);
                }
            }
            AppEvent::Completed(item) => {
                let settings = self.core.store.settings();
                if settings.sound_notifications {
                    win::beep();
                }
                // Aynı haberi iki kez vermeyelim: pencere açılıyorsa bildirim gösterilmez
                if settings.show_complete_dialog {
                    self.open_complete(&item);
                } else if settings.notify_on_complete {
                    let id = item.id.clone();
                    let buttons = [("open", self.tr("open")), ("reveal", self.tr("show_in_folder"))];
                    win::notify(&self.tr("done_title"), &item.filename, &buttons, move |button| {
                        let id = id.clone();
                        on_ui(move |app| app.act_on(&id, if button.is_empty() { "reveal" } else { &button }));
                    });
                }
                self.update_progress();
            }
            AppEvent::AllComplete => {
                let action = self.core.store.with_settings(|s| s.after_all_complete.clone());
                if action != "nothing" {
                    self.set_when_done("nothing");
                }
                self.finish(&action);
            }
            AppEvent::SchedulerAction(action) => self.finish(&action),
            AppEvent::VirusFound { filename } => {
                let text = self.fill("virus_text", &[("file", &filename)]);
                win::notify(&self.tr("virus_title"), &text, &[], |_| on_ui(|app| app.show_window()));
                self.show_window();
                self.message(&self.tr("virus_title"), &text);
            }
            AppEvent::SettingsChanged => self.apply_settings(),
            AppEvent::QuitForUpdate => drop(slint::quit_event_loop()),
            AppEvent::ShowWindow => self.show_window(),
            AppEvent::ServerReady(port) => log::info!("sunucu hazır: {port}"),
            AppEvent::ServerFailed(e) => {
                log::error!("sunucu açılamadı: {e}");
                self.show_window();
                self.message(NAME, &self.tr("server_failed"));
            }
        }
    }

    fn finish(self: &Rc<Self>, action: &str) {
        match action {
            "exit" => drop(slint::quit_event_loop()),
            "shutdown" | "sleep" => self.open_countdown(action),
            _ => {}
        }
    }

    pub fn show_window(&self) {
        if !self.window.window().is_visible() {
            self.revision.set(0);
            self.refresh();
        }
        if let Err(e) = self.window.show() {
            log::error!("pencere gösterilemedi: {e}");
        }
        let window = self.window.as_weak();
        Timer::single_shot(Duration::from_millis(30), move || {
            if let Some(window) = window.upgrade() {
                crate::bring_to_front(&window);
                // Açık kutunun yazma alanı odağını kaybetmesin
                if window.global::<Panel>().get_open() == Dialog::None {
                    window.invoke_focus_list();
                }
            }
        });
    }

    /// Komut satırı: `deepnode://add?url=…`, doğrudan adres ya da hiçbiri (pencereyi göster).
    fn open_args(self: &Rc<Self>, args: &[String], again: bool) {
        // Geliştirirken bir ekrana doğrudan bakmak için: "--goster=settings:2", "--goster=sniffer"
        if let Some(screen) = args.iter().find_map(|a| a.strip_prefix("--goster=")).filter(|_| cfg!(debug_assertions)) {
            return match screen.split_once(':') {
                Some((_, tab)) => {
                    self.window.set_settings_tab(tab.parse().unwrap_or(0));
                    self.window.set_settings_open(true);
                }
                None if screen == "countdown" => self.open_countdown("onizleme"), // hiçbir şey yapmaz
                None => self.act(screen),
            };
        }
        let url = args.iter().find_map(|a| {
            let link = if a.to_lowercase().starts_with("deepnode://") { url_query(a)? } else { a.clone() };
            Some(link).filter(|u| u.starts_with("http://") || u.starts_with("https://"))
        });
        match url {
            Some(url) => self.open_add(Prompt { url, ..Prompt::default() }),
            None if again && !args.iter().any(|a| a == "--hidden" || a == "--opened-at-login") => self.show_window(),
            None => {}
        }
    }

    /// Yapıştırılan ya da pencereye bırakılan bağlantılar.
    pub fn add_urls(self: &Rc<Self>, mut urls: Vec<String>, when_none: &str) {
        match urls.len() {
            0 => {
                self.show_window();
                self.toast(&self.tr(when_none));
            }
            1 => self.open_add(Prompt { url: urls.remove(0), ..Prompt::default() }),
            _ => self.open_batch(urls),
        }
    }

    // ---- Eylemler ----

    /// Araç çubuğu, tepsi ve kısayollar.
    pub fn act(self: &Rc<Self>, action: &str) {
        match action {
            "open" => self.show_window(),
            "quit" => drop(slint::quit_event_loop()),
            "add" => self.open_add(Prompt::default()),
            "paste" => self.add_urls(find_urls(&win::clipboard_text()), "no_link_copied"),
            "details" => self.set_details(!self.window.get_details_open()),
            "list-view" => self.set_compact(!self.window.get_compact()),
            "start-all" => self.core.start_all(None),
            "pause-all" => self.core.pause_all(None),
            "bulk-start" => self.selected().iter().filter(|i| can_start(i)).for_each(|i| self.core.start(&i.id, true)),
            "bulk-pause" => self.selected().iter().filter(|i| can_pause(i)).for_each(|i| self.core.pause(&i.id)),
            "bulk-remove" => self.ask_delete(self.selected().into_iter().map(|i| i.id).collect(), false),
            "website" => drop(win::open(WEBSITE)),
            "open-root" => drop(win::open(&self.core.store.with_settings(|s| s.download_dir.clone()))),
            "dismiss-update" => {
                self.update_dismissed.set(true);
                self.show_banners();
            }
            "dismiss-extension" => {
                self.extension_dismissed.set(true);
                self.show_banners();
            }
            "extension-help" if self.core.extension_status().stale() => self.message(&self.tr("extension_old"), &self.tr("extension_old_text")),
            "extension-help" => {
                self.window.set_settings_tab(3);
                self.window.set_settings_open(true);
            }
            "limit-menu" => self.limit_menu(),
            "done-menu" => self.done_menu(),
            "more" => {
                let item = |id: &str, key: &str, icon: &str| MenuItem::new(id, self.tr(key)).icon(icon);
                let items = vec![
                    item("paste", "paste_link", "paste").hint("Ctrl+V"),
                    item("import", "import_links", "file-down"),
                    item("export", "export_links", "file-up"),
                    MenuItem::line(),
                    item("clear", "clean_list", "eraser"),
                    item("new-queue", "new_queue", "list-plus"),
                    MenuItem::line(),
                    item("shortcuts", "shortcuts", "keyboard").hint("F1"),
                    item("about", "about", "info"),
                ];
                self.show_menu(items, |app, chosen| app.act(chosen));
            }
            _ => self.open_dialog(action),
        }
    }

    fn limit_menu(self: &Rc<Self>) {
        let current = self.core.store.with_settings(|s| s.global_speed_limit_kbps);
        let mut items = vec![MenuItem::new("0", self.tr("unlimited")).check(current <= 0), MenuItem::line()];
        items.extend(LIMITS.iter().map(|mb| MenuItem::new((mb * 1024).to_string(), speed(self.lang(), mb << 20)).check(current == mb * 1024)));
        items.push(MenuItem::line());
        let other = current > 0 && !LIMITS.contains(&(current / 1024));
        items.push(MenuItem::new("other", self.tr("other_value")).icon("sliders").check(other));
        self.show_menu(items, |app, chosen| match chosen.parse::<i64>() {
            Ok(kbps) => app.save(json!({ "globalSpeedLimitKbps": kbps })),
            Err(_) => app.open_dialog("speed-limit"),
        });
    }

    fn done_menu(self: &Rc<Self>) {
        let current = self.core.store.with_settings(|s| s.after_all_complete.clone());
        let items = [("nothing", "ban"), ("sleep", "moon"), ("shutdown", "power"), ("exit", "log-out")]
            .map(|(id, icon)| MenuItem::new(id, self.tr(&format!("done_{id}"))).icon(icon).check(current == id));
        self.show_menu(items.into(), |app, chosen| app.set_when_done(chosen));
    }

    fn set_when_done(&self, action: &str) {
        let updates = json!({ "afterAllComplete": action });
        if let Err(e) = self.core.change_settings(updates.as_object().cloned().unwrap_or_default()) {
            log::error!("ayar kaydedilemedi: {e}");
        }
    }

    fn queue_menu(self: &Rc<Self>, id: &str) {
        let item = |id: &str, key: &str, icon: &str| MenuItem::new(id, self.tr(key)).icon(icon);
        let mut items = vec![item("start", "start_queue", "play"), item("pause", "pause_queue", "pause"), item("schedule", "schedule_queue", "clock")];
        let own = !matches!(id, "main" | "sync");
        if own || id == "sync" {
            items.push(MenuItem::line());
        }
        if own {
            items.push(item("rename", "rename", "pencil"));
        }
        if id != "main" {
            items.push(item("delete", "delete_queue", "trash").danger());
        }
        let queue = id.to_string();
        self.show_menu(items, move |app, chosen| match chosen {
            "start" => app.core.start_all(Some(&queue)),
            "pause" => app.core.pause_all(Some(&queue)),
            "delete" => app.ask_delete_queue(&queue),
            "schedule" => app.open_scheduler(&queue),
            _ => app.rename_queue(&queue),
        });
    }

    /// Tek bir indirmeye yapılan işler.
    pub fn act_on(self: &Rc<Self>, id: &str, action: &str) {
        let Some(item) = self.core.download(id) else { return };
        match action {
            "start" => self.core.start(id, true),
            "pause" => self.core.pause(id),
            "menu" => self.open_menu(id),
            "details" => {
                self.show_item(id);
                self.set_details(true);
            }
            "open" => {
                let opened = item.path().filter(|p| p.is_file()).is_some_and(|p| win::open(&p.to_string_lossy()));
                if !opened {
                    self.show_window();
                    self.file_missing(&item);
                }
            }
            "reveal" => match item.path().filter(|p| p.exists()) {
                Some(path) => win::reveal(path.to_path_buf()),
                None => {
                    let root = self.core.store.with_settings(|s| s.download_dir.clone());
                    let dir = if std::path::Path::new(&item.save_dir).is_dir() { &item.save_dir } else { &root };
                    win::open(dir);
                }
            },
            "open-source" => {
                let page = item.public().referer.filter(|r| r.starts_with("http")).unwrap_or_else(|| item.url.clone());
                win::open(&page);
            }
            "copy-url" => self.copy(&item.url),
            "copy-hash" => self.copy(&item.checksum.unwrap_or_default()),
            "copy-error" => self.copy(&item.error_msg.unwrap_or_default()),
            "remove" => {
                let selected = self.list.borrow().selected.clone();
                let ids = if selected.len() > 1 && selected.contains(id) { selected.into_iter().collect() } else { vec![id.to_string()] };
                self.ask_delete(ids, false);
            }
            _ => match action.split_once(':') {
                Some(("move", direction)) => drop(self.core.move_download(id, direction)),
                Some(("priority", level)) => drop(self.core.set_priority(id, Priority::parse(level))),
                Some(("queue", queue)) => drop(self.core.move_to_queue(id, queue)),
                _ => self.open_item_dialog(&item, action),
            },
        }
    }

    pub fn copy(self: &Rc<Self>, text: &str) {
        *self.copied.borrow_mut() = text.into();
        match arboard::Clipboard::new().and_then(|mut c| c.set_text(text)) {
            Ok(()) => self.toast(&self.tr("copied")),
            Err(e) => log::warn!("panoya kopyalanamadı: {e}"),
        }
    }

    pub fn open_menu(self: &Rc<Self>, id: &str) {
        let Some(item) = self.core.download(id) else { return };
        let new = |id: &str, key: &str, icon: &str| MenuItem::new(id, self.tr(key)).icon(icon);
        let done = item.status == Status::Completed;
        let many = {
            let list = self.list.borrow();
            list.selected.len() > 1 && list.selected.contains(id)
        };
        if many {
            // Çoklu seçimde yalnız hepsine uygulanan işler
            let selected = self.selected();
            let mut menu = vec![];
            if selected.iter().any(can_start) {
                menu.push(new("bulk-start", "resume", "play"));
            }
            if selected.iter().any(can_pause) {
                menu.push(new("bulk-pause", "pause", "pause"));
            }
            menu.push(MenuItem::line());
            menu.push(new("copy", "copy_links", "copy").hint("Ctrl+C"));
            menu.push(MenuItem::line());
            menu.push(new("bulk-remove", "remove", "trash").hint("Del").danger());
            return self.show_menu(menu, |app, action| match action {
                "copy" => app.copy(&app.selected().into_iter().map(|i| i.url).collect::<Vec<_>>().join("\r\n")),
                _ => app.act(action),
            });
        }
        let mut menu = vec![];
        if done {
            menu.push(new("open", "open", "open-out").hint("Enter"));
        }
        if can_start(&item) {
            menu.push(new("start", "resume", "play"));
        }
        if can_pause(&item) {
            menu.push(new("pause", "pause", "pause"));
        }
        menu.push(new("reveal", "show_in_folder", "folder-open"));
        menu.push(new("copy-url", "copy_link", "copy").hint("Ctrl+C"));
        menu.push(new("details", "details", "panel-right").hint("Ctrl+I"));
        menu.push(MenuItem::line());
        menu.push(new("rename", "rename", "pencil").hint("F2"));
        if !done {
            menu.push(new("refresh", "renew_link", "link"));
            menu.push(new("speed", "speed_limit", "gauge").check(item.speed_limit_kbps > 0));
        }
        menu.push(new("redownload", "download_again", "rerun"));
        menu.push(MenuItem::line());
        if !done {
            let queues = self.core.store.queues();
            if queues.len() > 1 {
                let list = queues.iter().map(|q| MenuItem::new(format!("queue:{}", q.id), self.queue_name(q)).check(q.id == item.queue_id)).collect();
                menu.push(MenuItem::group(self.tr("move_to_queue"), "list", list));
            }
            let order = [("top", "move_top"), ("up", "move_up"), ("down", "move_down"), ("bottom", "move_bottom")];
            menu.push(MenuItem::group(self.tr("queue_order"), "sort", order.map(|(d, key)| MenuItem::new(format!("move:{d}"), self.tr(key))).into()));
            let levels = [(Priority::High, "high"), (Priority::Normal, "normal"), (Priority::Low, "low")];
            let levels = levels.map(|(p, name)| MenuItem::new(format!("priority:{name}"), self.tr(&format!("pri_{name}"))).check(item.priority == p));
            menu.push(MenuItem::group(self.tr("priority"), "flag", levels.into()));
            menu.push(MenuItem::line());
        }
        menu.push(new("remove", "remove", "trash").hint("Del").danger());
        self.show_menu(menu, move |app, action| app.act_on(&item.id, action));
    }
}

/// Son bir dakikanın hızı: yumuşatılmış, dolu bir eğri. Hiç hız yoksa boş. Şimdiki an, yazının
/// karşısındaki kenardadır.
fn curve(speeds: &[f64], width: f64, height: f64, rtl: bool) -> String {
    let top = speeds.iter().copied().fold(0.0, f64::max);
    if top <= 0.0 || width <= 0.0 {
        return String::new();
    }
    let step = width / (speeds.len() - 1) as f64;
    let y = |s: f64| height - s / top * height * 0.72;
    let at = |x: f64| if rtl { width - x } else { x };
    let mut path = format!("M{:.1} {height}L{:.1} {:.1}", at(0.0), at(0.0), y(speeds[0]));
    for (i, pair) in speeds.windows(2).enumerate() {
        let (x, half) = (i as f64 * step, step / 2.0);
        path += &format!("C{:.1} {:.1} {:.1} {:.1} {:.1} {:.1}", at(x + half), y(pair[0]), at(x + half), y(pair[1]), at(x + step), y(pair[1]));
    }
    path + &format!("L{:.1} {height}z", at(width))
}

pub fn find_urls(text: &str) -> Vec<String> {
    use std::sync::LazyLock;
    static URL: LazyLock<regex::Regex> = LazyLock::new(|| regex::Regex::new(r#"(?i)https?://[^\s"'<>]+"#).unwrap());
    let mut seen = HashSet::new();
    URL.find_iter(text).map(|m| m.as_str().trim_end_matches([',', ';']).to_string()).filter(|u| seen.insert(u.clone())).collect()
}

/// `deepnode://add?url=…` içindeki adres.
fn url_query(link: &str) -> Option<String> {
    let query = link.split_once("add")?.1.split_once('?')?.1;
    let value = query.split('&').find_map(|p| p.strip_prefix("url="))?;
    let mut bytes = vec![];
    let mut rest = value.as_bytes();
    while let Some((&b, tail)) = rest.split_first() {
        let hex = (b == b'%' && tail.len() >= 2).then(|| std::str::from_utf8(&tail[..2]).ok().and_then(|h| u8::from_str_radix(h, 16).ok())).flatten();
        match hex {
            Some(code) => {
                bytes.push(code);
                rest = &tail[2..];
            }
            None => {
                bytes.push(if b == b'+' { b' ' } else { b });
                rest = tail;
            }
        }
    }
    String::from_utf8(bytes).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links() {
        assert_eq!(url_query("deepnode://add?url=https%3A%2F%2Fx.t%2Fa.zip%3Fb%3D1&x=2").as_deref(), Some("https://x.t/a.zip?b=1"));
        assert_eq!(url_query("deepnode://add/?url=file:///c"), Some("file:///c".into()));
        assert_eq!(url_query("deepnode://other"), None);
        assert_eq!(find_urls("a https://x/1.zip, <https://x/2.zip> https://x/2.zip"), ["https://x/1.zip", "https://x/2.zip"]);
    }

    #[test]
    fn speed_curve() {
        assert_eq!(curve(&[0.0, 0.0], 100.0, 88.0, false), "");
        let path = curve(&[0.0, 10.0, 5.0], 100.0, 88.0, false);
        assert!(path.starts_with("M0.0 88L0.0 88.0C") && path.ends_with("L100.0 88z"), "{path}");
        assert!(curve(&[0.0, 10.0, 5.0], 100.0, 88.0, true).ends_with("L0.0 88z"));
        assert_eq!(path.matches('C').count(), 2);
    }
}
