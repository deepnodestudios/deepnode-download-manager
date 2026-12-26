//! Seçili indirmenin ayrıntı paneli: durum, sorun ve çözümü, bilgiler.

use ddm_core::item::{Item, Status};
use slint::{ModelRc, VecModel};

use crate::list::{can_pause, can_start, is_problem, is_retrying};
use crate::texts::{self, speed, time_left};
use crate::view::{sync, App};
use crate::{win, Detail, Fact};

/// Soruna karşı önerilen düğme: (eylem, metin)
fn remedy(kind: &str) -> (&'static str, &'static str) {
    match kind {
        "expired" => ("refresh", "renew_link"),
        "login" | "unavailable" => ("open-source", "open_page"),
        "unsupported" => ("", ""),
        _ => ("start", "try_again"),
    }
}

impl App {
    pub fn set_details(&self, open: bool) {
        self.list.borrow_mut().look.details = open;
        self.window.set_details_open(open);
        self.window.invoke_focus_list();
        self.refresh();
    }

    pub fn show_details(&self, item: Option<&Item>) {
        if !self.window.get_details_open() {
            return;
        }
        let Some(item) = item else {
            self.window.set_detail(Detail::default());
            return sync(&self.facts, vec![]);
        };
        let lang = self.lang();
        let mut detail = Detail {
            id: item.id.as_str().into(),
            name: Self::shown_name(item).into(),
            category: item.category.as_str().into(),
            status: self.status_text(item).into(),
            tone: Self::tone(item),
            fraction: item.percentage() as f32 / 100.0,
            percent: self.percent(item.percentage()).into(),
            amount: self.amount(item).into(),
            speed: speed(lang, item.speed).into(),
            remaining: time_left(lang, item.eta).into(),
            running: item.status == Status::Downloading,
            completed: item.status == Status::Completed,
            can_pause: can_pause(item),
            can_start: can_start(item),
            ..Detail::default()
        };
        if item.virus_alert {
            detail.problem = self.tr("virus_title").into();
            detail.advice = self.tr("virus_advice").into();
        } else if item.status == Status::Error {
            let message = item.error_msg.as_deref().unwrap_or_default();
            let kind = texts::error_key(message);
            let (action, text) = if is_retrying(item) { ("start", "try_now") } else { remedy(kind) };
            detail.problem = self.tr(if kind.is_empty() { "err_other".into() } else { format!("err_{kind}") }.as_str()).into();
            detail.advice = match item.retry_at {
                Some(at) => self.fill("will_retry", &[("time", &win::date_time(at).1)]),
                None => self.tr(if kind.is_empty() { "fix_other".into() } else { format!("fix_{kind}") }.as_str()),
            }
            .into();
            detail.fix = action.into();
            detail.fix_text = if text.is_empty() { String::new() } else { self.tr(text) }.into();
        }
        self.window.set_detail(detail);

        let parts: Vec<f32> = item.segments.iter().map(|s| if s.total > 0 { s.downloaded as f32 / s.total as f32 } else { 0.0 }).collect();
        self.window.set_parts(ModelRc::new(VecModel::from(parts)));
        sync(&self.facts, self.facts_of(item));
    }

    fn facts_of(&self, item: &Item) -> Vec<Fact> {
        let mut facts = vec![];
        let mut add = |key: &str, value: String, action: &str| {
            if !value.is_empty() {
                facts.push(Fact { label: self.tr(key).into(), value: value.into(), action: action.into() });
            }
        };
        let short = |text: &str| match text.char_indices().nth(150) {
            Some((at, _)) => format!("{}…", &text[..at]),
            None => text.to_string(),
        };
        let folder = item.path().and_then(|p| p.parent()).map(|p| p.to_string_lossy().into_owned()).unwrap_or_else(|| item.save_dir.clone());
        add("folder", folder, "reveal");
        add("link", short(&item.url), "copy-url");
        let page = item.public().referer.filter(|r| r.starts_with("http") && *r != item.url).unwrap_or_default();
        add("found_on", short(&page), "open-source");
        let (date, time) = win::date_time(item.added_at());
        add("added", format!("{date} {time}"), "");
        add("category", self.category_name(&item.category), "");
        if item.is_video() {
            add("quality", self.quality_name(item.quality.as_deref().unwrap_or("best")), "");
        }
        if item.status != Status::Completed {
            let queues = self.core.store.queues();
            if queues.len() > 1 {
                add("queue", queues.iter().find(|q| q.id == item.queue_id).map(|q| self.queue_name(q)).unwrap_or_default(), "");
            }
            if item.speed_limit_kbps > 0 {
                add("speed_limit", speed(self.lang(), item.speed_limit_kbps * 1024), "");
            }
            if item.segments.len() > 1 {
                add("parts", item.segments.len().to_string(), "");
            }
        }
        add("sha256", item.checksum.clone().filter(|c| c.len() == 64).unwrap_or_default(), "copy-hash");
        if is_problem(item) {
            add("technical", short(item.error_msg.as_deref().unwrap_or_default()), "copy-error");
        }
        facts
    }

    /// "1080p", "En iyi kalite"; tek biçim seçildiyse adı anlamsızdır, gösterilmez.
    pub fn quality_name(&self, quality: &str) -> String {
        match quality {
            "best" => self.tr("q_best"),
            "audio" => self.tr("q_audio"),
            height if height.parse::<u32>().is_ok() => format!("{height}p"),
            _ => String::new(),
        }
    }
}
