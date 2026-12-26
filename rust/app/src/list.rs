//! İndirme listesi: süzme, sıralama, bölümler, seçim ve sütunlar. Pencereye yalnız ekranda görünen
//! satırlar verilir; binlerce kayıtta da akıcı kalır.

use std::collections::HashSet;
use std::rc::Rc;

use chrono::{Datelike, Local, TimeZone};
use ddm_core::item::{Item, Status};
use ddm_core::storage::CATEGORIES;
use serde::{Deserialize, Serialize};
use slint::platform::Key;
use slint::{ComponentHandle, SharedString};

use crate::menu::MenuItem;
use crate::texts::{bytes, duration, join, speed, time_left};
use crate::view::{sync, App};
use crate::{win, Column, Dialog, NavItem, Panel, Row, Tone};

/// (satır, bölüm başlığı) yükseklikleri; ui/list.slint ile aynı
const WIDE: (f32, f32) = (62.0, 40.0);
const COMPACT: (f32, f32) = (40.0, 34.0);
/// Ad dışındaki sabit genişlikler: kenarlar, seçim kutusu, satır düğmeleri
const FIXED: f32 = 12.0 + 38.0 + 134.0;
const MAX_FOLDERS: usize = 6;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ColumnPref {
    pub id: String,
    pub width: f32,
    pub on: bool,
}

/// `~/.deepnode/ui.json`: yalnız görünüme ait tercihler.
#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Look {
    pub columns: Vec<ColumnPref>,
    pub sort: String,
    pub ascending: bool,
    pub width: f32,
    pub height: f32,
    pub maximized: bool,
    pub details: bool,
    /// Liste tek satırlık görünümde
    pub compact: bool,
    /// Yeni indirme penceresinde son seçilen klasörler ve "daha fazla seçenek" açık mı
    pub folders: Vec<String>,
    pub more: bool,
}

/// (kimlik, metin, genişlik, baştan görünür mü)
const COLUMNS: [(&str, &str, f32, bool); 6] = [
    ("name", "col_name", 0.0, true),
    ("size", "col_size", 96.0, true),
    ("status", "col_status", 142.0, true),
    ("date", "col_date", 108.0, true),
    ("speed", "col_speed", 104.0, false),
    ("eta", "col_eta", 104.0, false),
];

impl Default for Look {
    fn default() -> Self {
        Self {
            columns: COLUMNS.iter().map(|(id, _, width, on)| ColumnPref { id: id.to_string(), width: *width, on: *on }).collect(),
            sort: String::new(),
            ascending: false,
            width: 1240.0,
            height: 760.0,
            maximized: false,
            details: false,
            compact: false,
            folders: vec![],
            more: false,
        }
    }
}

impl Look {
    pub fn valid(mut self) -> Self {
        let mut seen = HashSet::new();
        self.columns.retain(|c| COLUMNS.iter().any(|k| k.0 == c.id) && seen.insert(c.id.clone()));
        for standard in Self::default().columns {
            if !self.columns.iter().any(|c| c.id == standard.id) {
                self.columns.push(standard);
            }
        }
        for column in &mut self.columns {
            column.on |= column.id == "name";
        }
        self.width = self.width.clamp(880.0, 4000.0);
        self.height = self.height.clamp(540.0, 3000.0);
        self
    }

    fn heights(&self) -> (f32, f32) {
        if self.compact { COMPACT } else { WIDE }
    }

    pub fn remember_folder(&mut self, folder: &str) {
        self.folders.retain(|f| !f.eq_ignore_ascii_case(folder));
        self.folders.insert(0, folder.into());
        self.folders.truncate(MAX_FOLDERS);
    }
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Section {
    Active,
    Unfinished,
    Today,
    Yesterday,
    Week,
    Older,
}

impl Section {
    fn of(item: &Item) -> Self {
        if is_running(item) {
            return Self::Active;
        }
        if item.status != Status::Completed {
            return Self::Unfinished;
        }
        match days_ago(item.added_at()) {
            ..=0 => Self::Today,
            1 => Self::Yesterday,
            2..=6 => Self::Week,
            _ => Self::Older,
        }
    }
    fn key(self) -> &'static str {
        match self {
            Self::Active => "when_active",
            Self::Unfinished => "when_unfinished",
            Self::Today => "when_today",
            Self::Yesterday => "when_yesterday",
            Self::Week => "when_week",
            Self::Older => "when_older",
        }
    }
}

/// Takvim günü olarak kaç gün önce?
fn days_ago(ms: i64) -> i64 {
    let day = |t: chrono::DateTime<Local>| i64::from(t.num_days_from_ce());
    Local.timestamp_millis_opt(ms).single().map_or(i64::MAX, |t| day(Local::now()) - day(t))
}

struct LineAt {
    y: f32,
    end: f32,
    /// `shown` içindeki sırası; başlıkta yok
    item: Option<usize>,
    title: String,
    count: usize,
}

#[derive(Default)]
pub struct Listing {
    pub look: Look,
    filter: String,
    search: String,
    pub selected: HashSet<String>,
    focused: Option<String>,
    /// Shift ile seçimin başladığı satır
    anchor: Option<String>,
    /// Ekrandaki sırayla
    shown: Vec<Item>,
    lines: Vec<LineAt>,
}

impl Listing {
    pub fn new(look: Look) -> Self {
        Self { look: look.valid(), filter: "all".into(), ..Self::default() }
    }

    fn place(&self, id: &str) -> Option<usize> {
        self.shown.iter().position(|i| i.id == id)
    }

    fn height(&self) -> f32 {
        self.lines.last().map_or(0.0, |l| l.end)
    }

    fn matches(&self, item: &Item) -> bool {
        let fits = match self.filter.as_str() {
            "all" => true,
            "active" => is_running(item),
            "completed" => item.status == Status::Completed,
            "unfinished" => is_unfinished(item),
            "problem" => is_problem(item),
            other => match other.strip_prefix("queue:") {
                // Kuyruk, sırasını bekleyenler içindir; bitenler orada kalabalık etmesin
                Some(queue) => item.queue_id == queue && item.status != Status::Completed,
                None => item.category == other,
            },
        };
        fits && (self.search.is_empty() || item.filename.to_lowercase().contains(&self.search) || item.url.to_lowercase().contains(&self.search))
    }

    /// Süzer, sıralar, bölümlere ayırır.
    fn arrange(&mut self, items: &[Item], title: impl Fn(Section) -> String) {
        let mut shown: Vec<Item> = items.iter().filter(|i| self.matches(i)).cloned().collect();
        let sort = self.look.sort.as_str();
        match sort {
            "name" => shown.sort_by_cached_key(|i| i.filename.to_lowercase()),
            "size" => shown.sort_by_key(|i| i.total_size),
            "status" => shown.sort_by_key(|i| (Section::of(i), i.status.name(), i.percentage())),
            "date" => shown.sort_by_key(Item::added_at),
            "speed" => shown.sort_by_key(|i| i.speed),
            "eta" => shown.sort_by_key(|i| i.eta),
            // Sürenler kuyruk sırasıyla, kalanlar yeniden eskiye
            _ => shown.sort_by_cached_key(|i| {
                let section = Section::of(i);
                (section, if section == Section::Active { 0 } else { -i.added_at() })
            }),
        }
        if !sort.is_empty() && !self.look.ascending {
            shown.reverse();
        }

        let (row, heading) = self.look.heights();
        let mut lines: Vec<LineAt> = Vec::with_capacity(shown.len() + 6);
        let sections: HashSet<u8> = shown.iter().map(|i| Section::of(i) as u8).collect();
        let grouped = sort.is_empty() && sections.len() > 1;
        let mut last = None;
        for (index, item) in shown.iter().enumerate() {
            let section = Section::of(item);
            let mut y = lines.last().map_or(0.0, |l| l.end);
            if grouped && last != Some(section) {
                last = Some(section);
                let count = shown.iter().filter(|i| Section::of(i) == section).count();
                lines.push(LineAt { y, end: y + heading, item: None, title: title(section), count });
                y += heading;
            }
            lines.push(LineAt { y, end: y + row, item: Some(index), title: String::new(), count: 0 });
        }

        let ids: HashSet<&str> = shown.iter().map(|i| i.id.as_str()).collect();
        self.selected.retain(|id| ids.contains(id.as_str()));
        self.focused = self.focused.take().filter(|id| ids.contains(id.as_str()));
        self.anchor = self.anchor.take().filter(|id| ids.contains(id.as_str()));
        (self.shown, self.lines) = (shown, lines);
    }

    /// Verilen yükseklikler arasındaki indirmeler.
    fn between(&self, from: f32, to: f32) -> impl Iterator<Item = &Item> {
        let (from, to) = (from.min(to), from.max(to));
        self.lines.iter().filter(move |l| l.y < to && l.end > from).filter_map(|l| l.item).map(|i| &self.shown[i])
    }
}

/// Sürüyor, sırada ya da az sonra kendiliğinden denenecek.
pub fn is_running(item: &Item) -> bool {
    item.status.is_active() || item.status == Status::Queued || is_retrying(item)
}
pub fn is_retrying(item: &Item) -> bool {
    item.status == Status::Error && item.retry_at.is_some()
}
pub fn is_problem(item: &Item) -> bool {
    (item.status == Status::Error && item.retry_at.is_none()) || item.virus_alert
}
pub fn is_unfinished(item: &Item) -> bool {
    matches!(item.status, Status::Paused | Status::Canceled) || (item.status == Status::Error && item.retry_at.is_none())
}
/// Yeniden denemeyi bekleyen indirme de durdurulabilir.
pub fn can_pause(item: &Item) -> bool {
    matches!(item.status, Status::Downloading | Status::Queued) || is_retrying(item)
}
pub fn can_start(item: &Item) -> bool {
    is_unfinished(item)
}

/// İndirmenin geldiği site, "www." olmadan.
pub fn site(item: &Item) -> String {
    let page = item.referer.as_deref().filter(|r| item.is_video() && r.starts_with("http")).unwrap_or(&item.url);
    let host = page.split("://").nth(1).unwrap_or("").split(['/', '?', '#']).next().unwrap_or("");
    let host = host.rsplit('@').next().unwrap_or(host);
    host.trim_start_matches("www.").to_string()
}

impl App {
    /// "123 MB / 286 MB"
    pub fn amount(&self, item: &Item) -> String {
        let lang = self.lang();
        match (item.status, item.total_size) {
            (Status::Completed, size) if size > 0 => bytes(lang, size),
            (Status::Completed, _) => String::new(),
            (_, size) if size > 0 && item.downloaded_bytes <= 0 => bytes(lang, size),
            (_, size) if size > 0 => format!("{} / {}", bytes(lang, item.downloaded_bytes.min(size)), bytes(lang, size)),
            (_, _) if item.downloaded_bytes > 0 => bytes(lang, item.downloaded_bytes),
            _ => String::new(),
        }
    }

    pub fn tone(item: &Item) -> Tone {
        match item.status {
            _ if item.virus_alert => Tone::Bad,
            Status::Downloading | Status::Merging => Tone::Active,
            Status::Completed => Tone::Good,
            Status::Error if item.retry_at.is_none() => Tone::Bad,
            Status::Paused | Status::Error => Tone::Hold,
            Status::Queued | Status::Canceled => Tone::Idle,
        }
    }

    pub fn shown_name(item: &Item) -> String {
        if item.filename.is_empty() { site(item) } else { item.filename.clone() }
    }

    fn row(&self, item: &Item, y: f32, list: &Listing) -> Row {
        let lang = self.lang();
        let running = item.status == Status::Downloading;
        let failed = item.error_msg.as_deref().filter(|_| item.status == Status::Error);
        let detail = match failed {
            _ if item.virus_alert => self.tr("virus_title"),
            Some(message) => self.error(message),
            None if running => {
                let speed = if item.speed > 0 { speed(lang, item.speed) } else { site(item) };
                join(&[&self.amount(item), &speed, &time_left(lang, item.eta)])
            }
            None if item.status == Status::Completed => join(&[&self.category_name(&item.category), &site(item)]),
            None => join(&[&self.amount(item), &site(item)]),
        };
        let percent = self.percent(item.percentage());
        let state = self.status_text(item);
        let (status, note) = match item.status {
            Status::Downloading | Status::Merging => (percent, state),
            Status::Paused | Status::Canceled if item.percentage() > 0 => (state, percent),
            Status::Error => match item.retry_at {
                Some(at) => (state, self.fill("retry_at", &[("time", &win::date_time(at).1)])),
                None => (state, if item.percentage() > 0 { percent } else { String::new() }),
            },
            _ => (state, String::new()),
        };
        let (date, time) = win::date_time(item.added_at());
        let days = days_ago(item.added_at());
        let date = match days {
            0 => self.tr("when_today"),
            1 => self.tr("when_yesterday"),
            _ => date,
        };
        // Dar görünümde iki satır tek satıra iner; eski kayıtta saat önemsizdir
        let (status, note, date, time) = match list.look.compact {
            false => (status, note, date, time),
            true if days <= 1 => (join(&[&status, &note]), String::new(), format!("{date} {time}"), String::new()),
            true => (join(&[&status, &note]), String::new(), date, String::new()),
        };
        Row {
            id: item.id.as_str().into(),
            y,
            heading: false,
            count: "".into(),
            name: Self::shown_name(item).into(),
            detail: detail.into(),
            detail_bad: is_problem(item),
            category: item.category.as_str().into(),
            fraction: item.percentage() as f32 / 100.0,
            size: match (item.total_size, item.downloaded_bytes) {
                (0, 0) => String::new(), // henüz bilinmiyor
                (0, done) => bytes(lang, done),
                (total, _) => bytes(lang, total),
            }
            .into(),
            speed: if running { speed(lang, item.speed) } else { String::new() }.into(),
            eta: if running { duration(lang, item.eta) } else { String::new() }.into(),
            status: status.into(),
            note: note.into(),
            tone: Self::tone(item),
            date: date.into(),
            time: time.into(),
            selected: list.selected.contains(&item.id),
            focused: list.focused.as_ref() == Some(&item.id),
            completed: item.status == Status::Completed,
            can_pause: can_pause(item),
            can_start: can_start(item),
        }
    }

    // ---- Çizim ----

    pub fn refresh(&self) {
        let items: Vec<Item> = self.core.downloads().into_iter().filter(|i| !i.preflight).collect();
        self.show_nav(&items);
        self.show_hero(&items);
        self.list.borrow_mut().arrange(&items, |section| self.tr(section.key()));

        let list = self.list.borrow();
        let w = &self.window;
        let picked: Vec<&Item> = list.shown.iter().filter(|i| list.selected.contains(&i.id)).collect();
        w.set_selected_count(picked.len() as i32);
        w.set_selected_can_start(picked.iter().any(|i| can_start(i)));
        w.set_selected_can_pause(picked.iter().any(|i| can_pause(i)));
        w.set_all_selected(if picked.is_empty() { "" } else if picked.len() == list.shown.len() { "all" } else { "some" }.into());
        w.set_sorted_by(list.look.sort.as_str().into());
        w.set_ascending(list.look.ascending);
        w.set_filter(list.filter.as_str().into());
        w.set_rows_height(list.height());
        w.set_compact(list.look.compact);

        let (empty, title, text) = match () {
            _ if !list.shown.is_empty() => ("", String::new(), String::new()),
            _ if !list.search.is_empty() => ("search", self.tr("nothing_found"), self.fill("nothing_found_text", &[("text", &list.search)])),
            _ if items.is_empty() => ("welcome", self.tr("welcome"), self.tr("welcome_text")),
            _ => {
                let key = match list.filter.as_str() {
                    "active" => "empty_active",
                    "completed" => "empty_completed",
                    "unfinished" | "problem" => "empty_unfinished",
                    f if f.starts_with("queue:") => "empty_queue",
                    _ => "empty_category",
                };
                ("plain", self.tr(key), String::new())
            }
        };
        w.set_empty(empty.into());
        w.set_empty_title(title.into());
        w.set_empty_text(text.into());
        w.set_suggest_extension(self.core.extension_status().last_seen_at == 0);

        // Liste kısaldıysa boşlukta kalınmasın
        let lowest = (list.height() + 12.0 - w.get_page()).max(0.0);
        if -w.get_scroll() > lowest {
            w.set_scroll(-lowest);
        }
        let detail = match picked.as_slice() {
            [one] => Some((*one).clone()),
            _ => None,
        };
        drop(list);
        self.show_rows();
        self.show_details(detail.as_ref());
    }

    /// Ekranda görünen satırlar. Kaydırırken satırlar yer değiştirmez, yalnız yeni görünen yazılır.
    pub fn show_rows(&self) {
        let list = self.list.borrow();
        let page = Some(self.window.get_page()).filter(|p| *p > 0.0).unwrap_or(list.look.height);
        let (row, _) = list.look.heights();
        let slots = ((page / row).ceil() as usize + 6).min(list.lines.len());
        let top = -self.window.get_scroll();
        let first = list.lines.partition_point(|l| l.end <= top - row).min(list.lines.len() - slots);
        let mut rows = vec![Row::default(); slots];
        for (index, line) in list.lines.iter().enumerate().skip(first).take(slots) {
            rows[index % slots] = match line.item {
                Some(item) => self.row(&list.shown[item], line.y, &list),
                None => Row { y: line.y, heading: true, name: line.title.as_str().into(), count: line.count.to_string().into(), ..Row::default() },
            };
        }
        drop(list);
        sync(&self.rows, rows);
    }

    fn show_nav(&self, items: &[Item]) {
        let number = |n: usize| SharedString::from(if n == 0 { String::new() } else { n.to_string() });
        let line = |id: &str, label: String, icon: &str, n: usize| NavItem { id: id.into(), label: label.into(), icon: icon.into(), count: number(n), ..Default::default() };
        let of = |test: &dyn Fn(&Item) -> bool| items.iter().filter(|i| test(i)).count();
        let mut nav = vec![
            line("all", self.tr("nav_all"), "inbox", items.len()),
            line("active", self.tr("nav_active"), "download", of(&is_running)),
            line("completed", self.tr("nav_completed"), "check-circle", of(&|i| i.status == Status::Completed)),
            line("unfinished", self.tr("nav_unfinished"), "pause-circle", of(&is_unfinished)),
        ];
        let problems = of(&is_problem);
        if problems > 0 || self.list.borrow().filter == "problem" {
            nav.push(NavItem { warning: problems > 0, ..line("problem", self.tr("nav_problem"), "warning", problems) });
        }
        nav.push(NavItem { label: self.tr("nav_categories").into(), heading: true, ..Default::default() });
        let icons = ["video", "music", "archive", "file-text", "cpu", "image", "folder"];
        nav.extend(CATEGORIES.iter().zip(icons).map(|(c, icon)| line(c, self.category_name(c), icon, of(&|i| i.category == *c))));
        nav.push(NavItem { label: self.tr("nav_queues").into(), heading: true, plus: true, ..Default::default() });
        for queue in self.core.store.queues() {
            let waiting = of(&|i| i.queue_id == queue.id && i.status != Status::Completed);
            let icon = if queue.scheduler_enabled || (queue.id == "main" && self.core.store.with_settings(|s| s.scheduler_enabled)) { "clock" } else { "list" };
            nav.push(NavItem { menu: true, ..line(&format!("queue:{}", queue.id), self.queue_name(&queue), icon, waiting) });
        }
        sync(&self.nav, nav);
    }

    // ---- Süzme ve seçim ----

    pub fn set_filter(&self, filter: &str) {
        {
            let mut list = self.list.borrow_mut();
            list.filter = filter.into();
            list.selected.clear();
        }
        self.window.set_scroll(0.0);
        self.refresh();
    }

    pub fn set_search(&self, text: &str) {
        self.list.borrow_mut().search = text.trim().to_lowercase();
        self.window.set_scroll(0.0);
        self.refresh();
    }

    pub fn clear_selection(&self) {
        {
            let mut list = self.list.borrow_mut();
            if list.selected.is_empty() && list.focused.is_none() {
                return;
            }
            list.selected.clear();
            list.focused = None;
            list.anchor = None;
        }
        self.refresh();
    }

    pub fn select(&self, id: &str, control: bool, shift: bool) {
        {
            let mut list = self.list.borrow_mut();
            let Some(at) = list.place(id) else { return };
            let anchor = list.anchor.as_deref().and_then(|a| list.place(a));
            match (control, shift, anchor) {
                (_, true, Some(from)) => {
                    let ids = list.shown[from.min(at)..=from.max(at)].iter().map(|i| i.id.clone()).collect();
                    list.selected = ids;
                }
                (true, ..) => {
                    if !list.selected.remove(id) {
                        list.selected.insert(id.into());
                    }
                    list.anchor = Some(id.into());
                }
                _ => {
                    list.selected = HashSet::from([id.to_string()]);
                    list.anchor = Some(id.into());
                }
            }
            list.focused = Some(id.into());
        }
        self.refresh();
    }

    pub fn select_span(&self, from: f32, to: f32) {
        {
            let mut list = self.list.borrow_mut();
            let ids: HashSet<String> = list.between(from, to).map(|i| i.id.clone()).collect();
            if ids == list.selected {
                return;
            }
            list.selected = ids;
        }
        self.refresh();
    }

    pub fn toggle_all(&self) {
        {
            let mut list = self.list.borrow_mut();
            list.selected = if list.selected.len() == list.shown.len() { HashSet::new() } else { list.shown.iter().map(|i| i.id.clone()).collect() };
        }
        self.refresh();
    }

    /// Ekrandaki sırayla seçili indirmeler, güncel halleriyle.
    pub fn selected(&self) -> Vec<Item> {
        let ids: Vec<String> = {
            let list = self.list.borrow();
            list.shown.iter().filter(|i| list.selected.contains(&i.id)).map(|i| i.id.clone()).collect()
        };
        ids.iter().filter_map(|id| self.core.download(id)).collect()
    }

    /// Kaydı seçer ve ekrana getirir; süzgeç onu gizliyorsa süzgeci kaldırır.
    pub fn show_item(&self, id: &str) {
        let hidden = self.list.borrow().place(id).is_none();
        if hidden {
            self.window.set_search("".into());
            self.list.borrow_mut().search.clear();
            self.set_filter("all");
        }
        self.select(id, false, false);
        self.reveal_row(id);
    }

    fn reveal_row(&self, id: &str) {
        let list = self.list.borrow();
        let Some(at) = list.place(id) else { return };
        let Some(line) = list.lines.iter().find(|l| l.item == Some(at)) else { return };
        let (top, page) = (-self.window.get_scroll(), self.window.get_page());
        let (_, heading) = list.look.heights();
        let to = if line.y < top + heading {
            (line.y - heading).max(0.0)
        } else if line.end > top + page {
            line.end + 8.0 - page
        } else {
            return;
        };
        drop(list);
        self.window.set_scroll(-to);
        self.show_rows();
    }

    pub fn list_key(self: &Rc<Self>, key: &str, control: bool, shift: bool) -> bool {
        let is = |k: Key| key == SharedString::from(k).as_str();
        let (count, focused) = {
            let list = self.list.borrow();
            (list.shown.len() as i32, list.focused.as_deref().and_then(|f| list.place(f)).map_or(-1, |i| i as i32))
        };
        if self.window.global::<Panel>().get_open() != Dialog::None || count == 0 || self.window.get_settings_open() {
            return false;
        }
        let page = ((self.window.get_page() / self.list.borrow().look.heights().0) as i32 - 1).max(1);
        let to = match () {
            _ if is(Key::DownArrow) => Some(focused + 1),
            _ if is(Key::UpArrow) => Some(focused - 1),
            _ if is(Key::PageDown) => Some(focused + page),
            _ if is(Key::PageUp) => Some(focused - page),
            _ if is(Key::Home) => Some(0),
            _ if is(Key::End) => Some(count - 1),
            _ => None,
        };
        if let Some(to) = to {
            let id = self.list.borrow().shown[to.clamp(0, count - 1) as usize].id.clone();
            if control {
                self.list.borrow_mut().focused = Some(id.clone());
                self.refresh();
            } else {
                self.select(&id, false, shift);
            }
            self.reveal_row(&id);
            return true;
        }
        let one = Some(self.selected()).filter(|s| s.len() == 1).map(|mut s| s.remove(0));
        match key {
            " " => {
                let id = self.list.borrow().focused.clone();
                if let Some(id) = id {
                    self.select(&id, true, false);
                }
            }
            "a" | "A" if control => {
                self.list.borrow_mut().selected.clear();
                self.toggle_all();
            }
            "c" | "C" if control => {
                let links: Vec<String> = self.selected().into_iter().map(|i| i.url).collect();
                if links.is_empty() {
                    return false;
                }
                self.copy(&links.join("\r\n"));
            }
            _ if is(Key::Delete) => self.ask_delete(self.selected().into_iter().map(|i| i.id).collect(), shift),
            _ if is(Key::F2) => {
                if let Some(item) = one {
                    self.act_on(&item.id, "rename");
                }
            }
            _ if is(Key::Return) => {
                if let Some(item) = one {
                    self.open_item(&item);
                }
            }
            _ if is(Key::Menu) => {
                if let Some(item) = one {
                    self.open_menu(&item.id);
                }
            }
            _ if is(Key::Escape) => self.clear_selection(),
            _ => return false,
        }
        true
    }

    /// Çift tıklama ve Enter: biten dosya açılır, diğerinin ayrıntıları gösterilir.
    pub fn open_item(self: &Rc<Self>, item: &Item) {
        if item.status == Status::Completed {
            self.act_on(&item.id, "open");
        } else {
            self.set_details(true);
        }
    }

    // ---- Sütunlar ----

    pub fn show_columns(&self) {
        let list = self.list.borrow();
        let width = Some(self.window.get_list_width()).filter(|w| *w > 0.0).unwrap_or(list.look.width - 250.0) - FIXED;
        let mut shown: Vec<&ColumnPref> = list.look.columns.iter().filter(|c| c.on).collect();
        // Dar pencerede ada yer kalsın diye önce daha az gerekenler gizlenir
        for least in ["eta", "speed", "date", "size"] {
            if width - shown.iter().filter(|c| c.id != "name").map(|c| c.width).sum::<f32>() >= 240.0 {
                break;
            }
            shown.retain(|c| c.id != least);
        }
        self.window.set_columns_width(shown.iter().filter(|c| c.id != "name").map(|c| c.width).sum());
        let title = |id: &str| COLUMNS.iter().find(|c| c.0 == id).map(|c| self.tr(c.1)).unwrap_or_default();
        sync(&self.columns, shown.into_iter().map(|c| Column { id: c.id.as_str().into(), title: title(&c.id).into(), width: c.width }).collect());
    }

    /// Tıklandıkça: azalan, artan, sonra yine bölümlere ayrılmış hali. Ad önce A'dan Z'ye.
    pub fn sort_by(&self, column: &str) {
        {
            let look = &mut self.list.borrow_mut().look;
            let first = column == "name";
            if look.sort != column {
                (look.sort, look.ascending) = (column.into(), first);
            } else if look.ascending == first {
                look.ascending = !first;
            } else {
                look.sort.clear();
            }
        }
        self.window.set_scroll(0.0);
        self.refresh();
    }

    pub fn resize_column(&self, id: &str, change: impl Fn(f32) -> f32) {
        if let Some(column) = self.list.borrow_mut().look.columns.iter_mut().find(|c| c.id == id) {
            column.width = change(column.width).clamp(64.0, 400.0);
        }
        self.show_columns();
    }

    pub fn fit_column(&self, id: &str) {
        let standard = COLUMNS.iter().find(|c| c.0 == id).map_or(96.0, |c| c.2);
        self.resize_column(id, |_| standard);
    }

    pub fn move_column(&self, id: &str, by: f32) {
        {
            let name = (self.window.get_list_width() - FIXED - self.window.get_columns_width()).max(180.0);
            let by = if self.rtl() { -by } else { by };
            let columns = &mut self.list.borrow_mut().look.columns;
            let Some(from) = columns.iter().position(|c| c.id == id) else { return };
            // Gizli sütunlar yer kaplamaz
            let widths: Vec<f32> = columns.iter().map(|c| if c.id == "name" { name } else if c.on { c.width } else { 0.0 }).collect();
            let center = widths[..from].iter().sum::<f32>() + widths[from] / 2.0 + by;
            let mut edge = 0.0;
            let to = widths.iter().take_while(|w| { edge += **w; edge < center }).count().min(widths.len() - 1);
            let column = columns.remove(from);
            columns.insert(to, column);
        }
        self.show_columns();
    }

    pub fn set_compact(&self, compact: bool) {
        self.list.borrow_mut().look.compact = compact;
        self.save_look();
        self.refresh();
        self.settings_changed();
    }

    pub fn column_menu(self: &Rc<Self>) {
        let look = self.list.borrow().look.clone();
        let mut items: Vec<MenuItem> = COLUMNS
            .iter()
            .filter(|c| c.0 != "name")
            .map(|(id, key, ..)| MenuItem::new(*id, self.tr(key)).check(look.columns.iter().any(|c| c.id == *id && c.on)))
            .collect();
        items.push(MenuItem::line());
        items.push(MenuItem::new("compact", self.tr("view_compact")).check(look.compact));
        items.push(MenuItem::new("reset", self.tr("restore_defaults")).icon("rerun"));
        self.show_menu(items, |app, chosen| {
            if chosen == "compact" {
                let compact = app.list.borrow().look.compact;
                return app.set_compact(!compact);
            }
            {
                let look = &mut app.list.borrow_mut().look;
                match look.columns.iter_mut().find(|c| c.id == chosen) {
                    Some(column) => column.on = !column.on,
                    None => look.columns = Look::default().columns,
                }
            }
            app.show_columns();
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(id: &str, status: Status) -> Item {
        Item { id: id.into(), status, filename: format!("{id}.zip"), category: "Compressed".into(), queue_id: "main".into(), ..Item::default() }
    }

    #[test]
    fn stored_look_is_repaired() {
        let stray = |id: &str, on| ColumnPref { id: id.into(), width: 70.0, on };
        let look = Look { columns: vec![stray("eski", true), stray("date", false), stray("date", true), stray("name", false)], width: 10.0, ..Look::default() }.valid();
        assert_eq!(look.columns.len(), COLUMNS.len());
        assert_eq!((look.columns[0].id.as_str(), look.columns[0].on, look.columns[1].on, look.width), ("date", false, true, 880.0));
        // Önceki biçimdeki dosya varsayılana döner, açılışı engellemez
        assert!(serde_json::from_str::<Look>(r#"{"columns":[["name",0.0]]}"#).is_err());
    }

    #[test]
    fn sections_and_span() {
        let now = ddm_core::now_ms();
        let done = |ago: i64| item(&format!("dl_{}_x", now - ago), Status::Completed);
        let items = [done(40 * 86_400_000), done(0), item("dl_1_p", Status::Paused), item("dl_2_q", Status::Queued), item("dl_3_d", Status::Downloading)];
        let mut list = Listing::new(Look::default());
        list.arrange(&items, |s| s.key().into());
        let titles: Vec<&str> = list.lines.iter().filter(|l| l.item.is_none()).map(|l| l.title.as_str()).collect();
        assert_eq!(titles, ["when_active", "when_unfinished", "when_today", "when_older"]);
        // Sürenler kuyruk sırasını korur
        assert_eq!((list.shown[0].id.as_str(), list.shown[1].id.as_str()), ("dl_2_q", "dl_3_d"));
        assert_eq!(list.height(), 4.0 * 40.0 + 5.0 * 62.0);
        assert_eq!(list.between(50.0, 103.0).count(), 2);
        assert_eq!(list.between(0.0, 5.0).count(), 0);

        list.look.sort = "name".into();
        list.arrange(&items, |s| s.key().into());
        assert_eq!((list.lines.len(), list.lines[1].y), (5, 62.0));
        list.look.compact = true;
        list.arrange(&items, |s| s.key().into());
        assert_eq!((list.lines[1].y, list.height()), (40.0, 200.0));

        list.look.sort.clear();
        list.filter = "queue:main".into();
        list.selected.insert(items[0].id.clone());
        list.arrange(&items, |s| s.key().into());
        assert_eq!((list.shown.len(), list.selected.len()), (3, 0));
    }

    #[test]
    fn sites() {
        let of = |url: &str| site(&Item { url: url.into(), ..Item::default() });
        assert_eq!((of("https://www.x.test/a/b.zip"), of("http://user@cdn.x.test:80?q"), of("bozuk")), ("x.test".into(), "cdn.x.test:80".into(), String::new()));
    }

    #[test]
    fn folders() {
        let mut look = Look::default();
        for folder in ["a", "b", "A", "c", "d", "e", "f", "g"] {
            look.remember_folder(folder);
        }
        assert_eq!(look.folders, ["g", "f", "e", "d", "c", "A"]);
    }
}
