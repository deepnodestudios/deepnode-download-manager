//! Sağ tık ve düğme menüleri: imlecin yanında açılan küçük bir pencere.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::atomic::Ordering::Relaxed;
use std::time::{Duration, Instant};

use slint::platform::Key;
use slint::winit_030::{winit::event::WindowEvent, EventResult, WinitWindowAccessor};
use slint::{ComponentHandle, LogicalSize, Model, ModelRc, PhysicalPosition, SharedString, Timer, VecModel};

use crate::view::{on_ui, sync, App, IS_MENU};
use crate::{handle_of, win, MenuKind, MenuRow, MenuWindow};

#[derive(Clone)]
pub struct MenuItem {
    id: String,
    row: MenuRow,
    children: Vec<MenuItem>,
}

impl MenuItem {
    pub fn new(id: impl Into<String>, text: impl Into<SharedString>) -> Self {
        Self { id: id.into(), row: MenuRow { text: text.into(), ..Default::default() }, children: vec![] }
    }
    pub fn line() -> Self {
        Self { id: String::new(), row: MenuRow { kind: MenuKind::Separator, ..Default::default() }, children: vec![] }
    }
    /// Tıklanınca altında açılan seçenekler.
    pub fn group(text: impl Into<SharedString>, icon: &str, children: Vec<MenuItem>) -> Self {
        let mut group = Self::new("", text).icon(icon);
        group.row.kind = MenuKind::Group;
        group.children = children;
        group
    }
    pub fn icon(mut self, icon: &str) -> Self {
        self.row.icon = icon.into();
        self
    }
    pub fn hint(mut self, keys: &str) -> Self {
        self.row.hint = keys.into();
        self
    }
    pub fn check(mut self, on: bool) -> Self {
        self.row.checked = on;
        self
    }
    pub fn danger(mut self) -> Self {
        self.row.danger = true;
        self
    }
}

type Done = Box<dyn FnOnce(&Rc<App>, &str)>;

#[derive(Default)]
pub struct Menu {
    window: RefCell<Option<MenuWindow>>,
    items: RefCell<Vec<MenuItem>>,
    /// Ekrandaki satırların `items` içindeki yeri: (üst, alt)
    places: RefCell<Vec<(usize, Option<usize>)>>,
    rows: Rc<VecModel<MenuRow>>,
    open_group: Cell<Option<usize>>,
    done: RefCell<Option<Done>>,
    /// Açan düğmeye yeniden tıklamak menüyü kapatmalı, tekrar açmamalı
    closed: RefCell<Option<(String, Instant)>>,
}

impl App {
    pub fn show_menu(self: &Rc<Self>, mut items: Vec<MenuItem>, done: impl FnOnce(&Rc<App>, &str) + 'static) {
        // Başta, sonda ve art arda çizgi kalmasın
        items.dedup_by(|b, a| a.row.kind == MenuKind::Separator && b.row.kind == MenuKind::Separator);
        while items.last().is_some_and(|i| i.row.kind == MenuKind::Separator) {
            items.pop();
        }
        let Some(first) = items.first().map(signature) else { return };
        self.close_menu();
        let menu = &self.menu;
        if menu.closed.borrow().as_ref().is_some_and(|(id, at)| *id == first && at.elapsed() < Duration::from_millis(250)) && !win::right_button() {
            return;
        }
        let window = {
            IS_MENU.store(true, Relaxed);
            let window = MenuWindow::new();
            IS_MENU.store(false, Relaxed);
            match window {
                Ok(window) => window,
                Err(e) => return log::error!("menü açılamadı: {e}"),
            }
        };
        crate::view::dress(&window, self);
        *menu.items.borrow_mut() = items;
        *menu.done.borrow_mut() = Some(Box::new(done));
        menu.open_group.set(None);
        window.set_rows(ModelRc::from(menu.rows.clone()));

        let weak = Rc::downgrade(self);
        window.on_chosen(move |index| {
            if let Some(app) = weak.upgrade() {
                app.choose_menu(index);
            }
        });
        let weak = window.as_weak();
        window.on_hovered(move |index| {
            if let Some(window) = weak.upgrade() {
                window.set_current(index);
            }
        });
        let weak = Rc::downgrade(self);
        window.on_key(move |key| {
            if let Some(app) = weak.upgrade() {
                app.menu_key(&key);
            }
        });
        window.window().on_winit_window_event(|_, event| {
            if matches!(event, WindowEvent::Focused(false)) {
                on_ui(|app| app.close_menu());
            }
            EventResult::Propagate
        });
        *menu.window.borrow_mut() = Some(window);
        self.fill_menu();
        self.place_menu(None);
        if let Some(window) = menu.window.borrow().as_ref() {
            if let Err(e) = window.show() {
                log::error!("menü gösterilemedi: {e}");
            }
            let weak = window.as_weak();
            Timer::single_shot(Duration::from_millis(20), move || {
                if let Some(window) = weak.upgrade() {
                    win::focus(handle_of(&window));
                }
            });
        }
    }

    pub fn close_menu(&self) {
        let Some(window) = self.menu.window.borrow_mut().take() else { return };
        let first = self.menu.items.borrow().first().map(signature).unwrap_or_default();
        *self.menu.closed.borrow_mut() = Some((first, Instant::now()));
        self.menu.done.borrow_mut().take();
        let _ = window.hide();
        // Pencere kendi geri çağrısı içinde yok edilmesin
        Timer::single_shot(Duration::ZERO, move || drop(window));
    }

    fn fill_menu(&self) {
        let menu = &self.menu;
        let open = menu.open_group.get();
        let (mut rows, mut places) = (vec![], vec![]);
        for (index, item) in menu.items.borrow().iter().enumerate() {
            rows.push(MenuRow { open: open == Some(index), ..item.row.clone() });
            places.push((index, None));
            if open == Some(index) {
                for (child, item) in item.children.iter().enumerate() {
                    rows.push(MenuRow { kind: MenuKind::Child, ..item.row.clone() });
                    places.push((index, Some(child)));
                }
            }
        }
        sync(&menu.rows, rows);
        *menu.places.borrow_mut() = places;
    }

    /// Menüyü ekrana sığdırır. `at`: açık menünün yeri; yoksa imlecin yanı.
    fn place_menu(&self, at: Option<PhysicalPosition>) {
        let menu = self.menu.window.borrow();
        let Some(window) = menu.as_ref() else { return };
        let scale = self.window.window().scale_factor();
        // ui/menu.slint içindeki ölçüler: kenar 6, satır 34, çizgi 9
        let mut size = LogicalSize::new(200.0, 12.0);
        for row in self.menu.rows.iter() {
            if row.kind == MenuKind::Separator {
                size.height += 9.0;
                continue;
            }
            size.height += 34.0;
            let measure = |text: SharedString| {
                window.set_probe(text);
                window.get_probe_width()
            };
            let start = if row.kind == MenuKind::Child { 56.0 } else { 37.0 };
            let end = if !row.hint.is_empty() { measure(row.hint.clone()) + 28.0 } else if row.kind == MenuKind::Group { 34.0 } else { 14.0 };
            size.width = size.width.max(12.0 + start + measure(row.text.clone()) + end);
        }
        size.width = size.width.min(400.0).ceil();
        let (width, height) = ((size.width * scale).round() as i32, (size.height * scale).round() as i32);
        let (cursor, area) = win::cursor();
        let to = match at {
            Some(at) => inside((at.x, at.y), (width, height), area),
            None => beside(cursor, (width, height), area, self.rtl()),
        };
        let to = PhysicalPosition::new(to.0, to.1);
        window.window().set_size(size);
        window.window().set_position(to);
    }

    fn choose_menu(self: &Rc<Self>, index: i32) {
        let Some((top, child)) = usize::try_from(index).ok().and_then(|i| self.menu.places.borrow().get(i).copied()) else { return };
        let (kind, id) = {
            let items = self.menu.items.borrow();
            let item = child.map_or(&items[top], |c| &items[top].children[c]);
            (item.row.kind, item.id.clone())
        };
        match kind {
            MenuKind::Separator => {}
            MenuKind::Group => {
                self.menu.open_group.set(if self.menu.open_group.get() == Some(top) { None } else { Some(top) });
                self.fill_menu();
                let at = self.menu.window.borrow().as_ref().map(|w| w.window().position());
                self.place_menu(at);
            }
            _ => {
                let done = self.menu.done.borrow_mut().take();
                self.close_menu();
                if let Some(done) = done {
                    done(self, &id);
                }
            }
        }
    }

    fn menu_key(self: &Rc<Self>, key: &str) {
        let is = |k: Key| key == SharedString::from(k).as_str();
        let current = self.menu.window.borrow().as_ref().map_or(-1, |w| w.get_current());
        let rows: Vec<MenuRow> = self.menu.rows.iter().collect();
        let count = rows.len() as i32;
        // Çizgileri atlayarak sıradaki satır
        let step = |from: i32, by: i32| {
            let mut to = from;
            for _ in 0..count {
                to = (to + by).rem_euclid(count);
                if rows[to as usize].kind != MenuKind::Separator {
                    break;
                }
            }
            to
        };
        let to = match () {
            _ if is(Key::Escape) => return self.close_menu(),
            _ if is(Key::Return) || key == " " => return self.choose_menu(current),
            _ if is(Key::RightArrow) || is(Key::LeftArrow) => {
                if rows.get(current.max(0) as usize).is_some_and(|r| r.kind == MenuKind::Group) {
                    self.choose_menu(current);
                }
                return;
            }
            _ if is(Key::DownArrow) => step(current, 1),
            _ if is(Key::UpArrow) => step(if current < 0 { 0 } else { current }, -1),
            _ if is(Key::Home) => step(-1, 1),
            _ if is(Key::End) => step(0, -1),
            _ => {
                // Baş harfle atlama
                let letter = key.to_lowercase();
                let matching = (1..=count).map(|by| (current.max(-1) + by).rem_euclid(count)).find(|i| {
                    let row = &rows[*i as usize];
                    row.kind != MenuKind::Separator && row.text.to_lowercase().starts_with(&letter)
                });
                match matching {
                    Some(index) if !letter.is_empty() => index,
                    _ => return,
                }
            }
        };
        if let Some(window) = self.menu.window.borrow().as_ref() {
            window.set_current(to);
        }
    }
}

type Area = (i32, i32, i32, i32);

/// Ekran alanından taşmayan yer.
fn inside(at: (i32, i32), size: (i32, i32), area: Area) -> (i32, i32) {
    (at.0.min(area.2 - size.0 - 4).max(area.0 + 4), at.1.min(area.3 - size.1 - 4).max(area.1 + 4))
}

/// İmlecin yanı; altta yer yoksa üstü.
fn beside(cursor: (i32, i32), size: (i32, i32), area: Area, rtl: bool) -> (i32, i32) {
    let x = if rtl { cursor.0 - size.0 } else { cursor.0 };
    let y = if cursor.1 + size.1 > area.3 { cursor.1 - size.1 } else { cursor.1 };
    inside((x, y), size, area)
}

/// Aynı düğmenin menüsünü tanımak için.
fn signature(item: &MenuItem) -> String {
    format!("{}{}", item.id, item.row.text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn menus_stay_on_the_screen() {
        let area = (0, 0, 2560, 1380);
        let size = (250, 378);
        assert_eq!(beside((100, 100), size, area, false), (100, 100));
        assert_eq!(beside((1699, 1281), size, area, false), (1699, 903));
        assert_eq!(beside((2550, 100), size, area, false), (2306, 100));
        assert_eq!(beside((100, 100), size, area, true), (4, 100));
        assert_eq!(beside((-3000, 900), size, (-3840, -357, -1440, 933), false), (-3000, 522));
        // Açılan seçeneklerle uzayan menü yukarı kayar
        assert_eq!(inside((300, 1100), size, area), (300, 998));
    }
}
